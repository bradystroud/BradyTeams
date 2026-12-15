//! A Chromium on a DevTools pipe (macOS): the app starts it, drives it and stops it without a
//! debugging port. The fake browser below speaks the pipe's framing, NUL-terminated JSON.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use browser::{
    App, Browser, BrowserError, BrowserEvent, Config, ConfigInputs, LaunchRequest, Launcher,
    LoginState, Mode, PipedBrowser, Platform, RendererState, Timeouts, Watchdog, WatchdogConfig,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::watch;

const TEAMS: &str = "https://teams.cloud.microsoft/";
const PARKED: &str = "https://teams.cloud.microsoft/robots.txt";
const LOGIN: &str = "https://login.microsoftonline.com/common/oauth2/authorize";
const FOREIGN: &str = "https://example.com/";

#[derive(Default)]
struct Fake {
    /// What happened, in order: launches, sweeps of the profile and DevTools commands.
    log: Vec<String>,
    requests: Vec<LaunchRequest>,
    tabs: Vec<(String, String)>,
    attached: Vec<String>,
    opened: usize,
    sessions: usize,
    hung: bool,
    /// The process stays but answers nothing.
    frozen: bool,
    ignore_close: bool,
    fail: bool,
    /// The process dies before it reads its first command.
    exits_at_start: bool,
    /// Start URLs a launch shows instead of the requested ones.
    foreign: Option<Vec<&'static str>>,
    /// Ends the running browser when dropped or sent to.
    kill: Option<watch::Sender<bool>>,
}

#[derive(Default)]
struct FakeLauncher {
    state: Arc<Mutex<Fake>>,
}

impl FakeLauncher {
    fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }

    fn commands(&self) -> Vec<String> {
        let log = self.log();
        log.into_iter().filter(|line| line.contains('.')).collect()
    }

    fn urls(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        state.tabs.iter().map(|(_, url)| url.clone()).collect()
    }

    fn set_urls(&self, urls: &[&str]) {
        self.state.lock().unwrap().tabs = numbered(urls);
    }

    /// The browser process dies without a word.
    fn kill(&self) {
        if let Some(kill) = self.state.lock().unwrap().kill.take() {
            kill.send_replace(true);
        }
    }
}

fn numbered(urls: &[&str]) -> Vec<(String, String)> {
    urls.iter()
        .enumerate()
        .map(|(index, url)| (format!("P{index}"), (*url).to_owned()))
        .collect()
}

impl Launcher for FakeLauncher {
    fn spawn(&self, _request: &LaunchRequest) -> Result<(), BrowserError> {
        panic!("a browser on a pipe is never started on a debugging port");
    }

    fn kill_listener(&self, _port: u16) -> Result<(), BrowserError> {
        panic!("a browser on a pipe is never looked up by port");
    }

    fn runs_own_profile(&self, _port: u16) -> Option<browser::Owner> {
        panic!("a browser on a pipe is never looked up by port");
    }

    fn stop_profile_browsers(&self) -> Result<(), BrowserError> {
        let mut state = self.state.lock().unwrap();
        state.log.push("sweep".into());
        // Whatever still ran on the profile is gone after the sweep.
        if let Some(kill) = state.kill.take() {
            kill.send_replace(true);
        }
        Ok(())
    }

    fn spawn_piped(&self, request: &LaunchRequest) -> Result<PipedBrowser, BrowserError> {
        let mut state = self.state.lock().unwrap();
        state.log.push("launch".into());
        state.requests.push(request.clone());
        if state.fail {
            return Err(BrowserError::ChromeNotFound("fake failure".into()));
        }
        let urls: Vec<String> = match state.foreign.take() {
            Some(foreign) => foreign.into_iter().map(str::to_owned).collect(),
            None => request.start_urls.clone(),
        };
        let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
        state.tabs = numbered(&refs);
        state.attached.clear();
        state.hung = false;
        state.frozen = false;
        state.ignore_close = false;
        let (app_writer, browser_reader) = tokio::io::duplex(64 * 1024);
        let (browser_writer, app_reader) = tokio::io::duplex(64 * 1024);
        let (gone, exited) = watch::channel(false);
        let (kill, killed) = watch::channel(false);
        state.kill = Some(kill);
        if state.exits_at_start {
            gone.send_replace(true);
            return Ok(PipedBrowser {
                reader: Box::new(app_reader),
                writer: Box::new(app_writer),
                exited,
            });
        }
        tokio::spawn(run_fake(
            self.state.clone(),
            browser_reader,
            browser_writer,
            gone,
            killed,
        ));
        Ok(PipedBrowser {
            reader: Box::new(app_reader),
            writer: Box::new(app_writer),
            exited,
        })
    }
}

/// The browser's side: answers commands until it is told to close, is killed, or the app
/// lets go of its write end, as a real Chromium quits when the pipe closes.
async fn run_fake(
    state: Arc<Mutex<Fake>>,
    mut reader: DuplexStream,
    mut writer: DuplexStream,
    gone: watch::Sender<bool>,
    mut killed: watch::Receiver<bool>,
) {
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    'serve: loop {
        let count = tokio::select! {
            count = reader.read(&mut chunk) => count.unwrap_or(0),
            _ = killed.wait_for(|killed| *killed) => break,
        };
        if count == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..count]);
        while let Some(end) = buffer.iter().position(|byte| *byte == 0) {
            let message: Vec<u8> = buffer.drain(..=end).collect();
            let command: Value = serde_json::from_slice(&message[..end]).unwrap();
            let Some(reply) = answer(&state, &command) else {
                continue;
            };
            let closing = reply.is_null();
            if !closing {
                let mut bytes = reply.to_string().into_bytes();
                bytes.push(0);
                if writer.write_all(&bytes).await.is_err() {
                    break 'serve;
                }
            }
            if closing {
                break 'serve;
            }
        }
    }
    drop(writer);
    gone.send_replace(true);
}

/// The reply to `command`; `None` to stay silent, `Null` to quit.
fn answer(state: &Mutex<Fake>, command: &Value) -> Option<Value> {
    let mut state = state.lock().unwrap();
    let method = command["method"].as_str().unwrap_or_default();
    let session = command["sessionId"].as_str();
    state.log.push(match session {
        Some(session) => format!("{method}@{session}"),
        None => method.to_owned(),
    });
    let params = &command["params"];
    let page_of = |state: &Fake, session: &str| -> Option<String> {
        let id = session.split('#').next()?.to_owned();
        state.tabs.iter().any(|(tab, _)| *tab == id).then_some(id)
    };
    if state.frozen {
        return None;
    }
    let result = match (method, session) {
        ("Browser.getVersion", None) => json!({"product": "Chrome/154.0.0.1"}),
        ("Browser.close", None) => {
            if state.ignore_close {
                return None;
            }
            return Some(Value::Null);
        }
        ("Target.getTargets", None) => {
            let mut infos: Vec<Value> = state
                .tabs
                .iter()
                .map(|(id, url)| {
                    json!({"targetId": id, "type": "page", "url": url, "attached": state.attached.contains(id)})
                })
                .collect();
            infos.push(json!({"targetId": "W", "type": "service_worker", "url": "https://teams.cloud.microsoft/sw.js", "attached": false}));
            json!({"targetInfos": infos})
        }
        ("Target.createTarget", None) => {
            state.opened += 1;
            let id = format!("N{}", state.opened);
            let url = params["url"].as_str().unwrap_or_default().to_owned();
            state.tabs.push((id.clone(), url));
            json!({"targetId": id})
        }
        ("Target.closeTarget", None) => {
            let id = params["targetId"].as_str().unwrap_or_default().to_owned();
            state.tabs.retain(|(tab, _)| *tab != id);
            json!({"success": true})
        }
        ("Target.attachToTarget", None) => {
            assert_eq!(params["flatten"], true, "sessions must be flat");
            let id = params["targetId"].as_str().unwrap_or_default().to_owned();
            if !state.tabs.iter().any(|(tab, _)| *tab == id) {
                return Some(
                    json!({"id": command["id"], "error": {"message": "No target with given id found"}}),
                );
            }
            state.sessions += 1;
            json!({"sessionId": format!("{id}#{}", state.sessions)})
        }
        ("Target.detachFromTarget", None) => json!({}),
        ("Storage.getCookies", None) => json!({"cookies": []}),
        ("Runtime.evaluate", Some(session)) => {
            page_of(&state, session)?;
            if state.hung {
                return None;
            }
            json!({"result": {"type": "number", "value": 2}})
        }
        ("Page.navigate", Some(session)) => {
            let id = page_of(&state, session)?;
            let url = params["url"].as_str().unwrap_or_default().to_owned();
            if let Some(tab) = state.tabs.iter_mut().find(|(tab, _)| *tab == id) {
                tab.1 = url;
            }
            json!({"frameId": "F"})
        }
        ("Page.getNavigationHistory", Some(session)) => {
            let id = page_of(&state, session)?;
            let url = state.tabs.iter().find(|(tab, _)| *tab == id)?.1.clone();
            json!({"currentIndex": 0, "entries": [{"url": url}]})
        }
        _ => {
            return Some(json!({"id": command["id"], "error": {"message": "not found"}}));
        }
    };
    let mut reply = json!({"id": command["id"], "result": result});
    if let Some(session) = session {
        reply["sessionId"] = session.into();
    }
    Some(reply)
}

struct Harness {
    browser: Browser,
    launcher: Arc<FakeLauncher>,
    mode_file: std::path::PathBuf,
    /// Nothing may connect here: the configured port is unused on a pipe.
    port: tokio::net::TcpListener,
    _directory: tempfile::TempDir,
}

async fn harness() -> Harness {
    let directory = tempfile::tempdir().unwrap();
    let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to_local = |path: &str| path.to_owned();
    let inputs = ConfigInputs {
        windows_variables: Default::default(),
        linux_data_dir: Some(directory.path().to_path_buf()),
        home_dir: None,
        to_local: &to_local,
    };
    let config =
        Config::resolve(Platform::Macos, port.local_addr().unwrap().port(), &inputs).unwrap();
    assert!(config.debug_pipe());
    let mode_file = config.mode_file.clone();
    let launcher = Arc::new(FakeLauncher::default());
    let timeouts = Timeouts {
        start: Duration::from_secs(5),
        stop: Duration::from_millis(300),
        probe: Duration::from_millis(200),
        poll: Duration::from_millis(20),
        profile_release: Duration::from_millis(10),
        msal_key: Duration::from_millis(50),
        jitter_min: Duration::ZERO,
        jitter_max: Duration::ZERO,
    };
    let browser = Browser::with_launcher(config, launcher.clone(), timeouts);
    Harness {
        browser,
        launcher,
        mode_file,
        port,
        _directory: directory,
    }
}

impl Harness {
    /// True when nothing has connected to the configured debugging port.
    async fn port_untouched(&self) -> bool {
        tokio::time::timeout(Duration::from_millis(50), self.port.accept())
            .await
            .is_err()
    }
}

fn fast_watchdog() -> WatchdogConfig {
    WatchdogConfig {
        poll_interval: Duration::from_millis(20),
        initial_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(80),
        died_wait: Duration::from_millis(30),
        probe_interval: Duration::from_millis(40),
        probe_failures: 2,
        login_grace: Duration::from_millis(60),
    }
}

async fn next_event(watchdog: &mut Watchdog) -> BrowserEvent {
    tokio::time::timeout(Duration::from_secs(5), watchdog.events.recv())
        .await
        .expect("no watchdog event")
        .expect("watchdog stopped")
}

#[test]
fn only_chromium_on_macos_uses_the_pipe() {
    let to_local = |path: &str| path.to_owned();
    let inputs = ConfigInputs {
        windows_variables: [(
            "LOCALAPPDATA".to_owned(),
            r"C:\Users\u\AppData\Local".to_owned(),
        )]
        .into_iter()
        .collect(),
        linux_data_dir: Some("/data".into()),
        home_dir: None,
        to_local: &to_local,
    };
    assert!(
        Config::resolve(Platform::Macos, 9222, &inputs)
            .unwrap()
            .debug_pipe()
    );
    for platform in [Platform::Linux, Platform::Windows, Platform::Wsl] {
        let config = Config::resolve(platform, 9222, &inputs).unwrap();
        assert!(!config.debug_pipe(), "{platform:?}");
    }
}

#[tokio::test]
async fn a_down_browser_is_not_running_and_nothing_probes_the_port() {
    let harness = harness().await;
    assert!(!harness.browser.is_running().await);
    assert!(!harness.browser.port_taken().await);
    let status = harness.browser.status().await.unwrap();
    assert!(!status.running);
    assert_eq!(status.login_state, LoginState::Unknown);
    assert!(harness.browser.tabs().await.is_err());
    assert!(harness.port_untouched().await);
}

#[tokio::test]
async fn ensure_running_starts_headless_on_a_pipe_after_clearing_the_profile() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    {
        let state = harness.launcher.state.lock().unwrap();
        assert_eq!(state.requests.len(), 1);
        assert!(state.requests[0].headless);
        assert_eq!(state.requests[0].start_urls, [TEAMS]);
        // A browser left on the profile is stopped before the start, never joined.
        assert_eq!(&state.log[..3], ["sweep", "launch", "Browser.getVersion"]);
    }
    assert_eq!(
        std::fs::read_to_string(&harness.mode_file).unwrap(),
        "headless"
    );
    assert!(harness.browser.is_running().await);
    assert_eq!(harness.launcher.urls(), [TEAMS]);
    assert!(harness.port_untouched().await);
}

#[tokio::test]
async fn status_reads_the_tabs_over_the_pipe() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.launcher.set_urls(&[TEAMS, FOREIGN]);
    let status = harness.browser.status().await.unwrap();
    assert!(status.running);
    assert_eq!(status.mode, Mode::Headless);
    assert_eq!(status.tabs.len(), 2);
    assert_eq!(status.tabs[0].app, Some(App::Teams));
    assert_eq!(status.login_state, LoginState::NotRequired);
    harness.launcher.set_urls(&[TEAMS, LOGIN]);
    let status = harness.browser.status().await.unwrap();
    assert_eq!(status.login_state, LoginState::Required);
    assert_eq!(
        status.sign_in_host.as_deref(),
        Some("login.microsoftonline.com")
    );
}

#[tokio::test]
async fn ensure_running_on_a_running_browser_opens_only_the_missing_tab() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.launcher.set_urls(&[FOREIGN]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.launcher.state.lock().unwrap().requests.len(), 1);
    assert_eq!(harness.launcher.urls(), [FOREIGN, TEAMS]);
    assert!(
        harness
            .launcher
            .commands()
            .contains(&"Target.createTarget".to_owned())
    );
}

#[tokio::test]
async fn a_browser_that_shows_its_own_page_gets_the_start_urls_as_tabs() {
    let harness = harness().await;
    harness.launcher.state.lock().unwrap().foreign = Some(vec!["chrome://brave-origin-startup/"]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(
        harness.launcher.urls(),
        ["chrome://brave-origin-startup/", TEAMS]
    );
}

#[tokio::test]
async fn stop_asks_the_browser_to_close_and_waits_for_the_process() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.browser.stop().await.unwrap();
    assert!(!harness.browser.is_running().await);
    let commands = harness.launcher.commands();
    let close = commands
        .iter()
        .position(|command| command == "Browser.close");
    let cookies = commands
        .iter()
        .position(|command| command == "Storage.getCookies");
    assert!(cookies.is_some() && cookies < close, "{commands:?}");
    assert_eq!(harness.launcher.log().last().unwrap(), "sweep");
    assert!(harness.port_untouched().await);
}

#[tokio::test]
async fn a_browser_that_answers_nothing_is_not_running_and_is_replaced() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.launcher.state.lock().unwrap().frozen = true;
    assert!(!harness.browser.is_running().await);
    harness.browser.ensure_running().await.unwrap();
    assert!(harness.browser.is_running().await);
    let launches = harness.launcher.log();
    assert_eq!(
        launches.iter().filter(|entry| *entry == "launch").count(),
        2
    );
}

#[tokio::test]
async fn a_browser_that_ignores_close_is_cut_off_and_swept() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.launcher.state.lock().unwrap().ignore_close = true;
    harness.browser.stop().await.unwrap();
    assert!(!harness.browser.is_running().await);
    assert_eq!(harness.launcher.log().last().unwrap(), "sweep");
    assert!(harness.launcher.state.lock().unwrap().kill.is_none());
}

#[tokio::test]
async fn stopping_a_browser_this_process_never_started_still_clears_the_profile() {
    let harness = harness().await;
    harness.browser.stop_or_kill().await.unwrap();
    assert_eq!(harness.launcher.log(), ["sweep"]);
}

#[tokio::test]
async fn launch_failure_is_reported() {
    let harness = harness().await;
    harness.launcher.state.lock().unwrap().fail = true;
    assert!(matches!(
        harness.browser.ensure_running().await,
        Err(BrowserError::ChromeNotFound(_))
    ));
    assert!(!harness.browser.is_running().await);
}

#[tokio::test]
async fn a_browser_that_exits_while_starting_is_an_error_not_a_hang() {
    let harness = harness().await;
    harness.launcher.state.lock().unwrap().exits_at_start = true;
    let start = tokio::time::timeout(Duration::from_secs(2), harness.browser.ensure_running());
    let error = start.await.expect("start hung").unwrap_err();
    assert!(
        matches!(error, BrowserError::Cdp(_) | BrowserError::NoBrowser(_)),
        "{error}"
    );
    assert!(!harness.browser.is_running().await);
    harness.launcher.state.lock().unwrap().exits_at_start = false;
    harness.browser.ensure_running().await.unwrap();
    assert!(harness.browser.is_running().await);
}

#[tokio::test]
async fn login_window_restarts_visible_and_headless_goes_back() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.browser.login_window().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&harness.mode_file).unwrap(),
        "visible"
    );
    assert!(harness.browser.is_visible_managed());
    harness.browser.login_window().await.unwrap();
    harness.browser.headless().await.unwrap();
    assert!(!harness.browser.is_visible_managed());
    let state = harness.launcher.state.lock().unwrap();
    let modes: Vec<bool> = state
        .requests
        .iter()
        .map(|request| request.headless)
        .collect();
    assert_eq!(modes, [true, false, true]);
    assert_eq!(
        state
            .log
            .iter()
            .filter(|line| *line == "Browser.close")
            .count(),
        2
    );
}

#[tokio::test]
async fn wake_navigates_the_parked_tab_in_a_session_of_its_own() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.launcher.set_urls(&[PARKED]);
    harness.browser.wake(App::Teams).await.unwrap();
    assert_eq!(harness.launcher.urls(), [TEAMS]);
    let commands = harness.launcher.commands();
    let navigate = commands
        .iter()
        .position(|command| command.starts_with("Page.navigate@P0#"))
        .unwrap();
    assert_eq!(commands[navigate - 1], "Target.attachToTarget");
    // Detaching is sent without waiting for its answer, so give it a moment.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        harness.launcher.commands().last().unwrap(),
        "Target.detachFromTarget"
    );
}

#[tokio::test]
async fn probe_reports_ok_hung_and_no_tab() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Ok);
    harness.launcher.state.lock().unwrap().hung = true;
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Hung);
    harness.launcher.set_urls(&[FOREIGN]);
    assert_eq!(harness.browser.probe_renderer().await, RendererState::NoTab);
}

#[tokio::test]
async fn dedupe_closes_unattached_duplicates_after_a_launch() {
    let harness = harness().await;
    harness.launcher.state.lock().unwrap().foreign = Some(vec![TEAMS, TEAMS, LOGIN, FOREIGN]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.launcher.urls(), [TEAMS, LOGIN, FOREIGN]);
    assert!(
        harness
            .launcher
            .commands()
            .contains(&"Target.closeTarget".to_owned())
    );
}

#[tokio::test]
async fn login_pages_of_a_stale_tenant_are_closed_over_the_pipe() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.launcher.set_urls(&[
        TEAMS,
        "https://login.microsoftonline.com/aaaa-01/oauth2/v2.0/authorize",
        "https://login.microsoftonline.com/bbbb-02/oauth2/v2.0/authorize",
    ]);
    let closed = harness
        .browser
        .close_tenant_login_tabs(&["aaaa-01".to_owned()])
        .await;
    assert_eq!(closed, 1);
    assert_eq!(harness.launcher.urls().len(), 2);
}

#[tokio::test]
async fn the_session_transport_drives_the_teams_tab_over_the_pipe() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let transport = browser::session_transport(&harness.browser, "http://127.0.0.1:1");
    assert!(transport.supports_cdp());
    transport.check().await.unwrap();
    let (control, events) = transport
        .open(session::App::Teams, true)
        .await
        .unwrap()
        .unwrap();
    assert!(events.is_some());
    assert_eq!(control.evaluate("1+1").await.unwrap(), 2);
    assert!(
        harness
            .launcher
            .commands()
            .iter()
            .any(|command| command.starts_with("Runtime.evaluate@P0#"))
    );
    // The transport follows the browser across a restart: no endpoint to look up again.
    harness.browser.login_window().await.unwrap();
    assert!(control.evaluate("1+1").await.is_err());
    let (control, _) = transport
        .open(session::App::Teams, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(control.evaluate("1+1").await.unwrap(), 2);
    harness.browser.stop().await.unwrap();
    assert!(matches!(
        transport.check().await,
        Err(session::Error::NoBrowser { .. })
    ));
    assert!(harness.port_untouched().await);
}

#[tokio::test]
async fn watchdog_reports_start_death_and_restart() {
    let harness = harness().await;
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Started);
    harness.launcher.kill();
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Died);
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Restarted);
    assert_eq!(harness.launcher.state.lock().unwrap().requests.len(), 2);
    assert!(harness.browser.is_running().await);
}

#[tokio::test]
async fn watchdog_restarts_a_hung_renderer() {
    let harness = harness().await;
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Started);
    harness.launcher.state.lock().unwrap().hung = true;
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Hung);
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Restarted);
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Ok);
}

#[tokio::test]
async fn watchdog_does_not_restart_after_an_explicit_stop() {
    let harness = harness().await;
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(next_event(&mut watchdog).await, BrowserEvent::Started);
    harness.browser.stop().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!harness.browser.is_running().await);
    assert_eq!(harness.launcher.state.lock().unwrap().requests.len(), 1);
}
