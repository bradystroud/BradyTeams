use std::collections::BTreeSet;
use std::sync::Arc;

use bteams::{Cli, Client, run};
use chrono::{TimeZone, Utc};
use clap::Parser;
use mcp::{
    Access, AgentHub, AgentPolicy, EncodedImage, McpEndpoint, MessageExtras, ServerHandle,
    SourceError, SourceFuture, TeamsSource,
};
use store::{ChannelRecord, ChatRecord, MessageRecord, Store, TeamRecord};

const TOKEN: &str = "test-token";
const PLANNING: &str = "19:planning@thread.v2";
const PLANNING_REVIEW: &str = "19:planning-review@thread.v2";
const HIDDEN: &str = "19:hidden@thread.v2";
const CHANNEL: &str = "19:general@thread.tacv2";

struct FakeSource {
    store: Arc<Store>,
}

impl TeamsSource for FakeSource {
    fn store(&self) -> Result<Arc<Store>, SourceError> {
        Ok(self.store.clone())
    }

    fn me_id(&self) -> Option<String> {
        Some("user-me".to_owned())
    }

    fn message_extras(&self, message: &MessageRecord, _my_user_id: Option<&str>) -> MessageExtras {
        MessageExtras {
            text: store::plain_text(&message.body_html),
            ..MessageExtras::default()
        }
    }

    fn image<'a>(
        &'a self,
        _message: &'a MessageRecord,
        _image_id: &'a str,
        _max_edge: u32,
    ) -> SourceFuture<'a, EncodedImage> {
        Box::pin(async { Err(SourceError::Failed("no images".to_owned())) })
    }

    fn reaction_supported(&self, emoji: &str) -> bool {
        matches!(emoji, "\u{1F44D}" | "\u{2764}\u{FE0F}")
    }

    fn image_dimensions(&self, _bytes: &[u8]) -> Option<(u32, u32)> {
        None
    }

    fn rendered_text(&self, markdown: &str) -> String {
        markdown.to_owned()
    }

    fn plain_mention_spans(
        &self,
        _markdown: &str,
        names: &[String],
        _ignore_case: bool,
    ) -> Vec<Vec<std::ops::Range<usize>>> {
        names.iter().map(|_| Vec::new()).collect()
    }

    fn refresh_recent(&self, _conversation_ids: Vec<String>) -> SourceFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct Harness {
    _store: Arc<Store>,
    hub: Arc<AgentHub>,
    server: ServerHandle,
}

impl Harness {
    async fn start(review: bool) -> Harness {
        let store = Arc::new(Store::open_in_memory().unwrap());
        seed(&store);
        let policy = AgentPolicy {
            enabled: true,
            chats: Access::Selected(BTreeSet::from([
                PLANNING.to_owned(),
                PLANNING_REVIEW.to_owned(),
            ])),
            channels: Access::All,
            write: true,
            review,
            ..AgentPolicy::default()
        };
        let (ui, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), policy, ui);
        let server = mcp::start(
            hub.clone(),
            Arc::new(FakeSource {
                store: store.clone(),
            }),
            0,
            TOKEN.to_owned(),
        )
        .await
        .unwrap();
        Harness {
            _store: store,
            hub,
            server,
        }
    }

    async fn run(&self, arguments: &[&str]) -> Result<String, String> {
        let cli = Cli::try_parse_from(std::iter::once("bteams").chain(arguments.iter().copied()))
            .map_err(|error| error.to_string())?;
        let client = Client::connect(McpEndpoint {
            url: format!("http://{}/mcp", self.server.addr),
            token: TOKEN.to_owned(),
        })
        .await?;
        let mut printed = String::new();
        run(&cli, &client, &mut |text| printed.push_str(text)).await?;
        Ok(printed)
    }
}

fn seed(store: &Store) {
    let time = |minute: u32| Utc.with_ymd_and_hms(2026, 10, 6, 9, minute, 0).unwrap();
    let chat = |id: &str, title: &str, minute: u32| ChatRecord {
        id: id.to_owned(),
        kind: "group".to_owned(),
        title: title.to_owned(),
        last_message_at: Some(time(minute)),
        ..ChatRecord::default()
    };
    store
        .upsert_chats(&[
            chat(PLANNING, "Planning", 5),
            chat(PLANNING_REVIEW, "Planning review", 4),
            chat(HIDDEN, "Secrets", 6),
        ])
        .unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "team-1".to_owned(),
            name: "Platform".to_owned(),
        }])
        .unwrap();
    store
        .upsert_channels(&[ChannelRecord {
            id: CHANNEL.to_owned(),
            team_id: "team-1".to_owned(),
            name: "General".to_owned(),
            membership_type: None,
            last_message_at: Some(time(6)),
            unread: false,
        }])
        .unwrap();
    let message =
        |conversation_id: &str, message_id: &str, minute: u32, html: &str| MessageRecord {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            sender_id: Some("user-ada".to_owned()),
            sender_name: Some("Ada Example".to_owned()),
            created_at: time(minute),
            body_html: html.to_owned(),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            links_json: "[]".to_owned(),
            ..MessageRecord::default()
        };
    store
        .upsert_messages(&[
            message(PLANNING, "m1", 1, "<p>budget <b>plan</b></p>"),
            message(PLANNING, "m2", 2, "<p>lunch at noon</p>"),
            message(HIDDEN, "m3", 3, "<p>budget secrets</p>"),
            message(CHANNEL, "m4", 4, "<p>budget channel post</p>"),
        ])
        .unwrap();
}

#[tokio::test]
async fn chats_lists_only_allowed_chats() {
    let harness = Harness::start(true).await;
    let printed = harness.run(&["chats"]).await.unwrap();
    assert!(printed.contains("Planning"));
    assert!(printed.contains(PLANNING));
    assert!(!printed.contains("Secrets"));
}

#[tokio::test]
async fn find_matches_chats_and_channels_by_name() {
    let harness = Harness::start(true).await;
    let printed = harness.run(&["find", "general"]).await.unwrap();
    assert!(printed.contains("Platform / General"));
    let printed = harness.run(&["--json", "find", "plan"]).await.unwrap();
    let found: serde_json::Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(found["conversations"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn read_takes_a_chat_name_and_prints_the_messages() {
    let harness = Harness::start(true).await;
    let printed = harness.run(&["read", "planning"]).await.unwrap();
    assert!(printed.contains("Ada Example  [m1]"));
    assert!(printed.contains("  budget plan\n"));
    assert!(printed.contains("lunch at noon"));
}

#[tokio::test]
async fn an_ambiguous_name_lists_the_candidates() {
    let harness = Harness::start(true).await;
    let error = harness.run(&["read", "plan"]).await.unwrap_err();
    assert!(error.contains("matches 2"), "{error}");
}

#[tokio::test]
async fn a_hidden_chat_cannot_be_read_by_id() {
    let harness = Harness::start(true).await;
    let error = harness.run(&["read", HIDDEN]).await.unwrap_err();
    assert!(error.contains("not allowed"), "{error}");
}

#[tokio::test]
async fn send_with_review_waits_for_the_user() {
    let harness = Harness::start(true).await;
    let printed = harness
        .run(&["send", "Planning", "see", "you", "at", "noon"])
        .await
        .unwrap();
    assert!(printed.contains("waits for your review"), "{printed}");
    let pending = harness.hub.pending_proposal(PLANNING).unwrap();
    assert_eq!(pending.text, "see you at noon");
    assert_eq!(pending.agent.as_deref(), Some("bteams"));
}

#[tokio::test]
async fn send_without_review_goes_out_at_once() {
    let harness = Harness::start(false).await;
    let printed = harness.run(&["send", PLANNING, "hello"]).await.unwrap();
    assert_eq!(printed, "Message: sending.\n");
}

#[tokio::test]
async fn react_accepts_a_reaction_name() {
    let harness = Harness::start(false).await;
    let printed = harness
        .run(&["react", "Planning", "m1", "like"])
        .await
        .unwrap();
    assert_eq!(printed, "Reaction: sending.\n");
}

#[tokio::test]
async fn search_finds_messages_in_allowed_conversations_only() {
    let harness = Harness::start(true).await;
    let printed = harness.run(&["search", "budget"]).await.unwrap();
    assert!(printed.contains("budget plan"));
    assert!(printed.contains("budget channel post"));
    assert!(!printed.contains("secrets"));
}

#[tokio::test]
async fn call_passes_any_tool_through() {
    let harness = Harness::start(true).await;
    let printed = harness
        .run(&["call", "list_chats", r#"{"limit":1}"#])
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(result["chats"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_wrong_token_is_refused() {
    let harness = Harness::start(true).await;
    let result = Client::connect(McpEndpoint {
        url: format!("http://{}/mcp", harness.server.addr),
        token: "wrong".to_owned(),
    })
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn send_keeps_text_that_starts_with_a_hyphen() {
    let harness = Harness::start(true).await;
    harness
        .run(&["send", "Planning", "-5", "degrees"])
        .await
        .unwrap();
    assert_eq!(
        harness.hub.pending_proposal(PLANNING).unwrap().text,
        "-5 degrees"
    );
}

#[tokio::test]
async fn connect_any_skips_an_endpoint_with_a_wrong_token() {
    let harness = Harness::start(true).await;
    let url = format!("http://{}/mcp", harness.server.addr);
    let client = Client::connect_any(vec![
        McpEndpoint {
            url: url.clone(),
            token: "stale".to_owned(),
        },
        McpEndpoint {
            url,
            token: TOKEN.to_owned(),
        },
    ])
    .await;
    assert!(client.is_ok());
}
