use std::collections::BTreeSet;

use store::{ChatRecord, Store};

pub const DEFAULT_PORT: u16 = 40615;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Access {
    #[default]
    None,
    Selected(BTreeSet<String>),
    All,
}

impl Access {
    pub fn allows(&self, conversation_id: &str) -> bool {
        match self {
            Access::None => false,
            Access::Selected(ids) => ids.contains(conversation_id),
            Access::All => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationKind {
    Chat,
    Meeting,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPolicy {
    pub enabled: bool,
    pub port: u16,
    pub chats: Access,
    pub channels: Access,
    pub write: bool,
    pub review: bool,
    pub calendar: bool,
    pub transcripts: bool,
    pub meetings: bool,
    /// Conversations with a running write window: readable and writable while it lasts.
    pub granted: BTreeSet<String>,
}

impl Default for AgentPolicy {
    fn default() -> Self {
        AgentPolicy {
            enabled: false,
            port: DEFAULT_PORT,
            chats: Access::None,
            channels: Access::None,
            write: false,
            review: true,
            calendar: false,
            transcripts: false,
            meetings: false,
            granted: BTreeSet::new(),
        }
    }
}

impl AgentPolicy {
    pub fn access(&self, kind: ConversationKind) -> &Access {
        match kind {
            ConversationKind::Chat | ConversationKind::Meeting => &self.chats,
            ConversationKind::Channel => &self.channels,
        }
    }

    pub fn can_read(&self, kind: ConversationKind, conversation_id: &str) -> bool {
        self.enabled
            && (self.access(kind).allows(conversation_id) || self.granted.contains(conversation_id))
    }

    pub fn can_write(&self, kind: ConversationKind, conversation_id: &str) -> bool {
        self.can_read(kind, conversation_id)
            && (self.write || self.granted.contains(conversation_id))
    }

    pub fn can_organize_meetings(&self) -> bool {
        self.enabled && self.meetings
    }

    /// Each kind has its own scope, so the kind is read from the store. A conversation the
    /// store does not hold has no kind and is readable only when both scopes allow it, or when
    /// the user granted it a write window.
    pub fn can_read_stored(&self, store: &Store, conversation_id: &str) -> bool {
        if !self.enabled {
            return false;
        }
        if self.granted.contains(conversation_id) {
            return true;
        }
        match stored_kind(store, conversation_id) {
            Ok(Some(kind)) => self.access(kind).allows(conversation_id),
            Ok(None) => self.chats.allows(conversation_id) && self.channels.allows(conversation_id),
            Err(_) => false,
        }
    }

    pub fn readable_ids<'a>(
        &self,
        kind: ConversationKind,
        conversation_ids: impl IntoIterator<Item = &'a str>,
    ) -> Vec<String> {
        conversation_ids
            .into_iter()
            .filter(|conversation_id| self.can_read(kind, conversation_id))
            .map(str::to_owned)
            .collect()
    }
}

pub fn stored_kind(
    store: &Store,
    conversation_id: &str,
) -> store::Result<Option<ConversationKind>> {
    if let Some(chat) = store.chat(conversation_id)? {
        return Ok(Some(chat_kind(&chat)));
    }
    Ok(store
        .channel(conversation_id)?
        .map(|_| ConversationKind::Channel))
}

pub fn chat_kind(chat: &ChatRecord) -> ConversationKind {
    if chat.kind.eq_ignore_ascii_case("meeting") {
        ConversationKind::Meeting
    } else {
        ConversationKind::Chat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(ids: &[&str]) -> Access {
        Access::Selected(ids.iter().map(|id| (*id).to_owned()).collect())
    }

    fn policy(chats: Access, channels: Access, write: bool) -> AgentPolicy {
        AgentPolicy {
            enabled: true,
            chats,
            channels,
            write,
            ..AgentPolicy::default()
        }
    }

    #[test]
    fn a_write_window_opens_one_conversation_for_reading_and_writing() {
        let mut policy = policy(Access::None, Access::None, false);
        policy.granted.insert("c1".to_owned());
        assert!(policy.can_read(ConversationKind::Chat, "c1"));
        assert!(policy.can_write(ConversationKind::Channel, "c1"));
        let store = Store::open_in_memory().unwrap();
        assert!(policy.can_read_stored(&store, "c1"));
        assert!(!policy.can_read_stored(&store, "c2"));
        assert!(!policy.can_read(ConversationKind::Chat, "c2"));
        policy.enabled = false;
        assert!(!policy.can_write(ConversationKind::Chat, "c1"));
    }

    #[test]
    fn read_and_write_follow_scope_and_flags() {
        use ConversationKind::{Channel, Chat, Meeting};
        let cases = [
            (
                policy(Access::None, Access::None, true),
                Chat,
                "a",
                false,
                false,
            ),
            (
                policy(Access::All, Access::None, false),
                Chat,
                "a",
                true,
                false,
            ),
            (
                policy(Access::All, Access::None, true),
                Chat,
                "a",
                true,
                true,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Chat,
                "a",
                true,
                true,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Chat,
                "b",
                false,
                false,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Meeting,
                "a",
                true,
                true,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Channel,
                "a",
                false,
                false,
            ),
            (
                policy(Access::None, Access::All, true),
                Channel,
                "a",
                true,
                true,
            ),
            (
                policy(Access::All, selected(&["c"]), false),
                Channel,
                "d",
                false,
                false,
            ),
        ];
        for (policy, kind, id, read, write) in cases {
            assert_eq!(policy.can_read(kind, id), read, "{kind:?} {id}");
            assert_eq!(policy.can_write(kind, id), write, "{kind:?} {id}");
        }
    }

    #[test]
    fn disabled_policy_allows_nothing() {
        let policy = AgentPolicy {
            enabled: false,
            chats: Access::All,
            channels: Access::All,
            write: true,
            ..AgentPolicy::default()
        };
        assert!(!policy.can_read(ConversationKind::Chat, "a"));
        assert!(!policy.can_write(ConversationKind::Channel, "a"));
    }

    #[test]
    fn default_is_closed() {
        let policy = AgentPolicy::default();
        assert_eq!(policy.port, DEFAULT_PORT);
        assert!(
            !policy.enabled
                && !policy.write
                && policy.review
                && !policy.calendar
                && !policy.transcripts
        );
        assert_eq!(policy.chats, Access::None);
        assert_eq!(policy.channels, Access::None);
    }

    #[test]
    fn readable_ids_keeps_only_allowed() {
        let policy = policy(selected(&["a", "c"]), Access::None, false);
        assert_eq!(
            policy.readable_ids(ConversationKind::Chat, ["a", "b", "c"]),
            ["a", "c"]
        );
    }
}
