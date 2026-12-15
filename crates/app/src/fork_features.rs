//! Upstream features that BradyTeams hides instead of deleting, switched on in
//! Settings > General > Features. Only their entry points check the switch, so
//! merges from upstream stay conflict-free. A local setting: Teams does not know
//! it, so it stays in the local DB. Every feature is off until switched on.

use gpui_kit::*;
use store::Store;

use crate::i18n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    /// Google Calendar in Settings > Calendar accounts. An account that is
    /// already connected still shows, so it can be disconnected.
    GoogleCalendar,
    /// CalDAV calendars in Settings > Calendar accounts. An account that is
    /// already connected still shows, so it can be removed.
    CalDav,
    /// The chat pane that asks Microsoft Copilot about a chat. The pane still
    /// shows when «Write with» names a local agent, because then it does not
    /// use Copilot.
    MicrosoftCopilot,
}

impl Feature {
    pub const ALL: [Feature; 3] = [
        Feature::GoogleCalendar,
        Feature::CalDav,
        Feature::MicrosoftCopilot,
    ];

    fn meta_key(self) -> &'static str {
        match self {
            Feature::GoogleCalendar => "features.google_calendar",
            Feature::CalDav => "features.caldav",
            Feature::MicrosoftCopilot => "features.microsoft_copilot",
        }
    }

    fn index(self) -> usize {
        match self {
            Feature::GoogleCalendar => 0,
            Feature::CalDav => 1,
            Feature::MicrosoftCopilot => 2,
        }
    }

    pub fn element_id(self) -> &'static str {
        match self {
            Feature::GoogleCalendar => "settings-feature-google-calendar",
            Feature::CalDav => "settings-feature-caldav",
            Feature::MicrosoftCopilot => "settings-feature-microsoft-copilot",
        }
    }

    pub fn title(self) -> String {
        match self {
            Feature::GoogleCalendar => tr("settings.general.feature_google_calendar"),
            Feature::CalDav => tr("settings.general.feature_caldav"),
            Feature::MicrosoftCopilot => tr("settings.general.feature_microsoft_copilot"),
        }
    }

    pub fn detail(self) -> String {
        match self {
            Feature::GoogleCalendar => tr("settings.general.feature_google_calendar_detail"),
            Feature::CalDav => tr("settings.general.feature_caldav_detail"),
            Feature::MicrosoftCopilot => tr("settings.general.feature_microsoft_copilot_detail"),
        }
    }
}

#[derive(Default)]
struct EnabledFeatures([bool; Feature::ALL.len()]);

impl Global for EnabledFeatures {}

pub fn load(store: &Store, feature: Feature) -> bool {
    store
        .meta(feature.meta_key())
        .ok()
        .flatten()
        .is_some_and(|text| text.trim() == "on")
}

pub fn install(store: &Store, cx: &mut App) {
    let mut enabled = EnabledFeatures::default();
    for feature in Feature::ALL {
        enabled.0[feature.index()] = load(store, feature);
    }
    cx.set_global(enabled);
}

pub fn enabled(feature: Feature, cx: &App) -> bool {
    cx.try_global::<EnabledFeatures>()
        .is_some_and(|enabled| enabled.0[feature.index()])
}

pub fn set(feature: Feature, on: bool, store: &Store, cx: &mut App) {
    let _ = store.set_meta(feature.meta_key(), if on { "on" } else { "off" });
    cx.default_global::<EnabledFeatures>().0[feature.index()] = on;
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use store::Store;

    use super::{Feature, enabled, install, load, set};

    #[gpui_kit::test]
    fn features_start_off_and_a_switch_is_saved_and_applied(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            install(&store, cx);
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
            }
            set(Feature::CalDav, true, &store, cx);
            assert!(enabled(Feature::CalDav, cx));
            assert!(!enabled(Feature::GoogleCalendar, cx));
        });
        assert!(load(&store, Feature::CalDav));
        assert!(!load(&store, Feature::MicrosoftCopilot));
    }
}
