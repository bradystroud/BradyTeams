//! Message notifications for the OS notification center (macOS `UNUserNotificationCenter`): what
//! each one says, which actions it carries, and when the app uses it instead of its own toast
//! windows. Whether to notify at all is still [`super::rules::decide`]; the macOS calls live in
//! `app_base::notify::platform`.
//!
//! Ring and meeting cards never come here: Teams keeps calls, requests to join and meeting starts
//! out of the OS notification settings, Focus included.

use serde::{Deserialize, Serialize};

use super::desktop_payload::{self, MessageLabels, action};
use super::rules::{ChatKind, NotificationStyle};
use super::stack::ToastModel;
use super::text::describe;

/// The action id of a click on the notification itself. macOS reports it as
/// `UNNotificationDefaultActionIdentifier`; the platform layer maps it to this.
pub const OPEN_ACTION: &str = action::DEFAULT;
pub const REPLY_ACTION: &str = action::REPLY;
pub const MARK_READ_ACTION: &str = action::MARK_READ;

/// Whether the app may post to the notification center.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAccess {
    /// No notification center: not running from the app bundle, or not macOS.
    Unavailable,
    /// Never asked. The app asks the first time a notification would be shown.
    NotDetermined,
    Allowed,
    /// Turned off in System Settings.
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presenter {
    Native,
    InApp,
}

/// A notification that the notification center cannot show goes to the in-app toast instead.
/// `NotDetermined` counts as native: the notification waits for the answer to the prompt.
pub fn presenter(style: NotificationStyle, access: NativeAccess) -> Presenter {
    match (style, access) {
        (NotificationStyle::Native, NativeAccess::Allowed | NativeAccess::NotDetermined) => {
            Presenter::Native
        }
        _ => Presenter::InApp,
    }
}

/// The set of actions on a notification, registered as one `UNNotificationCategory` each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCategory {
    /// Reply and Mark as read: a chat or channel message.
    Message,
    /// Mark as read only: an agent toast or a status change, which has nothing to reply to.
    MarkRead,
    /// No actions: a message from another org, whose engine does not run in this window.
    Plain,
}

impl NativeCategory {
    pub const ALL: [NativeCategory; 3] = [
        NativeCategory::Message,
        NativeCategory::MarkRead,
        NativeCategory::Plain,
    ];

    pub fn identifier(self) -> &'static str {
        match self {
            NativeCategory::Message => "teams.message",
            NativeCategory::MarkRead => "teams.mark-read",
            NativeCategory::Plain => "teams.plain",
        }
    }

    pub fn actions(self) -> &'static [&'static str] {
        match self {
            NativeCategory::Message => &[REPLY_ACTION, MARK_READ_ACTION],
            NativeCategory::MarkRead => &[MARK_READ_ACTION],
            NativeCategory::Plain => &[],
        }
    }
}

/// Labels of the actions, in the app language.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeLabels {
    pub reply: String,
    pub send: String,
    pub reply_placeholder: String,
    pub mark_read: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeActionSpec {
    pub id: &'static str,
    pub title: String,
    /// Button title and placeholder of a text field action.
    pub text_input: Option<(String, String)>,
}

pub fn category_actions(category: NativeCategory, labels: &NativeLabels) -> Vec<NativeActionSpec> {
    category
        .actions()
        .iter()
        .map(|id| match *id {
            REPLY_ACTION => NativeActionSpec {
                id,
                title: labels.reply.clone(),
                text_input: Some((labels.send.clone(), labels.reply_placeholder.clone())),
            },
            _ => NativeActionSpec {
                id,
                title: labels.mark_read.clone(),
                text_input: None,
            },
        })
        .collect()
}

/// The folder in the account's data folder that holds sender pictures until Notification Center
/// takes them. A sign-out removes it with the account.
pub const PICTURE_FOLDER: &str = "notification-pictures";

/// The signed-in account a notification was posted for. Delivered notifications outlive the
/// process, and another account of the same app can run beside this one, so a response acts only
/// in the session that posted it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeSession {
    pub tenant_id: String,
    pub user_id: String,
}

impl NativeSession {
    /// Without the user id nothing can be matched, so no response acts.
    pub fn is_known(&self) -> bool {
        !self.user_id.is_empty()
    }

    /// Marks this session's entries in Notification Center, so removing a read chat's entries
    /// leaves another account's. The user id alone: the engine stores the tenant id only once a
    /// feature needs it, so the same user's entries from an earlier run must match without it.
    /// Responses still need both ids to match (`native_gate::native_act`).
    pub fn removal_key(&self) -> &str {
        &self.user_id
    }
}

/// What a click or an action on a delivered notification acts on. Travels in the notification's
/// `userInfo`, so it still works after the toast and even the app process are gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeTarget {
    pub conversation_id: String,
    pub message_id: String,
    #[serde(default)]
    pub is_channel: bool,
    #[serde(default)]
    pub org: Option<app_base::orgs::Org>,
    #[serde(default)]
    pub proposal_id: Option<String>,
    #[serde(default)]
    pub session: NativeSession,
}

impl NativeTarget {
    pub fn of(toast: &ToastModel, session: &NativeSession) -> NativeTarget {
        NativeTarget {
            conversation_id: toast.conversation_id.clone(),
            message_id: toast.message_id.clone(),
            is_channel: matches!(toast.kind, ChatKind::Channel { .. }),
            org: toast.org.clone(),
            proposal_id: toast
                .agent
                .as_ref()
                .and_then(|agent| agent.proposal_id().map(str::to_owned)),
            session: session.clone(),
        }
    }

    /// A chat known only by its thread, with no session: only a click may use it.
    pub fn conversation(conversation_id: &str) -> NativeTarget {
        NativeTarget {
            conversation_id: conversation_id.to_owned(),
            message_id: String::new(),
            is_channel: false,
            org: None,
            proposal_id: None,
            session: NativeSession::default(),
        }
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(text: &str) -> Option<NativeTarget> {
        serde_json::from_str(text).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeNotification {
    /// Unique per message: a second request with the same identifier replaces the first. An urgent
    /// message keeps one identifier, so its reminders replace the entry and alert again instead
    /// of adding one every two minutes.
    pub identifier: String,
    /// The conversation of a chat message: macOS groups by it, and reading the chat removes its
    /// notifications. Agent toasts and status changes have threads of their own, so reading a
    /// chat leaves them.
    pub thread_id: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub category: NativeCategory,
    pub sound: bool,
    /// Whose picture to attach, once it is loaded.
    pub sender_id: Option<String>,
    pub target: NativeTarget,
}

/// The notification for a toast the stack built. Title and body are the ones the Linux desktop
/// notification and the in-app card show, so the preview setting applies the same way.
/// `serial` makes the identifier unique; the caller passes the time in milliseconds.
pub fn native_notification(
    toast: &ToastModel,
    preview_on: bool,
    sound: bool,
    serial: i64,
    session: &NativeSession,
) -> NativeNotification {
    let labels = MessageLabels {
        mark_read: String::new(),
        reply: String::new(),
    };
    let payload = desktop_payload::message_payload(toast, preview_on, &labels);
    let has = |id: &str| payload.actions.iter().any(|action| action.id == id);
    let category = if toast.conversation_id.is_empty() {
        NativeCategory::Plain
    } else if has(REPLY_ACTION) {
        NativeCategory::Message
    } else if has(MARK_READ_ACTION) {
        NativeCategory::MarkRead
    } else {
        NativeCategory::Plain
    };
    let identifier = if toast.urgent {
        format!("{}|{}|urgent", toast.conversation_id, toast.message_id)
    } else {
        format!("{}|{}|{serial}", toast.conversation_id, toast.message_id)
    };
    NativeNotification {
        identifier,
        thread_id: thread_id(toast),
        title: payload.summary,
        subtitle: subtitle(toast, preview_on),
        body: payload.body,
        category,
        sound,
        sender_id: toast.sender_id.clone(),
        target: NativeTarget::of(toast, session),
    }
}

pub const AGENT_THREAD: &str = "teams.agents";
pub const STATUS_THREAD: &str = "teams.status";

pub fn thread_id(toast: &ToastModel) -> String {
    if toast.agent.is_some() {
        AGENT_THREAD.to_owned()
    } else if toast.status_change {
        STATUS_THREAD.to_owned()
    } else {
        toast.conversation_id.clone()
    }
}

/// Only where the title does not already say it: a 1:1 chat is the sender, a group chat's title
/// is the chat. A channel names team and channel, another org names the org.
fn subtitle(toast: &ToastModel, preview_on: bool) -> String {
    if let Some(org) = &toast.org {
        return org.name.clone();
    }
    if let Some(agent) = &toast.agent {
        return agent.header.clone();
    }
    if toast.status_change {
        return String::new();
    }
    match &toast.kind {
        ChatKind::Channel { .. } => describe(toast, preview_on).subtitle,
        // The urgent title names the sender, so the chat goes below it.
        ChatKind::Group { .. } if toast.urgent => toast.chat_title.clone(),
        ChatKind::Direct | ChatKind::Group { .. } => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeResponse {
    Open,
    MarkRead,
    Reply(String),
}

pub fn native_response(action_id: &str, text: Option<&str>) -> Option<NativeResponse> {
    match action_id {
        OPEN_ACTION => Some(NativeResponse::Open),
        MARK_READ_ACTION => Some(NativeResponse::MarkRead),
        REPLY_ACTION => {
            let text = text.map(str::trim).filter(|text| !text.is_empty())?;
            Some(NativeResponse::Reply(text.to_owned()))
        }
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Instant;

    use super::*;
    use crate::notify::rules::Preview;
    use crate::notify::stack::{AgentToast, AgentToastKind, Fade, ReplyState, ToastTimer};

    pub(crate) fn toast(kind: ChatKind, preview: &str) -> ToastModel {
        ToastModel {
            id: 4,
            conversation_id: "19:chat".into(),
            message_id: "m1".into(),
            kind,
            chat_title: "Release planning".into(),
            sender_id: Some("u-priya".into()),
            sender_name: "Priya Nair".into(),
            preview: Preview::Text(preview.into()),
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(Instant::now(), false),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            hovered: false,
            time: String::new(),
            queued: false,
            dismissed: false,
            fade: Fade::shown(Instant::now()),
            agent: None,
            status_change: false,
            urgent: false,
            org: None,
            source: None,
        }
    }

    pub(crate) fn group() -> ChatKind {
        ChatKind::Group { member_count: 5 }
    }

    pub(crate) fn session() -> NativeSession {
        NativeSession {
            tenant_id: "tenant-a".into(),
            user_id: "u-dana".into(),
        }
    }

    #[test]
    fn a_direct_message_names_the_sender_without_a_subtitle() {
        let native = native_notification(
            &toast(ChatKind::Direct, "Lunch?"),
            true,
            true,
            7,
            &session(),
        );
        assert_eq!(native.title, "Priya Nair");
        assert_eq!(native.subtitle, "");
        assert_eq!(native.body, "Lunch?");
        assert_eq!(native.thread_id, "19:chat");
        assert_eq!(native.identifier, "19:chat|m1|7");
        assert_eq!(native.category, NativeCategory::Message);
        assert!(native.sound);
        assert_eq!(native.sender_id.as_deref(), Some("u-priya"));
        assert_eq!(native.target.session, session());
    }

    #[test]
    fn an_urgent_message_keeps_its_identifier_and_other_messages_get_new_ones() {
        let mut urgent = toast(group(), "Server down");
        urgent.urgent = true;
        let first = native_notification(&urgent, true, true, 1, &session());
        let reminder = native_notification(&urgent, true, true, 2, &session());
        assert_eq!(first.identifier, reminder.identifier);
        let plain = toast(group(), "Build is green");
        assert_ne!(
            native_notification(&plain, true, true, 1, &session()).identifier,
            native_notification(&plain, true, true, 2, &session()).identifier
        );
    }

    #[test]
    fn a_group_message_is_titled_with_the_chat_and_names_the_sender_in_the_body() {
        let native = native_notification(
            &toast(group(), "Build is green"),
            true,
            false,
            1,
            &session(),
        );
        assert_eq!(native.title, "Release planning");
        assert_eq!(native.subtitle, "");
        assert_eq!(native.body, "Priya: Build is green");
        assert!(!native.sound);
    }

    #[test]
    fn an_urgent_group_message_keeps_the_chat_in_the_subtitle() {
        let mut urgent = toast(group(), "Server down");
        urgent.urgent = true;
        let native = native_notification(&urgent, true, true, 1, &session());
        assert_eq!(native.title, "Priya Nair sent an urgent message");
        assert_eq!(native.subtitle, "Release planning");
    }

    #[test]
    fn a_channel_message_names_team_and_channel() {
        let kind = ChatKind::Channel {
            team: "Platform".into(),
            channel: "Releases".into(),
        };
        let native = native_notification(&toast(kind, "@Dana approve?"), true, true, 1, &session());
        assert_eq!(native.title, "Priya Nair");
        assert_eq!(native.subtitle, "Platform > Releases");
        assert!(native.target.is_channel);
        assert_eq!(native.category, NativeCategory::Message);
    }

    #[test]
    fn preview_off_hides_the_text_but_keeps_the_sender() {
        let native = native_notification(
            &toast(ChatKind::Direct, "secret"),
            false,
            true,
            1,
            &session(),
        );
        assert_eq!(native.title, "Priya Nair");
        assert_eq!(native.body, "New message");
        assert!(!format!("{native:?}").contains("secret"));
    }

    #[test]
    fn another_orgs_message_has_no_actions_and_names_the_org() {
        let mut other = toast(ChatKind::Direct, "Hi");
        other.org = Some(app_base::orgs::Org {
            id: "tenant-b".into(),
            name: "Contoso".into(),
            guest: true,
        });
        let native = native_notification(&other, true, true, 1, &session());
        assert_eq!(native.category, NativeCategory::Plain);
        assert_eq!(native.subtitle, "Contoso");
        assert_eq!(native.target.org.as_ref().unwrap().id, "tenant-b");
    }

    #[test]
    fn an_agent_toast_can_be_marked_read_but_not_answered() {
        let mut agent = toast(ChatKind::Direct, "Summary ready");
        agent.agent = Some(AgentToast {
            kind: AgentToastKind::Proposal {
                proposal_id: "p1".into(),
            },
            header: "Release planning".into(),
            title: "Claude proposes a reply".into(),
            body: "Summary ready".into(),
        });
        let native = native_notification(&agent, true, false, 1, &session());
        assert_eq!(native.category, NativeCategory::MarkRead);
        assert_eq!(native.thread_id, AGENT_THREAD);
        assert_eq!(native.target.conversation_id, "19:chat");
        assert_eq!(native.title, "Claude proposes a reply");
        assert_eq!(native.subtitle, "Release planning");
        assert_eq!(native.target.proposal_id.as_deref(), Some("p1"));
    }

    #[test]
    fn a_status_change_without_a_chat_has_no_actions() {
        let mut status = toast(ChatKind::Direct, "Available");
        status.status_change = true;
        status.conversation_id.clear();
        let native = native_notification(&status, false, false, 1, &session());
        assert_eq!(native.category, NativeCategory::Plain);
        assert_eq!(native.thread_id, STATUS_THREAD);
        assert_eq!(native.body, "Available");
        assert_eq!(native.subtitle, "");
    }

    #[test]
    fn the_message_category_offers_a_text_reply_and_mark_as_read() {
        let labels = NativeLabels {
            reply: "Reply".into(),
            send: "Send".into(),
            reply_placeholder: "Reply ...".into(),
            mark_read: "Mark as read".into(),
        };
        let actions = category_actions(NativeCategory::Message, &labels);
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].id, REPLY_ACTION);
        assert_eq!(
            actions[0].text_input,
            Some(("Send".to_owned(), "Reply ...".to_owned()))
        );
        assert_eq!(actions[1].id, MARK_READ_ACTION);
        assert_eq!(actions[1].title, "Mark as read");
        assert_eq!(actions[1].text_input, None);
        assert!(category_actions(NativeCategory::Plain, &labels).is_empty());
        let identifiers: std::collections::HashSet<_> = NativeCategory::ALL
            .iter()
            .map(|category| category.identifier())
            .collect();
        assert_eq!(identifiers.len(), NativeCategory::ALL.len());
    }

    #[test]
    fn the_target_survives_the_round_trip_through_user_info() {
        let target = native_notification(&toast(group(), "Hi"), true, true, 1, &session()).target;
        assert_eq!(NativeTarget::decode(&target.encode()), Some(target));
        assert_eq!(NativeTarget::decode("not json"), None);
        let older = NativeTarget::decode(r#"{"conversation_id":"c","message_id":"m"}"#).unwrap();
        assert!(!older.is_channel && older.org.is_none());
        assert!(!older.session.is_known());
    }

    #[test]
    fn responses_map_to_open_mark_read_and_reply() {
        assert_eq!(
            native_response(OPEN_ACTION, None),
            Some(NativeResponse::Open)
        );
        assert_eq!(
            native_response(MARK_READ_ACTION, None),
            Some(NativeResponse::MarkRead)
        );
        assert_eq!(
            native_response(REPLY_ACTION, Some("  on my way ")),
            Some(NativeResponse::Reply("on my way".into()))
        );
        assert_eq!(native_response(REPLY_ACTION, Some("   ")), None);
        assert_eq!(native_response("something-else", None), None);
    }

    #[test]
    fn the_style_and_the_permission_pick_the_presenter() {
        use NativeAccess::*;
        use NotificationStyle::*;
        assert_eq!(presenter(Native, Allowed), Presenter::Native);
        assert_eq!(presenter(Native, NotDetermined), Presenter::Native);
        assert_eq!(presenter(Native, Denied), Presenter::InApp);
        assert_eq!(presenter(Native, Unavailable), Presenter::InApp);
        for access in [Allowed, NotDetermined, Denied, Unavailable] {
            assert_eq!(presenter(InApp, access), Presenter::InApp);
        }
    }
}
