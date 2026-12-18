//! Settings for one org (tenant) that win over the app's own settings in every window that opens
//! that org, whichever account opens it.
//!
//! The rules live in one file beside the sign-in browser choice, shared by all accounts and
//! windows. A field without a value means the window uses its normal setting.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::appearance::{AppearanceSettings, ThemeChoice, nearest_zoom_step};
use crate::orgs::Org;
use crate::theme::{self, ColorScheme};

pub const RULES_FILE: &str = "rusty-teams-tenant-profiles.json";

/// A setting that a tenant rule can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scoped {
    ColorScheme,
    Theme,
    Zoom,
    SignInBrowser,
    MuteNotifications,
    MuteSounds,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TenantRule {
    pub tenant_id: String,
    /// The org name when the rule was last written, for display only.
    #[serde(default)]
    pub name: String,
    /// A color scheme id from `theme::SCHEMES`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<String>,
    /// A `ThemeChoice` key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f32>,
    /// The browser program path; an empty string is Automatic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_browser: Option<String>,
    /// No banners and no sounds for messages of this org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_notifications: Option<bool>,
    /// Banners without a sound for messages of this org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_sounds: Option<bool>,
}

impl TenantRule {
    pub fn new(org: &Org) -> TenantRule {
        TenantRule {
            tenant_id: org.id.clone(),
            name: org.name.clone(),
            ..TenantRule::default()
        }
    }

    pub fn has(&self, setting: Scoped) -> bool {
        match setting {
            Scoped::ColorScheme => self.color_scheme.is_some(),
            Scoped::Theme => self.theme.is_some(),
            Scoped::Zoom => self.zoom.is_some(),
            Scoped::SignInBrowser => self.sign_in_browser.is_some(),
            Scoped::MuteNotifications => self.mute_notifications.is_some(),
            Scoped::MuteSounds => self.mute_sounds.is_some(),
        }
    }

    pub fn clear(&mut self, setting: Scoped) {
        match setting {
            Scoped::ColorScheme => self.color_scheme = None,
            Scoped::Theme => self.theme = None,
            Scoped::Zoom => self.zoom = None,
            Scoped::SignInBrowser => self.sign_in_browser = None,
            Scoped::MuteNotifications => self.mute_notifications = None,
            Scoped::MuteSounds => self.mute_sounds = None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.color_scheme.is_none()
            && self.theme.is_none()
            && self.zoom.is_none()
            && self.sign_in_browser.is_none()
            && self.mute_notifications.is_none()
            && self.mute_sounds.is_none()
    }

    /// The rule's scheme while the app still has it.
    pub fn scheme(&self) -> Option<&'static ColorScheme> {
        self.color_scheme.as_deref().and_then(theme::scheme_by_id)
    }

    pub fn theme_choice(&self) -> Option<ThemeChoice> {
        self.theme.as_deref().and_then(ThemeChoice::from_key)
    }

    pub fn zoom_step(&self) -> Option<f32> {
        self.zoom
            .filter(|zoom| zoom.is_finite())
            .map(nearest_zoom_step)
    }

    pub fn notifications_muted(&self) -> bool {
        self.mute_notifications == Some(true)
    }

    pub fn sounds_muted(&self) -> bool {
        self.notifications_muted() || self.mute_sounds == Some(true)
    }

    /// `base` with this rule's appearance values on top. A value the app does not know is skipped.
    pub fn appearance(&self, base: AppearanceSettings) -> AppearanceSettings {
        AppearanceSettings {
            color_scheme: self.scheme().unwrap_or(base.color_scheme),
            theme: self.theme_choice().unwrap_or(base.theme),
            zoom: self.zoom_step().unwrap_or(base.zoom),
            ..base
        }
    }

    /// Takes the values of `settings` for the appearance fields this rule holds.
    pub fn absorb(&mut self, settings: &AppearanceSettings) {
        if self.color_scheme.is_some() {
            self.color_scheme = Some(settings.color_scheme.id.to_owned());
        }
        if self.theme.is_some() {
            self.theme = Some(settings.theme.key().to_owned());
        }
        if self.zoom.is_some() {
            self.zoom = Some(settings.zoom);
        }
    }

    /// Starts holding `setting` with its value in `settings`. Only appearance fields.
    pub fn hold(&mut self, setting: Scoped, settings: &AppearanceSettings) {
        match setting {
            Scoped::ColorScheme => self.color_scheme = Some(settings.color_scheme.id.to_owned()),
            Scoped::Theme => self.theme = Some(settings.theme.key().to_owned()),
            Scoped::Zoom => self.zoom = Some(settings.zoom),
            Scoped::SignInBrowser | Scoped::MuteNotifications | Scoped::MuteSounds => {}
        }
    }
}

/// The values of `settings` for the fields `rule` does not hold, the others from `base`: what
/// the window saves as its own setting when `settings` is shown.
pub fn unscoped(
    base: AppearanceSettings,
    settings: &AppearanceSettings,
    rule: Option<&TenantRule>,
) -> AppearanceSettings {
    let holds = |setting| rule.is_some_and(|rule| rule.has(setting));
    AppearanceSettings {
        color_scheme: if holds(Scoped::ColorScheme) {
            base.color_scheme
        } else {
            settings.color_scheme
        },
        theme: if holds(Scoped::Theme) {
            base.theme
        } else {
            settings.theme
        },
        zoom: if holds(Scoped::Zoom) {
            base.zoom
        } else {
            settings.zoom
        },
        app_icon: settings.app_icon,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TenantRules {
    #[serde(default)]
    pub tenants: Vec<TenantRule>,
}

impl TenantRules {
    /// Beside the sign-in browser choice in the user's data folder, shared by every account.
    pub fn default_path() -> Option<PathBuf> {
        directories::BaseDirs::new().map(|dirs| dirs.data_dir().join(RULES_FILE))
    }

    /// A missing or unreadable file has no rules.
    pub fn load(path: &Path) -> TenantRules {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes a temporary file and renames it, so another window never reads half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let folder = path
            .parent()
            .ok_or_else(|| std::io::Error::other("no folder"))?;
        std::fs::create_dir_all(folder)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn rule(&self, tenant_id: &str) -> Option<&TenantRule> {
        self.tenants
            .iter()
            .find(|rule| rule.tenant_id.eq_ignore_ascii_case(tenant_id))
    }

    /// The rule of `org`, made when there is none. Its name follows the org's current name.
    pub fn rule_mut(&mut self, org: &Org) -> &mut TenantRule {
        let index = match self
            .tenants
            .iter()
            .position(|rule| rule.tenant_id.eq_ignore_ascii_case(&org.id))
        {
            Some(index) => index,
            None => {
                self.tenants.push(TenantRule::new(org));
                self.tenants.len() - 1
            }
        };
        let rule = &mut self.tenants[index];
        if !org.name.trim().is_empty() {
            rule.name = org.name.clone();
        }
        rule
    }

    pub fn remove(&mut self, tenant_id: &str) {
        self.tenants
            .retain(|rule| !rule.tenant_id.eq_ignore_ascii_case(tenant_id));
    }

    /// Drops rules that hold no setting.
    pub fn prune(&mut self) {
        self.tenants.retain(|rule| !rule.is_empty());
    }

    /// Copies the scheme a window of `org` saved as its own setting into the org's rule, unless
    /// the rule has a scheme already or the saved scheme is the default. True when it changed.
    pub fn adopt_saved_scheme(&mut self, org: &Org, saved: Option<&'static ColorScheme>) -> bool {
        let Some(saved) = saved.filter(|scheme| scheme.id != theme::default_scheme().id) else {
            return false;
        };
        if self
            .rule(&org.id)
            .is_some_and(|rule| rule.color_scheme.is_some())
        {
            return false;
        }
        self.rule_mut(org).color_scheme = Some(saved.id.to_owned());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTOSO: &str = "00000000-0000-0000-0000-00000000c0de";
    const FABRIKAM: &str = "00000000-0000-0000-0000-0000000fab01";

    fn org(id: &str, name: &str) -> Org {
        Org {
            id: id.into(),
            name: name.into(),
            guest: true,
        }
    }

    fn scheme(id: &str) -> &'static ColorScheme {
        theme::scheme_by_id(id).expect("known scheme")
    }

    #[test]
    fn a_rule_wins_only_for_the_fields_it_holds() {
        let base = AppearanceSettings {
            color_scheme: scheme("teams"),
            theme: ThemeChoice::Light,
            zoom: 1.25,
            ..AppearanceSettings::default()
        };
        let rule = TenantRule {
            tenant_id: CONTOSO.into(),
            color_scheme: Some("ssw".into()),
            zoom: Some(0.9),
            ..TenantRule::default()
        };
        let resolved = rule.appearance(base);
        assert_eq!(resolved.color_scheme.id, "ssw");
        assert_eq!(resolved.theme, ThemeChoice::Light);
        assert_eq!(resolved.zoom, 0.9);
        assert_eq!(TenantRule::default().appearance(base), base);
    }

    #[test]
    fn unknown_rule_values_fall_back_to_the_normal_setting() {
        let base = AppearanceSettings::default();
        let rule = TenantRule {
            tenant_id: CONTOSO.into(),
            color_scheme: Some("solarized".into()),
            theme: Some("sepia".into()),
            zoom: Some(f32::NAN),
            ..TenantRule::default()
        };
        assert_eq!(rule.appearance(base), base);
        let odd_zoom = TenantRule {
            zoom: Some(1.3),
            ..TenantRule::default()
        };
        assert_eq!(odd_zoom.zoom_step(), Some(1.25));
    }

    #[test]
    fn a_change_goes_to_the_rule_or_to_the_window_setting() {
        let base = AppearanceSettings::default();
        let mut rule = TenantRule {
            tenant_id: CONTOSO.into(),
            color_scheme: Some("ssw".into()),
            ..TenantRule::default()
        };
        let shown = AppearanceSettings {
            color_scheme: scheme("teams"),
            theme: ThemeChoice::Light,
            ..base
        };
        rule.absorb(&shown);
        assert_eq!(rule.color_scheme.as_deref(), Some("teams"));
        assert_eq!(rule.theme, None);
        let own = unscoped(base, &shown, Some(&rule));
        assert_eq!(own.color_scheme.id, base.color_scheme.id);
        assert_eq!(own.theme, ThemeChoice::Light);
        assert_eq!(unscoped(base, &shown, None), shown);
    }

    #[test]
    fn holding_and_clearing_a_setting() {
        let mut rule = TenantRule::new(&org(CONTOSO, "Contoso"));
        assert!(rule.is_empty());
        let shown = AppearanceSettings {
            zoom: 1.5,
            ..AppearanceSettings::default()
        };
        rule.hold(Scoped::Zoom, &shown);
        assert!(rule.has(Scoped::Zoom));
        assert_eq!(rule.zoom, Some(1.5));
        rule.clear(Scoped::Zoom);
        assert!(rule.is_empty());
    }

    #[test]
    fn muted_notifications_also_mute_sounds() {
        let mut rule = TenantRule::new(&org(CONTOSO, "Contoso"));
        assert!(!rule.sounds_muted());
        rule.mute_sounds = Some(true);
        assert!(rule.sounds_muted() && !rule.notifications_muted());
        rule.mute_sounds = None;
        rule.mute_notifications = Some(true);
        assert!(rule.sounds_muted() && rule.notifications_muted());
    }

    #[test]
    fn rules_are_found_by_tenant_id_and_keep_the_org_name_current() {
        let mut rules = TenantRules::default();
        rules.rule_mut(&org(CONTOSO, "Contoso")).zoom = Some(1.1);
        rules
            .rule_mut(&org(&CONTOSO.to_uppercase(), "Contoso Ltd"))
            .theme = Some("light".into());
        assert_eq!(rules.tenants.len(), 1);
        let rule = rules.rule(CONTOSO).expect("rule");
        assert_eq!(rule.name, "Contoso Ltd");
        assert_eq!(rule.zoom, Some(1.1));
        rules.rule_mut(&org(FABRIKAM, "Fabrikam"));
        rules.prune();
        assert!(rules.rule(FABRIKAM).is_none());
        rules.remove(CONTOSO);
        assert!(rules.tenants.is_empty());
    }

    #[test]
    fn the_file_round_trips_and_skips_empty_fields() {
        let folder = tempfile::tempdir().expect("temp folder");
        let path = folder.path().join("nested").join(RULES_FILE);
        assert_eq!(TenantRules::load(&path), TenantRules::default());
        let mut rules = TenantRules::default();
        let rule = rules.rule_mut(&org(CONTOSO, "Contoso"));
        rule.color_scheme = Some("ssw".into());
        rule.sign_in_browser = Some(String::new());
        rule.mute_sounds = Some(true);
        rules.save(&path).expect("saved");
        assert_eq!(TenantRules::load(&path), rules);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("\"sign_in_browser\": \"\""));
        assert!(!text.contains("\"theme\""));
        std::fs::write(&path, "not json").expect("written");
        assert_eq!(TenantRules::load(&path), TenantRules::default());
    }

    #[test]
    fn a_saved_scheme_becomes_the_rule_once_and_never_replaces_one() {
        let mut rules = TenantRules::default();
        let contoso = org(CONTOSO, "Contoso");
        assert!(!rules.adopt_saved_scheme(&contoso, None));
        assert!(!rules.adopt_saved_scheme(&contoso, Some(theme::default_scheme())));
        assert!(rules.tenants.is_empty());
        assert!(rules.adopt_saved_scheme(&contoso, Some(scheme("ssw"))));
        assert!(!rules.adopt_saved_scheme(&contoso, Some(scheme("teams"))));
        assert_eq!(
            rules
                .rule(CONTOSO)
                .and_then(|rule| rule.color_scheme.as_deref()),
            Some("ssw")
        );
    }
}
