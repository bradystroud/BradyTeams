//! Human output. `--json` skips this and prints what the server returned.

use chrono::{DateTime, Local};
use serde_json::Value;

use crate::conversation::Conversation;

pub fn time(rfc3339: Option<&str>) -> String {
    rfc3339
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|time| {
            time.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "-".repeat(16))
}

pub fn conversations(list: &[&Conversation]) -> String {
    if list.is_empty() {
        return "No conversations. Allow chats and channels in BradyTeams Settings > MCP.\n"
            .to_owned();
    }
    let mut out = String::new();
    for conversation in list {
        let mark = if conversation.unread { "*" } else { " " };
        out.push_str(&format!(
            "{mark} {}  {:<8}  {}\n    {}\n",
            time(conversation.last_message_at.as_deref()),
            conversation.kind,
            conversation.title,
            conversation.id
        ));
    }
    out
}

pub fn message(message: &Value) -> String {
    let sender = message["sender"].as_str().unwrap_or("(unknown)");
    let id = message["message_id"].as_str().unwrap_or_default();
    let mut out = format!("{}  {sender}  [{id}]", time(message["time"].as_str()));
    if message["edited_at"].is_string() {
        out.push_str("  (edited)");
    }
    out.push('\n');
    if let Some(subject) = message["subject"].as_str().filter(|text| !text.is_empty()) {
        out.push_str(&format!("  Subject: {subject}\n"));
    }
    if let Some(quote) = message.get("quote").filter(|quote| quote.is_object()) {
        out.push_str(&format!(
            "  > {}: {}\n",
            quote["sender"].as_str().unwrap_or("?"),
            quote["text"].as_str().unwrap_or_default()
        ));
    }
    for line in message["text"].as_str().unwrap_or_default().lines() {
        out.push_str(&format!("  {line}\n"));
    }
    for forwarded in array(message, "forwarded") {
        out.push_str(&format!(
            "  Forwarded from {}: {}\n",
            forwarded["sender"].as_str().unwrap_or("?"),
            forwarded["text"].as_str().unwrap_or_default()
        ));
    }
    for file in array(message, "files") {
        out.push_str(&format!(
            "  File: {} {}\n",
            file["name"].as_str().unwrap_or("?"),
            file["link"].as_str().unwrap_or_default()
        ));
    }
    for image in array(message, "images") {
        out.push_str(&format!(
            "  Image: {} {}\n",
            image["image_id"].as_str().unwrap_or("?"),
            image["alt"].as_str().unwrap_or_default()
        ));
    }
    for card in array(message, "cards") {
        out.push_str(&format!("  Card: {}\n", card.as_str().unwrap_or_default()));
    }
    let reactions: Vec<String> = array(message, "reactions")
        .map(|reaction| {
            let mine = if reaction["mine"].as_bool() == Some(true) {
                " (you)"
            } else {
                ""
            };
            format!(
                "{} {}{mine}",
                reaction["emoji"].as_str().unwrap_or("?"),
                reaction["count"].as_u64().unwrap_or(1)
            )
        })
        .collect();
    if !reactions.is_empty() {
        out.push_str(&format!("  {}\n", reactions.join("  ")));
    }
    out
}

pub fn messages(messages: &[Value], with_conversation: bool) -> String {
    if messages.is_empty() {
        return "No messages.\n".to_owned();
    }
    let mut out = String::new();
    for item in messages {
        if with_conversation {
            out.push_str(&format!(
                "# {}  ({})\n",
                item["conversation"].as_str().unwrap_or("?"),
                item["conversation_id"].as_str().unwrap_or_default()
            ));
        }
        out.push_str(&message(item));
        out.push('\n');
    }
    out
}

pub fn hits(hits: &[Value]) -> String {
    if hits.is_empty() {
        return "No messages found.\n".to_owned();
    }
    let mut out = String::new();
    for hit in hits {
        out.push_str(&format!(
            "{}  {}  in {}\n  {}\n  [{} {}]\n",
            time(hit["time"].as_str()),
            hit["sender"].as_str().unwrap_or("?"),
            hit["conversation"].as_str().unwrap_or("?"),
            hit["snippet"].as_str().unwrap_or_default(),
            hit["conversation_id"].as_str().unwrap_or_default(),
            hit["message_id"].as_str().unwrap_or_default(),
        ));
    }
    out
}

pub fn proposal(result: &Value, what: &str) -> String {
    match result["state"].as_str() {
        Some("pending") => format!(
            "{what} waits for your review in BradyTeams (Settings > MCP > Review before sending).\n"
        ),
        Some(state) => format!("{what}: {state}.\n"),
        None => format!("{result}\n"),
    }
}

pub fn event(event: &Value, titles: &dyn Fn(&str) -> String) -> Option<String> {
    let conversation = event["conversation_id"]
        .as_str()
        .map(titles)
        .unwrap_or_default();
    let line = match event["type"].as_str()? {
        "new_message" => format!(
            "{conversation}  {}: {}  [{}]",
            event["sender"].as_str().unwrap_or("?"),
            event["preview"].as_str().unwrap_or_default(),
            event["message_id"].as_str().unwrap_or_default()
        ),
        "user_typing" => return None,
        "user_sent" => format!("{conversation}  you sent a message"),
        "proposal_resolved" => format!(
            "{conversation}  draft {}",
            event["outcome"].as_str().unwrap_or("resolved")
        ),
        "reaction_resolved" => format!(
            "{conversation}  reaction {}",
            event["outcome"].as_str().unwrap_or("resolved")
        ),
        "reaction_changed" => format!(
            "{conversation}  reactions changed on [{}]",
            event["message_id"].as_str().unwrap_or_default()
        ),
        other => format!("{conversation}  {other}"),
    };
    Some(line)
}

pub fn meetings(meetings: &[Value]) -> String {
    if meetings.is_empty() {
        return "No meetings.\n".to_owned();
    }
    let mut out = String::new();
    for meeting in meetings {
        out.push_str(&format!(
            "{} - {}  {}\n",
            time(meeting["start"].as_str()),
            time(meeting["end"].as_str()).get(11..).unwrap_or_default(),
            meeting["title"].as_str().unwrap_or("?"),
        ));
        if let Some(organizer) = meeting["organizer"].as_str() {
            out.push_str(&format!("    Organizer: {organizer}\n"));
        }
        if let Some(chat) = meeting["meeting_chat_id"].as_str() {
            out.push_str(&format!("    Chat: {chat}\n"));
        }
    }
    out
}

pub fn transcript(result: &Value) -> String {
    let mut out = String::new();
    for turn in array(result, "turns") {
        let start = turn["start_seconds"].as_f64().unwrap_or_default() as u64;
        out.push_str(&format!(
            "[{:02}:{:02}:{:02}] {}: {}\n",
            start / 3600,
            start / 60 % 60,
            start % 60,
            turn["speaker"].as_str().unwrap_or("?"),
            turn["text"].as_str().unwrap_or_default()
        ));
    }
    for caption in array(result, "live_captions") {
        out.push_str(&format!(
            "(live) {}: {}\n",
            caption["speaker"].as_str().unwrap_or("?"),
            caption["text"].as_str().unwrap_or_default()
        ));
    }
    if out.is_empty() {
        out.push_str("No transcript yet.\n");
    }
    out
}

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_message_shows_its_id_text_and_reactions() {
        let text = message(&json!({
            "message_id": "m5",
            "sender": "Ada Example",
            "time": "2026-10-06T09:05:00+00:00",
            "text": "line one\nline two",
            "reactions": [{ "emoji": "\u{1F44D}", "count": 2, "mine": true }],
        }));
        assert!(text.contains("Ada Example  [m5]"));
        assert!(text.contains("  line one\n  line two\n"));
        assert!(text.contains("\u{1F44D} 2 (you)"));
    }

    #[test]
    fn a_pending_proposal_points_at_the_review_setting() {
        let text = proposal(&json!({ "state": "pending" }), "Message");
        assert!(text.contains("waits for your review"));
        assert_eq!(
            proposal(&json!({ "state": "sending" }), "Message"),
            "Message: sending.\n"
        );
    }

    #[test]
    fn typing_events_are_not_printed() {
        let titles = |id: &str| id.to_owned();
        assert!(
            event(
                &json!({ "type": "user_typing", "conversation_id": "c" }),
                &titles
            )
            .is_none()
        );
        let line = event(
            &json!({ "type": "new_message", "conversation_id": "c", "sender": "Ada",
                     "preview": "hi", "message_id": "m1" }),
            &titles,
        )
        .unwrap();
        assert_eq!(line, "c  Ada: hi  [m1]");
    }
}
