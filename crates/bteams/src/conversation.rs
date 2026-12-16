//! Turns what the user typed (a raw id, or a part of a chat or channel name) into one
//! conversation id.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub last_message_at: Option<String>,
    pub unread: bool,
}

impl Conversation {
    pub fn from_chat(chat: &Value) -> Option<Conversation> {
        Some(Conversation {
            id: chat["id"].as_str()?.to_owned(),
            title: chat["title"].as_str().unwrap_or_default().to_owned(),
            kind: chat["kind"].as_str().unwrap_or("chat").to_owned(),
            last_message_at: chat["last_message_at"].as_str().map(str::to_owned),
            unread: chat["unread"].as_bool().unwrap_or(false),
        })
    }

    pub fn from_channel(channel: &Value) -> Option<Conversation> {
        let team = channel["team"].as_str().unwrap_or_default();
        let name = channel["channel"].as_str().unwrap_or_default();
        Some(Conversation {
            id: channel["id"].as_str()?.to_owned(),
            title: format!("{team} / {name}"),
            kind: "channel".to_owned(),
            last_message_at: channel["last_message_at"].as_str().map(str::to_owned),
            unread: channel["unread"].as_bool().unwrap_or(false),
        })
    }
}

/// Teams conversation ids look like `19:...@thread.v2`, `19:...@unq.gbl.spaces` or
/// `48:notes`: digits, a colon, then no spaces. A chat name such as "1:1 Ada" or
/// "9:30 standup" has a space, so it stays a name.
pub fn looks_like_id(reference: &str) -> bool {
    let Some((prefix, rest)) = reference.split_once(':') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.bytes().all(|byte| byte.is_ascii_digit())
        && !rest.is_empty()
        && !rest.chars().any(char::is_whitespace)
        && (rest.contains('@')
            || (rest.starts_with(|first: char| first.is_ascii_alphabetic())
                && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())))
}

/// Every word of the query must be in the title, in any order, case ignored.
pub fn find<'a>(conversations: &'a [Conversation], query: &str) -> Vec<&'a Conversation> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    conversations
        .iter()
        .filter(|conversation| {
            let title = conversation.title.to_lowercase();
            words.iter().all(|word| title.contains(word.as_str()))
        })
        .collect()
}

pub fn pick<'a>(
    conversations: &'a [Conversation],
    reference: &str,
) -> Result<&'a Conversation, String> {
    let matches = find(conversations, reference);
    let exact: Vec<_> = matches
        .iter()
        .copied()
        .filter(|conversation| conversation.title.to_lowercase() == reference.trim().to_lowercase())
        .collect();
    match (matches.as_slice(), exact.as_slice()) {
        ([], _) => Err(format!(
            "no chat or channel matches \"{reference}\" (only the 200 newest chats allowed in \
             Settings > MCP are searched by name; use the id for an older one)"
        )),
        ([only], _) | (_, [only]) => Ok(only),
        (many, _) => {
            let mut message = format!(
                "\"{reference}\" matches {} conversations, be more specific or use the id:",
                many.len()
            );
            for conversation in many.iter().take(10) {
                message.push_str(&format!("\n  {}  {}", conversation.id, conversation.title));
            }
            Err(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation(id: &str, title: &str) -> Conversation {
        Conversation {
            id: id.to_owned(),
            title: title.to_owned(),
            kind: "group".to_owned(),
            last_message_at: None,
            unread: false,
        }
    }

    #[test]
    fn ids_are_recognised_by_their_numeric_prefix() {
        assert!(looks_like_id("19:abc@thread.v2"));
        assert!(looks_like_id("48:notes"));
        assert!(!looks_like_id("Ada Example"));
        assert!(!looks_like_id("Re: budget"));
        assert!(!looks_like_id("19:"));
        assert!(!looks_like_id("1:1 Ada / Bob"));
        assert!(!looks_like_id("9:30 standup"));
        assert!(!looks_like_id("9:30"));
    }

    #[test]
    fn every_word_must_match_in_any_order() {
        let all = [
            conversation("1", "Ada Example"),
            conversation("2", "Planning group"),
            conversation("3", "Ada and Bob planning"),
        ];
        let ids: Vec<_> = find(&all, "planning ada")
            .into_iter()
            .map(|found| found.id.as_str())
            .collect();
        assert_eq!(ids, ["3"]);
    }

    #[test]
    fn an_exact_title_wins_over_partial_matches() {
        let all = [conversation("1", "Ada"), conversation("2", "Ada Example")];
        assert_eq!(pick(&all, "ada").unwrap().id, "1");
    }

    #[test]
    fn several_partial_matches_list_the_candidates() {
        let all = [conversation("1", "Ada One"), conversation("2", "Ada Two")];
        let error = pick(&all, "ada").unwrap_err();
        assert!(error.contains("matches 2"));
        assert!(error.contains("Ada Two"));
    }

    #[test]
    fn no_match_says_where_access_is_set() {
        let error = pick(&[conversation("1", "Ada")], "zed").unwrap_err();
        assert!(error.contains("Settings > MCP"));
    }
}
