//! The Chromium the app started on a DevTools pipe, and a [`session::Transport`] over that pipe.
//! A tab channel is a page session of the shared connection, where the debugging port gave
//! every channel a socket of its own.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, Error, OpenedTab, Result, TabChannel, TabCommand, TabEvent, Target,
    Transport, has_login_tab,
};
use tokio::sync::{mpsc, watch};

use crate::cdp_pipe::{CdpPipe, PageSession};
use crate::error::BrowserError;
use crate::launch::PipedBrowser;

const ENDPOINT_NAME: &str = "DevTools pipe";
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Running {
    pub(crate) pipe: CdpPipe,
    exited: watch::Receiver<bool>,
}

impl Running {
    fn gone(&self) -> bool {
        self.pipe.is_closed() || *self.exited.borrow()
    }

    /// Waits until the browser process is gone, at most `wait`. True when it is.
    pub(crate) async fn exited_within(&mut self, wait: Duration) -> bool {
        // A sender that went away without a word means the process was reaped too.
        tokio::time::timeout(wait, self.exited.wait_for(|exited| *exited))
            .await
            .is_ok()
    }
}

/// The browser this process started on a pipe, while it runs. Clones share it.
#[derive(Clone, Default)]
pub(crate) struct PipeHost {
    running: Arc<Mutex<Option<Running>>>,
}

impl PipeHost {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn started(&self, browser: PipedBrowser) {
        let running = Running {
            pipe: CdpPipe::open(browser.reader, browser.writer),
            exited: browser.exited,
        };
        if let Some(previous) = self.slot().replace(running) {
            previous.pipe.close();
        }
    }

    /// The pipe of the running browser.
    pub(crate) fn pipe(&self) -> std::result::Result<CdpPipe, BrowserError> {
        let mut slot = self.slot();
        if slot.as_ref().is_some_and(Running::gone)
            && let Some(ended) = slot.take()
        {
            ended.pipe.close();
        }
        slot.as_ref()
            .map(|running| running.pipe.clone())
            .ok_or_else(|| BrowserError::NoBrowser(ENDPOINT_NAME.into()))
    }

    pub(crate) fn is_running(&self) -> bool {
        self.pipe().is_ok()
    }

    /// Hands out the browser to stop it; the host then has none.
    pub(crate) fn take(&self) -> Option<Running> {
        self.slot().take()
    }

    /// One command on the browser itself.
    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> std::result::Result<Value, BrowserError> {
        let pipe = self.pipe()?;
        within(timeout, method, pipe.call(None, method, params)).await
    }

    /// One command on the page `tab_id`.
    pub(crate) async fn page_call(
        &self,
        tab_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> std::result::Result<Value, BrowserError> {
        let pipe = self.pipe()?;
        within(timeout, method, pipe.page_call(tab_id, method, params)).await
    }

    /// The browser's targets as a `/json/list` body, so both transports are read the same way.
    pub(crate) async fn list_body(
        &self,
        timeout: Duration,
    ) -> std::result::Result<Vec<u8>, BrowserError> {
        let targets = self.call("Target.getTargets", json!({}), timeout).await?;
        Ok(list_body(&targets))
    }
}

async fn within<T>(
    timeout: Duration,
    method: &str,
    call: impl Future<Output = std::result::Result<T, BrowserError>>,
) -> std::result::Result<T, BrowserError> {
    tokio::time::timeout(timeout, call)
        .await
        .map_err(|_| BrowserError::Cdp(format!("{method} timed out")))?
}

fn list_body(targets: &Value) -> Vec<u8> {
    let list: Vec<Value> = targets["targetInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|info| json!({"id": info["targetId"], "type": info["type"], "url": info["url"]}))
        .collect();
    serde_json::to_vec(&list).unwrap_or_default()
}

pub struct PipeTransport {
    host: PipeHost,
}

impl PipeTransport {
    pub(crate) fn new(host: PipeHost) -> Self {
        PipeTransport { host }
    }

    fn pipe(&self) -> Result<CdpPipe> {
        self.host.pipe().map_err(no_browser)
    }

    /// The browser's targets, with the target id where the debugging port has a socket URL.
    async fn targets(&self, pipe: &CdpPipe) -> Result<Vec<Target>> {
        let answer = within(CALL_TIMEOUT, "Target.getTargets", pipe.targets())
            .await
            .map_err(no_browser)?;
        Ok(answer["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|info| Target {
                kind: info["type"].as_str().unwrap_or_default().to_owned(),
                url: info["url"].as_str().unwrap_or_default().to_owned(),
                websocket_url: info["targetId"].as_str().map(str::to_owned),
            })
            .collect())
    }

    async fn attach(&self, pipe: &CdpPipe, target: &Target) -> Result<PageSession> {
        let id = target.websocket_url.as_deref().unwrap_or_default();
        within(CALL_TIMEOUT, "Target.attachToTarget", pipe.attach(id))
            .await
            .map_err(protocol)
    }
}

fn no_browser(error: BrowserError) -> Error {
    Error::NoBrowser {
        endpoint: ENDPOINT_NAME.into(),
        reason: error.to_string(),
    }
}

fn protocol(error: BrowserError) -> Error {
    match error {
        BrowserError::Cdp(reason) => Error::Cdp(reason),
        other => Error::Cdp(other.to_string()),
    }
}

impl Transport for PipeTransport {
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.targets(&self.pipe()?).await.map(drop) })
    }

    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            let pipe = self.pipe()?;
            let targets = self.targets(&pipe).await?;
            let Some(target) = session::find_app_tab(&targets, app) else {
                return Ok(None);
            };
            let page = self.attach(&pipe, target).await?;
            let channel = TabChannel::new(with_events);
            tokio::spawn(serve(page, channel.commands, channel.event_sink));
            Ok(Some((channel.control, channel.events)))
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let pipe = self.pipe()?;
            let targets = self.targets(&pipe).await?;
            let Some(target) = session::find_app_tab(&targets, app) else {
                return Ok(());
            };
            let page = self.attach(&pipe, target).await?;
            let (method, params) = if app.is_park_url(&target.url) {
                (
                    "Page.navigate",
                    json!({"url": app.start_url_like(&target.url)}),
                )
            } else {
                ("Page.reload", json!({"ignoreCache": false}))
            };
            within(CALL_TIMEOUT, method, page.call(method, params))
                .await
                .map(drop)
                .map_err(protocol)
        })
    }

    fn diagnose(&self) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let targets = self.targets(&self.pipe()?).await?;
            Ok(Diagnosis {
                login_pending: has_login_tab(&targets),
                app_tab_open: App::ALL
                    .iter()
                    .any(|&app| session::find_app_tab(&targets, app).is_some()),
            })
        })
    }
}

async fn sink_closed(sink: &Option<mpsc::UnboundedSender<TabEvent>>) {
    match sink {
        Some(sink) => sink.closed().await,
        None => std::future::pending().await,
    }
}

/// Serves one tab channel on its page session until the channel's owner lets go of it, the
/// page goes away or the browser does. Dropping `page` detaches the session.
async fn serve(
    mut page: PageSession,
    mut commands: mpsc::UnboundedReceiver<TabCommand>,
    sink: Option<mpsc::UnboundedSender<TabEvent>>,
) {
    let mut commands_open = true;
    loop {
        tokio::select! {
            command = commands.recv(), if commands_open => match command {
                Some(mut command) => {
                    let method = std::mem::take(&mut command.method);
                    let params = command.params.take();
                    let reply = Box::new(move |outcome: std::result::Result<Value, BrowserError>| {
                        command.respond(outcome.map_err(protocol));
                    });
                    page.dispatch(&method, params, reply);
                }
                None if sink.is_none() => break,
                None => commands_open = false,
            },
            event = page.events.recv() => match (event, &sink) {
                (Some(event), Some(sink)) => {
                    if sink.send(event).is_err() {
                        break;
                    }
                }
                (Some(_), None) => {}
                (None, _) => break,
            },
            _ = sink_closed(&sink) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp_pipe::testing::{Peer, pair};

    const TEAMS: &str = "https://teams.cloud.microsoft/v2/";

    fn host_on(pipe: CdpPipe) -> (PipeHost, watch::Sender<bool>) {
        let (gone, exited) = watch::channel(false);
        let host = PipeHost::default();
        *host.slot() = Some(Running { pipe, exited });
        (host, gone)
    }

    fn transport() -> (PipeTransport, Peer, watch::Sender<bool>) {
        let (pipe, peer) = pair();
        let (host, gone) = host_on(pipe);
        (PipeTransport::new(host), peer, gone)
    }

    fn targets(pages: &[(&str, &str)]) -> Value {
        let mut infos: Vec<Value> = pages
            .iter()
            .map(|(id, url)| json!({"targetId": id, "type": "page", "url": url, "attached": false}))
            .collect();
        infos.push(json!({"targetId": "W", "type": "service_worker", "url": "https://teams.cloud.microsoft/sw.js"}));
        json!({"targetInfos": infos})
    }

    #[tokio::test]
    async fn a_tab_channel_is_a_page_session_of_the_teams_tab() {
        let (transport, mut peer, _gone) = transport();
        let open = tokio::spawn(async move {
            let opened = transport.open(App::Teams, true).await;
            (transport, opened)
        });
        peer.expect(
            "Target.getTargets",
            targets(&[("L", "https://login.microsoftonline.com/x"), ("T", TEAMS)]),
        )
        .await;
        let attach = peer
            .expect("Target.attachToTarget", json!({"sessionId": "S"}))
            .await;
        assert_eq!(attach["params"]["targetId"], "T");
        let (_transport, opened) = open.await.unwrap();
        let (control, events) = opened.unwrap().unwrap();
        let mut events = events.unwrap();

        let call = tokio::spawn({
            let control = control.clone();
            async move { control.evaluate("1+1").await }
        });
        let command = peer.command().await.unwrap();
        assert_eq!(command["method"], "Runtime.evaluate");
        assert_eq!(command["sessionId"], "S");
        assert_eq!(command["params"]["expression"], "1+1");
        peer.answer(&command, json!({"result": {"value": 2}})).await;
        assert_eq!(call.await.unwrap().unwrap(), 2);

        peer.send(json!({"method": "Runtime.bindingCalled", "sessionId": "S", "params": {"name": "sink", "payload": "hello"}}))
            .await;
        let event = events.recv().await.unwrap();
        assert_eq!(event.binding_payload("sink"), Some("hello"));

        drop(control);
        drop(events);
        let detach = peer.command().await.unwrap();
        assert_eq!(detach["method"], "Target.detachFromTarget");
        assert_eq!(detach["params"]["sessionId"], "S");
    }

    #[tokio::test]
    async fn a_command_error_keeps_the_browsers_wording() {
        let (transport, mut peer, _gone) = transport();
        let open = tokio::spawn(async move { transport.open(App::Teams, false).await });
        peer.expect("Target.getTargets", targets(&[("T", TEAMS)]))
            .await;
        peer.expect("Target.attachToTarget", json!({"sessionId": "S"}))
            .await;
        let (control, events) = open.await.unwrap().unwrap().unwrap();
        assert!(events.is_none());
        let call = tokio::spawn({
            let control = control.clone();
            async move { control.call("Page.navigate", json!({})).await }
        });
        let command = peer.command().await.unwrap();
        peer.send(json!({"id": command["id"], "sessionId": "S", "error": {"message": "Cannot navigate to invalid URL"}}))
            .await;
        let error = call.await.unwrap().unwrap_err();
        assert!(matches!(error, Error::Cdp(reason) if reason == "Cannot navigate to invalid URL"));
    }

    #[tokio::test]
    async fn a_channel_without_events_ends_with_its_control() {
        let (transport, mut peer, _gone) = transport();
        let open = tokio::spawn(async move { transport.open(App::Teams, false).await });
        peer.expect("Target.getTargets", targets(&[("T", TEAMS)]))
            .await;
        peer.expect("Target.attachToTarget", json!({"sessionId": "S"}))
            .await;
        let (control, _) = open.await.unwrap().unwrap().unwrap();
        drop(control);
        assert_eq!(
            peer.command().await.unwrap()["method"],
            "Target.detachFromTarget"
        );
    }

    #[tokio::test]
    async fn a_closed_tab_closes_its_channel() {
        let (transport, mut peer, _gone) = transport();
        let open = tokio::spawn(async move { transport.open(App::Teams, true).await });
        peer.expect("Target.getTargets", targets(&[("T", TEAMS)]))
            .await;
        peer.expect("Target.attachToTarget", json!({"sessionId": "S"}))
            .await;
        let (control, events) = open.await.unwrap().unwrap().unwrap();
        let mut events = events.unwrap();
        peer.send(json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S"}}))
            .await;
        assert!(events.recv().await.is_none());
        assert!(control.call("Runtime.evaluate", json!({})).await.is_err());
    }

    #[tokio::test]
    async fn no_teams_tab_opens_nothing_and_attaches_nothing() {
        let (transport, mut peer, _gone) = transport();
        let open = tokio::spawn(async move {
            let opened = transport.open(App::Teams, true).await;
            let diagnosis = transport.diagnose().await;
            (opened, diagnosis)
        });
        let pages = targets(&[
            ("L", "https://login.microsoftonline.com/common/oauth2"),
            ("X", "https://teams.cloud.microsoft.evil.example/"),
        ]);
        peer.expect("Target.getTargets", pages.clone()).await;
        peer.expect("Target.getTargets", pages).await;
        let (opened, diagnosis) = open.await.unwrap();
        assert!(opened.unwrap().is_none());
        assert_eq!(
            diagnosis.unwrap(),
            Diagnosis {
                login_pending: true,
                app_tab_open: false
            }
        );
    }

    #[tokio::test]
    async fn wake_reloads_a_live_tab_and_navigates_a_parked_one() {
        for (url, method) in [
            (TEAMS, "Page.reload"),
            ("https://teams.cloud.microsoft/robots.txt", "Page.navigate"),
        ] {
            let (transport, mut peer, _gone) = transport();
            let wake = tokio::spawn(async move { transport.wake(App::Teams).await });
            peer.expect("Target.getTargets", targets(&[("T", url)]))
                .await;
            peer.expect("Target.attachToTarget", json!({"sessionId": "S"}))
                .await;
            let command = peer.expect(method, json!({})).await;
            assert_eq!(command["sessionId"], "S");
            if method == "Page.navigate" {
                assert_eq!(command["params"]["url"], "https://teams.cloud.microsoft/");
            }
            wake.await.unwrap().unwrap();
            assert_eq!(
                peer.command().await.unwrap()["method"],
                "Target.detachFromTarget"
            );
        }
    }

    #[tokio::test]
    async fn a_browser_that_is_gone_is_no_browser() {
        let (transport, peer, gone) = transport();
        assert!(transport.host.is_running());
        gone.send_replace(true);
        assert!(!transport.host.is_running());
        assert!(matches!(
            transport.check().await,
            Err(Error::NoBrowser { .. })
        ));
        // The host let go of the pipe, so the browser's read end closes.
        let mut peer = peer;
        assert!(peer.command().await.is_none());
        assert!(matches!(
            PipeTransport::new(PipeHost::default())
                .open(App::Teams, true)
                .await,
            Err(Error::NoBrowser { .. })
        ));
    }

    /// Run with `cargo test -p browser --lib real_chromium -- --ignored --nocapture`.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "starts a real Chromium headless on a throwaway profile"]
    async fn a_real_chromium_answers_on_the_pipe_and_opens_no_port() {
        use crate::launch::{LaunchRequest, Launcher, SystemLauncher};

        let directory = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::detect().unwrap();
        config.profile = directory.path().join("profile").display().to_string();
        let launcher = SystemLauncher::new(config.clone());
        let request = LaunchRequest {
            headless: true,
            start_urls: vec!["about:blank".into()],
        };
        let started = launcher.spawn_piped(&request).unwrap();
        let host = PipeHost::default();
        host.started(started);
        let start = Duration::from_secs(20);
        let version = host
            .call("Browser.getVersion", json!({}), start)
            .await
            .unwrap();
        println!("browser: {}", version["product"]);

        let listing = std::process::Command::new("ps")
            .args(["-axww", "-o", "pid=,command="])
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
        let mut pids = Vec::new();
        for line in listing
            .lines()
            .filter(|line| line.contains(&config.profile))
        {
            assert!(!line.contains("--remote-debugging-port"), "{line}");
            pids.extend(line.split_whitespace().next().map(str::to_owned));
        }
        assert!(!pids.is_empty(), "the browser is not in the process list");
        let listeners = std::process::Command::new("lsof")
            .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-p", &pids.join(",")])
            .output()
            .unwrap();
        let listeners = String::from_utf8_lossy(&listeners.stdout).into_owned();
        assert!(
            listeners.trim().is_empty(),
            "listening sockets: {listeners}"
        );
        assert!(
            !std::path::Path::new(&config.profile)
                .join("DevToolsActivePort")
                .exists()
        );

        let pipe = host.pipe().unwrap();
        let targets = pipe.targets().await.unwrap();
        let page = targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|info| info["type"] == "page")
            .expect("no page target")["targetId"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut session = pipe.attach(&page).await.unwrap();
        let sum = session
            .call(
                "Runtime.evaluate",
                json!({"expression": "1+1", "returnByValue": true}),
            )
            .await
            .unwrap();
        assert_eq!(sum["result"]["value"], 2);
        session
            .call("Runtime.addBinding", json!({"name": "sink"}))
            .await
            .unwrap();
        session
            .call("Runtime.evaluate", json!({"expression": "sink('hello')"}))
            .await
            .unwrap();
        let event = tokio::time::timeout(start, session.events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.binding_payload("sink"), Some("hello"));
        let big = session
            .call(
                "Runtime.evaluate",
                json!({"expression": "'x'.repeat(3 * 1024 * 1024)", "returnByValue": true}),
            )
            .await
            .unwrap();
        assert_eq!(
            big["result"]["value"].as_str().map(str::len),
            Some(3 * 1024 * 1024)
        );
        drop(session);
        let after = pipe.targets().await.unwrap();
        let info = after["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|info| info["targetId"] == page.as_str())
            .unwrap();
        assert_eq!(info["attached"], false, "the session did not detach");

        // Letting go of the pipe is enough to make the browser quit.
        let mut running = host.take().unwrap();
        running.pipe.close();
        assert!(
            running.exited_within(start).await,
            "the browser outlived its pipe"
        );
        launcher.stop_profile_browsers().unwrap();
    }

    /// The session layer's own calls on a real page of the Teams origin. Nobody is signed in:
    /// the page is the static file the app parks on.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "starts a real Chromium headless and loads teams.cloud.microsoft/robots.txt"]
    async fn a_real_chromium_serves_a_tab_channel() {
        use crate::launch::{LaunchRequest, Launcher, SystemLauncher};

        let directory = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::detect().unwrap();
        config.profile = directory.path().join("profile").display().to_string();
        let launcher = SystemLauncher::new(config);
        let request = LaunchRequest {
            headless: true,
            start_urls: vec![App::Teams.park_url(false).into()],
        };
        let host = PipeHost::default();
        host.started(launcher.spawn_piped(&request).unwrap());
        let transport = PipeTransport::new(host.clone());
        let wait = Duration::from_secs(30);
        let opened = tokio::time::timeout(wait, async {
            loop {
                if let Ok(Some(opened)) = transport.open(App::Teams, true).await {
                    break opened;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .expect("the page did not load");
        let (control, events) = opened;
        let mut events = events.unwrap();
        control.enable_events().await.unwrap();
        control.add_binding("sink").await.unwrap();
        let script = control
            .inject_script("globalThis.injected = 41;")
            .await
            .unwrap();
        assert!(!script.is_empty());
        assert_eq!(control.evaluate("injected + 1").await.unwrap(), 42);
        control
            .evaluate("sink(JSON.stringify({seen: injected}))")
            .await
            .unwrap();
        let payload = tokio::time::timeout(wait, async {
            loop {
                let event = events.recv().await.expect("the channel closed");
                if let Some(payload) = event.binding_payload("sink") {
                    break payload.to_owned();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(payload, r#"{"seen":41}"#);
        let cookies = control.call("Storage.getCookies", json!({})).await.unwrap();
        assert!(cookies["cookies"].is_array());
        let failure = control.evaluate("throw new Error('boom')").await;
        assert!(failure.unwrap_err().to_string().contains("boom"));
        assert_eq!(
            transport.diagnose().await.unwrap(),
            Diagnosis {
                login_pending: false,
                app_tab_open: true
            }
        );
        // A second channel on the same page is a session of its own.
        let (second, _) = transport.open(App::Teams, false).await.unwrap().unwrap();
        assert_eq!(second.evaluate("injected").await.unwrap(), 41);
        control.remove_injected_script(&script).await.unwrap();
        drop(second);
        drop(control);
        drop(events);

        let mut running = host.take().unwrap();
        running
            .pipe
            .dispatch(None, "Browser.close", json!({}), Box::new(|_| {}));
        assert!(
            running.exited_within(wait).await,
            "Browser.close was ignored"
        );
        launcher.stop_profile_browsers().unwrap();
    }

    #[test]
    fn the_target_list_reads_like_the_debugging_ports() {
        let body = list_body(&targets(&[("T", TEAMS)]));
        let tabs = crate::targets::parse_tabs(&body).unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, "T");
        assert_eq!(tabs[0].app, Some(crate::targets::App::Teams));
    }
}
