//! The tenant rules (`app_base::tenant_profiles`) as this window uses them: the rule of the org
//! the window shows wins over the window's own settings.
//!
//! The rules file is shared by every window, so a change reads it again first and writes it at
//! once. The demo keeps its rules in memory and never touches the file.
use std::path::PathBuf;

use app_base::appearance::{self, AppearanceSettings};
use app_base::orgs::Org;
use app_base::tenant_profiles::{TenantRule, TenantRules};
use gpui_kit::*;
use store::Store;

/// Set in the store once its saved scheme has been copied into its org's rule.
const SCHEME_ADOPTED_KEY: &str = "tenant_profiles.scheme_adopted";

#[derive(Debug, Clone, Default)]
pub struct TenantProfile {
    /// `None` in the demo: the rules stay in memory.
    path: Option<PathBuf>,
    rules: TenantRules,
    /// The org this window shows, `None` until the account's org list is known.
    org: Option<Org>,
}

impl Global for TenantProfile {}

impl TenantProfile {
    pub fn open(demo: bool, org: Option<Org>) -> TenantProfile {
        let path = if demo {
            None
        } else {
            TenantRules::default_path()
        };
        let rules = path.as_deref().map(TenantRules::load).unwrap_or_default();
        TenantProfile { path, rules, org }
    }

    pub fn org(&self) -> Option<&Org> {
        self.org.as_ref()
    }

    pub fn rules(&self) -> &TenantRules {
        &self.rules
    }

    /// The rule of the org this window shows.
    pub fn rule(&self) -> Option<&TenantRule> {
        self.rules.rule(&self.org.as_ref()?.id)
    }

    pub fn appearance(&self, base: AppearanceSettings) -> AppearanceSettings {
        match self.rule() {
            Some(rule) => rule.appearance(base),
            None => base,
        }
    }

    /// Copies the scheme this store saved into its org's rule, once per store. A store whose org
    /// is not known yet tries again at the next start. The saved scheme stays in the store.
    pub fn adopt_saved_scheme(&mut self, store: &Store) {
        let Some(org) = self.org.clone() else {
            return;
        };
        if self.path.is_none() || store.meta(SCHEME_ADOPTED_KEY).ok().flatten().is_some() {
            return;
        }
        let saved = appearance::saved_scheme(store);
        let saved_ok = self.change(|rules| {
            rules.adopt_saved_scheme(&org, saved);
        });
        if saved_ok {
            let _ = store.set_meta(SCHEME_ADOPTED_KEY, "1");
        }
    }

    /// Reads the file again, applies `change`, drops empty rules and writes the file. False when
    /// the file could not be written; the change still holds for this window.
    fn change(&mut self, change: impl FnOnce(&mut TenantRules)) -> bool {
        if let Some(path) = &self.path {
            self.rules = TenantRules::load(path);
        }
        let before = self.rules.clone();
        change(&mut self.rules);
        self.rules.prune();
        let Some(path) = &self.path else {
            return true;
        };
        if self.rules == before {
            return true;
        }
        match self.rules.save(path) {
            Ok(()) => true,
            Err(error) => {
                app_base::diagnostics::record(format!("tenant rules not saved: {error}"));
                false
            }
        }
    }
}

pub fn install(profile: TenantProfile, cx: &mut App) {
    cx.set_global(profile);
}

pub fn org(cx: &App) -> Option<Org> {
    cx.try_global::<TenantProfile>()
        .and_then(|profile| profile.org.clone())
}

/// The rule of the org this window shows.
pub fn rule(cx: &App) -> Option<TenantRule> {
    cx.try_global::<TenantProfile>()
        .and_then(|profile| profile.rule().cloned())
}

pub fn rule_of(tenant_id: &str, cx: &App) -> Option<TenantRule> {
    cx.try_global::<TenantProfile>()
        .and_then(|profile| profile.rules.rule(tenant_id).cloned())
}

pub fn rules(cx: &App) -> TenantRules {
    cx.try_global::<TenantProfile>()
        .map(|profile| profile.rules.clone())
        .unwrap_or_default()
}

pub fn appearance(base: AppearanceSettings, cx: &App) -> AppearanceSettings {
    match cx.try_global::<TenantProfile>() {
        Some(profile) => profile.appearance(base),
        None => base,
    }
}

/// Names the org this window shows once it is known after the start, as in the demo.
pub fn set_org(org: Option<Org>, cx: &mut App) {
    if let Some(profile) = cx.try_global::<TenantProfile>()
        && profile.org == org
    {
        return;
    }
    let mut profile = cx
        .try_global::<TenantProfile>()
        .cloned()
        .unwrap_or_default();
    profile.org = org;
    cx.set_global(profile);
}

/// Changes the rules and saves them. Nothing happens without the global.
pub fn change(cx: &mut App, change: impl FnOnce(&mut TenantRules)) {
    if cx.try_global::<TenantProfile>().is_none() {
        return;
    }
    cx.update_global::<TenantProfile, _>(|profile, _| {
        profile.change(change);
    });
}

/// Changes the rule of the org this window shows, made when there is none. Nothing happens while
/// the org is not known.
pub fn change_rule(cx: &mut App, change_rule: impl FnOnce(&mut TenantRule)) {
    let Some(org) = org(cx) else {
        return;
    };
    change(cx, |rules| change_rule(rules.rule_mut(&org)));
}

/// Demo rules, so the Profiles page has something to show.
pub fn seed_demo(cx: &mut App) {
    let org = Org {
        id: "demo-org-fabrikam".to_owned(),
        name: "Fabrikam".to_owned(),
        guest: true,
    };
    change(cx, |rules| {
        let rule = rules.rule_mut(&org);
        rule.color_scheme = Some("teams".to_owned());
        rule.theme = Some(appearance::ThemeChoice::Light.key().to_owned());
        rule.mute_sounds = Some(true);
    });
}

#[cfg(test)]
mod tests {
    use app_base::appearance::{self, AppearanceSettings};
    use app_base::orgs::Org;
    use app_base::tenant_profiles::TenantRules;
    use store::Store;

    use super::TenantProfile;

    fn org() -> Org {
        Org {
            id: "00000000-0000-0000-0000-00000000c0de".to_owned(),
            name: "Contoso".to_owned(),
            guest: true,
        }
    }

    #[test]
    fn the_rule_of_the_shown_org_wins() {
        let mut profile = TenantProfile::open(true, Some(org()));
        profile.change(|rules| rules.rule_mut(&org()).color_scheme = Some("ssw".to_owned()));
        let resolved = profile.appearance(AppearanceSettings::default());
        assert_eq!(resolved.color_scheme.id, "ssw");
        let elsewhere = TenantProfile {
            org: None,
            ..profile.clone()
        };
        assert_eq!(
            elsewhere.appearance(AppearanceSettings::default()),
            AppearanceSettings::default()
        );
    }

    #[test]
    fn the_demo_never_adopts_a_scheme_into_the_file() {
        let store = Store::open_in_memory().expect("store");
        let ssw = app_base::theme::scheme_by_id("ssw").expect("ssw");
        appearance::save(
            &store,
            &AppearanceSettings {
                color_scheme: ssw,
                ..AppearanceSettings::default()
            },
        );
        let mut profile = TenantProfile::open(true, Some(org()));
        profile.adopt_saved_scheme(&store);
        assert!(profile.rules.tenants.is_empty());
    }

    #[test]
    fn a_saved_scheme_is_adopted_once() {
        let folder = tempfile::tempdir().expect("temp folder");
        let store = Store::open_in_memory().expect("store");
        let ssw = app_base::theme::scheme_by_id("ssw").expect("ssw");
        appearance::save(
            &store,
            &AppearanceSettings {
                color_scheme: ssw,
                ..AppearanceSettings::default()
            },
        );
        let path = folder.path().join(app_base::tenant_profiles::RULES_FILE);
        let mut profile = TenantProfile {
            path: Some(path.clone()),
            rules: TenantRules::default(),
            org: Some(org()),
        };
        profile.adopt_saved_scheme(&store);
        assert_eq!(
            TenantRules::load(&path)
                .rule(&org().id)
                .and_then(|rule| rule.color_scheme.clone())
                .as_deref(),
            Some("ssw")
        );
        // The user clears the rule; the next start does not bring it back.
        profile.change(|rules| rules.remove(&org().id));
        profile.adopt_saved_scheme(&store);
        assert!(TenantRules::load(&path).tenants.is_empty());
        assert_eq!(appearance::saved_scheme(&store), Some(ssw));
    }
}
