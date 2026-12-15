//! The state between the toast stack and the OS notification center (ADR 0044): whether a
//! notification is posted, waits for the permission prompt, or shows in the app; which posted
//! chats to take back once they are read; and which responses this process may act on.
//!
//! No OS calls and no clock: the caller passes the time, so every path is testable.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::native::{
    AGENT_THREAD, NativeAccess, NativeNotification, NativeResponse, NativeSession, NativeTarget,
    Presenter, STATUS_THREAD, native_response, presenter,
};
use super::rules::{Decision, NotificationStyle};
use super::stack::{MESSAGE_DURATION, ToastModel};

/// How long notifications wait for an answer to the permission prompt. macOS keeps an
/// unanswered prompt in Notification Center; after this they, and the next ones, show in the app
/// until the user answers.
pub const PROMPT_WAIT: Duration = Duration::from_secs(20);
/// The sidebar marks a new message unread a moment after its notification. A posted chat that
/// has not shown as unread yet is kept this long before it counts as one that never will.
pub const UNREAD_GRACE: Duration = MESSAGE_DURATION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Alert {
    Silent,
    Sound,
    Urgent,
}

impl Alert {
    pub fn of(sound: bool) -> Alert {
        if sound { Alert::Sound } else { Alert::Silent }
    }

    pub fn plays(self) -> bool {
        self != Alert::Silent
    }
}

/// The alert of a chat message. `audible` is the in-app rule: the sound throttle, and a message
/// joining a toast plays only when it turns it into a mention. A Notification Center entry is
/// never joined, so a mention plays even inside the throttle.
pub fn message_alert(decision: Decision, audible: bool, mentions_me: bool) -> Alert {
    if !decision.sound || !(audible || mentions_me) {
        Alert::Silent
    } else if decision.urgent_sound {
        Alert::Urgent
    } else {
        Alert::Sound
    }
}

/// A toast on its way to the notification center, with what the in-app fallback needs.
#[derive(Debug, Clone)]
pub struct Pending {
    pub toast: ToastModel,
    pub native: NativeNotification,
    pub alert: Alert,
    pub arrived: DateTime<Utc>,
}

/// What the settings row says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeStatus {
    /// The in-app style is chosen.
    InApp,
    /// Notifications go to the notification center, or will once the user is asked.
    Ready,
    /// The permission prompt is up. Notifications wait, then show in the app until it is answered.
    AwaitingAnswer,
    /// Turned off in System Settings.
    Denied,
    /// No notification center: not running from the app bundle.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Post,
    /// Waits for the answer to the permission prompt. `ask`: show the prompt now.
    Wait {
        ask: bool,
    },
    InApp,
}

/// The waiting notifications once the prompt is answered.
#[derive(Debug, Default)]
pub struct Flush {
    pub post: Vec<Pending>,
    pub in_app: Vec<Pending>,
}

/// What to do with a response from the notification center.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeAct {
    Open(NativeTarget),
    MarkRead(NativeTarget),
    Reply(NativeTarget, String),
    /// Brings the app forward and nothing else: the notification belongs to another session, or
    /// says too little to open anything.
    Raise,
    Ignore,
}

/// Acts only in the session that posted the notification: after a sign-out, an account or org
/// switch, or in a second account's process beside this one, Reply and Mark as read would act as
/// the wrong user. A target that does not decode allows a click into its thread and nothing
/// else, since a reply could land as a new post instead of a channel reply.
pub fn native_act(
    action: &str,
    text: Option<&str>,
    target: &str,
    thread_id: &str,
    session: &NativeSession,
) -> NativeAct {
    let Some(response) = native_response(action, text) else {
        return NativeAct::Ignore;
    };
    let Some(target) = NativeTarget::decode(target) else {
        let chat = !thread_id.is_empty() && thread_id != AGENT_THREAD && thread_id != STATUS_THREAD;
        return match response {
            NativeResponse::Open if chat => NativeAct::Open(NativeTarget::conversation(thread_id)),
            NativeResponse::Open => NativeAct::Raise,
            _ => NativeAct::Ignore,
        };
    };
    if !session.is_known() || target.session != *session {
        return match response {
            NativeResponse::Open => NativeAct::Raise,
            _ => NativeAct::Ignore,
        };
    }
    let chat = !target.conversation_id.is_empty();
    match response {
        NativeResponse::Open => NativeAct::Open(target),
        NativeResponse::MarkRead if chat => NativeAct::MarkRead(target),
        NativeResponse::Reply(text) if chat => NativeAct::Reply(target, text),
        NativeResponse::MarkRead | NativeResponse::Reply(_) => NativeAct::Ignore,
    }
}

struct Posted {
    at: Instant,
    seen_unread: bool,
}

pub struct NativeGate {
    access: NativeAccess,
    asked: Option<Instant>,
    waiting: Vec<Pending>,
    in_flight: HashMap<String, Pending>,
    /// Chats with entries in the notification center, to take them back once read.
    posted: HashMap<String, Posted>,
    last_serial: i64,
}

impl NativeGate {
    /// `available`: the notification center can be used at all. Until its settings are read the
    /// permission counts as never asked.
    pub fn new(available: bool) -> NativeGate {
        NativeGate {
            access: if available {
                NativeAccess::NotDetermined
            } else {
                NativeAccess::Unavailable
            },
            asked: None,
            waiting: Vec::new(),
            in_flight: HashMap::new(),
            posted: HashMap::new(),
            last_serial: 0,
        }
    }

    /// The permission as the app uses it: an unanswered prompt counts as denied once
    /// [`PROMPT_WAIT`] is over.
    pub fn access(&self, now: Instant) -> NativeAccess {
        match (self.access, self.asked) {
            (NativeAccess::NotDetermined, Some(asked))
                if now.saturating_duration_since(asked) >= PROMPT_WAIT =>
            {
                NativeAccess::Denied
            }
            (access, _) => access,
        }
    }

    /// A prompt left unanswered past [`PROMPT_WAIT`] still reads as waiting for the answer.
    pub fn status(&self, style: NotificationStyle) -> NativeStatus {
        if style == NotificationStyle::InApp {
            return NativeStatus::InApp;
        }
        match self.access {
            NativeAccess::Unavailable => NativeStatus::Unavailable,
            NativeAccess::Denied => NativeStatus::Denied,
            NativeAccess::NotDetermined if self.asked.is_some() => NativeStatus::AwaitingAnswer,
            NativeAccess::NotDetermined | NativeAccess::Allowed => NativeStatus::Ready,
        }
    }

    pub fn presents_natively(&self, style: NotificationStyle, now: Instant) -> bool {
        presenter(style, self.access(now)) == Presenter::Native
    }

    /// Whether a fresh read of the permission could change where notifications go: the user may
    /// have answered the prompt or changed System Settings.
    pub fn wants_refresh(&self, style: NotificationStyle) -> bool {
        style == NotificationStyle::Native
            && (self.access == NativeAccess::Denied
                || (self.access == NativeAccess::NotDetermined && self.asked.is_some()))
    }

    /// Where a new notification goes. The first one that would wait asks for permission.
    pub fn route(&mut self, style: NotificationStyle, now: Instant) -> Route {
        if !self.presents_natively(style, now) {
            return Route::InApp;
        }
        match self.access {
            NativeAccess::Allowed => Route::Post,
            _ => {
                let ask = self.asked.is_none();
                if ask {
                    self.asked = Some(now);
                }
                Route::Wait { ask }
            }
        }
    }

    pub fn wait(&mut self, pending: Pending) {
        self.waiting.push(pending);
    }

    pub fn waiting(&self) -> &[Pending] {
        &self.waiting
    }

    /// Posted, until the notification center takes or refuses it. `unread`: the sidebar shows its
    /// chat unread now.
    pub fn send(&mut self, pending: Pending, unread: bool, now: Instant) {
        let thread = &pending.native.thread_id;
        if !thread.is_empty() && *thread == pending.toast.conversation_id {
            let posted = self.posted.entry(thread.clone()).or_insert(Posted {
                at: now,
                seen_unread: false,
            });
            posted.at = now;
            posted.seen_unread |= unread;
        }
        self.in_flight
            .insert(pending.native.identifier.clone(), pending);
    }

    pub fn delivered(&mut self, identifier: &str) {
        self.in_flight.remove(identifier);
    }

    /// A notification the center refused, for the in-app toast. `not_allowed`: notifications
    /// are off for the app.
    pub fn refused(&mut self, identifier: &str, not_allowed: bool) -> Option<Pending> {
        if not_allowed {
            self.access = NativeAccess::Denied;
        }
        self.in_flight.remove(identifier)
    }

    /// The permission as the notification center reports it, from the prompt or its settings.
    /// Waiting notifications are posted when it allows them and the style is still the macOS
    /// one; otherwise they show in the app.
    pub fn answered(
        &mut self,
        access: NativeAccess,
        style: NotificationStyle,
        now: Instant,
    ) -> Flush {
        self.access = access;
        if access == NativeAccess::NotDetermined && self.access(now) == NativeAccess::NotDetermined
        {
            return Flush::default();
        }
        let waiting = std::mem::take(&mut self.waiting);
        if access == NativeAccess::Allowed && style == NotificationStyle::Native {
            Flush {
                post: waiting,
                in_app: Vec::new(),
            }
        } else {
            Flush {
                post: Vec::new(),
                in_app: waiting,
            }
        }
    }

    /// Notifications that waited past [`PROMPT_WAIT`], for the in-app toasts.
    pub fn expired(&mut self, now: Instant) -> Vec<Pending> {
        if self.waiting.is_empty() || self.access(now) != NativeAccess::Denied {
            return Vec::new();
        }
        std::mem::take(&mut self.waiting)
    }

    /// The chat was opened or marked read here: its waiting messages are not shown any more.
    pub fn forget_conversation(&mut self, conversation_id: &str) {
        self.waiting.retain(|pending| {
            pending.toast.agent.is_some() || pending.toast.conversation_id != conversation_id
        });
    }

    /// Chats read since their notification, here or on another device. A chat counts once it
    /// has shown as unread; one that never does (a channel reply the sidebar does not mark) is
    /// dropped after [`UNREAD_GRACE`] and keeps its entry.
    pub fn read_since(&mut self, unread: &HashSet<&str>, now: Instant) -> Vec<String> {
        let mut read = Vec::new();
        self.posted.retain(|conversation_id, posted| {
            if unread.contains(conversation_id.as_str()) {
                posted.seen_unread = true;
                return true;
            }
            if posted.seen_unread {
                read.push(conversation_id.clone());
                return false;
            }
            now.saturating_duration_since(posted.at) < UNREAD_GRACE
        });
        read.sort();
        read
    }

    pub fn has_posted(&self) -> bool {
        !self.posted.is_empty()
    }

    /// Unique and increasing: `now_millis`, or one more than the last.
    pub fn serial(&mut self, now_millis: i64) -> i64 {
        self.last_serial = now_millis.max(self.last_serial + 1);
        self.last_serial
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::native::native_notification;
    use crate::notify::native::tests::{group, session, toast};
    use crate::notify::rules::ChatKind;

    const NATIVE: NotificationStyle = NotificationStyle::Native;

    fn pending(conversation_id: &str, alert: Alert) -> Pending {
        let mut toast = toast(group(), "Build is green");
        toast.conversation_id = conversation_id.into();
        let native = native_notification(&toast, true, alert.plays(), 1, &session());
        Pending {
            toast,
            native,
            alert,
            arrived: Utc::now(),
        }
    }

    fn conversations(pending: &[Pending]) -> Vec<&str> {
        pending
            .iter()
            .map(|pending| pending.toast.conversation_id.as_str())
            .collect()
    }

    #[test]
    fn the_first_notification_asks_once_and_waits() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        assert_eq!(gate.route(NATIVE, start), Route::Wait { ask: true });
        assert_eq!(gate.route(NATIVE, start), Route::Wait { ask: false });
        assert_eq!(gate.status(NATIVE), NativeStatus::AwaitingAnswer);
        assert_eq!(
            gate.route(NotificationStyle::InApp, start),
            Route::InApp,
            "the in-app style never asks"
        );
    }

    #[test]
    fn an_unanswered_prompt_sends_the_waiting_notifications_to_the_app() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        gate.route(NATIVE, start);
        gate.wait(pending("a", Alert::Sound));
        gate.wait(pending("b", Alert::Urgent));
        assert!(gate.expired(start + PROMPT_WAIT / 2).is_empty());
        let late = start + PROMPT_WAIT;
        let shown = gate.expired(late);
        assert_eq!(conversations(&shown), ["a", "b"]);
        assert_eq!(
            shown[1].alert,
            Alert::Urgent,
            "the fallback keeps the sound"
        );
        assert_eq!(gate.route(NATIVE, late), Route::InApp);
        assert_eq!(gate.status(NATIVE), NativeStatus::AwaitingAnswer);
        assert!(gate.wants_refresh(NATIVE));
    }

    #[test]
    fn an_allowed_answer_posts_the_waiting_ones_unless_the_style_changed() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        gate.route(NATIVE, start);
        gate.wait(pending("a", Alert::Sound));
        let flush = gate.answered(NativeAccess::Allowed, NATIVE, start);
        assert_eq!(conversations(&flush.post), ["a"]);
        assert!(flush.in_app.is_empty());
        assert_eq!(gate.route(NATIVE, start), Route::Post);

        let mut gate = NativeGate::new(true);
        gate.route(NATIVE, start);
        gate.wait(pending("a", Alert::Sound));
        let flush = gate.answered(NativeAccess::Allowed, NotificationStyle::InApp, start);
        assert!(flush.post.is_empty());
        assert_eq!(conversations(&flush.in_app), ["a"]);
    }

    #[test]
    fn a_denial_or_a_refused_post_falls_back_with_its_sound() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        gate.route(NATIVE, start);
        gate.wait(pending("a", Alert::Sound));
        let flush = gate.answered(NativeAccess::Denied, NATIVE, start);
        assert_eq!(flush.in_app[0].alert, Alert::Sound);
        assert_eq!(gate.route(NATIVE, start), Route::InApp);
        assert_eq!(gate.status(NATIVE), NativeStatus::Denied);

        let mut gate = NativeGate::new(true);
        gate.answered(NativeAccess::Allowed, NATIVE, start);
        let sent = pending("b", Alert::Urgent);
        let identifier = sent.native.identifier.clone();
        gate.send(sent, true, start);
        let back = gate.refused(&identifier, true).unwrap();
        assert_eq!(back.alert, Alert::Urgent);
        assert_eq!(gate.route(NATIVE, start), Route::InApp);
        assert!(gate.refused(&identifier, true).is_none());
    }

    #[test]
    fn opening_a_chat_drops_its_waiting_messages() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        gate.route(NATIVE, start);
        gate.wait(pending("a", Alert::Sound));
        gate.wait(pending("b", Alert::Sound));
        gate.forget_conversation("a");
        assert_eq!(conversations(gate.waiting()), ["b"]);
    }

    #[test]
    fn a_chat_read_elsewhere_after_the_sidebar_caught_up_is_taken_back() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        gate.answered(NativeAccess::Allowed, NATIVE, start);
        // Posted before the sidebar loaded the new message: not unread yet.
        gate.send(pending("a", Alert::Sound), false, start);
        let second = Duration::from_secs(1);
        assert!(gate.read_since(&HashSet::new(), start + second).is_empty());
        assert!(
            gate.read_since(&HashSet::from(["a"]), start + 2 * second)
                .is_empty()
        );
        assert_eq!(gate.read_since(&HashSet::new(), start + 3 * second), ["a"]);
        assert!(!gate.has_posted());
    }

    #[test]
    fn a_chat_that_never_shows_unread_keeps_its_entry() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        gate.send(pending("a", Alert::Sound), false, start);
        assert!(
            gate.read_since(&HashSet::new(), start + UNREAD_GRACE)
                .is_empty()
        );
        assert!(!gate.has_posted());
    }

    #[test]
    fn agent_toasts_are_not_tracked_as_chats() {
        let start = Instant::now();
        let mut gate = NativeGate::new(true);
        let mut agent = pending("a", Alert::Silent);
        agent.native.thread_id = AGENT_THREAD.into();
        gate.send(agent, true, start);
        assert!(!gate.has_posted());
    }

    #[test]
    fn a_mention_plays_inside_the_throttle_and_urgent_keeps_its_tone() {
        let decision = |sound, urgent_sound| Decision {
            toast: true,
            sound,
            urgent_sound,
        };
        assert_eq!(
            message_alert(decision(true, false), true, false),
            Alert::Sound
        );
        assert_eq!(
            message_alert(decision(true, false), false, false),
            Alert::Silent
        );
        assert_eq!(
            message_alert(decision(true, false), false, true),
            Alert::Sound
        );
        assert_eq!(
            message_alert(decision(true, true), true, false),
            Alert::Urgent
        );
        assert_eq!(
            message_alert(decision(false, false), true, true),
            Alert::Silent
        );
    }

    #[test]
    fn serials_only_go_up() {
        let mut gate = NativeGate::new(true);
        assert_eq!(gate.serial(100), 100);
        assert_eq!(gate.serial(100), 101);
        assert_eq!(gate.serial(50), 102);
        assert_eq!(gate.serial(500), 500);
    }

    fn target() -> String {
        native_notification(&toast(ChatKind::Direct, "Hi"), true, true, 1, &session())
            .target
            .encode()
    }

    #[test]
    fn a_click_in_the_posting_session_opens_the_chat_and_actions_act() {
        let target = target();
        let NativeAct::Open(open) = native_act("default", None, &target, "19:chat", &session())
        else {
            panic!("a click opens");
        };
        assert_eq!(open.conversation_id, "19:chat");
        assert!(matches!(
            native_act("mark-read", None, &target, "19:chat", &session()),
            NativeAct::MarkRead(_)
        ));
        assert!(matches!(
            native_act("inline-reply", Some("ok"), &target, "19:chat", &session()),
            NativeAct::Reply(_, text) if text == "ok"
        ));
    }

    #[test]
    fn another_session_only_brings_the_app_forward() {
        let target = target();
        let other = NativeSession {
            tenant_id: "tenant-a".into(),
            user_id: "u-someone-else".into(),
        };
        let other_tenant = NativeSession {
            tenant_id: "tenant-b".into(),
            user_id: "u-dana".into(),
        };
        for session in [other, other_tenant, NativeSession::default()] {
            assert_eq!(
                native_act("default", None, &target, "19:chat", &session),
                NativeAct::Raise
            );
            assert_eq!(
                native_act("inline-reply", Some("ok"), &target, "19:chat", &session),
                NativeAct::Ignore
            );
            assert_eq!(
                native_act("mark-read", None, &target, "19:chat", &session),
                NativeAct::Ignore
            );
        }
    }

    #[test]
    fn an_unreadable_target_allows_only_a_click_into_its_thread() {
        assert_eq!(
            native_act("default", None, "garbage", "19:chat", &session()),
            NativeAct::Open(NativeTarget::conversation("19:chat"))
        );
        assert_eq!(
            native_act("inline-reply", Some("ok"), "garbage", "19:chat", &session()),
            NativeAct::Ignore
        );
        assert_eq!(
            native_act("mark-read", None, "garbage", "19:chat", &session()),
            NativeAct::Ignore
        );
        assert_eq!(
            native_act("default", None, "garbage", AGENT_THREAD, &session()),
            NativeAct::Raise
        );
    }
}
