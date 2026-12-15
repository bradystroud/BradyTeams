//! The [`session::Transport`] of the built-in view. WebKit runs on the main thread only, so every
//! call becomes a request the host carries out there; answers and events come back on channels.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use session::{
    App, BoxFuture, Diagnosis, Error, OpenedTab, Result, TabChannel, TabCommand, TabEvent,
    Transport, is_login_url,
};
use tokio::sync::{mpsc::UnboundedSender, watch};

use crate::pages::Pages;
use crate::saver::SnapshotSaver;

const ENDPOINT_NAME: &str = "WebKit";
const READY_WAIT: Duration = Duration::from_secs(30);

pub(crate) enum UiRequest {
    Call {
        app: App,
        channel: u64,
        command: TabCommand,
    },
    Subscribe {
        app: App,
        channel: u64,
        sink: UnboundedSender<TabEvent>,
    },
    /// Every handle of the channel is gone: its bindings, scripts and event sink go too.
    Close {
        channel: u64,
    },
    Wake {
        app: App,
    },
    Hold {
        app: App,
        held: bool,
    },
    /// Shows the sign-in window. Without `force` a window the user closed stays closed.
    ShowSignIn {
        force: bool,
    },
    /// The session is online: the window hides unless a sign-in still shows in it.
    SignedIn,
    /// Hides the window and keeps it closed until asked for, as if the user had closed it.
    DismissSignIn,
    /// Opens `url` in the first app's view and shows the window once it asks for a sign-in.
    SignInAt {
        url: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostState {
    pub ready: bool,
    pub failure: Option<String>,
    pub urls: HashMap<App, String>,
    /// The sign-in window is on screen.
    pub window_visible: bool,
}

impl HostState {
    /// The host of the sign-in page the window shows, for the banner.
    pub fn sign_in_host(&self, app: App) -> Option<String> {
        let url = self.urls.get(&app).filter(|_| self.window_visible)?;
        if app.is_app_url(url) {
            return None;
        }
        url::Url::parse(url).ok()?.host_str().map(str::to_owned)
    }
}

/// Hands a request to the main thread.
pub(crate) type Post = Arc<dyn Fn(UiRequest) + Send + Sync>;

pub struct WebKitTransport {
    post: Post,
    state: watch::Receiver<HostState>,
    pages: Pages,
    ready_wait: Duration,
    next_channel: AtomicU64,
    saver: Option<Arc<SnapshotSaver>>,
}

impl WebKitTransport {
    pub(crate) fn new(post: Post, state: watch::Receiver<HostState>, pages: Pages) -> Self {
        WebKitTransport {
            post,
            state,
            pages,
            ready_wait: READY_WAIT,
            next_channel: AtomicU64::new(1),
            saver: None,
        }
    }

    pub(crate) fn with_saver(mut self, saver: Arc<SnapshotSaver>) -> Self {
        self.saver = Some(saver);
        self
    }

    /// Waits up to `wait` for the newest session snapshot to be saved, e.g. before the app quits.
    /// `false` while a write is still going on, or when the newest one was not saved.
    pub fn flush_snapshot(&self, wait: Duration) -> bool {
        self.saver.as_ref().is_none_or(|saver| saver.flush(wait))
    }

    /// The host's state, for the sign-in banner and splash.
    pub fn state(&self) -> watch::Receiver<HostState> {
        self.state.clone()
    }

    /// Shows the sign-in window, loading Teams first when the page is not on a sign-in page.
    pub fn show_sign_in(&self, force: bool) {
        (self.post)(UiRequest::ShowSignIn { force });
    }

    /// The session is online again.
    pub fn signed_in(&self) {
        (self.post)(UiRequest::SignedIn);
    }

    /// The sign-in cannot help, e.g. Microsoft refused the account: the window goes away.
    pub fn dismiss_sign_in(&self) {
        (self.post)(UiRequest::DismissSignIn);
    }

    /// Loads `url`, e.g. a guest org's Teams, and shows the window when it asks for a sign-in.
    pub fn sign_in_at(&self, url: String) {
        (self.post)(UiRequest::SignInAt { url });
    }
}

fn no_browser(reason: String) -> Error {
    Error::NoBrowser {
        endpoint: ENDPOINT_NAME.into(),
        reason,
    }
}

impl Transport for WebKitTransport {
    /// Only the translated subset of CDP reaches the page.
    fn supports_cdp(&self) -> bool {
        false
    }

    fn supports_cookie_storage(&self) -> bool {
        true
    }

    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut state = self.state.clone();
            let settled = state.wait_for(|state| state.ready || state.failure.is_some());
            let state = tokio::time::timeout(self.ready_wait, settled)
                .await
                .map_err(|_| no_browser("the web view did not start in time".into()))?
                .map_err(|_| no_browser("the web view host stopped".into()))?;
            match &state.failure {
                Some(reason) if !state.ready => Err(no_browser(reason.clone())),
                _ => Ok(()),
            }
        })
    }

    /// No tab while the view is not on the app, e.g. on a sign-in page: as with Chrome during a
    /// sign-in, the session waits instead of sending its calls into a page that refuses them.
    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            let on_app = {
                let state = self.state.borrow();
                state.ready
                    && state
                        .urls
                        .get(&app)
                        .is_some_and(|url| self.pages.is_app_url(app, url))
            };
            if !on_app {
                return Ok(None);
            }
            let channel = self.next_channel.fetch_add(1, Ordering::Relaxed);
            let tab = TabChannel::new(with_events);
            if let Some(sink) = tab.event_sink {
                (self.post)(UiRequest::Subscribe { app, channel, sink });
            }
            let post = self.post.clone();
            let mut commands = tab.commands;
            tokio::spawn(async move {
                while let Some(command) = commands.recv().await {
                    post(UiRequest::Call {
                        app,
                        channel,
                        command,
                    });
                }
                post(UiRequest::Close { channel });
            });
            Ok(Some((tab.control, tab.events)))
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            (self.post)(UiRequest::Wake { app });
            Ok(())
        })
    }

    fn hold(&self, app: App, held: bool) {
        (self.post)(UiRequest::Hold { app, held });
    }

    fn diagnose(&self) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let state = self.state.borrow();
            Ok(Diagnosis {
                login_pending: state.window_visible
                    || state.urls.values().any(|url| is_login_url(url)),
                app_tab_open: state.ready,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    struct FakeHost {
        transport: WebKitTransport,
        state: watch::Sender<HostState>,
        requests: UnboundedReceiver<UiRequest>,
    }

    fn fake_host() -> FakeHost {
        let (sender, requests) = unbounded_channel();
        let sender = Mutex::new(sender);
        let post: Post = Arc::new(move |request| {
            let _ = sender.lock().unwrap().send(request);
        });
        let (state, receiver) = watch::channel(HostState::default());
        FakeHost {
            transport: WebKitTransport::new(post, receiver, Pages::Teams),
            state,
            requests,
        }
    }

    const TEAMS: &str = "https://teams.cloud.microsoft/v2/";

    fn ready(urls: &[(App, &str)]) -> HostState {
        HostState {
            ready: true,
            urls: urls
                .iter()
                .map(|&(app, url)| (app, url.to_owned()))
                .collect(),
            ..HostState::default()
        }
    }

    #[tokio::test]
    async fn check_waits_for_the_host() {
        let host = fake_host();
        let state = host.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            state.send_replace(ready(&[]));
        });
        host.transport.check().await.unwrap();
    }

    #[tokio::test]
    async fn a_start_failure_is_no_browser() {
        let host = fake_host();
        host.state.send_replace(HostState {
            failure: Some("no data store".into()),
            ..HostState::default()
        });
        let error = host.transport.check().await.unwrap_err();
        assert!(matches!(error, Error::NoBrowser { .. }), "{error}");
    }

    #[tokio::test]
    async fn before_the_host_is_ready_there_is_no_tab() {
        let host = fake_host();
        assert!(
            host.transport
                .open(App::Teams, false)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_view_off_the_app_has_no_tab() {
        let host = fake_host();
        let opens = |state: HostState| {
            host.state.send_replace(state);
            async {
                host.transport
                    .open(App::Teams, false)
                    .await
                    .unwrap()
                    .is_some()
            }
        };
        assert!(!opens(ready(&[])).await);
        assert!(
            !opens(ready(&[(
                App::Teams,
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
            )]))
            .await
        );
        assert!(
            !opens(ready(&[(
                App::Teams,
                "https://idp.contoso.example/adfs/ls/"
            )]))
            .await
        );
        assert!(opens(ready(&[(App::Teams, TEAMS)])).await);
        assert!(
            opens(ready(&[(
                App::Teams,
                "https://teams.cloud.microsoft/robots.txt"
            )]))
            .await
        );
    }

    #[tokio::test]
    async fn calls_reach_the_main_thread_and_answers_come_back() {
        let mut host = fake_host();
        host.state.send_replace(ready(&[(App::Teams, TEAMS)]));
        let (control, events) = host
            .transport
            .open(App::Teams, false)
            .await
            .unwrap()
            .unwrap();
        assert!(events.is_none());
        let answer = tokio::spawn(async move {
            let Some(UiRequest::Call {
                app,
                channel,
                command,
            }) = host.requests.recv().await
            else {
                panic!("expected a call");
            };
            assert_eq!(app, App::Teams);
            assert_eq!(channel, 1);
            assert_eq!(command.method, "Page.reload");
            command.respond(Ok(json!({})));
            host.requests
        });
        let result: Value = control.call("Page.reload", json!({})).await.unwrap();
        assert_eq!(result, json!({}));
        let mut requests = answer.await.unwrap();
        drop(control);
        assert!(matches!(
            requests.recv().await,
            Some(UiRequest::Close { channel: 1 })
        ));
    }

    #[tokio::test]
    async fn a_channel_with_events_subscribes_first() {
        let mut host = fake_host();
        host.state.send_replace(ready(&[(App::Teams, TEAMS)]));
        let (_control, events) = host
            .transport
            .open(App::Teams, true)
            .await
            .unwrap()
            .unwrap();
        let mut events = events.unwrap();
        let Some(UiRequest::Subscribe { app, sink, .. }) = host.requests.recv().await else {
            panic!("expected a subscription");
        };
        assert_eq!(app, App::Teams);
        let event = crate::command::binding_called("sink", "{}");
        sink.send(event.clone()).unwrap();
        assert_eq!(events.recv().await, Some(event));
    }

    #[tokio::test]
    async fn every_channel_gets_its_own_number() {
        let mut host = fake_host();
        host.state.send_replace(ready(&[(App::Teams, TEAMS)]));
        let mut channels = Vec::new();
        for _ in 0..2 {
            host.transport.open(App::Teams, true).await.unwrap();
            let Some(UiRequest::Subscribe { channel, .. }) = host.requests.recv().await else {
                panic!("expected a subscription");
            };
            channels.push(channel);
        }
        assert_ne!(channels[0], channels[1]);
    }

    #[tokio::test]
    async fn a_login_page_or_a_shown_window_is_a_pending_login() {
        let host = fake_host();
        host.state.send_replace(ready(&[(
            App::Teams,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
        )]));
        let diagnosis = host.transport.diagnose().await.unwrap();
        assert!(diagnosis.login_pending && diagnosis.app_tab_open);
        host.state.send_replace(HostState {
            window_visible: true,
            ..ready(&[(App::Teams, "https://idp.contoso.example/")])
        });
        assert!(host.transport.diagnose().await.unwrap().login_pending);
        host.state
            .send_replace(ready(&[(App::Teams, "https://teams.cloud.microsoft/")]));
        assert!(!host.transport.diagnose().await.unwrap().login_pending);
    }

    #[test]
    fn the_banner_names_the_sign_in_page_while_the_window_shows_it() {
        let shown = |url: &str| HostState {
            window_visible: true,
            ..ready(&[(App::Teams, url)])
        };
        assert_eq!(
            shown("https://idp.contoso.example/adfs/ls/")
                .sign_in_host(App::Teams)
                .as_deref(),
            Some("idp.contoso.example")
        );
        assert_eq!(
            shown("https://teams.cloud.microsoft/").sign_in_host(App::Teams),
            None
        );
        let hidden = ready(&[(App::Teams, "https://login.microsoftonline.com/")]);
        assert_eq!(hidden.sign_in_host(App::Teams), None);
    }

    #[tokio::test]
    async fn wake_hold_and_the_window_are_requests() {
        let mut host = fake_host();
        host.transport.wake(App::Teams).await.unwrap();
        host.transport.hold(App::Teams, true);
        host.transport.show_sign_in(true);
        assert!(matches!(
            host.requests.recv().await,
            Some(UiRequest::Wake { app: App::Teams })
        ));
        assert!(matches!(
            host.requests.recv().await,
            Some(UiRequest::Hold {
                app: App::Teams,
                held: true
            })
        ));
        assert!(matches!(
            host.requests.recv().await,
            Some(UiRequest::ShowSignIn { force: true })
        ));
        assert!(host.transport.supports_cookie_storage());
        assert!(!host.transport.supports_cdp());
    }
}
