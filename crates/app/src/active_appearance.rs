use gpui_kit::*;
use store::Store;

use app_base::tenant_profiles::{self, Scoped};

use crate::appearance::{self, AppIcon, AppearanceSettings, SystemTheme, ThemeChoice};
use crate::tenant_profile;
use crate::theme::{self, ColorScheme};
use crate::zoom;

#[derive(Default)]
pub struct ActiveAppearance {
    /// The window's own settings, as saved in its store.
    base: AppearanceSettings,
    /// What the window shows: `base` with the org's tenant rule on top.
    settings: AppearanceSettings,
    system: SystemTheme,
}

impl Global for ActiveAppearance {}

pub fn system_theme(appearance: WindowAppearance) -> SystemTheme {
    SystemTheme {
        dark: matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
        high_contrast: appearance::system_high_contrast(),
    }
}

pub fn install(store: &Store, cx: &mut App) {
    let base = appearance::load(store);
    let settings = tenant_profile::appearance(base, cx);
    let system = system_theme(cx.window_appearance());
    // Tests keep the fixed fallback accent, so they do not depend on the machine's setting.
    #[cfg(not(test))]
    theme::refresh_system_accent();
    theme::set_active_scheme(settings.color_scheme.id);
    theme::set_active_shade(settings.theme.shade(system));
    zoom::set_factor(settings.zoom);
    cx.set_global(ActiveAppearance {
        base,
        settings,
        system,
    });
}

/// Shows the window's own settings with the org's rule on top again, after the rule changed.
pub fn reapply(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveAppearance>() else {
        return;
    };
    let base = active.base;
    let system = active.system;
    let previous_zoom = active.settings.zoom;
    let settings = tenant_profile::appearance(base, cx);
    cx.set_global(ActiveAppearance {
        base,
        settings,
        system,
    });
    if (settings.zoom - previous_zoom).abs() > f32::EPSILON {
        zoom::set_factor(settings.zoom);
    }
    restyle(cx);
}

/// Starts or stops saving `setting` in the rule of the window's org. Starting keeps what the
/// window shows; stopping shows the window's own setting again.
pub fn set_org_only(setting: Scoped, on: bool, cx: &mut App) {
    let settings = current(cx);
    tenant_profile::change_rule(cx, |rule| {
        if on {
            rule.hold(setting, &settings);
        } else {
            rule.clear(setting);
        }
    });
    reapply(cx);
}

/// Applies a scheme and theme given on the command line (`--scheme`, `--theme`) for this
/// run only: nothing is saved, so the next start shows the stored choice again.
pub fn override_for_session(
    scheme: Option<&'static ColorScheme>,
    choice: Option<ThemeChoice>,
    cx: &mut App,
) {
    if scheme.is_none() && choice.is_none() {
        return;
    }
    let current = current(cx);
    let settings = AppearanceSettings {
        color_scheme: scheme.unwrap_or(current.color_scheme),
        theme: choice.unwrap_or(current.theme),
        ..current
    };
    let system = system(cx);
    let base = base(cx);
    cx.set_global(ActiveAppearance {
        base,
        settings,
        system,
    });
    restyle(cx);
}

/// Re-reads the system accent; the Native scheme repaints when it changed. AppKit sends no
/// GPUI event for an accent change, so this runs when the window gains focus.
pub fn refresh_system_accent(cx: &mut App) {
    if theme::refresh_system_accent() && theme::is_native() {
        theme::apply(cx);
        cx.refresh_windows();
    }
}

pub fn current(cx: &App) -> AppearanceSettings {
    cx.try_global::<ActiveAppearance>()
        .map(|active| active.settings)
        .unwrap_or_default()
}

fn system(cx: &App) -> SystemTheme {
    cx.try_global::<ActiveAppearance>()
        .map(|active| active.system)
        .unwrap_or_default()
}

fn base(cx: &App) -> AppearanceSettings {
    cx.try_global::<ActiveAppearance>()
        .map(|active| active.base)
        .unwrap_or_default()
}

/// Saves each field where it belongs: in the org's rule when the rule holds it, else in the
/// window's store.
fn store_settings(settings: AppearanceSettings, store: &Store, cx: &mut App) {
    let rule = tenant_profile::rule(cx);
    if rule.is_some() {
        tenant_profile::change_rule(cx, |rule| rule.absorb(&settings));
    }
    let base = tenant_profiles::unscoped(base(cx), &settings, rule.as_ref());
    appearance::save(store, &base);
    let system = system(cx);
    cx.set_global(ActiveAppearance {
        base,
        settings,
        system,
    });
}

fn restyle(cx: &mut App) {
    let active = cx.global::<ActiveAppearance>();
    let shade = active.settings.theme.shade(active.system);
    let scheme = active.settings.color_scheme.id;
    if theme::scheme().id != scheme || theme::shade() != shade {
        theme::set_active_scheme(scheme);
        theme::set_active_shade(shade);
        theme::apply(cx);
    }
    cx.refresh_windows();
}

pub fn set_color_scheme(scheme: &'static ColorScheme, store: &Store, cx: &mut App) {
    let current = current(cx);
    // The Native look follows the system's light or dark appearance like every Mac app.
    // Picking it switches a fixed Light or Dark theme to Follow; High contrast stays.
    let theme = if scheme.id == theme::NATIVE_ID
        && scheme.id != current.color_scheme.id
        && matches!(current.theme, ThemeChoice::Light | ThemeChoice::Dark)
    {
        ThemeChoice::FollowOperatingSystem
    } else {
        current.theme
    };
    let settings = AppearanceSettings {
        color_scheme: scheme,
        theme,
        ..current
    };
    store_settings(settings, store, cx);
    restyle(cx);
}

pub fn set_theme(choice: ThemeChoice, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        theme: choice,
        ..current(cx)
    };
    store_settings(settings, store, cx);
    restyle(cx);
}

pub fn system_appearance_changed(appearance: WindowAppearance, cx: &mut App) {
    let system = system_theme(appearance);
    if cx.try_global::<ActiveAppearance>().is_none() || self::system(cx) == system {
        return;
    }
    let settings = current(cx);
    let base = base(cx);
    cx.set_global(ActiveAppearance {
        base,
        settings,
        system,
    });
    restyle(cx);
}

/// The dock and app grid show the `.desktop` icon; it follows the chosen app icon.
#[cfg(target_os = "linux")]
pub fn show_app_icon_on_desktop(cx: &App) {
    let icon = current(cx).app_icon;
    app_base::linux_desktop::show_app_icon(icon.png(), icon == AppIcon::default());
}

pub fn set_zoom(zoom: f32, store: &Store, cx: &mut App) -> bool {
    let current = current(cx);
    if (current.zoom - zoom).abs() < f32::EPSILON {
        return false;
    }
    let settings = AppearanceSettings { zoom, ..current };
    store_settings(settings, store, cx);
    zoom::set_factor(zoom);
    cx.refresh_windows();
    true
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use gpui_kit::{TestAppContext, WindowAppearance};
    use store::Store;

    use super::{
        current, install, set_color_scheme, set_theme, set_zoom, system_appearance_changed,
    };
    use crate::appearance::{self, AppearanceSettings, ThemeChoice};
    use crate::theme::{self, Shade};

    /// The active scheme and shade are process-wide (`theme::set_active_scheme` and
    /// friends), and every test here writes and reads them end to end. The harness
    /// runs tests in parallel threads, so without this lock a sibling `install()`
    /// resets the scheme to the default between one test's write and its assertion.
    static THEME_STATE: Mutex<()> = Mutex::new(());

    fn theme_state() -> MutexGuard<'static, ()> {
        THEME_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[gpui_kit::test]
    fn switching_saves_and_applies_live(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            theme::set_thread_scheme(None);
            theme::set_thread_shade(None);
            assert_eq!(current(cx), AppearanceSettings::default());
            let teams = theme::scheme_by_id("teams").expect("teams scheme");
            set_color_scheme(teams, &store, cx);
            assert_eq!(theme::scheme().id, "teams");
            assert_eq!(theme::accent(), theme::color(teams.dark.accent));
            assert_eq!(appearance::load(&store), current(cx));
            set_theme(ThemeChoice::Light, &store, cx);
            assert_eq!(theme::shade(), Shade::Light);
            assert_eq!(theme::background(), theme::color(teams.light.background));
            assert_eq!(appearance::load(&store).theme, ThemeChoice::Light);
            set_color_scheme(theme::default_scheme(), &store, cx);
            set_theme(ThemeChoice::Dark, &store, cx);
            assert_eq!(theme::scheme().id, "bradyteams");
            assert_eq!(theme::shade(), Shade::Dark);
        });
    }

    #[gpui_kit::test]
    fn follow_os_tracks_the_window_appearance_at_runtime(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            set_theme(ThemeChoice::FollowOperatingSystem, &store, cx);
            system_appearance_changed(WindowAppearance::Dark, cx);
            assert_eq!(theme::shade(), Shade::Dark);
            system_appearance_changed(WindowAppearance::Light, cx);
            assert_eq!(theme::shade(), Shade::Light);
            set_theme(ThemeChoice::Dark, &store, cx);
            system_appearance_changed(WindowAppearance::Light, cx);
            assert_eq!(theme::shade(), Shade::Dark);
        });
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn picking_native_follows_the_system(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            theme::set_thread_scheme(None);
            theme::set_thread_shade(None);
            let native = theme::scheme_by_id(theme::NATIVE_ID).expect("native scheme");
            set_color_scheme(native, &store, cx);
            assert!(theme::is_native());
            assert_eq!(current(cx).theme, ThemeChoice::FollowOperatingSystem);
            set_color_scheme(theme::default_scheme(), &store, cx);
            set_theme(ThemeChoice::Dark, &store, cx);
            assert!(!theme::is_native());
        });
    }

    #[gpui_kit::test]
    fn a_setting_the_org_holds_goes_to_its_rule(cx: &mut TestAppContext) {
        use crate::tenant_profile::{self, TenantProfile};
        use app_base::orgs::Org;
        use app_base::tenant_profiles::Scoped;

        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        let org = Org {
            id: "00000000-0000-0000-0000-00000000c0de".to_owned(),
            name: "Contoso".to_owned(),
            guest: true,
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            tenant_profile::install(TenantProfile::open(true, Some(org.clone())), cx);
            tenant_profile::change_rule(cx, |rule| rule.color_scheme = Some("ssw".to_owned()));
            install(&store, cx);
            theme::set_thread_scheme(None);
            theme::set_thread_shade(None);
            assert_eq!(current(cx).color_scheme.id, "ssw");
            assert_eq!(theme::scheme().id, "ssw");
            let teams = theme::scheme_by_id("teams").expect("teams scheme");
            set_color_scheme(teams, &store, cx);
            set_theme(ThemeChoice::Light, &store, cx);
            let rule = tenant_profile::rule(cx).expect("rule");
            assert_eq!(rule.color_scheme.as_deref(), Some("teams"));
            assert_eq!(rule.theme, None);
            let own = appearance::load(&store);
            assert_eq!(own.color_scheme.id, theme::default_scheme().id);
            assert_eq!(own.theme, ThemeChoice::Light);
            super::set_org_only(Scoped::ColorScheme, false, cx);
            assert!(tenant_profile::rule(cx).is_none());
            assert_eq!(current(cx).color_scheme.id, theme::default_scheme().id);
            super::set_org_only(Scoped::Theme, true, cx);
            set_theme(ThemeChoice::Dark, &store, cx);
            assert_eq!(appearance::load(&store).theme, ThemeChoice::Light);
            assert_eq!(
                tenant_profile::rule(cx).and_then(|rule| rule.theme),
                Some("dark".to_owned())
            );
        });
    }

    #[gpui_kit::test]
    fn zoom_is_saved_and_unchanged_steps_report_nothing(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            assert!(set_zoom(1.25, &store, cx));
            assert!(!set_zoom(1.25, &store, cx));
            assert_eq!(appearance::load(&store).zoom, 1.25);
            assert!(set_zoom(1., &store, cx));
        });
    }
}
