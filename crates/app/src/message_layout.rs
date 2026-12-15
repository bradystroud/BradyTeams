//! How chat messages are laid out in the conversation pane. A local setting (Settings > Appearance):
//! Teams does not know it, so it stays in the local DB.

use gpui_kit::*;
use store::Store;

use crate::i18n::tr;

const META_KEY: &str = "appearance.message_layout";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MessageLayout {
    /// Every message on the left under its sender's avatar and name, as in the Teams desktop client.
    #[default]
    List,
    /// Chat bubbles, own messages on the right.
    Bubbles,
}

impl MessageLayout {
    pub const ALL: [MessageLayout; 2] = [MessageLayout::List, MessageLayout::Bubbles];

    fn key(self) -> &'static str {
        match self {
            MessageLayout::List => "list",
            MessageLayout::Bubbles => "bubbles",
        }
    }

    fn from_key(key: &str) -> Option<MessageLayout> {
        MessageLayout::ALL
            .into_iter()
            .find(|layout| layout.key() == key.trim())
    }

    pub fn label(self) -> String {
        match self {
            MessageLayout::List => tr("settings.appearance.message_layout_list"),
            MessageLayout::Bubbles => tr("settings.appearance.message_layout_bubbles"),
        }
    }
}

struct ActiveMessageLayout(MessageLayout);

impl Global for ActiveMessageLayout {}

pub fn load(store: &Store) -> MessageLayout {
    store
        .meta(META_KEY)
        .ok()
        .flatten()
        .and_then(|text| MessageLayout::from_key(&text))
        .unwrap_or_default()
}

pub fn install(store: &Store, cx: &mut App) {
    cx.set_global(ActiveMessageLayout(load(store)));
}

pub fn current(cx: &App) -> MessageLayout {
    cx.try_global::<ActiveMessageLayout>()
        .map(|active| active.0)
        .unwrap_or_default()
}

pub fn set(layout: MessageLayout, store: &Store, cx: &mut App) {
    let _ = store.set_meta(META_KEY, layout.key());
    apply(layout, cx);
}

/// Switches the layout for this run without saving it.
pub fn apply(layout: MessageLayout, cx: &mut App) {
    cx.set_global(ActiveMessageLayout(layout));
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use store::Store;

    use super::{MessageLayout, current, install, load, set};

    #[test]
    fn keys_round_trip_and_unknown_keys_fall_back_to_the_default() {
        for layout in MessageLayout::ALL {
            assert_eq!(MessageLayout::from_key(layout.key()), Some(layout));
        }
        assert_eq!(MessageLayout::from_key("cards"), None);
        assert_eq!(MessageLayout::default(), MessageLayout::List);
    }

    #[gpui_kit::test]
    fn choosing_a_layout_saves_it_and_applies_it(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            install(&store, cx);
            assert_eq!(current(cx), MessageLayout::List);
            set(MessageLayout::Bubbles, &store, cx);
            assert_eq!(current(cx), MessageLayout::Bubbles);
        });
        assert_eq!(load(&store), MessageLayout::Bubbles);
    }
}
