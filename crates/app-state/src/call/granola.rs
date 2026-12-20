//! Starts a Granola note when a call connects.
//!
//! Granola finds a call by the bundle identifier of the app that uses the microphone, and it
//! knows only a fixed list of apps. This app is not on that list, so it opens Granola's
//! `new-document` deep link itself.

use calling::CallState;
use gpui_kit::*;

use crate::app_state::AppState;

pub const GRANOLA_NOTES_META_KEY: &str = "call_granola_notes";

/// True when this update is the first time the call reached `Connected`. A reconnect goes
/// from `Reconnecting` and does not count.
pub(super) fn first_connect(before: &CallState, after: &CallState) -> bool {
    matches!(before, CallState::Idle | CallState::Connecting)
        && matches!(after, CallState::Connected { .. })
}

impl AppState {
    pub fn set_granola_notes(&mut self, on: bool, cx: &mut Context<Self>) {
        self.granola_notes = on;
        let _ = self
            .store
            .set_meta(GRANOLA_NOTES_META_KEY, if on { "1" } else { "0" });
        cx.notify();
    }

    /// One note covers the whole session: a held call, a consult call and a breakout move
    /// connect again, but Granola keeps the note it already has.
    pub(super) fn start_granola_note(&mut self, cx: &mut Context<Self>) {
        if !self.granola_notes || self.granola_note_open {
            return;
        }
        self.granola_note_open = true;
        crate::diagnostics::record("calls: opened a Granola note".to_owned());
        app_base::open_link::open_granola_note(cx);
    }

    pub(super) fn granola_session_ended(&mut self) {
        self.granola_note_open = false;
    }
}
