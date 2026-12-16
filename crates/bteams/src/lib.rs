//! `bteams`: a command line for a running BradyTeams app. It is a client of the app's local
//! MCP server, so the app keeps the Teams sign-in, and the access the user gave agents in
//! Settings > MCP (which chats, writing, review before sending) also limits the CLI.

pub mod conversation;
pub mod emoji;
pub mod endpoint;
pub mod render;

use std::io::Read;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use mcp::{McpEndpoint, ToolSession};
use serde_json::{Value, json};

use crate::conversation::Conversation;

/// Shown to the user next to a draft or a sent message, like an agent's name.
const AGENT_NAME: &str = "bteams";
const MAX_LIST: usize = 200;
const MIN_RETRY: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Parser, Debug)]
#[command(
    name = "bteams",
    version,
    about = "Use a running BradyTeams app from the command line",
    long_about = "Use a running BradyTeams app from the command line.\n\n\
        bteams talks to the app's local MCP server. Turn it on in BradyTeams Settings > MCP, \
        and allow the chats and channels you want to use. Sending and reacting also need \
        \"Allow writing\"; with \"Review before sending\" on, each message waits for you in the app."
)]
pub struct Cli {
    /// Print the server's JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,
    /// MCP port. Default: the port in the app's settings.
    #[arg(long, global = true, env = endpoint::PORT_ENV)]
    pub port: Option<u16>,
    /// MCP token. Default: the token the app keeps in the OS keyring.
    #[arg(long, global = true, env = endpoint::TOKEN_ENV, hide_env_values = true)]
    pub token: Option<String>,
    /// Named account, as started with `teams --account <name>`.
    #[arg(long, global = true)]
    pub account: Option<String>,
    /// The app's database file, to find the port and token of a non-default install.
    #[arg(long, global = true)]
    pub database: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List chats, newest activity first.
    Chats {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Only chats with unread messages.
        #[arg(long)]
        unread: bool,
    },
    /// List channels.
    Channels {
        #[arg(long)]
        unread: bool,
    },
    /// Find chats and channels by name: every word must be in the name.
    Find {
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
    },
    /// Read the messages of a chat or channel, oldest first.
    Read {
        /// Conversation id, or a part of the chat or channel name.
        conversation: String,
        #[arg(long, short = 'n', default_value_t = 30)]
        limit: usize,
        /// Only messages older than this message id.
        #[arg(long)]
        before: Option<String>,
        /// Only one channel thread: its root message id.
        #[arg(long)]
        thread: Option<String>,
    },
    /// Send a message. Use "-" as the text to read it from standard input.
    Send {
        /// Conversation id, or a part of the chat or channel name.
        conversation: String,
        /// Message text, Markdown allowed.
        #[arg(required = true, num_args = 1.., allow_hyphen_values = true)]
        text: Vec<String>,
        /// Reply in the thread of this message (channels).
        #[arg(long)]
        reply_to: Option<String>,
        /// Subject of a new channel post.
        #[arg(long)]
        subject: Option<String>,
    },
    /// React to a message with an emoji or a name: like, heart, laugh, surprised, sad, angry.
    React {
        /// Conversation id, or a part of the chat or channel name.
        conversation: String,
        /// The message id, as `read` shows it in brackets.
        message_id: String,
        /// An emoji, or a name such as like or heart.
        emoji: String,
    },
    /// Search messages in all allowed conversations. "from:name" filters by sender.
    Search {
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// The newest messages across all allowed conversations, newest first.
    Recent {
        /// Only messages after this time (RFC 3339). Default: 24 hours ago.
        #[arg(long)]
        since: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        unread: bool,
    },
    /// Print new messages and other events as they come. Stop with Ctrl+C.
    Watch {
        /// Only events of this conversation (id or a part of its name).
        conversation: Option<String>,
        /// Stop after the first wait, also when nothing came.
        #[arg(long, hide = true)]
        once: bool,
    },
    /// List calendar meetings (needs calendar access in Settings > MCP).
    Meetings {
        /// Start of the window (RFC 3339). Default: today.
        #[arg(long)]
        start: Option<String>,
        /// End of the window (RFC 3339). Default: 7 days after start.
        #[arg(long)]
        end: Option<String>,
    },
    /// The transcript of a meeting, by its meeting chat id (needs transcript access).
    Transcript { meeting_chat_id: String },
    /// Check that the app answers, and print the endpoint.
    Status,
    /// List every tool the app's MCP server offers.
    Tools,
    /// Call any tool of the app's MCP server with JSON arguments.
    Call {
        tool: String,
        /// Arguments as a JSON object. Default: {}.
        arguments: Option<String>,
    },
}

impl Cli {
    pub fn overrides(&self) -> endpoint::Overrides {
        endpoint::Overrides {
            port: self.port,
            token: self.token.clone(),
            account: self.account.clone(),
            database: self.database.clone(),
        }
    }
}

pub struct Client {
    session: ToolSession,
    endpoint: McpEndpoint,
}

impl Client {
    /// Tries each endpoint in turn: the app answers only the one whose token it holds.
    pub async fn connect_any(endpoints: Vec<McpEndpoint>) -> Result<Client, String> {
        let mut first_error = None;
        for endpoint in endpoints {
            match Client::connect(endpoint).await {
                Ok(client) => return Ok(client),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.unwrap_or_else(|| "no endpoint to try".to_owned()))
    }

    pub async fn connect(endpoint: McpEndpoint) -> Result<Client, String> {
        let session = ToolSession::connect(&endpoint).await.map_err(|error| {
            let reason = if error.contains("error sending request") {
                "nothing answers there".to_owned()
            } else {
                error
            };
            format!(
                "cannot reach BradyTeams at {}: {reason}. Is the app running, with the MCP \
                 server on in Settings > MCP?",
                endpoint.url
            )
        })?;
        Ok(Client { session, endpoint })
    }

    async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let text = self.session.call(tool, &arguments.to_string()).await?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn chats(&self) -> Result<Vec<Conversation>, String> {
        let result = self
            .call("list_chats", json!({ "limit": MAX_LIST }))
            .await?;
        Ok(items(&result, "chats", Conversation::from_chat))
    }

    async fn channels(&self) -> Result<Vec<Conversation>, String> {
        let result = self.call("list_channels", json!({})).await?;
        Ok(items(&result, "channels", Conversation::from_channel))
    }

    async fn conversations(&self) -> Result<Vec<Conversation>, String> {
        let mut all = self.chats().await?;
        all.extend(self.channels().await?);
        Ok(all)
    }

    async fn conversation_id(&self, reference: &str) -> Result<String, String> {
        if conversation::looks_like_id(reference) {
            return Ok(reference.to_owned());
        }
        let all = self.conversations().await?;
        conversation::pick(&all, reference).map(|found| found.id.clone())
    }
}

fn items(result: &Value, key: &str, map: fn(&Value) -> Option<Conversation>) -> Vec<Conversation> {
    result[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(map)
        .collect()
}

fn values<'a>(result: &'a Value, key: &str) -> &'a [Value] {
    result[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn pretty(value: &Value) -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(value).unwrap_or_default()
    )
}

fn message_text(words: &[String]) -> Result<String, String> {
    let text = if words == ["-"] {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| format!("cannot read standard input: {error}"))?;
        text
    } else {
        words.join(" ")
    };
    let text = text.trim_end().to_owned();
    if text.trim().is_empty() {
        return Err("the message is empty".to_owned());
    }
    Ok(text)
}

/// Runs one command and returns what to print. `watch` writes as events come, through `out`.
pub async fn run(cli: &Cli, client: &Client, out: &mut dyn FnMut(&str)) -> Result<(), String> {
    let json = cli.json;
    match &cli.command {
        Command::Chats { limit, unread } => {
            let result = client
                .call("list_chats", json!({ "limit": (*limit).min(MAX_LIST) }))
                .await?;
            if json {
                out(&pretty(&result));
                return Ok(());
            }
            let chats = items(&result, "chats", Conversation::from_chat);
            let shown: Vec<_> = chats
                .iter()
                .filter(|chat| !*unread || chat.unread)
                .collect();
            out(&render::conversations(&shown));
        }
        Command::Channels { unread } => {
            let result = client.call("list_channels", json!({})).await?;
            if json {
                out(&pretty(&result));
                return Ok(());
            }
            let channels = items(&result, "channels", Conversation::from_channel);
            let shown: Vec<_> = channels
                .iter()
                .filter(|channel| !*unread || channel.unread)
                .collect();
            out(&render::conversations(&shown));
        }
        Command::Find { query } => {
            let all = client.conversations().await?;
            let found = conversation::find(&all, &query.join(" "));
            if json {
                let list: Vec<Value> = found
                    .iter()
                    .map(|item| {
                        json!({ "id": item.id, "title": item.title, "kind": item.kind,
                                "last_message_at": item.last_message_at, "unread": item.unread })
                    })
                    .collect();
                out(&pretty(&json!({ "conversations": list })));
            } else {
                out(&render::conversations(&found));
            }
        }
        Command::Read {
            conversation,
            limit,
            before,
            thread,
        } => {
            let id = client.conversation_id(conversation).await?;
            let mut arguments = json!({ "conversation_id": id, "limit": limit });
            if let Some(before) = before {
                arguments["before_message_id"] = json!(before);
            }
            if let Some(thread) = thread {
                arguments["thread_root_id"] = json!(thread);
            }
            let result = client.call("read_messages", arguments).await?;
            if json {
                out(&pretty(&result));
            } else {
                out(&render::messages(values(&result, "messages"), false));
            }
        }
        Command::Send {
            conversation,
            text,
            reply_to,
            subject,
        } => {
            let id = client.conversation_id(conversation).await?;
            let mut arguments = json!({
                "conversation_id": id,
                "text": message_text(text)?,
                "agent": AGENT_NAME,
            });
            if let Some(reply_to) = reply_to {
                arguments["reply_to_message_id"] = json!(reply_to);
            }
            if let Some(subject) = subject {
                arguments["subject"] = json!(subject);
            }
            let result = client.call("write_message", arguments).await?;
            out(&if json {
                pretty(&result)
            } else {
                render::proposal(&result, "Message")
            });
        }
        Command::React {
            conversation,
            message_id,
            emoji,
        } => {
            let id = client.conversation_id(conversation).await?;
            let result = client
                .call(
                    "add_reaction",
                    json!({
                        "conversation_id": id,
                        "message_id": message_id,
                        "emoji": emoji::resolve(emoji),
                        "agent": AGENT_NAME,
                    }),
                )
                .await
                .map_err(|error| {
                    if error.contains("not a reaction") {
                        format!("{error}\nNames you can use: {}", emoji::names())
                    } else {
                        error
                    }
                })?;
            out(&if json {
                pretty(&result)
            } else {
                render::proposal(&result, "Reaction")
            });
        }
        Command::Search { query, limit } => {
            let result = client
                .call(
                    "search_messages",
                    json!({ "query": query.join(" "), "limit": limit }),
                )
                .await?;
            out(&if json {
                pretty(&result)
            } else {
                render::hits(values(&result, "hits"))
            });
        }
        Command::Recent {
            since,
            limit,
            unread,
        } => {
            let mut arguments = json!({ "limit": limit, "unread_only": unread });
            if let Some(since) = since {
                arguments["since"] = json!(since);
            }
            let result = client.call("recent_messages", arguments).await?;
            out(&if json {
                pretty(&result)
            } else {
                render::messages(values(&result, "messages"), true)
            });
        }
        Command::Watch { conversation, once } => {
            watch(client, conversation.as_deref(), *once, json, out).await?;
        }
        Command::Meetings { start, end } => {
            let mut arguments = json!({});
            if let Some(start) = start {
                arguments["start"] = json!(start);
            }
            if let Some(end) = end {
                arguments["end"] = json!(end);
            }
            let result = client.call("list_meetings", arguments).await?;
            out(&if json {
                pretty(&result)
            } else {
                render::meetings(values(&result, "meetings"))
            });
        }
        Command::Transcript { meeting_chat_id } => {
            let result = client
                .call(
                    "get_transcript",
                    json!({ "meeting_chat_id": meeting_chat_id }),
                )
                .await?;
            out(&if json {
                pretty(&result)
            } else {
                render::transcript(&result)
            });
        }
        Command::Status => {
            let chats = client.chats().await?.len();
            let channels = client.channels().await?.len();
            if json {
                out(&pretty(&json!({
                    "url": client.endpoint.url,
                    "chats": chats,
                    "channels": channels,
                })));
            } else {
                out(&format!(
                    "Connected to {}\n{chats} chats and {channels} channels allowed.\n",
                    client.endpoint.url
                ));
            }
        }
        Command::Tools => {
            let tools = client.session.tools().await?;
            if json {
                let list: Vec<Value> = tools
                    .iter()
                    .map(|tool| {
                        json!({ "name": tool.name, "description": tool.description,
                                "parameters": tool.parameters })
                    })
                    .collect();
                out(&pretty(&json!({ "tools": list })));
            } else {
                for tool in tools {
                    let summary = tool.description.split(". ").next().unwrap_or_default();
                    out(&format!("{:<20} {summary}\n", tool.name));
                }
            }
        }
        Command::Call { tool, arguments } => {
            let arguments = match arguments {
                Some(text) => serde_json::from_str::<Value>(text)
                    .map_err(|error| format!("arguments are not JSON: {error}"))?,
                None => json!({}),
            };
            let result = client.call(tool, arguments).await?;
            out(&pretty(&result));
        }
    }
    Ok(())
}

async fn watch(
    client: &Client,
    conversation: Option<&str>,
    once: bool,
    json: bool,
    out: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let all = client.conversations().await?;
    let only = match conversation {
        Some(reference) if conversation::looks_like_id(reference) => Some(reference.to_owned()),
        Some(reference) => Some(conversation::pick(&all, reference)?.id.clone()),
        None => None,
    };
    let titles = |id: &str| {
        all.iter()
            .find(|item| item.id == id)
            .map(|item| item.title.clone())
            .unwrap_or_else(|| id.to_owned())
    };
    let mut since: Option<u64> = None;
    let mut reconnected: Option<Client> = None;
    let mut backoff = MIN_RETRY;
    loop {
        let mut arguments = json!({ "timeout_seconds": 50 });
        if let Some(since) = since {
            arguments["since"] = json!(since);
        }
        let current = reconnected.as_ref().unwrap_or(client);
        let result = match current.call("wait_for_event", arguments).await {
            Ok(result) => {
                backoff = MIN_RETRY;
                result
            }
            Err(error) if once => return Err(error),
            Err(error) => {
                // A restart, sleep or expired session ends the MCP session. Event numbers
                // start again with a new app process, so the cursor starts again too.
                eprintln!(
                    "bteams: lost the app ({error}), trying again in {} s",
                    backoff.as_secs()
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_RETRY);
                since = None;
                if let Ok(client) = Client::connect(current.endpoint.clone()).await {
                    reconnected = Some(client);
                }
                continue;
            }
        };
        since = result["next"].as_u64().or(since);
        for event in values(&result, "events") {
            let wanted = only
                .as_deref()
                .is_none_or(|id| event["conversation_id"].as_str() == Some(id));
            if !wanted {
                continue;
            }
            if json {
                out(&format!("{event}\n"));
            } else if let Some(line) = render::event(event, &titles) {
                out(&format!(
                    "{}  {line}\n",
                    chrono::Local::now().format("%H:%M")
                ));
            }
        }
        if once {
            return Ok(());
        }
    }
}
