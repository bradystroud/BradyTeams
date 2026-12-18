use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use app_base::tenant_profiles::{Scoped, TenantRule};

use super::rows::{caption, control_row, switch, text_button};
use crate::active_appearance;
use crate::app_state::AppState;
use crate::appearance;
use crate::i18n::{tr, tr_with};
use crate::tenant_profile;
use crate::theme;

const SUMMARY_SEPARATOR: &str = " · ";

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let active = tenant_profile::org(cx);
    let rules = tenant_profile::rules(cx);
    let mut orgs: Vec<(String, String)> = app
        .read(cx)
        .orgs
        .list
        .iter()
        .map(|org| (org.id.clone(), org.name.clone()))
        .collect();
    for rule in &rules.tenants {
        if !orgs
            .iter()
            .any(|(id, _)| id.eq_ignore_ascii_case(&rule.tenant_id))
        {
            let name = if rule.name.trim().is_empty() {
                rule.tenant_id.clone()
            } else {
                rule.name.clone()
            };
            orgs.push((rule.tenant_id.clone(), name));
        }
    }
    let rows: Vec<Div> = orgs
        .into_iter()
        .enumerate()
        .map(|(index, (id, name))| {
            let rule = rules.rule(&id);
            let title = if active.as_ref().is_some_and(|org| org.id == id) {
                tr_with("settings.profiles.this_window", &[("name", &name)])
            } else {
                name
            };
            let detail = rule
                .map(summary)
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| tr("settings.profiles.none"));
            let clear = rule.map(|_| {
                text_button(
                    SharedString::from(format!("settings-profile-clear-{index}")),
                    tr("settings.profiles.clear"),
                )
                .on_click(move |_, _, cx| {
                    tenant_profile::change(cx, |rules| rules.remove(&id));
                    active_appearance::reapply(cx);
                })
            });
            control_row(title, detail, div().flex_none().children(clear))
        })
        .collect();
    let empty = rows.is_empty().then(|| {
        control_row(
            tr("settings.profiles.empty"),
            tr("settings.profiles.empty_detail"),
            div(),
        )
    });
    v_flex()
        .w_full()
        .child(control_row(
            tr("settings.profiles.intro"),
            tr("settings.profiles.intro_detail"),
            div(),
        ))
        .child(caption(tr("settings.profiles.caption")))
        .children(rows)
        .children(empty)
}

/// The settings a rule holds, in words.
fn summary(rule: &TenantRule) -> String {
    let mut parts = Vec::new();
    if let Some(scheme) = rule.scheme() {
        parts.push(format!(
            "{}: {}",
            tr("settings.appearance.color_scheme"),
            scheme.name
        ));
    }
    if let Some(choice) = rule.theme_choice() {
        parts.push(format!(
            "{}: {}",
            tr("settings.appearance.theme"),
            choice.label()
        ));
    }
    if let Some(zoom) = rule.zoom_step() {
        parts.push(format!(
            "{}: {}%",
            tr("settings.profiles.zoom"),
            appearance::zoom_percent(zoom)
        ));
    }
    if let Some(browser) = &rule.sign_in_browser {
        parts.push(format!(
            "{}: {}",
            tr("settings.profiles.sign_in_browser"),
            browser_name(browser)
        ));
    }
    if rule.notifications_muted() {
        parts.push(tr("settings.profiles.notifications_muted"));
    } else if rule.sounds_muted() {
        parts.push(tr("settings.profiles.sounds_muted"));
    }
    parts.join(SUMMARY_SEPARATOR)
}

/// `Microsoft Edge` for `/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge`.
fn browser_name(path: &str) -> String {
    if path.trim().is_empty() {
        return tr("settings.general.sign_in_browser_automatic");
    }
    let path = std::path::Path::new(path);
    path.components()
        .filter_map(|part| part.as_os_str().to_str())
        .find_map(|part| part.strip_suffix(".app"))
        .map(str::to_owned)
        .or_else(|| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// The "This org only" switch beside a setting. `None` while the window's org is not known.
pub fn org_only(
    id: &'static str,
    setting: Scoped,
    toggle: impl Fn(bool, &mut App) + 'static,
    cx: &App,
) -> Option<Stateful<Div>> {
    tenant_profile::org(cx)?;
    let on = tenant_profile::rule(cx).is_some_and(|rule| rule.has(setting));
    Some(
        h_flex()
            .id(id)
            .flex_none()
            .gap(px(8.))
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(theme::text_muted())
                    .child(tr("settings.profiles.org_only")),
            )
            .child(switch(on))
            .on_click(move |_, _, cx| toggle(!on, cx)),
    )
}

/// The "This org only" switch of an appearance setting.
pub fn appearance_org_only(id: &'static str, setting: Scoped, cx: &App) -> Option<Stateful<Div>> {
    org_only(
        id,
        setting,
        move |on, cx| active_appearance::set_org_only(setting, on, cx),
        cx,
    )
}

/// A row with a setting's control and, beside it, its "This org only" switch.
pub fn with_org_only(control: impl IntoElement, switch: Option<Stateful<Div>>) -> Div {
    h_flex()
        .flex_none()
        .gap(px(16.))
        .items_center()
        .children(switch)
        .child(control)
}

/// Rows for muting the window's org; empty while the org is not known.
pub fn mute_rows(cx: &App) -> Vec<Stateful<Div>> {
    let Some(org) = tenant_profile::org(cx) else {
        return Vec::new();
    };
    let rule = tenant_profile::rule(cx);
    let notifications = rule.as_ref().is_some_and(TenantRule::notifications_muted);
    let sounds = rule
        .as_ref()
        .is_some_and(|rule| rule.mute_sounds == Some(true));
    let row = |id: &'static str, title: String, detail: String, on: bool, setting: Scoped| {
        super::rows::toggle_row(id, title, detail, theme::text_muted(), on).on_click(
            move |_, _, cx| {
                tenant_profile::change_rule(cx, |rule| match (setting, on) {
                    (Scoped::MuteNotifications, false) => rule.mute_notifications = Some(true),
                    (Scoped::MuteSounds, false) => rule.mute_sounds = Some(true),
                    _ => rule.clear(setting),
                });
                cx.refresh_windows();
            },
        )
    };
    vec![
        row(
            "settings-org-mute-notifications",
            tr_with(
                "settings.profiles.mute_notifications",
                &[("name", &org.name)],
            ),
            tr("settings.profiles.mute_notifications_detail"),
            notifications,
            Scoped::MuteNotifications,
        ),
        row(
            "settings-org-mute-sounds",
            tr_with("settings.profiles.mute_sounds", &[("name", &org.name)]),
            tr("settings.profiles.mute_sounds_detail"),
            sounds,
            Scoped::MuteSounds,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::browser_name;

    #[test]
    fn a_browser_is_named_after_its_app() {
        assert_eq!(
            browser_name("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            "Microsoft Edge"
        );
        assert_eq!(
            browser_name("/usr/bin/microsoft-edge-stable"),
            "microsoft-edge-stable"
        );
    }
}
