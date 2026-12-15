//! Chromium's DevTools protocol over the pipe pair the browser inherits as file descriptors 3
//! and 4 (`--remote-debugging-pipe`). No socket exists, so only the process that started the
//! browser can drive it. A message is JSON followed by a NUL byte. The whole app shares the one
//! connection and reaches a page through a flat session (`Target.attachToTarget`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use serde_json::{Value, json};
use session::TabEvent;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

use crate::error::BrowserError;

/// A downloaded picture arrives as one base64 message, up to the session's 60 MiB download cap.
const MAX_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
const READ_CHUNK: usize = 64 * 1024;

pub(crate) type Reply = Box<dyn FnOnce(Result<Value, BrowserError>) + Send>;

/// Splits the pipe's byte stream into its NUL-terminated messages.
struct Frames {
    buffer: Vec<u8>,
    /// How much of `buffer` was already searched for a NUL.
    scanned: usize,
    limit: usize,
}

impl Frames {
    fn new(limit: usize) -> Frames {
        Frames {
            buffer: Vec::new(),
            scanned: 0,
            limit,
        }
    }

    /// Adds `bytes` and returns the messages they complete. An unfinished message longer than
    /// the limit is an error: the stream cannot be read on from there.
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, BrowserError> {
        self.buffer.extend_from_slice(bytes);
        let mut messages = Vec::new();
        let mut start = 0;
        while let Some(offset) = self.buffer[self.scanned..]
            .iter()
            .position(|byte| *byte == 0)
        {
            let end = self.scanned + offset;
            if end > start {
                messages.push(self.buffer[start..end].to_vec());
            }
            start = end + 1;
            self.scanned = start;
        }
        self.buffer.drain(..start);
        self.scanned = self.buffer.len();
        if self.buffer.len() > self.limit {
            return Err(BrowserError::Cdp(format!(
                "a DevTools message is longer than {} bytes",
                self.limit
            )));
        }
        Ok(messages)
    }
}

/// `message` as the pipe carries it. JSON text never holds a raw NUL, so the terminator is
/// unambiguous.
fn frame(message: &Value) -> Vec<u8> {
    let mut bytes = message.to_string().into_bytes();
    bytes.push(0);
    bytes
}

struct Pending {
    session: Option<String>,
    reply: Reply,
}

#[derive(Default)]
struct State {
    /// Messages for the writer; `None` once the pipe is closed.
    outgoing: Option<mpsc::UnboundedSender<Vec<u8>>>,
    pending: HashMap<u64, Pending>,
    /// Where the events of each attached page session go.
    sessions: HashMap<String, mpsc::UnboundedSender<TabEvent>>,
}

struct Shared {
    next_id: AtomicU64,
    state: Mutex<State>,
    closed: watch::Sender<bool>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fails every waiting call, ends every page session and lets go of the pipe's write end,
    /// which makes the browser quit.
    fn close(&self) {
        let (pending, sessions) = {
            let mut state = self.state();
            state.outgoing = None;
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.sessions),
            )
        };
        for (_, pending) in pending {
            (pending.reply)(Err(closed()));
        }
        drop(sessions);
        self.closed.send_replace(true);
    }

    /// Ends the page session: its events stop and its waiting calls fail. True when it was
    /// still attached.
    fn end_session(&self, session: &str) -> bool {
        let (attached, pending) = {
            let mut state = self.state();
            let attached = state.sessions.remove(session).is_some();
            let ids: Vec<u64> = state
                .pending
                .iter()
                .filter(|(_, pending)| pending.session.as_deref() == Some(session))
                .map(|(id, _)| *id)
                .collect();
            let pending: Vec<Pending> = ids
                .iter()
                .filter_map(|id| state.pending.remove(id))
                .collect();
            (attached, pending)
        };
        for pending in pending {
            (pending.reply)(Err(BrowserError::Cdp("the page session ended".into())));
        }
        attached
    }

    fn deliver(&self, message: &[u8]) {
        let Ok(mut frame) = serde_json::from_slice::<Value>(message) else {
            return;
        };
        if let Some(id) = frame.get("id").and_then(Value::as_u64) {
            let pending = self.state().pending.remove(&id);
            if let Some(pending) = pending {
                (pending.reply)(answer_of(&mut frame));
            }
            return;
        }
        let Some(method) = frame
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return;
        };
        let params = frame.get_mut("params").map_or(Value::Null, Value::take);
        if method == "Target.detachedFromTarget" {
            if let Some(session) = params["sessionId"].as_str() {
                self.end_session(session);
            }
            return;
        }
        let Some(session) = frame.get("sessionId").and_then(Value::as_str) else {
            return;
        };
        let mut state = self.state();
        if let Some(sink) = state.sessions.get(session)
            && sink.send(TabEvent { method, params }).is_err()
        {
            state.sessions.remove(session);
        }
    }
}

fn closed() -> BrowserError {
    BrowserError::Cdp("the DevTools pipe is closed".into())
}

/// The answer as the browser worded it: the session layer matches on the plain error text.
fn answer_of(frame: &mut Value) -> Result<Value, BrowserError> {
    if let Some(failure) = frame.get("error") {
        let reason = failure
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(BrowserError::Cdp(reason.to_owned()));
    }
    Ok(frame.get_mut("result").map_or(Value::Null, Value::take))
}

#[derive(Clone)]
pub(crate) struct CdpPipe {
    shared: Arc<Shared>,
}

impl CdpPipe {
    /// Takes the pipe's two ends: `reader` is what the browser writes, `writer` what it reads.
    /// The tasks hold the connection only weakly, so the write end closes, and the browser
    /// quits, once the last handle is gone.
    pub(crate) fn open<R, W>(reader: R, writer: W) -> CdpPipe
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        CdpPipe::open_with_limit(reader, writer, MAX_MESSAGE_BYTES)
    }

    fn open_with_limit<R, W>(reader: R, writer: W, limit: usize) -> CdpPipe
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (outgoing, messages) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            next_id: AtomicU64::new(1),
            state: Mutex::new(State {
                outgoing: Some(outgoing),
                ..State::default()
            }),
            closed: watch::Sender::new(false),
        });
        tokio::spawn(write(writer, messages, Arc::downgrade(&shared)));
        tokio::spawn(read(
            reader,
            Arc::downgrade(&shared),
            shared.closed.subscribe(),
            limit,
        ));
        CdpPipe { shared }
    }

    pub(crate) fn is_closed(&self) -> bool {
        *self.shared.closed.borrow()
    }

    pub(crate) fn close(&self) {
        self.shared.close();
    }

    /// Sends the command and hands its answer to `reply`, which runs on the reader task and
    /// must not block. Commands leave in the order of the calls. `None` when the pipe is
    /// closed; `reply` has then already got the error.
    pub(crate) fn dispatch(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        reply: Reply,
    ) -> Option<u64> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let mut state = self.shared.state();
        let sent = state
            .outgoing
            .as_ref()
            .is_some_and(|outgoing| outgoing.send(frame(&message)).is_ok());
        if !sent {
            drop(state);
            reply(Err(closed()));
            return None;
        }
        let session = session.map(str::to_owned);
        state.pending.insert(id, Pending { session, reply });
        Some(id)
    }

    /// One command on the browser (`session` is `None`) or on a page session. A dropped call
    /// is forgotten, so a caller's timeout leaves nothing behind.
    pub(crate) async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        let (sender, answer) = oneshot::channel();
        let id = self.dispatch(
            session,
            method,
            params,
            Box::new(move |outcome| {
                let _ = sender.send(outcome);
            }),
        );
        let _forget = Forget { pipe: self, id };
        match answer.await {
            Ok(Err(BrowserError::Cdp(reason))) => {
                Err(BrowserError::Cdp(format!("{method}: {reason}")))
            }
            Ok(outcome) => outcome,
            Err(_) => Err(closed()),
        }
    }

    /// A flat session on the page `target_id`. Its events are kept from the attach on.
    pub(crate) async fn attach(&self, target_id: &str) -> Result<PageSession, BrowserError> {
        let (sink, events) = mpsc::unbounded_channel();
        let (sender, answer) = oneshot::channel();
        let shared = Arc::downgrade(&self.shared);
        // The session is registered on the reader task, before it reads on: no event of the
        // new session can pass unseen.
        let reply: Reply = Box::new(move |outcome| {
            let mut session = outcome.and_then(|result| {
                result["sessionId"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| BrowserError::Cdp("the browser named no session".into()))
            });
            let Some(shared) = shared.upgrade() else {
                return;
            };
            if let Ok(id) = &session {
                let mut state = shared.state();
                // A pipe that closed meanwhile has ended its sessions already; one added now
                // would never see its events end.
                if state.outgoing.is_some() {
                    state.sessions.insert(id.clone(), sink);
                } else {
                    drop(state);
                    session = Err(closed());
                }
            }
            if let Err(Ok(session)) = sender.send(session) {
                CdpPipe { shared }.detach(&session);
            }
        });
        let params = json!({"targetId": target_id, "flatten": true});
        self.dispatch(None, "Target.attachToTarget", params, reply);
        let id = match answer.await {
            Ok(Err(BrowserError::Cdp(reason))) => {
                return Err(BrowserError::Cdp(format!(
                    "Target.attachToTarget: {reason}"
                )));
            }
            Ok(outcome) => outcome?,
            Err(_) => return Err(closed()),
        };
        Ok(PageSession {
            pipe: self.clone(),
            id,
            events,
        })
    }

    /// One command on the page `target_id`, in a session of its own.
    pub(crate) async fn page_call(
        &self,
        target_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        let page = self.attach(target_id).await?;
        page.call(method, params).await
    }

    /// The `Target.getTargets` answer: every page, worker and frame target of the browser.
    pub(crate) async fn targets(&self) -> Result<Value, BrowserError> {
        self.call(None, "Target.getTargets", json!({})).await
    }

    fn detach(&self, session: &str) {
        if self.shared.end_session(session) {
            let params = json!({"sessionId": session});
            self.dispatch(None, "Target.detachFromTarget", params, Box::new(|_| {}));
        }
    }

    fn forget(&self, id: u64) {
        self.shared.state().pending.remove(&id);
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.shared.state().pending.len()
    }
}

struct Forget<'a> {
    pipe: &'a CdpPipe,
    id: Option<u64>,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            self.pipe.forget(id);
        }
    }
}

/// A page the app is attached to. Dropping it detaches, which also removes the scripts and
/// bindings the session added, as closing a DevTools socket does.
pub(crate) struct PageSession {
    pipe: CdpPipe,
    id: String,
    /// The page's protocol events. The stream ends when the page goes away or the pipe closes.
    pub(crate) events: mpsc::UnboundedReceiver<TabEvent>,
}

impl PageSession {
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
        self.pipe.call(Some(&self.id), method, params).await
    }

    /// [`CdpPipe::dispatch`] on this page.
    pub(crate) fn dispatch(&self, method: &str, params: Value, reply: Reply) {
        self.pipe.dispatch(Some(&self.id), method, params, reply);
    }
}

impl Drop for PageSession {
    fn drop(&mut self) {
        self.pipe.detach(&self.id);
    }
}

async fn write<W>(
    mut writer: W,
    mut messages: mpsc::UnboundedReceiver<Vec<u8>>,
    shared: Weak<Shared>,
) where
    W: AsyncWrite + Unpin,
{
    while let Some(message) = messages.recv().await {
        let written = async {
            writer.write_all(&message).await?;
            writer.flush().await
        };
        if written.await.is_err() {
            if let Some(shared) = shared.upgrade() {
                shared.close();
            }
            return;
        }
    }
}

async fn read<R>(
    mut reader: R,
    shared: Weak<Shared>,
    mut closing: watch::Receiver<bool>,
    limit: usize,
) where
    R: AsyncRead + Unpin,
{
    let mut frames = Frames::new(limit);
    let mut chunk = vec![0u8; READ_CHUNK];
    loop {
        let count = tokio::select! {
            count = reader.read(&mut chunk) => count.unwrap_or(0),
            _ = closing.wait_for(|closed| *closed) => return,
        };
        let messages = match count {
            0 => None,
            count => frames
                .push(&chunk[..count])
                .inspect_err(|error| log::warn!("closing the DevTools pipe: {error}"))
                .ok(),
        };
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let Some(messages) = messages else {
            shared.close();
            return;
        };
        for message in messages {
            shared.deliver(&message);
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! The browser's side of the pipe, for tests.

    use super::*;
    use tokio::io::DuplexStream;

    pub(crate) struct Peer {
        reader: DuplexStream,
        writer: DuplexStream,
        frames: Frames,
        ready: std::collections::VecDeque<Value>,
    }

    /// A connected pipe and the browser's end of it.
    pub(crate) fn pair() -> (CdpPipe, Peer) {
        let (app_writer, browser_reader) = tokio::io::duplex(READ_CHUNK);
        let (browser_writer, app_reader) = tokio::io::duplex(READ_CHUNK);
        let peer = Peer {
            reader: browser_reader,
            writer: browser_writer,
            frames: Frames::new(MAX_MESSAGE_BYTES),
            ready: Default::default(),
        };
        (CdpPipe::open(app_reader, app_writer), peer)
    }

    impl Peer {
        /// The next command the app sent; `None` once the app closed its end.
        pub(crate) async fn command(&mut self) -> Option<Value> {
            let mut chunk = vec![0u8; READ_CHUNK];
            while self.ready.is_empty() {
                let count = self.reader.read(&mut chunk).await.ok()?;
                if count == 0 {
                    return None;
                }
                for message in self.frames.push(&chunk[..count]).unwrap() {
                    self.ready
                        .push_back(serde_json::from_slice(&message).unwrap());
                }
            }
            self.ready.pop_front()
        }

        pub(crate) async fn send(&mut self, message: Value) {
            self.send_bytes(&frame(&message)).await;
        }

        pub(crate) async fn send_bytes(&mut self, bytes: &[u8]) {
            self.writer.write_all(bytes).await.unwrap();
        }

        pub(crate) async fn answer(&mut self, command: &Value, result: Value) {
            let mut reply = json!({"id": command["id"], "result": result});
            if let Some(session) = command.get("sessionId") {
                reply["sessionId"] = session.clone();
            }
            self.send(reply).await;
        }

        /// Answers the next command, which must be `method`, and returns it.
        pub(crate) async fn expect(&mut self, method: &str, result: Value) -> Value {
            let command = self.command().await.expect("the app closed the pipe");
            assert_eq!(command["method"], method);
            self.answer(&command, result).await;
            command
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::testing::pair;
    use super::*;

    fn texts(messages: Vec<Vec<u8>>) -> Vec<String> {
        messages
            .into_iter()
            .map(|message| String::from_utf8(message).unwrap())
            .collect()
    }

    #[test]
    fn a_message_ends_at_its_nul_byte() {
        let mut frames = Frames::new(64);
        assert_eq!(
            texts(frames.push(b"{\"id\":1}\0").unwrap()),
            [r#"{"id":1}"#]
        );
        assert!(frames.buffer.is_empty());
    }

    #[test]
    fn a_message_split_over_reads_is_put_together() {
        let mut frames = Frames::new(64);
        assert!(frames.push(b"{\"id\"").unwrap().is_empty());
        assert!(frames.push(b":1").unwrap().is_empty());
        assert_eq!(texts(frames.push(b"}\0").unwrap()), [r#"{"id":1}"#]);
    }

    #[test]
    fn one_read_can_carry_several_messages_and_the_start_of_the_next() {
        let mut frames = Frames::new(64);
        assert_eq!(texts(frames.push(b"a\0bc\0de").unwrap()), ["a", "bc"]);
        assert_eq!(texts(frames.push(b"f\0").unwrap()), ["def"]);
    }

    #[test]
    fn a_nul_that_arrives_alone_ends_the_buffered_message() {
        let mut frames = Frames::new(64);
        assert!(frames.push(b"abc").unwrap().is_empty());
        assert_eq!(texts(frames.push(b"\0").unwrap()), ["abc"]);
    }

    #[test]
    fn empty_messages_are_skipped() {
        let mut frames = Frames::new(64);
        assert_eq!(texts(frames.push(b"\0\0a\0\0").unwrap()), ["a"]);
    }

    #[test]
    fn every_split_point_gives_the_same_messages() {
        let stream = b"{\"id\":1}\0{\"method\":\"x\"}\0{}\0";
        for split in 0..=stream.len() {
            let mut frames = Frames::new(64);
            let mut messages = frames.push(&stream[..split]).unwrap();
            messages.extend(frames.push(&stream[split..]).unwrap());
            assert_eq!(
                texts(messages),
                [r#"{"id":1}"#, r#"{"method":"x"}"#, "{}"],
                "split at {split}"
            );
        }
    }

    #[test]
    fn an_unfinished_message_over_the_limit_is_refused() {
        let mut frames = Frames::new(8);
        assert!(frames.push(b"12345678").unwrap().is_empty());
        assert!(frames.push(b"9").is_err());
    }

    #[test]
    fn a_finished_message_may_be_as_long_as_the_limit_allows_in_one_read() {
        let mut frames = Frames::new(8);
        assert_eq!(
            frames.push(b"123456789012\0ab").unwrap(),
            [b"123456789012".to_vec()]
        );
    }

    #[test]
    fn a_nul_in_a_string_is_escaped_so_the_frame_has_one_terminator() {
        let bytes = frame(&json!({"text": "a\u{0}b"}));
        assert_eq!(bytes.iter().filter(|byte| **byte == 0).count(), 1);
        assert_eq!(bytes.last(), Some(&0));
        let parsed: Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(parsed["text"], "a\u{0}b");
    }

    #[tokio::test]
    async fn a_call_gets_the_result_of_its_own_id() {
        let (pipe, mut peer) = pair();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "Browser.getVersion", json!({})).await }
        });
        let command = peer.command().await.unwrap();
        assert_eq!(command["method"], "Browser.getVersion");
        assert_eq!(command["params"], json!({}));
        assert!(command.get("sessionId").is_none());
        peer.send(json!({"id": 999, "result": {"product": "other"}}))
            .await;
        peer.answer(&command, json!({"product": "Chrome/154"}))
            .await;
        assert_eq!(call.await.unwrap().unwrap()["product"], "Chrome/154");
        assert_eq!(pipe.waiting(), 0);
    }

    #[tokio::test]
    async fn answers_in_another_order_reach_their_callers() {
        let (pipe, mut peer) = pair();
        let first = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "First", json!({})).await }
        });
        let one = peer.command().await.unwrap();
        let second = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "Second", json!({})).await }
        });
        let two = peer.command().await.unwrap();
        assert_ne!(one["id"], two["id"]);
        peer.answer(&two, json!({"n": 2})).await;
        peer.answer(&one, json!({"n": 1})).await;
        assert_eq!(first.await.unwrap().unwrap()["n"], 1);
        assert_eq!(second.await.unwrap().unwrap()["n"], 2);
    }

    #[tokio::test]
    async fn two_answers_in_one_write_and_one_answer_in_two_writes_arrive() {
        let (pipe, mut peer) = pair();
        let calls: Vec<_> = (0..3)
            .map(|_| {
                let pipe = pipe.clone();
                tokio::spawn(async move { pipe.call(None, "M", json!({})).await })
            })
            .collect();
        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(peer.command().await.unwrap()["id"].clone());
        }
        let mut bytes = frame(&json!({"id": ids[0], "result": {"n": 0}}));
        bytes.extend(frame(&json!({"id": ids[1], "result": {"n": 1}})));
        let last = frame(&json!({"id": ids[2], "result": {"n": 2}}));
        bytes.extend(&last[..5]);
        peer.send_bytes(&bytes).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        peer.send_bytes(&last[5..]).await;
        for (index, call) in calls.into_iter().enumerate() {
            assert_eq!(call.await.unwrap().unwrap()["n"], index);
        }
    }

    #[tokio::test]
    async fn a_message_larger_than_the_pipe_buffer_arrives_whole() {
        let (pipe, mut peer) = pair();
        let picture = "A".repeat(5 * 1024 * 1024);
        let expected = picture.len();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move {
                pipe.call(None, "Big", json!({"data": "B".repeat(300_000)}))
                    .await
            }
        });
        let command = peer.command().await.unwrap();
        assert_eq!(command["params"]["data"].as_str().unwrap().len(), 300_000);
        peer.answer(&command, json!({"base64": picture})).await;
        let answer = call.await.unwrap().unwrap();
        assert_eq!(answer["base64"].as_str().map(str::len), Some(expected));
    }

    #[tokio::test]
    async fn an_error_answer_names_the_method() {
        let (pipe, mut peer) = pair();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "Target.closeTarget", json!({})).await }
        });
        let command = peer.command().await.unwrap();
        peer.send(json!({"id": command["id"], "error": {"code": -32000, "message": "No target"}}))
            .await;
        let error = call.await.unwrap().unwrap_err();
        assert_eq!(error.to_string(), "devtools: Target.closeTarget: No target");
    }

    #[tokio::test]
    async fn lines_that_are_not_json_are_skipped() {
        let (pipe, mut peer) = pair();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "M", json!({})).await }
        });
        let command = peer.command().await.unwrap();
        peer.send_bytes(b"not json\0").await;
        peer.answer(&command, json!({"ok": true})).await;
        assert_eq!(call.await.unwrap().unwrap()["ok"], true);
    }

    #[tokio::test]
    async fn a_page_session_tags_its_commands_and_gets_only_its_events() {
        let (pipe, mut peer) = pair();
        let attach = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.attach("T1").await }
        });
        let command = peer
            .expect("Target.attachToTarget", json!({"sessionId": "S1"}))
            .await;
        assert_eq!(
            command["params"],
            json!({"targetId": "T1", "flatten": true})
        );
        let mut page = attach.await.unwrap().unwrap();

        peer.send(json!({"method": "Runtime.bindingCalled", "sessionId": "other", "params": {}}))
            .await;
        peer.send(json!({"method": "Target.targetCreated", "params": {}}))
            .await;
        peer.send(json!({"method": "Runtime.bindingCalled", "sessionId": "S1", "params": {"name": "sink", "payload": "1"}}))
            .await;
        let event = page.events.recv().await.unwrap();
        assert_eq!(event.method, "Runtime.bindingCalled");
        assert_eq!(event.binding_payload("sink"), Some("1"));

        let evaluate = tokio::spawn(async move {
            let value = page
                .call("Runtime.evaluate", json!({"expression": "1"}))
                .await;
            (page, value)
        });
        let command = peer.command().await.unwrap();
        assert_eq!(command["sessionId"], "S1");
        peer.answer(&command, json!({"result": {"value": 1}})).await;
        let (page, value) = evaluate.await.unwrap();
        assert_eq!(value.unwrap()["result"]["value"], 1);

        drop(page);
        let detach = peer.command().await.unwrap();
        assert_eq!(detach["method"], "Target.detachFromTarget");
        assert_eq!(detach["params"], json!({"sessionId": "S1"}));
        assert!(detach.get("sessionId").is_none());
    }

    #[tokio::test]
    async fn an_event_right_behind_the_attach_answer_is_not_lost() {
        let (pipe, mut peer) = pair();
        let attach = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.attach("T1").await }
        });
        let command = peer.command().await.unwrap();
        let mut bytes = frame(&json!({"id": command["id"], "result": {"sessionId": "S1"}}));
        bytes.extend(frame(
            &json!({"method": "Page.frameNavigated", "sessionId": "S1", "params": {}}),
        ));
        peer.send_bytes(&bytes).await;
        let mut page = attach.await.unwrap().unwrap();
        assert_eq!(
            page.events.recv().await.unwrap().method,
            "Page.frameNavigated"
        );
    }

    #[tokio::test]
    async fn a_page_that_goes_away_ends_its_events_and_fails_its_calls() {
        let (pipe, mut peer) = pair();
        let attach = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.attach("T1").await }
        });
        peer.expect("Target.attachToTarget", json!({"sessionId": "S1"}))
            .await;
        let mut page = attach.await.unwrap().unwrap();
        let (sender, answer) = oneshot::channel();
        page.dispatch(
            "Runtime.evaluate",
            json!({}),
            Box::new(move |outcome| {
                let _ = sender.send(outcome);
            }),
        );
        peer.command().await.unwrap();
        peer.send(json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S1", "targetId": "T1"}}))
            .await;
        assert!(page.events.recv().await.is_none());
        assert!(answer.await.unwrap().is_err());
        drop(page);
        // The browser already dropped the session, so no detach is sent for it.
        let next = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "Next", json!({})).await }
        });
        assert_eq!(peer.command().await.unwrap()["method"], "Next");
        next.abort();
    }

    #[tokio::test]
    async fn a_refused_attach_is_an_error() {
        let (pipe, mut peer) = pair();
        let attach = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.attach("gone").await }
        });
        let command = peer.command().await.unwrap();
        peer.send(
            json!({"id": command["id"], "error": {"message": "No target with given id found"}}),
        )
        .await;
        let error = attach.await.unwrap().err().unwrap();
        assert!(error.to_string().contains("No target with given id found"));
    }

    #[tokio::test]
    async fn an_attach_nobody_waits_for_any_more_is_detached_again() {
        let (pipe, mut peer) = pair();
        let attach = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.attach("T1").await }
        });
        let command = peer.command().await.unwrap();
        attach.abort();
        let _ = attach.await;
        peer.answer(&command, json!({"sessionId": "S1"})).await;
        let detach = peer.command().await.unwrap();
        assert_eq!(detach["method"], "Target.detachFromTarget");
        assert_eq!(detach["params"]["sessionId"], "S1");
    }

    #[tokio::test]
    async fn a_call_given_up_on_leaves_nothing_waiting() {
        let (pipe, mut peer) = pair();
        let call = tokio::time::timeout(
            Duration::from_millis(20),
            pipe.call(None, "Slow", json!({})),
        );
        assert!(call.await.is_err());
        assert_eq!(pipe.waiting(), 0);
        // A late answer for the forgotten call is ignored.
        let command = peer.command().await.unwrap();
        peer.answer(&command, json!({})).await;
        let next = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "Next", json!({})).await }
        });
        peer.expect("Next", json!({"ok": true})).await;
        assert_eq!(next.await.unwrap().unwrap()["ok"], true);
    }

    #[tokio::test]
    async fn a_browser_that_exits_fails_waiting_calls_and_closes_the_pipe() {
        let (pipe, mut peer) = pair();
        let attach = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.attach("T1").await }
        });
        peer.expect("Target.attachToTarget", json!({"sessionId": "S1"}))
            .await;
        let mut page = attach.await.unwrap().unwrap();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call(None, "Target.getTargets", json!({})).await }
        });
        peer.command().await.unwrap();
        drop(peer);
        assert!(call.await.unwrap().is_err());
        assert!(page.events.recv().await.is_none());
        assert!(pipe.is_closed());
        let error = pipe.call(None, "Later", json!({})).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "devtools: Later: the DevTools pipe is closed"
        );
        assert!(pipe.attach("T1").await.is_err());
    }

    #[tokio::test]
    async fn closing_lets_go_of_the_write_end() {
        let (pipe, mut peer) = pair();
        pipe.close();
        assert!(peer.command().await.is_none());
        assert!(pipe.is_closed());
    }

    #[tokio::test]
    async fn the_last_handle_going_away_lets_go_of_the_write_end() {
        let (pipe, mut peer) = pair();
        drop(pipe.clone());
        drop(pipe);
        assert!(peer.command().await.is_none());
    }

    #[tokio::test]
    async fn an_endless_message_closes_the_pipe() {
        let (app_writer, mut browser_reader) = tokio::io::duplex(READ_CHUNK);
        let (mut browser_writer, app_reader) = tokio::io::duplex(READ_CHUNK);
        let pipe = CdpPipe::open_with_limit(app_reader, app_writer, 16);
        browser_writer.write_all(&[b'x'; 64]).await.unwrap();
        // The app lets go of its write end, which is what makes the browser quit.
        let mut rest = Vec::new();
        browser_reader.read_to_end(&mut rest).await.unwrap();
        assert!(pipe.is_closed());
    }
}
