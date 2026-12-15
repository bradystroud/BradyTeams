//! The main-thread side of the built-in view: one `WKWebView` per app in a window that shows only
//! for a sign-in, answering the transport's requests with WebKit calls. What happens when is
//! decided by [`Flow`]; this module carries it out.
//!
//! The views share one memory-only data store, which WebKit never writes to disk. The session
//! survives restarts as a snapshot of the store's persistent cookies and local storage
//! ([`Snapshot`]), sealed in a file ([`crate::SealedFile`]): taken after cookie changes, when
//! local storage changed, at the park, and restored before the first page loads.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{ClassType, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSBundle, NSData, NSDate, NSDictionary, NSError, NSHTTPCookie, NSHTTPCookieDomain,
    NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookieOriginURL, NSHTTPCookiePath,
    NSHTTPCookieSameSiteLax, NSHTTPCookieSameSitePolicy, NSHTTPCookieSameSiteStrict,
    NSHTTPCookieSecure, NSHTTPCookieValue, NSObjectProtocol, NSPoint, NSRect, NSSet, NSSize,
    NSString, NSURL, NSURLRequest, NSUUID, ns_string,
};
use objc2_web_kit::{
    WKContentWorld, WKErrorCode, WKErrorDomain, WKFrameInfo, WKHTTPCookieStore,
    WKHTTPCookieStoreObserver, WKInactiveSchedulingPolicy, WKMediaCaptureType, WKNavigation,
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationType,
    WKPermissionDecision, WKPreferences, WKScriptMessage, WKScriptMessageHandler, WKSecurityOrigin,
    WKUIDelegate, WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWebsiteDataTypeLocalStorage, WKWindowFeatures,
};
use serde_json::{Value, json};
use session::{App, Error, TabCommand, TabEvent};
use tokio::sync::{mpsc::UnboundedSender, watch};
use uuid::Uuid;

use crate::command::{self, Evaluation, Operation};
use crate::cookies::{self, CookieFacts, CookieSpec, CookieTarget, SameSite};
use crate::flow::{Action, Destination, Flow, LOGIN_SHOW_DELAY, START_RETRY_DELAY};
use crate::pages::Pages;
use crate::policy::{self, ExternalOpens, Navigation, Popup, Rules};
use crate::saver::{Loaded, SnapshotSaver};
use crate::sealed::SessionVault;
use crate::snapshot::{Due, Snapshot, SnapshotTimer};
use crate::transport::{HostState, Post, UiRequest, WebKitTransport};

const WINDOW_WIDTH: f64 = 560.;
const WINDOW_HEIGHT: f64 = 720.;
const SAFARI_PATH: &str = "/Applications/Safari.app";
const JS_EXCEPTION_MESSAGE: &str = "WKJavaScriptExceptionMessage";
/// How long [`shut_down`] waits for the newest snapshot to be saved.
const SNAPSHOT_FLUSH_WAIT: Duration = Duration::from_secs(5);
/// How often a snapshot key that could not be read is read again while a snapshot waits to be
/// saved; each read may ask the user again.
const KEY_RETRY: Duration = Duration::from_secs(10 * 60);
/// A load the view itself replaced or a policy decision stopped; neither is a failed page.
const NSURL_ERROR_CANCELLED: isize = -999;
const FRAME_LOAD_INTERRUPTED_BY_POLICY_CHANGE: isize = 102;
const WEBKIT_ERROR_DOMAIN: &str = "WebKitErrorDomain";
/// Counts the MSAL credentials in the page's local storage by kind, never their values. MSAL
/// seals its entries (`id`, `nonce`, `data`) unless the user chose "Keep me signed in"; then
/// its tokens, refresh tokens included, are plain JSON with a `secret`.
const MSAL_COUNT_SCRIPT: &str = "const counts = {access: 0, refresh: 0, id: 0, sealed: 0};
for (let index = 0; index < localStorage.length; index++) {
  let entry;
  try { entry = JSON.parse(localStorage.getItem(localStorage.key(index))); } catch (error) { continue; }
  if (!entry || typeof entry !== 'object') continue;
  if (entry.id && entry.nonce && entry.data) { counts.sealed++; continue; }
  if (typeof entry.secret !== 'string') continue;
  const kind = String(entry.credentialType || '');
  if (kind.startsWith('AccessToken')) counts.access++;
  else if (kind === 'RefreshToken') counts.refresh++;
  else if (kind === 'IdToken') counts.id++;
}
return JSON.stringify(counts);";

pub struct HostConfig {
    /// Keeps the session across restarts; the store itself is memory-only.
    pub vault: Arc<dyn SessionVault>,
    /// Persistent data stores in which an earlier build kept this account's session, local
    /// storage and caches included. Those that exist are removed at start.
    pub legacy_stores: Vec<Uuid>,
    /// Gets the legacy stores that were removed, off the main thread, e.g. to remove their
    /// Keychain items.
    pub legacy_removed: Arc<dyn Fn(Vec<Uuid>) + Send + Sync>,
    /// How often the host checks whether local storage changed since the last snapshot.
    pub storage_check: Duration,
    /// The apps that get a view, as `session::App::ALL` or `session::App::PERSONAL`.
    pub apps: &'static [App],
    pub window_title: String,
    pub pages: Pages,
    /// Off in tests that load their own first page.
    pub load_start_pages: bool,
    /// Off in tests that must not put a window on screen.
    pub show_window: bool,
    /// How long the loaded app runs before it moves to its park page; `None` never parks.
    pub park: Option<Duration>,
    pub rules: Rules,
    /// Opens a link that leaves the sign-in in the user's default browser.
    pub open_external: Arc<dyn Fn(&str) + Send + Sync>,
    /// The user name the start page passes on to Microsoft's sign-in, when it is known.
    pub login_hint: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// The app ran behind the MCAS proxy when this store was last used. A proxied tenant's
    /// MSAL cache is in the proxied origin's storage, so the first page goes there.
    pub behind_mcas: bool,
    /// Keeps what [`HostConfig::behind_mcas`] is next time, when the view finds out.
    pub remember_mcas: Arc<dyn Fn(bool) + Send + Sync>,
    pub log: fn(&str),
}

/// Whether this macOS has what the view needs: a data store whose local storage can be fetched
/// and restored (`fetchDataOfTypes:` and `restoreData:`, macOS 26). Without them the session
/// could only survive a restart in a store on disk.
pub fn available() -> bool {
    let class = WKWebsiteDataStore::class();
    class.responds_to(sel!(fetchDataOfTypes:completionHandler:))
        && class.responds_to(sel!(restoreData:completionHandler:))
}

/// Starts the host on the main thread, once its run loop runs, and returns the transport to it.
/// The snapshot is read first, off the main thread: the Keychain may ask the user.
pub fn start(config: HostConfig) -> Arc<WebKitTransport> {
    let started = Instant::now();
    let (state, receiver) = watch::channel(HostState::default());
    let pages = config.pages.clone();
    // Posted before any request of the transport, so each of them finds the queue.
    DispatchQueue::main().exec_async(|| EARLY.with(|early| *early.borrow_mut() = Some(Vec::new())));
    let (vault, log) = (config.vault.clone(), config.log);
    let saver = SnapshotSaver::spawn(vault, log, KEY_RETRY, move |saver| {
        let saver = saver.clone();
        Box::new(move |loaded| {
            DispatchQueue::main().exec_async(move || launch(config, state, loaded, saver, started));
        })
    });
    let post: Post = Arc::new(|request| DispatchQueue::main().exec_async(move || handle(request)));
    Arc::new(WebKitTransport::new(post, receiver, pages).with_saver(saver))
}

/// Call on the main thread just before the process ends. The quit cannot wait for WebKit's
/// answers, so it takes no snapshot of its own; this logs a cookie change that came after the
/// last one.
pub fn before_exit() {
    if let Some(host) = host()
        && (host.snapshot_timer.borrow().waiting() || host.snapshot_running.get())
    {
        (host.config.log)("webkit: quitting; the newest cookie change is not in the snapshot");
    }
}

/// Closes every view and window and waits for the newest snapshot to be saved. Main thread only.
pub fn shut_down() {
    for request in EARLY
        .with(|early| early.borrow_mut().take())
        .into_iter()
        .flatten()
    {
        if let UiRequest::Call { command, .. } = request {
            command.respond(Err(Error::NoAppTab));
        }
    }
    let Some(host) = HOST.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    for popup in host.popups.borrow_mut().drain(..) {
        detach_popup(&popup);
        popup.window.close();
    }
    unsafe {
        host.cookie_store()
            .removeObserver(ProtocolObject::from_ref(&*host.delegate))
    };
    for view in host.views.values() {
        unsafe {
            view.web_view.stopLoading();
            view.web_view.setNavigationDelegate(None);
            view.web_view.setUIDelegate(None);
            view.controller.removeAllScriptMessageHandlers();
            view.controller.removeAllUserScripts();
        }
        view.window.setDelegate(None);
        view.window.setContentView(None);
        view.window.close();
    }
    for (_, waiting) in host.waiting.borrow_mut().drain() {
        for (_, command) in waiting {
            command.respond(Err(Error::NoAppTab));
        }
    }
    host.saver.close();
    if !host.saver.flush(SNAPSHOT_FLUSH_WAIT) {
        (host.config.log)("webkit: the newest session snapshot was not saved");
    }
    host.state.send_modify(|state| {
        state.ready = false;
        state.window_visible = false;
    });
}

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
    /// Requests that came before the snapshot was back in the store, run in order then: a page
    /// loaded earlier would go without it. `None` once they ran, or after [`shut_down`].
    static EARLY: RefCell<Option<Vec<UiRequest>>> = const { RefCell::new(None) };
}

fn host() -> Option<Rc<Host>> {
    HOST.with(|slot| slot.borrow().clone())
}

struct View {
    web_view: Retained<WKWebView>,
    window: Retained<NSWindow>,
    controller: Retained<WKUserContentController>,
}

struct PopupView {
    web_view: Retained<WKWebView>,
    window: Retained<NSWindow>,
}

/// What one tab channel registered, so it can be undone when the channel closes.
#[derive(Default)]
struct Channel {
    app: Option<App>,
    sink: Option<UnboundedSender<TabEvent>>,
    bindings: HashSet<String>,
    scripts: HashSet<u64>,
    /// Sources added through `Page.addScriptToEvaluateOnNewDocument`.
    sources: HashSet<String>,
}

struct Script {
    app: App,
    source: String,
}

/// Runs once, after the last write of a batch.
type AfterWrites = Rc<Cell<Option<Box<dyn FnOnce(Rc<Host>)>>>>;

struct Host {
    mtm: MainThreadMarker,
    config: HostConfig,
    state: watch::Sender<HostState>,
    store: Retained<WKWebsiteDataStore>,
    views: HashMap<App, View>,
    delegate: Retained<Delegate>,
    page_world: Retained<WKContentWorld>,
    flow: RefCell<Flow>,
    channels: RefCell<HashMap<u64, Channel>>,
    scripts: RefCell<BTreeMap<u64, Script>>,
    next_script: Cell<u64>,
    /// Channels per message handler, which exists while one of them holds the binding.
    handlers: RefCell<HashMap<(App, String), usize>>,
    popups: RefCell<Vec<PopupView>>,
    /// Evaluations that came before the app's first page committed.
    waiting: RefCell<HashMap<App, Vec<(u64, TabCommand)>>>,
    external: RefCell<ExternalOpens>,
    saver: Arc<SnapshotSaver>,
    /// Until the snapshot is back in the store, a snapshot of the store would save an empty
    /// session over it.
    restored: Cell<bool>,
    snapshot_timer: RefCell<SnapshotTimer>,
    /// A snapshot is being read from the store; another is wanted once it is done.
    snapshot_running: Cell<bool>,
    snapshot_wanted: Cell<bool>,
    /// The hash of the snapshot saved last, so an unchanged store is not written again.
    saved_hash: Cell<Option<u64>>,
    /// When [`start`] ran, for the diagnostics of the start's steps.
    started: Instant,
    first_commit_logged: Cell<bool>,
    first_answer_logged: Cell<bool>,
    msal_counted: Cell<bool>,
}

fn launch(
    config: HostConfig,
    state: watch::Sender<HostState>,
    loaded: Loaded,
    saver: Arc<SnapshotSaver>,
    started: Instant,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        state.send_modify(|state| state.failure = Some("not on the main thread".into()));
        return;
    };
    if EARLY.with(|early| early.borrow().is_none()) {
        // Shut down while the snapshot was read.
        return;
    }
    let store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
    let delegate = Delegate::new(mtm);
    let page_world = unsafe { WKContentWorld::pageWorld(mtm) };
    let application_name = NSString::from_str(&policy::safari_application_name(
        installed_safari_version().as_deref(),
    ));
    let mut views = HashMap::new();
    for &app in config.apps {
        let configuration = unsafe { WKWebViewConfiguration::new(mtm) };
        unsafe {
            configuration.setWebsiteDataStore(&store);
            configuration.setApplicationNameForUserAgent(Some(&application_name));
            let preferences = configuration.preferences();
            // A hidden view is "inactive"; suspending it would stall every page call until shown.
            preferences.setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
            ease_hidden_page_timers(&preferences);
            // A popup needs a user's click; a page cannot open one by itself.
            preferences.setJavaScriptCanOpenWindowsAutomatically(false);
        }
        let controller = unsafe { configuration.userContentController() };
        let web_view = new_web_view(mtm, &configuration, &delegate);
        let window = new_window(mtm, &config.window_title, &delegate);
        window.setContentView(Some(&web_view));
        views.insert(
            app,
            View {
                web_view,
                window,
                controller,
            },
        );
    }
    let flow = Flow::new(
        config.pages.clone(),
        config.apps,
        config.load_start_pages,
        config.show_window,
        config.park,
    )
    .behind_mcas(config.behind_mcas);
    let host = Rc::new(Host {
        mtm,
        config,
        state,
        store,
        views,
        delegate,
        page_world,
        flow: RefCell::new(flow),
        channels: RefCell::new(HashMap::new()),
        scripts: RefCell::new(BTreeMap::new()),
        next_script: Cell::new(1),
        handlers: RefCell::new(HashMap::new()),
        popups: RefCell::new(Vec::new()),
        waiting: RefCell::new(HashMap::new()),
        external: RefCell::new(ExternalOpens::default()),
        saver,
        restored: Cell::new(false),
        snapshot_timer: RefCell::new(SnapshotTimer::default()),
        snapshot_running: Cell::new(false),
        snapshot_wanted: Cell::new(false),
        saved_hash: Cell::new(None),
        started,
        first_commit_logged: Cell::new(false),
        first_answer_logged: Cell::new(false),
        msal_counted: Cell::new(false),
    });
    HOST.with(|slot| *slot.borrow_mut() = Some(host.clone()));
    unsafe {
        host.cookie_store()
            .addObserver(ProtocolObject::from_ref(&*host.delegate))
    };
    host.remove_legacy_stores();
    host.check_storage_later();
    host.restore(loaded);
}

fn new_web_view(
    mtm: MainThreadMarker,
    configuration: &WKWebViewConfiguration,
    delegate: &Retained<Delegate>,
) -> Retained<WKWebView> {
    let frame = NSRect::new(
        NSPoint::new(0., 0.),
        NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let web_view =
        unsafe { WKWebView::initWithFrame_configuration(mtm.alloc(), frame, configuration) };
    unsafe {
        web_view.setNavigationDelegate(Some(ProtocolObject::from_ref(&**delegate)));
        web_view.setUIDelegate(Some(ProtocolObject::from_ref(&**delegate)));
        // Web Inspector would let anyone at this Mac read the signed-in page.
        web_view.setInspectable(cfg!(debug_assertions));
    }
    web_view
}

fn new_window(
    mtm: MainThreadMarker,
    title: &str,
    delegate: &Retained<Delegate>,
) -> Retained<NSWindow> {
    let frame = NSRect::new(
        NSPoint::new(0., 0.),
        NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // The window is kept and shown again; AppKit must not free it on close.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(title));
    window.setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
    window.center();
    window
}

/// The page runs in a hidden window while Teams runs, and WebKit throttles a hidden page's
/// timers apart from the scheduling policy: in the live test on macOS 27, a 10 ms interval ran
/// 8 times in 2 seconds, which stretches Teams' start and its token renewals. With these
/// `WKPreferences` SPI switches off it ran 167 times. Where WebKit lacks them, the page only
/// runs slower.
fn ease_hidden_page_timers(preferences: &WKPreferences) {
    use objc2::sel;
    unsafe {
        if preferences.respondsToSelector(sel!(_setHiddenPageDOMTimerThrottlingEnabled:)) {
            let _: () = msg_send![preferences, _setHiddenPageDOMTimerThrottlingEnabled: false];
        }
        if preferences.respondsToSelector(sel!(_setHiddenPageDOMTimerThrottlingAutoIncreases:)) {
            let _: () =
                msg_send![preferences, _setHiddenPageDOMTimerThrottlingAutoIncreases: false];
        }
        if preferences.respondsToSelector(sel!(_setPageVisibilityBasedProcessSuppressionEnabled:)) {
            let _: () =
                msg_send![preferences, _setPageVisibilityBasedProcessSuppressionEnabled: false];
        }
    }
}

fn installed_safari_version() -> Option<String> {
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(SAFARI_PATH))?;
    let version = bundle.objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString"))?;
    Some(version.downcast_ref::<NSString>()?.to_string())
}

fn load(web_view: &WKWebView, url: &str) {
    let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        return;
    };
    let request = NSURLRequest::requestWithURL(&url);
    unsafe { web_view.loadRequest(&request) };
}

fn url_of(web_view: &WKWebView) -> String {
    unsafe { web_view.URL() }
        .and_then(|url| url.absoluteString())
        .map(|url| url.to_string())
        .unwrap_or_default()
}

fn request_url(action: &WKNavigationAction) -> String {
    unsafe { action.request() }
        .URL()
        .and_then(|url| url.absoluteString())
        .map(|url| url.to_string())
        .unwrap_or_default()
}

fn origin_of(origin: &WKSecurityOrigin) -> String {
    unsafe {
        policy::origin_url(
            &origin.protocol().to_string(),
            &origin.host().to_string(),
            origin.port() as i64,
        )
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or_default()
}

fn handle(request: UiRequest) {
    let Some(request) = EARLY.with(|early| match early.borrow_mut().as_mut() {
        Some(queue) => {
            queue.push(request);
            None
        }
        None => Some(request),
    }) else {
        return;
    };
    let Some(host) = host() else {
        if let UiRequest::Call { command, .. } = request {
            command.respond(Err(Error::Cdp("the web view host is not running".into())));
        }
        return;
    };
    match request {
        UiRequest::Call {
            app,
            channel,
            command,
        } => {
            if command.method == "Runtime.evaluate" && host.flow.borrow().waits_for_first_page(app)
            {
                host.waiting
                    .borrow_mut()
                    .entry(app)
                    .or_default()
                    .push((channel, command));
                return;
            }
            host.call(app, channel, command)
        }
        UiRequest::Subscribe { app, channel, sink } => {
            let mut channels = host.channels.borrow_mut();
            let entry = channels.entry(channel).or_default();
            entry.app = Some(app);
            entry.sink = Some(sink);
        }
        UiRequest::Close { channel } => host.close_channel(channel),
        UiRequest::Wake { app } => {
            let url = host.current_url(app);
            let loading = host
                .view(app)
                .is_some_and(|view| unsafe { view.web_view.isLoading() });
            let actions = host
                .flow
                .borrow_mut()
                .wake(app, &url, loading, Instant::now());
            host.apply(actions);
        }
        UiRequest::Hold { app, held } => host.flow.borrow_mut().gate().hold(app, held),
        UiRequest::ShowSignIn { force } => {
            let url = host.primary_url();
            let actions = host.flow.borrow_mut().show_sign_in(force, &url);
            host.apply(actions);
        }
        UiRequest::SignedIn => {
            let url = host.primary_url();
            let actions = host.flow.borrow_mut().signed_in(&url);
            host.apply(actions);
        }
        UiRequest::DismissSignIn => {
            let actions = host.flow.borrow_mut().closed_by_user();
            host.apply(actions);
        }
        UiRequest::SignInAt { url } => {
            if policy::navigation(&url, true, false, host.config.rules) == Navigation::Allow {
                let actions = host.flow.borrow_mut().sign_in_at(&url);
                host.apply(actions);
            }
        }
    }
}

impl Host {
    fn view(&self, app: App) -> Option<&View> {
        self.views.get(&app)
    }

    fn app_of(&self, web_view: &WKWebView) -> Option<App> {
        self.views
            .iter()
            .find(|(_, view)| std::ptr::eq(&*view.web_view, web_view))
            .map(|(&app, _)| app)
    }

    fn current_url(&self, app: App) -> String {
        self.view(app)
            .map(|view| url_of(&view.web_view))
            .unwrap_or_default()
    }

    fn primary_url(&self) -> String {
        let primary = self.flow.borrow().primary();
        primary.map(|app| self.current_url(app)).unwrap_or_default()
    }

    fn cookie_store(&self) -> Retained<WKHTTPCookieStore> {
        unsafe { self.store.httpCookieStore() }
    }

    /// Carries out what the flow decided.
    fn apply(self: &Rc<Self>, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Show(app) => self.show_window(app),
                Action::Hide => self.hide_window(),
                Action::ShowLater { app, generation } => after(LOGIN_SHOW_DELAY, move |host| {
                    let url = host.current_url(app);
                    let actions = host.flow.borrow_mut().show_due(app, generation, &url);
                    host.apply(actions);
                }),
                Action::Load(app, destination) => {
                    // Teams is done with its start by its park; what it stored goes in now.
                    if matches!(destination, Destination::Park { .. }) {
                        self.take_snapshot();
                    }
                    let url = self.destination_url(app, destination);
                    if let Some(view) = self.view(app) {
                        load(&view.web_view, &url);
                    }
                }
                Action::Reload(app) => {
                    if let Some(view) = self.view(app) {
                        unsafe { view.web_view.reload() };
                    }
                }
                Action::ParkLater {
                    app,
                    generation,
                    delay,
                } => after(delay, move |host| {
                    let url = host.current_url(app);
                    let actions = host.flow.borrow_mut().park_due(app, generation, &url);
                    host.apply(actions);
                }),
                Action::ClosePopups => self.close_popups(),
                Action::RunWaiting(app) => {
                    let waiting = self.waiting.borrow_mut().remove(&app);
                    for (channel, command) in waiting.into_iter().flatten() {
                        if !command.is_closed() {
                            self.call(app, channel, command);
                        }
                    }
                }
                Action::FailWaiting(app) => {
                    let waiting = self.waiting.borrow_mut().remove(&app);
                    for (_, command) in waiting.into_iter().flatten() {
                        command.respond(Err(Error::NoAppTab));
                    }
                }
                Action::RetryStartLater(app) => after(START_RETRY_DELAY, move |host| {
                    let actions = host.flow.borrow_mut().start_retry_due(app);
                    host.apply(actions);
                }),
                Action::RememberMcas(behind) => {
                    (self.config.log)(if behind {
                        "webkit: the app runs behind the MCAS proxy; starts go there"
                    } else {
                        "webkit: the app runs on its own host; starts skip the MCAS proxy"
                    });
                    (self.config.remember_mcas)(behind);
                }
            }
        }
    }

    fn destination_url(&self, app: App, destination: Destination) -> String {
        let pages = &self.config.pages;
        match destination {
            Destination::Start { mcas } => {
                pages.start_url(app, mcas, (self.config.login_hint)().as_deref())
            }
            Destination::Guest(url) => url,
            Destination::Park { mcas } => pages.park_url(app, mcas),
        }
    }

    fn show_window(&self, app: App) {
        let Some(view) = self.view(app) else {
            return;
        };
        if !view.window.isVisible() {
            view.window.center();
        }
        view.window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(self.mtm).activate();
        self.state
            .send_if_modified(|state| !std::mem::replace(&mut state.window_visible, true));
    }

    fn hide_window(&self) {
        for view in self.views.values() {
            view.window.orderOut(None);
        }
        self.close_popups();
        self.state
            .send_if_modified(|state| std::mem::replace(&mut state.window_visible, false));
    }

    fn call(self: &Rc<Self>, app: App, channel: u64, command: TabCommand) {
        let Some(view) = self.view(app) else {
            return command.respond(Err(Error::Cdp(format!("no web view for {app}"))));
        };
        let operation = {
            let channels = self.channels.borrow();
            let injected = |source: &str| {
                channels
                    .get(&channel)
                    .is_some_and(|channel| channel.sources.contains(source))
            };
            command::operation(&command.method, &command.params, injected)
        };
        let operation = match operation {
            Ok(operation) => operation,
            Err(error) => return command.respond(Err(error)),
        };
        let web_view = view.web_view.clone();
        match operation {
            Operation::Acknowledge => command.respond(Ok(json!({}))),
            Operation::Evaluate(evaluation) => {
                // As on the Chrome path, the session's calls reach the app's page only.
                if !self.config.pages.is_app_url(app, &url_of(&web_view)) {
                    return command.respond(Err(Error::NoAppTab));
                }
                match evaluation {
                    Evaluation::Expression(expression) => {
                        self.evaluate(app, &web_view, &expression, command)
                    }
                    Evaluation::Script(source) => {
                        self.run_script(&web_view, &source, Some(command))
                    }
                }
            }
            Operation::AddBinding(name) => self.add_binding(app, channel, &name, command),
            Operation::AddScript(source) => {
                let identifier = self.add_script(app, channel, source, true);
                command.respond(Ok(json!({"identifier": identifier.to_string()})));
            }
            Operation::RemoveScript(identifier) => {
                if let Ok(identifier) = identifier.parse::<u64>() {
                    self.remove_scripts(&[identifier]);
                    if let Some(channel) = self.channels.borrow_mut().get_mut(&channel) {
                        channel.scripts.remove(&identifier);
                    }
                }
                command.respond(Ok(json!({})));
            }
            Operation::Navigate(url) => {
                match policy::navigation(&url, true, false, self.config.rules) {
                    Navigation::Allow => {
                        load(&web_view, &url);
                        command.respond(Ok(command::navigated(app)));
                    }
                    _ => command.respond(Err(Error::Cdp(format!(
                        "the built-in view does not load {url}"
                    )))),
                }
            }
            Operation::Reload => {
                unsafe { web_view.reload() };
                command.respond(Ok(json!({})));
            }
            Operation::NavigationHistory => {
                let title = unsafe { web_view.title() }
                    .map(|title| title.to_string())
                    .unwrap_or_default();
                command.respond(Ok(command::navigation_history(&url_of(&web_view), &title)));
            }
            Operation::Targets => {
                let title = unsafe { web_view.title() }
                    .map(|title| title.to_string())
                    .unwrap_or_default();
                command.respond(Ok(command::targets(app, &url_of(&web_view), &title)));
            }
            Operation::GetCookies => self.get_cookies(command),
            Operation::SetCookies(specs) => self.set_cookies(&specs, command),
        }
    }

    fn evaluate(
        self: &Rc<Self>,
        app: App,
        web_view: &WKWebView,
        expression: &str,
        command: TabCommand,
    ) {
        let page = self.flow.borrow_mut().gate().command_started(app);
        let origins = self.config.pages.app_origins(app);
        let body = NSString::from_str(&command::expression_body(expression, &origins));
        let reply = Cell::new(Some(command));
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            let Some(command) = reply.take() else {
                return;
            };
            if let Some(host) = host() {
                host.flow.borrow_mut().gate().command_finished(app, page);
                if error.is_null() && !host.first_answer_logged.replace(true) {
                    (host.config.log)(&format!(
                        "webkit: first evaluation on the app answered {} ms after start",
                        host.started.elapsed().as_millis()
                    ));
                }
            }
            let outcome = match unsafe { error.as_ref() } {
                Some(error) => Err(script_failure(error)),
                None => Ok(unsafe { result.as_ref() }
                    .and_then(|result| result.downcast_ref::<NSString>())
                    .map(|text| text.to_string())),
            };
            // A large answer, e.g. a downloaded picture, is parsed off the main thread.
            off_main_thread(move || {
                command.respond(match outcome {
                    Ok(text) => command::expression_value(text.as_deref())
                        .map(|value| command::evaluate_answer(Ok(value))),
                    Err(ScriptFailure::Thrown(text)) if command::is_not_app_page(&text) => {
                        Err(Error::NoAppTab)
                    }
                    Err(ScriptFailure::Thrown(text)) => Ok(command::evaluate_answer(Err(text))),
                    Err(ScriptFailure::Unreportable) => {
                        Ok(command::evaluate_answer(Ok(Value::Null)))
                    }
                    Err(ScriptFailure::Failed(text)) => Err(Error::Cdp(text)),
                })
            });
        });
        unsafe {
            web_view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &body,
                None,
                None,
                &self.page_world,
                Some(&block),
            );
        }
    }

    /// Runs `source` as a script in the main frame; its value is not reported.
    fn run_script(&self, web_view: &WKWebView, source: &str, command: Option<TabCommand>) {
        let reply = Cell::new(command);
        let block = RcBlock::new(move |_result: *mut AnyObject, error: *mut NSError| {
            let Some(command) = reply.take() else {
                return;
            };
            command.respond(match unsafe { error.as_ref() }.map(script_failure) {
                None | Some(ScriptFailure::Unreportable) => {
                    Ok(command::evaluate_answer(Ok(Value::Null)))
                }
                Some(ScriptFailure::Thrown(text)) => Ok(command::evaluate_answer(Err(text))),
                Some(ScriptFailure::Failed(text)) => Err(Error::Cdp(text)),
            });
        });
        unsafe {
            web_view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(source),
                None,
                &self.page_world,
                Some(&block),
            );
        }
    }

    fn add_binding(self: &Rc<Self>, app: App, channel: u64, name: &str, command: TabCommand) {
        let Some(view) = self.view(app) else {
            return command.respond(Err(Error::Cdp(format!("no web view for {app}"))));
        };
        let added = {
            let mut channels = self.channels.borrow_mut();
            let entry = channels.entry(channel).or_default();
            entry.app = Some(app);
            entry.bindings.insert(name.to_owned())
        };
        if added {
            let mut handlers = self.handlers.borrow_mut();
            let count = handlers.entry((app, name.to_owned())).or_default();
            if *count == 0 {
                unsafe {
                    view.controller.addScriptMessageHandler_contentWorld_name(
                        ProtocolObject::from_ref(&*self.delegate),
                        &self.page_world,
                        &NSString::from_str(name),
                    );
                }
            }
            *count += 1;
            drop(handlers);
            self.add_script(app, channel, command::binding_source(name), false);
        }
        let web_view = view.web_view.clone();
        self.run_script(&web_view, &command::binding_source(name), Some(command));
    }

    /// Adds a script that runs at the start of every main-frame document. `injected` marks a
    /// source the session may evaluate once right after.
    fn add_script(&self, app: App, channel: u64, source: String, injected: bool) -> u64 {
        let identifier = self.next_script.get();
        self.next_script.set(identifier + 1);
        {
            let mut channels = self.channels.borrow_mut();
            let entry = channels.entry(channel).or_default();
            entry.app = Some(app);
            entry.scripts.insert(identifier);
            if injected {
                entry.sources.insert(source.clone());
            }
        }
        if let Some(view) = self.view(app) {
            unsafe { view.controller.addUserScript(&self.user_script(&source)) };
        }
        self.scripts
            .borrow_mut()
            .insert(identifier, Script { app, source });
        identifier
    }

    fn user_script(&self, source: &str) -> Retained<WKUserScript> {
        unsafe {
            WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                self.mtm.alloc(),
                &NSString::from_str(source),
                WKUserScriptInjectionTime::AtDocumentStart,
                true,
                &self.page_world,
            )
        }
    }

    /// WebKit removes user scripts only all at once, so the remaining ones of the app go back in.
    fn remove_scripts(&self, identifiers: &[u64]) {
        let mut apps = HashSet::new();
        {
            let mut scripts = self.scripts.borrow_mut();
            for identifier in identifiers {
                if let Some(script) = scripts.remove(identifier) {
                    apps.insert(script.app);
                }
            }
        }
        let scripts = self.scripts.borrow();
        for app in apps {
            let Some(view) = self.view(app) else {
                continue;
            };
            unsafe { view.controller.removeAllUserScripts() };
            for script in scripts.values().filter(|script| script.app == app) {
                unsafe {
                    view.controller
                        .addUserScript(&self.user_script(&script.source))
                };
            }
        }
    }

    fn close_channel(&self, channel: u64) {
        let Some(closed) = self.channels.borrow_mut().remove(&channel) else {
            return;
        };
        let scripts: Vec<u64> = closed.scripts.into_iter().collect();
        self.remove_scripts(&scripts);
        let Some(app) = closed.app else {
            return;
        };
        let Some(view) = self.view(app) else {
            return;
        };
        let mut handlers = self.handlers.borrow_mut();
        for name in closed.bindings {
            let key = (app, name);
            let Some(count) = handlers.get_mut(&key) else {
                continue;
            };
            *count -= 1;
            if *count == 0 {
                handlers.remove(&key);
                let name = NSString::from_str(&key.1);
                unsafe {
                    view.controller
                        .removeScriptMessageHandlerForName_contentWorld(&name, &self.page_world);
                }
            }
        }
    }

    /// Sends `event` to the app's channels with events; a binding call goes, as in CDP, only to
    /// the channels that added the binding.
    fn publish(&self, app: App, event: &TabEvent, binding: Option<&str>) {
        for channel in self.channels.borrow_mut().values_mut() {
            if channel.app != Some(app)
                || binding.is_some_and(|name| !channel.bindings.contains(name))
            {
                continue;
            }
            if let Some(sink) = &channel.sink
                && sink.send(event.clone()).is_err()
            {
                channel.sink = None;
            }
        }
    }

    fn note_url(&self, app: App, url: &str) {
        self.state.send_if_modified(|state| {
            if state.urls.get(&app).map(String::as_str) == Some(url) {
                return false;
            }
            state.urls.insert(app, url.to_owned());
            true
        });
    }

    fn on_commit(self: &Rc<Self>, web_view: &WKWebView) {
        let url = url_of(web_view);
        let Some(app) = self.app_of(web_view) else {
            self.popup_committed(web_view, &url);
            return;
        };
        if let Some(host) = url::Url::parse(&url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
        {
            (self.config.log)(&format!("webkit: page committed on {host}"));
        }
        if self.config.pages.is_app_url(app, &url) && !self.first_commit_logged.replace(true) {
            (self.config.log)(&format!(
                "webkit: first app page committed {} ms after start",
                self.started.elapsed().as_millis()
            ));
        }
        self.note_url(app, &url);
        self.publish(app, &command::frame_navigated(app, &url), None);
        let actions = self.flow.borrow_mut().commit(app, &url, Instant::now());
        self.apply(actions);
    }

    fn on_finish(self: &Rc<Self>, app: App, url: &str) {
        self.note_url(app, url);
        let actions = self.flow.borrow_mut().finish(app, url);
        self.apply(actions);
    }

    fn on_load_failed(self: &Rc<Self>, web_view: &WKWebView, error: &NSError) {
        let Some(app) = self.app_of(web_view) else {
            return;
        };
        let code = error.code();
        if code == NSURL_ERROR_CANCELLED
            || (code == FRAME_LOAD_INTERRUPTED_BY_POLICY_CHANGE
                && error.domain().to_string() == WEBKIT_ERROR_DOMAIN)
        {
            return;
        }
        (self.config.log)(&format!(
            "webkit: {app} page did not load: {}",
            error.localizedDescription()
        ));
        let actions = self.flow.borrow_mut().load_failed(app);
        self.apply(actions);
    }

    fn on_process_ended(self: &Rc<Self>, web_view: &WKWebView) {
        let Some(app) = self.app_of(web_view) else {
            return;
        };
        (self.config.log)(&format!(
            "webkit: {app} page process ended, loading it again"
        ));
        let actions = self.flow.borrow_mut().process_ended(app, &url_of(web_view));
        self.apply(actions);
    }

    fn on_script_message(&self, message: &WKScriptMessage) {
        let Some(web_view) = (unsafe { message.webView() }) else {
            return;
        };
        let Some(app) = self.app_of(&web_view) else {
            return;
        };
        let frame = unsafe { message.frameInfo() };
        if !unsafe { frame.isMainFrame() } {
            return;
        }
        let origin = origin_of(&*unsafe { frame.securityOrigin() });
        if !self.config.pages.trusted_binding_origin(app, &origin) {
            return;
        }
        let name = unsafe { message.name() }.to_string();
        let body = unsafe { message.body() };
        let Some(payload) = body.downcast_ref::<NSString>() else {
            return;
        };
        let event = command::binding_called(&name, &payload.to_string());
        self.publish(app, &event, Some(&name));
    }

    fn decide_navigation(
        &self,
        web_view: &WKWebView,
        action: &WKNavigationAction,
    ) -> WKNavigationActionPolicy {
        let url = request_url(action);
        let main_frame =
            unsafe { action.targetFrame() }.is_none_or(|frame| unsafe { frame.isMainFrame() });
        let link_click = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
        let rules = self.config.rules;
        let navigation = if main_frame && self.app_of(web_view).is_none() {
            policy::popup_navigation(&url, link_click, rules)
        } else {
            policy::navigation(&url, main_frame, link_click, rules)
        };
        match navigation {
            Navigation::Allow => WKNavigationActionPolicy::Allow,
            Navigation::Cancel => WKNavigationActionPolicy::Cancel,
            Navigation::OpenExternally(url) => {
                self.open_external(&url);
                WKNavigationActionPolicy::Cancel
            }
        }
    }

    fn open_external(&self, url: &str) {
        if self.external.borrow_mut().allow(Instant::now()) {
            (self.config.open_external)(url);
        } else {
            (self.config.log)("webkit: a link was not opened, too many in a short time");
        }
    }

    fn create_popup(
        &self,
        configuration: &WKWebViewConfiguration,
        action: &WKNavigationAction,
    ) -> Option<Retained<WKWebView>> {
        let url = request_url(action);
        let from_microsoft = unsafe { action.sourceFrame() }.is_some_and(|frame| {
            let main_frame = unsafe { frame.isMainFrame() };
            let origin = origin_of(&*unsafe { frame.securityOrigin() });
            main_frame && policy::is_microsoft_origin(&origin, self.config.rules)
        });
        let link_click = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
        match policy::popup(&url, from_microsoft, link_click, self.config.rules) {
            Popup::Embed => {
                let web_view = new_web_view(self.mtm, configuration, &self.delegate);
                let window = new_window(self.mtm, &self.popup_title(&url), &self.delegate);
                window.setContentView(Some(&web_view));
                window.makeKeyAndOrderFront(None);
                self.popups.borrow_mut().push(PopupView {
                    web_view: web_view.clone(),
                    window,
                });
                Some(web_view)
            }
            Popup::OpenExternally(url) => {
                self.open_external(&url);
                None
            }
            Popup::Refuse => None,
        }
    }

    /// A popup names the host of its page, so the user sees where they type.
    fn popup_title(&self, url: &str) -> String {
        match url::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
        {
            Some(host) => format!("{} ({host})", self.config.window_title),
            None => self.config.window_title.clone(),
        }
    }

    fn popup_committed(&self, web_view: &WKWebView, url: &str) {
        let popups = self.popups.borrow();
        if let Some(popup) = popups
            .iter()
            .find(|popup| std::ptr::eq(&*popup.web_view, web_view))
        {
            popup
                .window
                .setTitle(&NSString::from_str(&self.popup_title(url)));
        }
    }

    /// Takes the popup out; `close` closes its window, unless AppKit is closing it already.
    fn close_popup(&self, matches: impl Fn(&PopupView) -> bool, close: bool) -> bool {
        let mut popups = self.popups.borrow_mut();
        let Some(index) = popups.iter().position(matches) else {
            return false;
        };
        let popup = popups.remove(index);
        drop(popups);
        detach_popup(&popup);
        if close {
            popup.window.close();
        }
        // The window may be inside its own close right now; it is released on a later turn.
        after(Duration::ZERO, move |_| drop(popup));
        true
    }

    fn close_popups(&self) {
        let popups: Vec<PopupView> = self.popups.borrow_mut().drain(..).collect();
        for popup in popups {
            detach_popup(&popup);
            popup.window.close();
            after(Duration::ZERO, move |_| drop(popup));
        }
    }

    /// Puts the snapshot back into the store, local storage first, then starts the pages. A
    /// snapshot that does not parse is logged and the view starts signed out.
    fn restore(self: &Rc<Self>, loaded: Loaded) {
        let snapshot = match loaded {
            Loaded::Saved(bytes) => match Snapshot::read(&bytes, unix_now()) {
                Ok(snapshot) => Some(snapshot),
                Err(error) => {
                    (self.config.log)(&format!(
                        "webkit: the session snapshot does not parse, so the view signs in again: {error}"
                    ));
                    None
                }
            },
            Loaded::Nothing | Loaded::Unreadable => None,
        };
        let Some(snapshot) = snapshot else {
            self.restored();
            return;
        };
        let begun = Instant::now();
        let storage = snapshot.storage().unwrap_or_else(|error| {
            (self.config.log)(&format!(
                "webkit: the snapshot's local storage does not decode: {error}"
            ));
            Vec::new()
        });
        let cookies: Vec<Retained<NSHTTPCookie>> =
            snapshot.cookies().iter().filter_map(ns_cookie).collect();
        let count = cookies.len();
        let bytes = storage.len();
        self.restore_storage(storage, move |host, stored| {
            host.write_cookies(cookies, move |host| {
                (host.config.log)(&format!(
                    "webkit: session restored, {count} cookies and {bytes} bytes of local storage{} in {} ms",
                    if stored { "" } else { " (not restored)" },
                    begun.elapsed().as_millis()
                ));
                host.restored();
            });
        });
    }

    /// `restoreData:` with `storage`, then `then` with whether it went in.
    fn restore_storage(
        self: &Rc<Self>,
        storage: Vec<u8>,
        then: impl FnOnce(Rc<Host>, bool) + 'static,
    ) {
        if storage.is_empty() {
            then(self.clone(), false);
            return;
        }
        let then = Cell::new(Some(then));
        let block = RcBlock::new(move |error: *mut NSError| {
            let Some(host) = host() else {
                return;
            };
            let stored = match unsafe { error.as_ref() } {
                Some(error) => {
                    (host.config.log)(&format!(
                        "webkit: local storage not restored: {}",
                        error.localizedDescription()
                    ));
                    false
                }
                None => true,
            };
            if let Some(then) = then.take() {
                then(host, stored);
            }
        });
        let data = NSData::from_vec(storage);
        unsafe { self.store.restoreData_completionHandler(&data, &block) };
    }

    fn restored(self: &Rc<Self>) {
        self.restored.set(true);
        if self.config.load_start_pages {
            let actions: Vec<Action> = self
                .config
                .apps
                .iter()
                .map(|&app| Action::Load(app, self.flow.borrow().start(app, "")))
                .collect();
            self.apply(actions);
        }
        self.state.send_modify(|state| {
            state.ready = true;
            state.failure = None;
        });
        for request in EARLY
            .with(|early| early.borrow_mut().take())
            .into_iter()
            .flatten()
        {
            if !matches!(&request, UiRequest::Call { command, .. } if command.is_closed()) {
                handle(request);
            }
        }
    }

    /// A response, the page or the host changed a cookie. The snapshot waits until the store is
    /// quiet ([`crate::snapshot::SNAPSHOT_QUIET`]).
    fn cookies_changed(self: &Rc<Self>) {
        if let Some(delay) = self.snapshot_timer.borrow_mut().changed(Instant::now()) {
            after(delay, |host| host.snapshot_due());
        }
    }

    fn snapshot_due(self: &Rc<Self>) {
        let due = self.snapshot_timer.borrow_mut().due(Instant::now());
        match due {
            Due::Now => self.take_snapshot(),
            Due::Later(delay) => after(delay, |host| host.snapshot_due()),
            Due::Idle => {}
        }
    }

    /// Local storage reports no changes, so it is checked now and then: a snapshot is saved only
    /// when the store's cookies or storage differ from the one saved last. The first check on an
    /// app page also counts its MSAL credentials, once per start.
    fn check_storage_later(self: &Rc<Self>) {
        after(self.config.storage_check, |host| {
            host.take_snapshot();
            host.count_msal_credentials();
            host.check_storage_later();
        });
    }

    /// Reads the store's cookies and local storage and hands the snapshot to the saver, unless it
    /// is the one saved last. One at a time; a request during one runs once it is done.
    fn take_snapshot(self: &Rc<Self>) {
        if !self.restored.get() {
            return;
        }
        if self.snapshot_running.get() {
            self.snapshot_wanted.set(true);
            return;
        }
        self.snapshot_running.set(true);
        let block = RcBlock::new(|cookies: NonNull<NSArray<NSHTTPCookie>>| {
            let Some(host) = host() else {
                return;
            };
            let facts: Vec<CookieFacts> = unsafe { cookies.as_ref() }
                .iter()
                .map(|cookie| facts_of(&cookie))
                .collect();
            host.fetch_storage(move |host, storage| {
                if let Some(storage) = storage {
                    host.save_snapshot(&Snapshot::take(&facts, &storage, unix_now()));
                }
                host.snapshot_running.set(false);
                if host.snapshot_wanted.replace(false) {
                    host.take_snapshot();
                }
            });
        });
        unsafe { self.cookie_store().getAllCookies(&block) };
    }

    /// `fetchDataOfTypes:` for local storage, then `then` with the data, or `None`, logged, when
    /// WebKit did not give it.
    fn fetch_storage(self: &Rc<Self>, then: impl FnOnce(Rc<Host>, Option<Vec<u8>>) + 'static) {
        let then = Cell::new(Some(then));
        let block = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
            let Some(host) = host() else {
                return;
            };
            let storage = match (unsafe { data.as_ref() }, unsafe { error.as_ref() }) {
                (Some(data), None) => Some(data.to_vec()),
                (_, error) => {
                    (host.config.log)(&format!(
                        "webkit: local storage not read for the snapshot: {}",
                        error.map_or("no data".to_owned(), |error| error
                            .localizedDescription()
                            .to_string())
                    ));
                    None
                }
            };
            if let Some(then) = then.take() {
                then(host, storage);
            }
        });
        let types = NSSet::from_slice(&[unsafe { WKWebsiteDataTypeLocalStorage }]);
        unsafe {
            self.store
                .fetchDataOfTypes_completionHandler(&types, &block)
        };
    }

    fn save_snapshot(&self, snapshot: &Snapshot) {
        let bytes = snapshot.to_bytes();
        let mut hasher = DefaultHasher::new();
        hasher.write(&bytes);
        let hash = hasher.finish();
        if self.saved_hash.replace(Some(hash)) != Some(hash) {
            self.saver.save(bytes);
        }
    }

    /// Logs, once per start, how many MSAL credentials the app page's local storage holds in
    /// the clear and how many sealed: plain refresh tokens mean "Keep me signed in". A cache with
    /// none, as before a sign-in finished, is counted again at the next check.
    fn count_msal_credentials(&self) {
        let Some(app) = self.flow.borrow().primary() else {
            return;
        };
        let Some(view) = self.view(app) else {
            return;
        };
        let url = url_of(&view.web_view);
        if self.msal_counted.get() || !self.config.pages.is_app_url(app, &url) {
            return;
        }
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            let Some(host) = host() else {
                return;
            };
            let counts = unsafe { result.as_ref() }
                .and_then(|result| result.downcast_ref::<NSString>())
                .and_then(|text| serde_json::from_str::<Value>(&text.to_string()).ok());
            let (Some(counts), None) = (counts, unsafe { error.as_ref() }) else {
                return;
            };
            let count = |kind: &str| counts[kind].as_u64().unwrap_or_default();
            if ["access", "refresh", "id", "sealed"]
                .iter()
                .all(|kind| count(kind) == 0)
            {
                return;
            }
            host.msal_counted.set(true);
            (host.config.log)(&format!(
                "webkit: MSAL credentials in local storage of {}: plain {} access, {} refresh, {} id; {} sealed",
                url::Url::parse(&url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_default(),
                count("access"),
                count("refresh"),
                count("id"),
                count("sealed")
            ));
        });
        unsafe {
            view.web_view
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(MSAL_COUNT_SCRIPT),
                    None,
                    None,
                    &self.page_world,
                    Some(&block),
                );
        }
    }

    /// Removes the legacy stores that exist ([`HostConfig::legacy_stores`]), one at a time, and
    /// logs it once.
    fn remove_legacy_stores(self: &Rc<Self>) {
        if self.config.legacy_stores.is_empty() {
            return;
        }
        let block = RcBlock::new(|identifiers: NonNull<NSArray<NSUUID>>| {
            let Some(host) = host() else {
                return;
            };
            let present: Vec<Uuid> = unsafe { identifiers.as_ref() }
                .iter()
                .filter_map(|id| id.UUIDString().to_string().parse().ok())
                .filter(|id| host.config.legacy_stores.contains(id))
                .collect();
            host.remove_next_legacy(present, Vec::new(), Vec::new());
        });
        unsafe { WKWebsiteDataStore::fetchAllDataStoreIdentifiers(&block, self.mtm) };
    }

    fn remove_next_legacy(
        self: &Rc<Self>,
        mut left: Vec<Uuid>,
        removed: Vec<Uuid>,
        failed: Vec<String>,
    ) {
        let Some(id) = left.pop() else {
            if removed.is_empty() && failed.is_empty() {
                return;
            }
            (self.config.log)(&format!(
                "webkit: removed the on-disk data store of an earlier build, which may hold a plain-text refresh token: {} removed{}",
                removed.len(),
                if failed.is_empty() {
                    String::new()
                } else {
                    format!(", not removed: {}", failed.join("; "))
                }
            ));
            if !removed.is_empty() {
                let forget = self.config.legacy_removed.clone();
                off_main_thread(move || forget(removed));
            }
            return;
        };
        let progress = Cell::new(Some((left, removed, failed)));
        let block = RcBlock::new(move |error: *mut NSError| {
            let Some(host) = host() else {
                return;
            };
            let Some((left, mut removed, mut failed)) = progress.take() else {
                return;
            };
            match unsafe { error.as_ref() } {
                Some(error) => failed.push(format!("{id}: {}", error.localizedDescription())),
                None => removed.push(id),
            }
            host.remove_next_legacy(left, removed, failed);
        });
        unsafe {
            WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(
                &crate::store::ns_uuid(&id),
                &block,
                self.mtm,
            )
        };
    }

    /// Writes `cookies` to the store, then calls `then`.
    fn write_cookies(
        self: &Rc<Self>,
        cookies: Vec<Retained<NSHTTPCookie>>,
        then: impl FnOnce(Rc<Host>) + 'static,
    ) {
        if cookies.is_empty() {
            then(self.clone());
            return;
        }
        let store = self.cookie_store();
        let left = Rc::new(Cell::new(cookies.len()));
        let then: AfterWrites = Rc::new(Cell::new(Some(Box::new(then))));
        for cookie in cookies {
            let (left, then) = (left.clone(), then.clone());
            let block = RcBlock::new(move || {
                let Some(host) = host() else {
                    return;
                };
                left.set(left.get().saturating_sub(1));
                if left.get() == 0
                    && let Some(then) = then.take()
                {
                    then(host);
                }
            });
            unsafe { store.setCookie_completionHandler(&cookie, Some(&block)) };
        }
    }

    /// `Storage.getCookies`: the store's cookies.
    fn get_cookies(&self, command: TabCommand) {
        let reply = Cell::new(Some(command));
        let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
            let Some(command) = reply.take() else {
                return;
            };
            let facts: Vec<CookieFacts> = unsafe { cookies.as_ref() }
                .iter()
                .map(|cookie| facts_of(&cookie))
                .collect();
            command.respond(Ok(cookies::cdp_cookies(&facts)));
        });
        unsafe { self.cookie_store().getAllCookies(&block) };
    }

    /// `Storage.setCookies`: each cookie with its expiry, as a browser keeps it.
    fn set_cookies(self: &Rc<Self>, specs: &[CookieSpec], command: TabCommand) {
        let mut cookies = Vec::with_capacity(specs.len());
        for spec in specs {
            match ns_cookie(spec) {
                Some(cookie) => cookies.push(cookie),
                None => {
                    return command.respond(Err(Error::Cdp(format!(
                        "cookie {} was not accepted",
                        spec.name
                    ))));
                }
            }
        }
        self.write_cookies(cookies, move |_| command.respond(Ok(json!({}))));
    }
}

fn detach_popup(popup: &PopupView) {
    unsafe {
        popup.web_view.stopLoading();
        popup.web_view.setNavigationDelegate(None);
        popup.web_view.setUIDelegate(None);
    }
    popup.window.setDelegate(None);
}

/// Runs `work` on the main thread after `delay`, if the host still runs then.
fn after(delay: Duration, work: impl FnOnce(Rc<Host>) + 'static) {
    let work = MainThreadWork(Box::new(work));
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, move || {
        let work = work;
        if let Some(host) = host() {
            (work.0)(host);
        }
    });
}

/// Work created on the main thread that only ever runs, or is dropped, on the main queue.
struct MainThreadWork(Box<dyn FnOnce(Rc<Host>)>);

// SAFETY: built on the main thread and run or dropped only by the main queue.
unsafe impl Send for MainThreadWork {}

fn off_main_thread(work: impl FnOnce() + Send + 'static) {
    DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
        dispatch2::DispatchQoS::UserInitiated,
    ))
    .exec_async(work);
}

enum ScriptFailure {
    /// The page threw; CDP reports it as `exceptionDetails`.
    Thrown(String),
    /// The script ran but its value has no JavaScript-to-Objective-C form.
    Unreportable,
    Failed(String),
}

fn script_failure(error: &NSError) -> ScriptFailure {
    let in_webkit = &*error.domain() == unsafe { WKErrorDomain };
    let code = error.code();
    if in_webkit && code == WKErrorCode::JavaScriptExceptionOccurred.0 {
        let message = error
            .userInfo()
            .objectForKey(&NSString::from_str(JS_EXCEPTION_MESSAGE))
            .and_then(|message| {
                message
                    .downcast_ref::<NSString>()
                    .map(|text| text.to_string())
            })
            .unwrap_or_else(|| error.localizedDescription().to_string());
        return ScriptFailure::Thrown(message);
    }
    if in_webkit && code == WKErrorCode::JavaScriptResultTypeIsUnsupported.0 {
        return ScriptFailure::Unreportable;
    }
    ScriptFailure::Failed(error.localizedDescription().to_string())
}

fn facts_of(cookie: &NSHTTPCookie) -> CookieFacts {
    let same_site = cookie.sameSitePolicy().and_then(|policy| {
        if &*policy == unsafe { NSHTTPCookieSameSiteLax } {
            Some(SameSite::Lax)
        } else if &*policy == unsafe { NSHTTPCookieSameSiteStrict } {
            Some(SameSite::Strict)
        } else {
            None
        }
    });
    CookieFacts {
        name: cookie.name().to_string(),
        value: cookie.value().to_string(),
        domain: cookie.domain().to_string(),
        path: cookie.path().to_string(),
        secure: cookie.isSecure(),
        http_only: cookie.isHTTPOnly(),
        same_site,
        expires: (!cookie.isSessionOnly())
            .then(|| {
                cookie
                    .expiresDate()
                    .map(|date| date.timeIntervalSince1970())
            })
            .flatten(),
    }
}

fn ns_cookie(spec: &CookieSpec) -> Option<Retained<NSHTTPCookie>> {
    let text = |value: &str| -> Retained<AnyObject> { NSString::from_str(value).into() };
    let mut keys: Vec<&NSString> = Vec::new();
    let mut values: Vec<Retained<AnyObject>> = Vec::new();
    let mut put = |key: &'static NSString, value: Retained<AnyObject>| {
        keys.push(key);
        values.push(value);
    };
    unsafe {
        put(NSHTTPCookieName, text(&spec.name));
        put(NSHTTPCookieValue, text(&spec.value));
        put(NSHTTPCookiePath, text(&spec.path));
        match &spec.target {
            CookieTarget::Host { origin_url, host } => {
                put(NSHTTPCookieDomain, text(host));
                put(NSHTTPCookieOriginURL, text(origin_url));
            }
            CookieTarget::Domain(domain) => put(NSHTTPCookieDomain, text(domain)),
        }
        if spec.secure {
            put(NSHTTPCookieSecure, text("TRUE"));
        }
        if let Some(expires) = spec.expires {
            put(
                NSHTTPCookieExpires,
                NSDate::dateWithTimeIntervalSince1970(expires).into(),
            );
        }
        match spec.same_site {
            Some(SameSite::Lax) => put(
                NSHTTPCookieSameSitePolicy,
                NSHTTPCookieSameSiteLax.retain().into(),
            ),
            Some(SameSite::Strict) => put(
                NSHTTPCookieSameSitePolicy,
                NSHTTPCookieSameSiteStrict.retain().into(),
            ),
            Some(SameSite::None) | None => {}
        }
    }
    if spec.http_only {
        // Foundation has no public constant for it; this is the key `properties` reports.
        put(ns_string!("HttpOnly"), text("TRUE"));
    }
    let values: Vec<&AnyObject> = values.iter().map(|value| &**value).collect();
    let properties = NSDictionary::from_slices(&keys, &values);
    unsafe { NSHTTPCookie::cookieWithProperties(&properties) }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `Delegate` has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustyTeamsWebKitDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            web_view: &WKWebView,
            action: &WKNavigationAction,
            decision: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let policy = match host() {
                Some(host) => host.decide_navigation(web_view, action),
                None => WKNavigationActionPolicy::Cancel,
            };
            decision.call((policy,));
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            note_url(web_view);
        }

        #[unsafe(method(webView:didReceiveServerRedirectForProvisionalNavigation:))]
        fn did_redirect(&self, web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            note_url(web_view);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            if let Some(host) = host() {
                host.on_load_failed(web_view, error);
            }
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            if let Some(host) = host() {
                host.on_commit(web_view);
            }
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            if let Some(host) = host()
                && let Some(app) = host.app_of(web_view)
            {
                host.on_finish(app, &url_of(web_view));
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            if let Some(host) = host() {
                host.on_load_failed(web_view, error);
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn content_process_terminated(&self, web_view: &WKWebView) {
            if let Some(host) = host() {
                host.on_process_ended(web_view);
            }
        }
    }

    unsafe impl WKUIDelegate for Delegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            host().and_then(|host| host.create_popup(configuration, action))
        }

        #[unsafe(method(webViewDidClose:))]
        fn did_close(&self, web_view: &WKWebView) {
            if let Some(host) = host() {
                host.close_popup(|popup| std::ptr::eq(&*popup.web_view, web_view), true);
            }
        }

        // Teams calls run natively; the sign-in never needs the camera or microphone.
        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn media_capture(
            &self,
            _web_view: &WKWebView,
            _origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            _kind: WKMediaCaptureType,
            decision: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            decision.call((WKPermissionDecision::Deny,));
        }
    }

    unsafe impl WKScriptMessageHandler for Delegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_message(
            &self,
            _controller: &WKUserContentController,
            message: &WKScriptMessage,
        ) {
            if let Some(host) = host() {
                host.on_script_message(message);
            }
        }
    }

    unsafe impl WKHTTPCookieStoreObserver for Delegate {
        #[unsafe(method(cookiesDidChangeInCookieStore:))]
        fn cookies_did_change(&self, _store: &WKHTTPCookieStore) {
            if let Some(host) = host() {
                host.cookies_changed();
            }
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, window: &NSWindow) -> bool {
            // The view windows only hide, so their pages keep running; a popup really closes.
            match host() {
                Some(host) => {
                    let popup =
                        host.close_popup(|popup| std::ptr::eq(&*popup.window, window), false);
                    if !popup {
                        let actions = host.flow.borrow_mut().closed_by_user();
                        host.apply(actions);
                    }
                    popup
                }
                None => true,
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

fn note_url(web_view: &WKWebView) {
    if let Some(host) = host()
        && let Some(app) = host.app_of(web_view)
    {
        host.note_url(app, &url_of(web_view));
    }
}
