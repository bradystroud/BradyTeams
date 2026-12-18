//! When the idle Teams page may move to its park page. Pure, so it is tested on every platform.

use std::collections::HashMap;

use session::App;

/// A page promise that never settles keeps its call counted; after this many waits it no longer
/// blocks the park.
const MAX_COMMAND_WAITS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkDecision {
    Park,
    Wait,
}

/// A navigation of the page ends every running evaluation and the page sockets of a live call,
/// so parking waits until the page is idle and not held.
#[derive(Debug, Default)]
pub(crate) struct ParkGate {
    holds: HashMap<App, usize>,
    in_flight: HashMap<App, usize>,
    command_waits: HashMap<App, usize>,
    /// Counts the documents of each app, so an answer from an old one is not counted.
    pages: HashMap<App, u64>,
}

impl ParkGate {
    pub(crate) fn hold(&mut self, app: App, held: bool) {
        adjust(&mut self.holds, app, held);
    }

    pub(crate) fn held(&self, app: App) -> bool {
        self.holds.get(&app).copied().unwrap_or(0) > 0
    }

    /// Returns the page the evaluation runs on, for [`Self::command_finished`].
    pub(crate) fn command_started(&mut self, app: App) -> u64 {
        adjust(&mut self.in_flight, app, true);
        self.page(app)
    }

    pub(crate) fn command_finished(&mut self, app: App, page: u64) {
        if page == self.page(app) {
            adjust(&mut self.in_flight, app, false);
        }
    }

    /// A new document ends every evaluation of the old one, whose answers may never come.
    pub(crate) fn page_changed(&mut self, app: App) {
        self.in_flight.remove(&app);
        self.command_waits.remove(&app);
        *self.pages.entry(app).or_default() += 1;
    }

    fn page(&self, app: App) -> u64 {
        self.pages.get(&app).copied().unwrap_or_default()
    }

    pub(crate) fn decide(&mut self, app: App) -> ParkDecision {
        if self.held(app) {
            return ParkDecision::Wait;
        }
        let waits = self.command_waits.entry(app).or_default();
        if self.in_flight.get(&app).copied().unwrap_or(0) > 0 && *waits < MAX_COMMAND_WAITS {
            *waits += 1;
            return ParkDecision::Wait;
        }
        *waits = 0;
        ParkDecision::Park
    }
}

fn adjust(counts: &mut HashMap<App, usize>, app: App, up: bool) {
    let count = counts.entry(app).or_default();
    *count = if up {
        *count + 1
    } else {
        count.saturating_sub(1)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_page_parks() {
        assert_eq!(ParkGate::default().decide(App::Teams), ParkDecision::Park);
    }

    #[test]
    fn a_held_page_waits_until_every_hold_is_released() {
        let mut gate = ParkGate::default();
        gate.hold(App::Teams, true);
        gate.hold(App::Teams, true);
        gate.hold(App::Teams, false);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Wait);
        gate.hold(App::Teams, false);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Park);
    }

    #[test]
    fn a_running_call_delays_the_park_a_few_times_only() {
        let mut gate = ParkGate::default();
        let page = gate.command_started(App::Teams);
        for _ in 0..MAX_COMMAND_WAITS {
            assert_eq!(gate.decide(App::Teams), ParkDecision::Wait);
        }
        assert_eq!(gate.decide(App::Teams), ParkDecision::Park);
        gate.command_finished(App::Teams, page);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Park);
    }

    #[test]
    fn a_new_page_forgets_the_calls_of_the_old_one() {
        let mut gate = ParkGate::default();
        let old = gate.command_started(App::Teams);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Wait);
        gate.page_changed(App::Teams);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Park);
        // The new page's call stays counted when the old page's answer arrives late.
        let new = gate.command_started(App::Teams);
        gate.command_finished(App::Teams, old);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Wait);
        gate.command_finished(App::Teams, new);
        assert_eq!(gate.decide(App::Teams), ParkDecision::Park);
    }
}
