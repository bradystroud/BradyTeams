//! Upstream features that BradyTeams hides instead of deleting. Keeping the code
//! and only gating its entry points keeps merges from upstream conflict-free.
//! Set a switch to `true` to show the feature again.

/// Google Calendar in Settings > Calendar accounts. An account that is already
/// connected still shows, so it can be disconnected.
pub const GOOGLE_CALENDAR: bool = false;

/// CalDAV calendars in Settings > Calendar accounts. An account that is already
/// connected still shows, so it can be removed.
pub const CALDAV: bool = false;

/// The chat pane that asks Microsoft Copilot about a chat. The pane still shows
/// when «Write with» names a local agent, because then it does not use Copilot.
pub const MICROSOFT_COPILOT_PANE: bool = false;
