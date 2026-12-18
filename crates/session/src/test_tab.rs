use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::app::App;
use crate::error::{Error, Result};
use crate::events::{TabChannel, TabCommand};
use crate::transport::{BoxFuture, Diagnosis, OpenedTab, Transport};

/// A Teams tab that answers each `Runtime.evaluate` with the next scripted answer.
/// Without an answer left the evaluation stays pending, like a stuck page, until one is pushed.
#[derive(Default)]
pub(crate) struct ScriptedTab {
    answers: Arc<Mutex<VecDeque<Answer>>>,
    expressions: Arc<Mutex<Vec<String>>>,
    pushed: Arc<tokio::sync::Notify>,
}

enum Answer {
    Value(Value),
    /// The page is not the app's, as the built-in view reports a sign-in page.
    NoAppTab,
}

impl Answer {
    fn respond(self, command: TabCommand) {
        match self {
            Answer::Value(value) => command.respond(Ok(json!({"result": {"value": value}}))),
            Answer::NoAppTab => command.respond(Err(Error::NoAppTab)),
        }
    }
}

impl ScriptedTab {
    pub(crate) fn answering(answers: Vec<Value>) -> Arc<Self> {
        Arc::new(ScriptedTab {
            answers: Arc::new(Mutex::new(answers.into_iter().map(Answer::Value).collect())),
            expressions: Arc::default(),
            pushed: Arc::default(),
        })
    }

    pub(crate) fn push(&self, answer: Value) {
        self.answers
            .lock()
            .unwrap()
            .push_back(Answer::Value(answer));
        self.pushed.notify_one();
    }

    pub(crate) fn push_no_app_tab(&self) {
        self.answers.lock().unwrap().push_back(Answer::NoAppTab);
        self.pushed.notify_one();
    }

    pub(crate) fn expressions(&self) -> Vec<String> {
        self.expressions.lock().unwrap().clone()
    }
}

/// One page answer with a single result.
pub(crate) fn page_result(status: u16, retry_after: Option<&str>) -> Value {
    json!({"results": [{"status": status, "body": null, "retryAfter": retry_after}]})
}

impl Transport for ScriptedTab {
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            if app != App::Teams {
                return Ok(None);
            }
            let TabChannel {
                control,
                mut commands,
                ..
            } = TabChannel::new(false);
            let answers = self.answers.clone();
            let expressions = self.expressions.clone();
            let pushed = self.pushed.clone();
            tokio::spawn(async move {
                let mut stuck: VecDeque<TabCommand> = VecDeque::new();
                loop {
                    let command = tokio::select! {
                        command = commands.recv() => command,
                        _ = pushed.notified() => {
                            // A pushed answer goes to the oldest evaluation still waiting.
                            while !stuck.is_empty() {
                                let Some(answer) = answers.lock().unwrap().pop_front() else {
                                    break;
                                };
                                answer.respond(stuck.pop_front().expect("checked above"));
                            }
                            continue;
                        }
                    };
                    let Some(command) = command else { break };
                    if command.method != "Runtime.evaluate" {
                        command.respond(Ok(json!({})));
                        continue;
                    }
                    expressions.lock().unwrap().push(
                        command.params["expression"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    );
                    let next = answers.lock().unwrap().pop_front();
                    match next {
                        Some(answer) => answer.respond(command),
                        None => stuck.push_back(command),
                    }
                }
            });
            Ok(Some((control, None)))
        })
    }

    fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn diagnose(&self) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async { Ok(Diagnosis::default()) })
    }
}
