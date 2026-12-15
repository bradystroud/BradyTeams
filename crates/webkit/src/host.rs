//! The main-thread side of the built-in view: one `WKWebView` per app in a window that shows only
//! for a sign-in, answering the transport's requests with WebKit calls.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSBundle, NSDate, NSDictionary, NSError, NSHTTPCookie, NSHTTPCookieDomain,
    NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookieOriginURL, NSHTTPCookiePath,
    NSHTTPCookieSameSiteLax, NSHTTPCookieSameSitePolicy, NSHTTPCookieSameSiteStrict,
    NSHTTPCookieSecure, NSHTTPCookieValue, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSURL, NSURLRequest, ns_string,
};
use objc2_web_kit::{
    WKContentWorld, WKErrorCode, WKErrorDomain, WKInactiveSchedulingPolicy, WKNavigation,
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationType,
    WKScriptMessage, WKScriptMessageHandler, WKUIDelegate, WKUserContentController, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
    WKWindowFeatures,
};
use serde_json::{Value, json};
use session::{App, Error, TabCommand, TabEvent, is_mcas_url};
use tokio::sync::{mpsc::UnboundedSender, watch};
use uuid::Uuid;

use crate::command::{self, Evaluation, Operation};
use crate::cookies::{self, CookieFacts, CookieSpec, CookieTarget, SameSite};
use crate::park::{ParkDecision, ParkGate};
use crate::policy::{self, Navigation, Popup, Rules};
use crate::transport::{HostState, Post, UiRequest, WebKitTransport};

/// A sign-in page that only flashes past during single sign-on never shows the window.
const LOGIN_SHOW_DELAY: Duration = Duration::from_secs(4);
/// How long the loaded app runs before it moves to its park page.
const PARK_DELAY: Duration = Duration::from_secs(60);
const WINDOW_WIDTH: f64 = 560.;
const WINDOW_HEIGHT: f64 = 720.;
const SAFARI_PATH: &str = "/Applications/Safari.app";
const JS_EXCEPTION_MESSAGE: &str = "WKJavaScriptExceptionMessage";

pub struct HostConfig {
    /// Identifier of the account's persistent data store ([`crate::data_store_id`]).
    pub data_store: Uuid,
    /// The apps that get a view, as `session::App::ALL` or `session::App::PERSONAL`.
    pub apps: &'static [App],
    pub window_title: String,
    /// Off in tests, which load their own pages.
    pub load_start_pages: bool,
    /// Off in tests that must not put a window on screen.
    pub show_window: bool,
    /// Moves an idle app to its park page.
    pub park: bool,
    pub rules: Rules,
    /// Origins whose main frame may call a binding ([`crate::trusted_binding_origin`]).
    pub trusted_origin: fn(&str) -> bool,
    /// Opens a link that leaves the sign-in in the user's default browser.
    pub open_external: Arc<dyn Fn(&str) + Send + Sync>,
    /// The user name the start page passes on to Microsoft's sign-in, when it is known.
    pub login_hint: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub log: fn(&str),
}

/// Starts the host on the main thread, once its run loop runs, and returns the transport to it.
pub fn start(config: HostConfig) -> Arc<WebKitTransport> {
    let (state, receiver) = watch::channel(HostState::default());
    DispatchQueue::main().exec_async(move || launch(config, state));
    let post: Post = Arc::new(|request| DispatchQueue::main().exec_async(move || handle(request)));
    Arc::new(WebKitTransport::new(post, receiver))
}

/// Closes every view and window, so the data store is no longer in use. Main thread only.
pub fn shut_down() {
    let Some(host) = HOST.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    for popup in host.popups.borrow_mut().drain(..) {
        popup.window.close();
    }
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
    host.state.send_modify(|state| {
        state.ready = false;
        state.window_visible = false;
    });
}

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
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

struct Host {
    mtm: MainThreadMarker,
    config: HostConfig,
    state: watch::Sender<HostState>,
    views: HashMap<App, View>,
    delegate: Retained<Delegate>,
    page_world: Retained<WKContentWorld>,
    channels: RefCell<HashMap<u64, Channel>>,
    scripts: RefCell<BTreeMap<u64, Script>>,
    next_script: Cell<u64>,
    /// Channels per message handler, which exists while one of them holds the binding.
    handlers: RefCell<HashMap<(App, String), usize>>,
    park_gate: RefCell<ParkGate>,
    park_generation: Cell<u64>,
    login_generation: Cell<u64>,
    /// Like a closed sign-in browser, a window the user closed opens again only when asked to,
    /// or once the session was online again.
    closed_by_user: Cell<bool>,
    /// The next sign-in page shows at once, not after [`LOGIN_SHOW_DELAY`].
    show_on_login: Cell<bool>,
    /// A sign-in page loaded while the window showed: back on the app, it may hide.
    login_seen: Cell<bool>,
    /// The guest org's Teams, which a reload or wake keeps instead of the home org's.
    guest_start: RefCell<Option<String>>,
    popups: RefCell<Vec<PopupView>>,
    /// Evaluations that came before the app's first page committed. Until then the view holds
    /// an empty document, where the page's storage is out of reach.
    before_first_page: RefCell<HashMap<App, Vec<(u64, TabCommand)>>>,
}

fn launch(config: HostConfig, state: watch::Sender<HostState>) {
    let Some(mtm) = MainThreadMarker::new() else {
        state.send_modify(|state| state.failure = Some("not on the main thread".into()));
        return;
    };
    let store_id = crate::store::ns_uuid(&config.data_store);
    let store = unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&store_id, mtm) };
    let delegate = Delegate::new(mtm);
    let page_world = unsafe { WKContentWorld::pageWorld(mtm) };
    let application_name = NSString::from_str(&policy::safari_application_name(
        installed_safari_version().as_deref(),
    ));
    let (apps, load_start_pages) = (config.apps, config.load_start_pages);
    let mut views = HashMap::new();
    for &app in config.apps {
        let configuration = unsafe { WKWebViewConfiguration::new(mtm) };
        unsafe {
            configuration.setWebsiteDataStore(&store);
            configuration.setApplicationNameForUserAgent(Some(&application_name));
            // A hidden view is "inactive"; suspending it would stall every page call until shown.
            configuration
                .preferences()
                .setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
        }
        let controller = unsafe { configuration.userContentController() };
        let web_view = new_web_view(mtm, &configuration, &delegate);
        let window = new_window(mtm, &config.window_title, &delegate);
        window.setContentView(Some(&web_view));
        if config.load_start_pages {
            load(
                &web_view,
                &policy::start_url(app, false, (config.login_hint)().as_deref()),
            );
        }
        views.insert(
            app,
            View {
                web_view,
                window,
                controller,
            },
        );
    }
    let host = Rc::new(Host {
        mtm,
        config,
        state,
        views,
        delegate,
        page_world,
        channels: RefCell::new(HashMap::new()),
        scripts: RefCell::new(BTreeMap::new()),
        next_script: Cell::new(1),
        handlers: RefCell::new(HashMap::new()),
        park_gate: RefCell::new(ParkGate::default()),
        park_generation: Cell::new(0),
        login_generation: Cell::new(0),
        closed_by_user: Cell::new(false),
        show_on_login: Cell::new(false),
        login_seen: Cell::new(false),
        guest_start: RefCell::new(None),
        popups: RefCell::new(Vec::new()),
        before_first_page: RefCell::new(if load_start_pages {
            apps.iter().map(|&app| (app, Vec::new())).collect()
        } else {
            HashMap::new()
        }),
    });
    HOST.with(|slot| *slot.borrow_mut() = Some(host.clone()));
    host.state.send_modify(|state| {
        state.ready = true;
        state.failure = None;
    });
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

fn handle(request: UiRequest) {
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
            if command.method == "Runtime.evaluate"
                && let Some(waiting) = host.before_first_page.borrow_mut().get_mut(&app)
            {
                waiting.push((channel, command));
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
        UiRequest::Wake { app } => host.wake(app),
        UiRequest::Hold { app, held } => host.park_gate.borrow_mut().hold(app, held),
        UiRequest::ShowSignIn { force } => host.show_sign_in(force),
        UiRequest::SignedIn => host.signed_in(),
        UiRequest::DismissSignIn => host.closed_by_user(),
        UiRequest::SignInAt { url } => host.sign_in_at(&url),
    }
}

fn is_running_app(app: App, url: &str) -> bool {
    app.is_app_url(url) && !app.is_park_url(url)
}

/// The view only ever loads its app; any other web page in it is part of a sign-in, Microsoft's
/// or that of the identity provider the tenant federates to.
fn is_sign_in_page(app: App, url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "https" | "http"))
        && !app.is_app_url(url)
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

    fn primary(&self) -> Option<App> {
        self.config.apps.first().copied()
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
            Operation::Evaluate(Evaluation::Expression(expression)) => {
                self.evaluate(app, &web_view, &expression, command)
            }
            Operation::Evaluate(Evaluation::Script(source)) => {
                self.run_script(&web_view, &source, Some(command))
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
            Operation::GetCookies => get_cookies(&web_view, command),
            Operation::SetCookies(specs) => set_cookies(&web_view, &specs, command),
        }
    }

    fn evaluate(
        self: &Rc<Self>,
        app: App,
        web_view: &WKWebView,
        expression: &str,
        command: TabCommand,
    ) {
        self.park_gate.borrow_mut().command_started(app);
        let body = NSString::from_str(&command::expression_body(expression));
        let reply = Cell::new(Some(command));
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            let Some(command) = reply.take() else {
                return;
            };
            if let Some(host) = host() {
                host.park_gate.borrow_mut().command_finished(app);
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

    fn on_commit(self: &Rc<Self>, app: App, url: &str) {
        self.note_url(app, url);
        self.publish(app, &command::frame_navigated(app, url), None);
        let waiting = self.before_first_page.borrow_mut().remove(&app);
        for (channel, command) in waiting.into_iter().flatten() {
            self.call(app, channel, command);
        }
        if is_sign_in_page(app, url) {
            self.login_seen.set(true);
            if self.show_on_login.replace(false) && !self.closed_by_user.get() {
                self.show(app);
            } else {
                self.show_after_delay(app);
            }
        } else if app.is_app_url(url) && self.login_seen.replace(false) {
            self.hide();
        }
    }

    fn on_finish(self: &Rc<Self>, app: App, url: &str) {
        self.note_url(app, url);
        if self.config.park && is_running_app(app, url) {
            self.schedule_park(app, PARK_DELAY);
        }
    }

    fn show_after_delay(self: &Rc<Self>, app: App) {
        let generation = self.login_generation.get() + 1;
        self.login_generation.set(generation);
        after(LOGIN_SHOW_DELAY, move |host| {
            if host.login_generation.get() == generation
                && is_sign_in_page(app, &host.current_url(app))
                && !host.window_visible()
                && !host.closed_by_user.get()
            {
                host.show(app);
            }
        });
    }

    fn window_visible(&self) -> bool {
        self.views.values().any(|view| view.window.isVisible())
    }

    fn show(&self, app: App) {
        let Some(view) = self.view(app).filter(|_| self.config.show_window) else {
            return;
        };
        if !view.window.isVisible() {
            view.window.center();
            self.login_seen
                .set(is_sign_in_page(app, &url_of(&view.web_view)));
        }
        view.window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(self.mtm).activate();
        self.state
            .send_if_modified(|state| !std::mem::replace(&mut state.window_visible, true));
    }

    fn hide(&self) {
        for view in self.views.values() {
            view.window.orderOut(None);
        }
        self.login_seen.set(false);
        self.show_on_login.set(false);
        self.state
            .send_if_modified(|state| std::mem::replace(&mut state.window_visible, false));
    }

    fn closed_by_user(&self) {
        self.closed_by_user.set(true);
        self.hide();
    }

    /// The session is online: the window may open by itself again, and hides unless it shows a
    /// sign-in still going on, e.g. a guest org's.
    fn signed_in(&self) {
        self.closed_by_user.set(false);
        let on_sign_in = self
            .primary()
            .is_some_and(|app| is_sign_in_page(app, &self.current_url(app)));
        if !on_sign_in {
            self.hide();
        }
    }

    /// `force` is the user asking for the window; without it a closed window stays closed and a
    /// sign-in page shows only once it stays longer than single sign-on takes.
    fn show_sign_in(self: &Rc<Self>, force: bool) {
        let Some(app) = self.primary() else {
            return;
        };
        if force {
            self.closed_by_user.set(false);
        } else if self.closed_by_user.get() {
            return;
        }
        let url = self.current_url(app);
        if is_sign_in_page(app, &url) {
            match force {
                true => self.show(app),
                false => self.show_after_delay(app),
            }
            return;
        }
        if force {
            self.show(app);
            if !is_running_app(app, &url)
                && let Some(view) = self.view(app)
            {
                load(&view.web_view, &self.start_url(app, &url));
            }
        }
    }

    fn sign_in_at(self: &Rc<Self>, url: &str) {
        let Some(view) = self.primary().and_then(|app| self.view(app)) else {
            return;
        };
        if policy::navigation(url, true, false, self.config.rules) == Navigation::Allow {
            self.closed_by_user.set(false);
            self.show_on_login.set(true);
            *self.guest_start.borrow_mut() = Some(url.to_owned());
            load(&view.web_view, url);
        }
    }

    /// Where `app` starts again on the origin of `like`: the guest org while one is open.
    fn start_url(&self, app: App, like: &str) -> String {
        if Some(app) == self.primary()
            && let Some(guest) = self.guest_start.borrow().clone()
        {
            return guest;
        }
        policy::start_url(
            app,
            is_mcas_url(like),
            (self.config.login_hint)().as_deref(),
        )
    }

    fn wake(self: &Rc<Self>, app: App) {
        let Some(view) = self.view(app) else {
            return;
        };
        let url = url_of(&view.web_view);
        if is_sign_in_page(app, &url) {
            if !self.window_visible() && !self.closed_by_user.get() {
                self.show(app);
            }
            return;
        }
        if is_running_app(app, &url) {
            unsafe { view.web_view.reload() };
        } else {
            load(&view.web_view, &self.start_url(app, &url));
        }
    }

    fn schedule_park(self: &Rc<Self>, app: App, delay: Duration) {
        let generation = self.park_generation.get() + 1;
        self.park_generation.set(generation);
        after(delay, move |host| {
            if host.park_generation.get() != generation {
                return;
            }
            let url = host.current_url(app);
            if !is_running_app(app, &url) || host.window_visible() {
                return;
            }
            let decision = host.park_gate.borrow_mut().decide(app);
            match decision {
                ParkDecision::Park => {
                    if let Some(view) = host.view(app) {
                        load(&view.web_view, app.park_url(is_mcas_url(&url)));
                    }
                }
                ParkDecision::Wait => host.schedule_park(app, PARK_DELAY),
            }
        });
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
        let origin = unsafe { frame.securityOrigin() };
        let origin = unsafe {
            policy::origin_url(
                &origin.protocol().to_string(),
                &origin.host().to_string(),
                origin.port() as i64,
            )
        };
        if !(self.config.trusted_origin)(&origin) {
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

    fn decide_navigation(&self, action: &WKNavigationAction) -> WKNavigationActionPolicy {
        let request = unsafe { action.request() };
        let url = request
            .URL()
            .and_then(|url| url.absoluteString())
            .map(|url| url.to_string())
            .unwrap_or_default();
        let main_frame =
            unsafe { action.targetFrame() }.is_none_or(|frame| unsafe { frame.isMainFrame() });
        let link_click = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
        match policy::navigation(&url, main_frame, link_click, self.config.rules) {
            Navigation::Allow => WKNavigationActionPolicy::Allow,
            Navigation::Cancel => WKNavigationActionPolicy::Cancel,
            Navigation::OpenExternally(url) => {
                (self.config.open_external)(&url);
                WKNavigationActionPolicy::Cancel
            }
        }
    }

    fn create_popup(
        &self,
        configuration: &WKWebViewConfiguration,
        action: &WKNavigationAction,
    ) -> Option<Retained<WKWebView>> {
        let url = unsafe { action.request() }
            .URL()
            .and_then(|url| url.absoluteString())
            .map(|url| url.to_string())
            .unwrap_or_default();
        match policy::popup(&url, self.config.rules) {
            Popup::Embed => {
                let web_view = new_web_view(self.mtm, configuration, &self.delegate);
                let window = new_window(self.mtm, &self.config.window_title, &self.delegate);
                window.setContentView(Some(&web_view));
                window.makeKeyAndOrderFront(None);
                self.popups.borrow_mut().push(PopupView {
                    web_view: web_view.clone(),
                    window,
                });
                Some(web_view)
            }
            Popup::OpenExternally(url) => {
                (self.config.open_external)(&url);
                None
            }
            Popup::Refuse => None,
        }
    }

    fn close_popup(&self, matches: impl Fn(&PopupView) -> bool) -> bool {
        let mut popups = self.popups.borrow_mut();
        let Some(index) = popups.iter().position(matches) else {
            return false;
        };
        let popup = popups.remove(index);
        drop(popups);
        unsafe {
            popup.web_view.setNavigationDelegate(None);
            popup.web_view.setUIDelegate(None);
        }
        popup.window.setDelegate(None);
        popup.window.close();
        true
    }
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

/// Work created on the main thread that only ever runs on the main queue.
struct MainThreadWork(Box<dyn FnOnce(Rc<Host>)>);

// SAFETY: built on the main thread and run only by the main queue, so it never runs elsewhere.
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

fn get_cookies(web_view: &WKWebView, command: TabCommand) {
    let store = unsafe {
        web_view
            .configuration()
            .websiteDataStore()
            .httpCookieStore()
    };
    let reply = Cell::new(Some(command));
    let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
        let Some(command) = reply.take() else {
            return;
        };
        let cookies = unsafe { cookies.as_ref() };
        let facts: Vec<CookieFacts> = cookies.iter().map(|cookie| facts_of(&cookie)).collect();
        command.respond(Ok(cookies::cdp_cookies(&facts)));
    });
    unsafe { store.getAllCookies(&block) };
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

fn set_cookies(web_view: &WKWebView, specs: &[CookieSpec], command: TabCommand) {
    let mut built = Vec::with_capacity(specs.len());
    for spec in specs {
        match ns_cookie(spec) {
            Some(cookie) => built.push(cookie),
            None => {
                return command.respond(Err(Error::Cdp(format!(
                    "cookie {} was not accepted",
                    spec.name
                ))));
            }
        }
    }
    if built.is_empty() {
        return command.respond(Ok(json!({})));
    }
    let store = unsafe {
        web_view
            .configuration()
            .websiteDataStore()
            .httpCookieStore()
    };
    let left = Rc::new(Cell::new(built.len()));
    let reply = Rc::new(Cell::new(Some(command)));
    for cookie in built {
        let (left, reply) = (left.clone(), reply.clone());
        let block = RcBlock::new(move || {
            left.set(left.get().saturating_sub(1));
            if left.get() == 0
                && let Some(command) = reply.take()
            {
                command.respond(Ok(json!({})));
            }
        });
        unsafe { store.setCookie_completionHandler(&cookie, Some(&block)) };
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
            _web_view: &WKWebView,
            action: &WKNavigationAction,
            decision: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let policy = match host() {
                Some(host) => host.decide_navigation(action),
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

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            if let Some(host) = host()
                && let Some(app) = host.app_of(web_view)
            {
                host.on_commit(app, &url_of(web_view));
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

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn content_process_terminated(&self, web_view: &WKWebView) {
            if let Some(host) = host()
                && let Some(app) = host.app_of(web_view)
            {
                (host.config.log)(&format!("webkit: {app} page process ended, reloading"));
                unsafe { web_view.reload() };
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
                host.close_popup(|popup| std::ptr::eq(&*popup.web_view, web_view));
            }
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

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, window: &NSWindow) -> bool {
            // The view windows only hide, so their pages keep running; a popup really closes.
            match host() {
                Some(host) => {
                    if !host.close_popup(|popup| std::ptr::eq(&*popup.window, window)) {
                        host.closed_by_user();
                    }
                    false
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
