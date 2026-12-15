//! Drives a real `WKWebView` against pages served from 127.0.0.1: the wait for the first page,
//! evaluation and its guard, a script at document start, a binding round trip, navigation
//! events, cookies including HttpOnly ones, the park, and the removal of the data store.
//!
//! It also proves that persistent cookies never reach WebKit's cookie file: the file is watched
//! for the whole run, and a second process gets the cookies back from the keychain alone. The
//! keychain item uses a service of its own and is deleted at the end. Further processes show
//! when WebKit writes that file: not while the store is open once no persistent cookie is
//! left, but when the process ends, even when it is killed.
//!
//! WebKit needs the main thread, which libtest keeps for itself, so this test has its own `main`.
//! It touches no Microsoft page and opens no window unless `WEBKIT_LIVE_WINDOW` is set.
//!
//! Run with `cargo test -p webkit --test live -- --ignored`.

#[cfg(target_os = "macos")]
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let after = |flag: &str| {
        arguments
            .iter()
            .skip_while(|arg| *arg != flag)
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
    };
    let removed = after(macos::REMOVE);
    if !removed.is_empty() {
        macos::remove(&removed);
        return;
    }
    if let [store, tag, ..] = after(macos::RESTORE).as_slice() {
        macos::restore(store, tag);
        return;
    }
    if let [store, secret, end, ..] = after(macos::ON_DISK).as_slice() {
        macos::on_disk(store, secret, end);
        return;
    }
    if !arguments
        .iter()
        .any(|arg| arg == "--ignored" || arg == "--include-ignored")
    {
        println!("live WebKit test ignored; run it with -- --ignored");
        return;
    }
    macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::Cell;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation::{
        NSDate, NSDefaultRunLoopMode, NSDictionary, NSHTTPCookie, NSHTTPCookieDomain,
        NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieValue, NSRunLoop,
        NSString, NSUUID,
    };
    use objc2_web_kit::WKWebsiteDataStore;
    use serde_json::{Value, json};
    use session::{App, Error, TabControl, TabEvents, Transport};
    use uuid::Uuid;
    use webkit::{CookieVault, HostConfig, Pages, Rules};

    const WAIT: Duration = Duration::from_secs(20);
    /// Set to also check that the sign-in window shows; it appears on screen for a few seconds.
    const SHOW_WINDOW: &str = "WEBKIT_LIVE_WINDOW";
    const WEB_CONTENT: &str = "com.apple.WebKit.WebContent";
    /// The keychain service of this test only, never the app's.
    const KEYCHAIN_SERVICE: &str = "rusty-teams.webkit-live-test";
    const PARK_DELAY: Duration = Duration::from_secs(2);
    /// The server holds the first page back this long, so the first calls come before it.
    const FIRST_PAGE_DELAY: Duration = Duration::from_millis(1500);
    /// WebKit writes its cookie file about two seconds after a change; this is well past it.
    const COOKIE_FILE_SETTLE: f64 = 4.0;

    pub const REMOVE: &str = "--remove-store";
    pub const RESTORE: &str = "--restore";
    pub const ON_DISK: &str = "--on-disk";
    /// How the `ON_DISK` process ends.
    const ENDS: [&str; 2] = ["exit", "kill"];

    pub fn run() {
        let show_window = std::env::var_os(SHOW_WINDOW).is_some();
        application(show_window);
        let tag = Uuid::new_v4().simple().to_string()[..12].to_owned();
        let port = serve(tag.clone());
        let origin = format!("http://127.0.0.1:{port}");
        let store = Uuid::new_v4();
        // A sign-out removes the stores of both contexts, used or not.
        assert!(
            webkit::remove_data_stores(&[Uuid::new_v4()], Duration::from_secs(10)).is_empty(),
            "a store that was never made counts as removed"
        );
        println!("removing a store that never existed: ok");
        let secrets = [format!("K{tag}"), format!("W{tag}"), format!("B{tag}")];
        let watch = CookieFileWatch::start(&store, &secrets);
        let before = web_content_processes();
        let transport = webkit::start(config(store, &origin, show_window, Some(PARK_DELAY)));

        let scenario = {
            let (origin, tag) = (origin.clone(), tag.clone());
            std::thread::spawn(move || {
                runtime().block_on(scenario(transport, origin, port, tag, before, show_window))
            })
        };
        while !scenario.is_finished() {
            spin(0.05);
        }
        let outcome = scenario.join();
        autoreleasepool(|_| webkit::shut_down());
        spin(COOKIE_FILE_SETTLE);
        let mut passed = outcome.is_ok();

        let kept = TestVault::new(&store)
            .load()
            .ok()
            .flatten()
            .unwrap_or_default();
        if kept.contains(&format!("kept_{tag}"))
            && kept.contains(&format!("written_{tag}"))
            && kept.contains(&format!("B{tag}-8"))
        {
            println!("the persistent cookies are in the keychain: ok");
        } else {
            eprintln!("the keychain does not hold the persistent cookies");
            passed = false;
        }
        // A new process with the same store gets them back from the keychain alone.
        passed &= child(&[RESTORE, &store.to_string(), &tag]);
        passed &= watch.finish();
        let control = Uuid::new_v4();
        passed &= control_cookies_reach_disk(&control, &tag);
        passed &= swept_off_disk(&control, &origin, &tag);
        let ended: Vec<Uuid> = ENDS.iter().map(|_| Uuid::new_v4()).collect();
        for (end, store) in ENDS.iter().zip(&ended) {
            passed &= rewritten_when_the_process_ends(store, &tag, end);
        }

        // As at a sign-out, the store goes at the start of a process that has no view yet:
        // WebKit keeps a store in use while its cached page processes live.
        let mut stores = vec![store.to_string(), control.to_string()];
        stores.extend(ended.iter().map(Uuid::to_string));
        let mut arguments = vec![REMOVE];
        arguments.extend(stores.iter().map(String::as_str));
        passed &= child(&arguments);
        match passed {
            true => println!("live WebKit test passed"),
            false => std::process::exit(1),
        }
    }

    /// The second process: the same store and keychain item, a new server and port. It ends
    /// right after its page set a persistent cookie, before the host looked at the store:
    /// WebKit would write that cookie to its file as the process ends.
    pub fn restore(store: &str, tag: &str) {
        application(false);
        let store: Uuid = store.parse().expect("a store identifier");
        let port = serve(tag.to_owned());
        let origin = format!("http://127.0.0.1:{port}");
        let transport = webkit::start(config(store, &origin, false, None));
        let scenario = {
            let tag = tag.to_owned();
            std::thread::spawn(move || runtime().block_on(restored(transport, tag)))
        };
        while !scenario.is_finished() {
            spin(0.05);
        }
        let outcome = scenario.join();
        autoreleasepool(|_| webkit::shut_down());
        if outcome.is_err() {
            std::process::exit(1);
        }
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSApp: *mut objc2::runtime::AnyObject;
    }

    /// Runs where the app's sign-out does: before anything made the application object, which
    /// GPUI creates itself as its own subclass.
    pub fn remove(stores: &[String]) {
        let stores: Vec<Uuid> = stores
            .iter()
            .map(|store| store.parse().expect("a store identifier"))
            .collect();
        let failed = webkit::remove_data_stores(&stores, Duration::from_secs(20));
        let application_made = !unsafe { NSApp }.is_null();
        let vaults: Vec<TestVault> = stores.iter().map(TestVault::new).collect();
        let deleted = vaults.iter().try_for_each(|vault| {
            vault
                .entry()
                .and_then(|entry| match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(error) => Err(error),
                })
        });
        let gone = vaults.iter().all(|vault| matches!(vault.load(), Ok(None)));
        match (failed.as_slice(), application_made, deleted, gone) {
            ([], false, Ok(()), true) => {
                println!("data store and keychain item removed in a fresh process: ok")
            }
            (failed, application_made, deleted, gone) => {
                eprintln!(
                    "removal: failed {failed:?}, application made {application_made}, \
                     keychain {deleted:?}, gone {gone}"
                );
                std::process::exit(1);
            }
        }
    }

    fn application(show_window: bool) {
        let mtm = MainThreadMarker::new().expect("main thread");
        NSApplication::sharedApplication(mtm).setActivationPolicy(if show_window {
            NSApplicationActivationPolicy::Accessory
        } else {
            NSApplicationActivationPolicy::Prohibited
        });
    }

    fn config(store: Uuid, origin: &str, show_window: bool, park: Option<Duration>) -> HostConfig {
        HostConfig {
            data_store: store,
            apps: &App::ALL,
            window_title: "live test".into(),
            pages: Pages::Local(origin.to_owned()),
            load_start_pages: true,
            show_window,
            park,
            rules: Rules {
                allow_loopback_http: true,
            },
            vault: Arc::new(TestVault::new(&store)),
            open_external: Arc::new(|url| panic!("opened {url} outside the view")),
            login_hint: Arc::new(|| None),
            behind_mcas: false,
            remember_mcas: Arc::new(|_| {}),
            log: |line| println!("{line}"),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn child(arguments: &[&str]) -> bool {
        Command::new(std::env::current_exe().unwrap())
            .args(arguments)
            .status()
            .is_ok_and(|status| status.success())
    }

    /// One turn of the run loop, with the autorelease pool an app's event loop would drain.
    fn spin(seconds: f64) {
        let until = Instant::now() + Duration::from_secs_f64(seconds);
        loop {
            autoreleasepool(|_| {
                let next = NSDate::dateWithTimeIntervalSinceNow(seconds.min(0.05));
                unsafe {
                    NSRunLoop::currentRunLoop().runMode_beforeDate(NSDefaultRunLoopMode, &next)
                };
            });
            if Instant::now() >= until {
                return;
            }
        }
    }

    struct TestVault {
        entry: String,
    }

    impl TestVault {
        fn new(store: &Uuid) -> Self {
            TestVault {
                entry: webkit::vault_entry(store),
            }
        }

        fn entry(&self) -> keyring::Result<keyring::Entry> {
            keyring::Entry::new(KEYCHAIN_SERVICE, &self.entry)
        }
    }

    impl CookieVault for TestVault {
        fn load(&self) -> Result<Option<String>, String> {
            match self.entry().and_then(|entry| entry.get_password()) {
                Ok(cookies) => Ok(Some(cookies)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }

        fn save(&self, cookies: &str) -> Result<(), String> {
            self.entry()
                .and_then(|entry| entry.set_password(cookies))
                .map_err(|error| error.to_string())
        }
    }

    /// Reads WebKit's cookie file of the store every few milliseconds and remembers any secret
    /// it ever held.
    struct CookieFileWatch {
        path: PathBuf,
        stop: Arc<AtomicBool>,
        thread: std::thread::JoinHandle<(bool, Vec<String>)>,
    }

    impl CookieFileWatch {
        fn start(store: &Uuid, secrets: &[String]) -> Self {
            let path = cookie_file(store);
            let stop = Arc::new(AtomicBool::new(false));
            let (watched, stopped) = (path.clone(), stop.clone());
            let secrets = secrets.to_vec();
            let thread = std::thread::spawn(move || {
                let mut existed = false;
                let mut found = Vec::new();
                while !stopped.load(Ordering::SeqCst) {
                    if let Ok(bytes) = std::fs::read(&watched) {
                        existed = true;
                        let text = String::from_utf8_lossy(&bytes);
                        for secret in &secrets {
                            if text.contains(secret.as_str()) && !found.contains(secret) {
                                found.push(secret.clone());
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                (existed, found)
            });
            CookieFileWatch { path, stop, thread }
        }

        fn finish(self) -> bool {
            self.stop.store(true, Ordering::SeqCst);
            let (existed, found) = self.thread.join().unwrap_or((false, vec!["?".into()]));
            let store_folder = self.path.parent().and_then(|cookies| cookies.parent());
            if !store_folder.is_some_and(|folder| folder.is_dir()) {
                eprintln!("no WebKit store folder at {}", self.path.display());
                return false;
            }
            let file = match existed {
                true => "it was written, without them",
                false => "it was never written",
            };
            if found.is_empty() {
                println!(
                    "persistent cookies never on disk ({}; {file}): ok",
                    self.path.display()
                );
                true
            } else {
                eprintln!("the cookie file held {found:?}");
                false
            }
        }
    }

    /// Sets `name` in a store the host does not run, as a session cookie without `expires`.
    fn set_cookie(data: &WKWebsiteDataStore, name: &str, value: &str, expires: Option<f64>) {
        let text = |value: &str| -> Retained<AnyObject> { NSString::from_str(value).into() };
        let mut keys: Vec<&NSString> = unsafe {
            vec![
                NSHTTPCookieName,
                NSHTTPCookieValue,
                NSHTTPCookieDomain,
                NSHTTPCookiePath,
            ]
        };
        let mut values: Vec<Retained<AnyObject>> =
            vec![text(name), text(value), text("127.0.0.1"), text("/")];
        if let Some(seconds) = expires {
            keys.push(unsafe { NSHTTPCookieExpires });
            values.push(NSDate::dateWithTimeIntervalSinceNow(seconds).into());
        }
        let values: Vec<&AnyObject> = values.iter().map(|value| &**value).collect();
        let properties = NSDictionary::from_slices(&keys, &values);
        let cookie = unsafe { NSHTTPCookie::cookieWithProperties(&properties) }.unwrap();
        let set = Rc::new(Cell::new(false));
        let done = set.clone();
        let block = RcBlock::new(move || done.set(true));
        unsafe {
            data.httpCookieStore()
                .setCookie_completionHandler(&cookie, Some(&block))
        };
        let started = Instant::now();
        while !set.get() && started.elapsed() < WAIT {
            spin(0.05);
        }
    }

    fn data_store(store: &Uuid) -> Retained<WKWebsiteDataStore> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let id = NSUUID::from_string(&NSString::from_str(&store.to_string())).unwrap();
        unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&id, mtm) }
    }

    fn file_holds(store: &Uuid, secret: &str) -> bool {
        std::fs::read(cookie_file(store))
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(secret))
    }

    /// A store the host does not run keeps persistent cookies the way WebKit does by default.
    /// Its cookie file must show them; otherwise the watch above proves nothing. They stand for
    /// cookies a crash left there: `older_` also has a newer value in the keychain, `left_` none.
    fn control_cookies_reach_disk(store: &Uuid, tag: &str) -> bool {
        let data = data_store(store);
        let day = Some(86_400.);
        set_cookie(&data, &format!("older_{tag}"), &format!("O{tag}"), day);
        set_cookie(&data, &format!("left_{tag}"), &format!("L{tag}"), day);
        spin(COOKIE_FILE_SETTLE);
        drop(data);
        let written =
            file_holds(store, &format!("O{tag}")) && file_holds(store, &format!("L{tag}"));
        match written {
            true => println!("control: a store without the vault writes its cookies to disk: ok"),
            false => eprintln!(
                "control: no cookies in {}; the watch looks in the wrong place",
                cookie_file(store).display()
            ),
        }
        written
    }

    /// The host on a store whose cookie file holds persistent cookies, as one a crash left
    /// behind: the keychain's newer value wins, the cookie it lacks moves into it, and the file
    /// goes.
    fn swept_off_disk(store: &Uuid, origin: &str, tag: &str) -> bool {
        let vault = TestVault::new(store);
        let newer = json!({"cookies": [{
            "name": format!("older_{tag}"),
            "value": format!("N{tag}"),
            "domain": "127.0.0.1",
            "path": "/",
            "secure": false,
            "http_only": false,
            "same_site": null,
            "expires": unix_now() + 86_400. * 2.,
        }]});
        vault.save(&newer.to_string()).expect("a keychain item");
        let mut config = config(*store, origin, false, None);
        config.apps = &App::PERSONAL;
        config.load_start_pages = false;
        let transport = webkit::start(config);
        let started = Instant::now();
        let mut kept = String::new();
        while !kept.contains(&format!("L{tag}")) && started.elapsed() < WAIT {
            spin(0.1);
            kept = vault.load().ok().flatten().unwrap_or_default();
        }
        spin(COOKIE_FILE_SETTLE);
        autoreleasepool(|_| webkit::shut_down());
        drop(transport);
        let kept = vault.load().ok().flatten().unwrap_or_default();
        let outcome = (
            kept.contains(&format!("N{tag}")),
            kept.contains(&format!("O{tag}")),
            kept.contains(&format!("L{tag}")),
            file_holds(store, &format!("O{tag}")) || file_holds(store, &format!("L{tag}")),
        );
        match outcome {
            (true, false, true, false) => {
                println!(
                    "the keychain's value wins over the cookie file's, a cookie only on disk \
                     moves to the keychain, and the file goes: ok"
                );
                true
            }
            (newer, older, left, on_disk) => {
                eprintln!(
                    "sweep: keychain newer {newer}, older {older}, left {left}; still on disk \
                     {on_disk} ({})",
                    cookie_file(store).display()
                );
                false
            }
        }
    }

    /// A process without the host: a persistent cookie reaches the cookie file, then becomes a
    /// session cookie. While the store is open WebKit leaves the file as it is; then the process
    /// ends as `end` says.
    pub fn on_disk(store: &str, secret: &str, end: &str) {
        application(false);
        let store: Uuid = store.parse().expect("a store identifier");
        let data = data_store(&store);
        set_cookie(&data, "lingering", secret, Some(86_400.));
        let started = Instant::now();
        while !file_holds(&store, secret) && started.elapsed() < WAIT {
            spin(0.05);
        }
        set_cookie(&data, "lingering", secret, None);
        spin(COOKIE_FILE_SETTLE);
        if !file_holds(&store, secret) {
            eprintln!("the cookie file changed while the store was open");
            std::process::exit(1);
        }
        println!("while the store is open, a cookie made a session cookie stays in the file: ok");
        if end == "kill" {
            let _ = Command::new("/bin/kill")
                .args(["-9", &std::process::id().to_string()])
                .status();
            spin(WAIT.as_secs_f64());
            std::process::exit(1);
        }
    }

    fn rewritten_when_the_process_ends(store: &Uuid, tag: &str, end: &str) -> bool {
        let secret = format!("E{end}{tag}");
        let status = Command::new(std::env::current_exe().unwrap())
            .args([ON_DISK, &store.to_string(), &secret, end])
            .status();
        let ended_as_asked = status.is_ok_and(|status| match end {
            "kill" => status.signal() == Some(9),
            _ => status.success(),
        });
        let started = Instant::now();
        while file_holds(store, &secret) && started.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(50));
        }
        let left = file_holds(store, &secret);
        match (ended_as_asked, left) {
            (true, false) => {
                println!("the process ended ({end}) and WebKit wrote the file without it: ok");
                true
            }
            (ended, left) => {
                eprintln!(
                    "on-disk process ({end}): ended as asked {ended}, still in the file {left}"
                );
                false
            }
        }
    }

    fn cookie_file(store: &Uuid) -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        home.join("Library/WebKit")
            .join(name)
            .join("WebsiteDataStore")
            .join(store.to_string().to_uppercase())
            .join("Cookies/Cookies.binarycookies")
    }

    fn unix_now() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    }

    async fn scenario(
        transport: Arc<webkit::WebKitTransport>,
        origin: String,
        port: u16,
        tag: String,
        before: Vec<u32>,
        show_window: bool,
    ) {
        // The page parks only at the end. Asked before the host runs, it waits for it.
        transport.hold(App::Teams, true);
        transport.check().await.expect("host starts");
        let (tab, events) = open(&transport, true).await;
        let mut events = events.expect("events");
        let started = Instant::now();
        assert_eq!(evaluate(&tab, "location.pathname").await, json!("/app"));
        assert!(
            started.elapsed() >= FIRST_PAGE_DELAY / 2,
            "{:?}",
            started.elapsed()
        );
        println!("an evaluation before the first page waits for it: ok");
        wait_for_load(&tab).await;
        tokio::time::sleep(PARK_DELAY + Duration::from_secs(1)).await;
        assert_eq!(evaluate(&tab, "location.pathname").await, json!("/app"));
        println!("a hold asked for before the host ran keeps the page from parking: ok");

        call(&tab, "Page.enable", json!({})).await;
        call(&tab, "Runtime.enable", json!({})).await;
        call(&tab, "Runtime.addBinding", json!({"name": "__probe"})).await;
        let init = "window.__init = (window.__init || 0) + 1;";
        call(
            &tab,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": init}),
        )
        .await;

        let first = format!("{origin}/");
        call(&tab, "Page.navigate", json!({"url": first})).await;
        navigated(&mut events, &first).await;
        wait_for_load(&tab).await;
        println!("navigation event: ok");

        assert_eq!(evaluate(&tab, "window.__init").await, json!(1));
        assert_eq!(evaluate(&tab, "document.title").await, json!("probe"));
        println!("document-start script: ok");

        let agent = evaluate(&tab, "navigator.userAgent").await;
        let agent = agent.as_str().unwrap_or_default();
        assert!(
            agent.contains("(Macintosh;")
                && agent.contains(" Version/")
                && agent.ends_with(" Safari/605.1.15"),
            "{agent}"
        );
        println!("user agent: {agent}");

        assert_eq!(
            evaluate(
                &tab,
                "new Promise((done) => setTimeout(() => done({ a: [1, 'b'] }), 20));"
            )
            .await,
            json!({"a": [1, "b"]})
        );
        assert_eq!(evaluate(&tab, "undefined").await, Value::Null);
        let thrown = call(
            &tab,
            "Runtime.evaluate",
            json!({"expression": "(() => { throw new Error('boom') })()", "awaitPromise": true}),
        )
        .await;
        let description = thrown["exceptionDetails"]["exception"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(description.contains("boom"), "{thrown}");
        println!("evaluate (value, promise, undefined, exception): ok");

        // The view is hidden here, as while Teams runs. Throttled, a 10 ms interval runs about
        // once a second; with the hidden-page throttling off, over ten times as often.
        let timers = evaluate(
            &tab,
            "new Promise((done) => { let ticks = 0; const t = setInterval(() => ticks++, 10); \
             setTimeout(() => { clearInterval(t); done([ticks, document.visibilityState]); }, 2000); })",
        )
        .await;
        let ticks = timers[0].as_u64().unwrap_or_default();
        assert!(
            ticks >= 20,
            "a hidden page's timers are throttled: {timers}"
        );
        println!(
            "a hidden page's timers run ({ticks} ticks of 10 ms in 2 s, {}): ok",
            timers[1]
        );

        evaluate(&tab, "__probe('hello')").await;
        assert_eq!(binding(&mut events).await, "hello");
        println!("binding round trip: ok");

        let framed = format!("{origin}/frame");
        call(&tab, "Page.navigate", json!({"url": framed})).await;
        navigated(&mut events, &framed).await;
        wait_for_load(&tab).await;
        evaluate(
            &tab,
            "new Promise((done) => setTimeout(() => done(__probe('after-frame')), 300))",
        )
        .await;
        assert_eq!(
            binding(&mut events).await,
            "after-frame",
            "a binding call from a subframe must not reach the session"
        );
        assert_eq!(evaluate(&tab, "window.__init").await, json!(1));
        println!("subframe binding refused, script re-ran on the new document: ok");

        call(&tab, "Page.reload", json!({})).await;
        navigated(&mut events, &framed).await;
        println!("reload event: ok");

        let cookies = call(&tab, "Storage.getCookies", json!({})).await;
        let served = find_cookie(&cookies, "served").expect("the server's session cookie");
        assert_eq!(served["httpOnly"], json!(true), "{served}");
        assert_eq!(served["session"], json!(true), "{served}");
        let kept = find_cookie(&cookies, &format!("kept_{tag}")).expect("the persistent cookie");
        assert_eq!(kept["httpOnly"], json!(true), "{kept}");
        assert_eq!(kept["session"], json!(false), "{kept}");
        assert!(
            kept["expires"].as_f64().unwrap_or_default() > unix_now() + 86_400. * 80.,
            "{kept}"
        );
        println!("a persistent cookie from the server keeps its expiry: ok");
        let expires = unix_now() + 3600.;
        call(
            &tab,
            "Storage.setCookies",
            json!({"cookies": [{
                "name": format!("written_{tag}"),
                "value": format!("W{tag}"),
                "url": format!("{origin}/"),
                "httpOnly": true,
                "expires": expires,
            }]}),
        )
        .await;
        let cookies = call(&tab, "Storage.getCookies", json!({})).await;
        let written = find_cookie(&cookies, &format!("written_{tag}")).expect("the written one");
        assert_eq!(written["httpOnly"], json!(true), "{written}");
        assert_eq!(written["session"], json!(false), "{written}");
        assert_eq!(written["domain"], json!("127.0.0.1"), "{written}");
        let seen_by_page = evaluate(&tab, "document.cookie").await;
        assert!(
            !seen_by_page
                .as_str()
                .unwrap_or_default()
                .contains("written"),
            "an HttpOnly cookie is hidden from the page: {seen_by_page}"
        );
        let sent = evaluate(&tab, "fetch('/echo').then((answer) => answer.text())").await;
        let sent = sent.as_str().unwrap_or_default();
        assert!(
            sent.contains(&format!("written_{tag}=W{tag}"))
                && sent.contains(&format!("kept_{tag}=K{tag}"))
                && sent.contains("served=1"),
            "{sent}"
        );
        println!("cookies (get, set, HttpOnly, sent to the server): ok");

        // A burst of renewals of one cookie: the host looks once the store is quiet, and the
        // last value is the one the store and the keychain keep.
        evaluate(
            &tab,
            "(async () => { for (let n = 1; n <= 8; n++) { await fetch('/burst?n=' + n); \
             await new Promise((done) => setTimeout(done, 60)); } })()",
        )
        .await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let cookies = call(&tab, "Storage.getCookies", json!({})).await;
        let burst = find_cookie(&cookies, &format!("burst_{tag}")).expect("the burst cookie");
        assert_eq!(burst["value"], json!(format!("B{tag}-8")), "{burst}");
        assert_eq!(burst["session"], json!(false), "{burst}");
        println!("after a burst of renewals the last value is kept: ok");

        // Another origin is a sign-in page to the view: evaluations do not run there.
        let sign_in = format!("http://localhost:{port}/login");
        call(&tab, "Page.navigate", json!({"url": sign_in})).await;
        navigated(&mut events, &sign_in).await;
        let refused = tab
            .call(
                "Runtime.evaluate",
                json!({"expression": "document.title", "returnByValue": true}),
            )
            .await;
        assert!(matches!(refused, Err(Error::NoAppTab)), "{refused:?}");
        let opened = transport.open(App::Teams, false).await.unwrap();
        assert!(opened.is_none(), "no tab while the view is not on the app");
        println!("no evaluation and no new tab on a page that is not the app: ok");

        if show_window {
            let state = transport.state();
            let shown = tokio::time::timeout(WAIT, async {
                let mut state = state.clone();
                state.wait_for(|state| state.window_visible).await.is_ok()
            });
            assert!(shown.await.unwrap_or(false), "the sign-in window shows");
            println!("sign-in window shows for a sign-in page: ok");
        }

        let app = format!("{origin}/app");
        call(&tab, "Page.navigate", json!({"url": app})).await;
        navigated(&mut events, &app).await;
        wait_for_load(&tab).await;
        transport.hold(App::Teams, false);
        let park = format!("{origin}/robots.txt");
        navigated(&mut events, &park).await;
        println!("the idle app parked by itself: ok");
        tokio::time::sleep(Duration::from_secs(3)).await;
        report_memory(&before);

        let refused = tab
            .call("Network.enable", json!({}))
            .await
            .expect_err("untranslated methods are refused");
        println!("untranslated method refused: {refused}");
    }

    async fn restored(transport: Arc<webkit::WebKitTransport>, tag: String) {
        transport.check().await.expect("host starts");
        let (tab, _) = open(&transport, false).await;
        wait_for_load(&tab).await;
        let sent = evaluate(&tab, "fetch('/echo').then((answer) => answer.text())").await;
        let sent = sent.as_str().unwrap_or_default();
        assert!(
            sent.contains(&format!("kept_{tag}=K{tag}"))
                && sent.contains(&format!("written_{tag}=W{tag}")),
            "{sent}"
        );
        assert!(
            !sent.contains("served=1"),
            "a session cookie ends with the process: {sent}"
        );
        let cookies = call(&tab, "Storage.getCookies", json!({})).await;
        let kept = find_cookie(&cookies, &format!("kept_{tag}")).expect("the restored cookie");
        assert_eq!(kept["session"], json!(false), "{kept}");
        println!("a new process got the persistent cookies back from the keychain: ok");
    }

    /// The app's tab, once the view is on the app.
    async fn open(
        transport: &webkit::WebKitTransport,
        with_events: bool,
    ) -> (TabControl, Option<TabEvents>) {
        let started = Instant::now();
        loop {
            if let Some(opened) = transport.open(App::Teams, with_events).await.unwrap() {
                return opened;
            }
            assert!(started.elapsed() < WAIT, "no tab");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn call(tab: &TabControl, method: &str, params: Value) -> Value {
        tokio::time::timeout(WAIT, tab.call(method, params))
            .await
            .unwrap_or_else(|_| panic!("{method} timed out"))
            .unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    async fn evaluate(tab: &TabControl, expression: &str) -> Value {
        let answer = call(
            tab,
            "Runtime.evaluate",
            json!({"expression": expression, "awaitPromise": true, "returnByValue": true}),
        )
        .await;
        assert!(answer.get("exceptionDetails").is_none(), "{answer}");
        answer["result"]["value"].clone()
    }

    async fn wait_for_load(tab: &TabControl) {
        let started = Instant::now();
        while evaluate(tab, "document.readyState").await != json!("complete") {
            assert!(started.elapsed() < WAIT, "the page did not load");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn navigated(events: &mut TabEvents, url: &str) {
        let wait = async {
            while let Some(event) = events.recv().await {
                if event.method == "Page.frameNavigated"
                    && event.params["frame"]["parentId"].is_null()
                    && event.params["frame"]["url"] == url
                {
                    return;
                }
            }
            panic!("events ended");
        };
        tokio::time::timeout(WAIT, wait)
            .await
            .unwrap_or_else(|_| panic!("no navigation to {url}"));
    }

    async fn binding(events: &mut TabEvents) -> String {
        let wait = async {
            while let Some(event) = events.recv().await {
                if let Some(payload) = event.binding_payload("__probe") {
                    return payload.to_owned();
                }
            }
            panic!("events ended");
        };
        tokio::time::timeout(WAIT, wait)
            .await
            .expect("a binding call")
    }

    fn find_cookie(cookies: &Value, name: &str) -> Option<Value> {
        cookies["cookies"]
            .as_array()?
            .iter()
            .find(|cookie| cookie["name"] == name)
            .cloned()
    }

    fn web_content_processes() -> Vec<u32> {
        let listed = Command::new("pgrep").args(["-f", WEB_CONTENT]).output();
        listed
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(|line| line.trim().parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The page process WebKit started for the view, measured with `top` (its MEM column is the
    /// physical footprint Activity Monitor shows as Memory) and `ps` (resident size).
    fn report_memory(before: &[u32]) {
        let started: Vec<u32> = web_content_processes()
            .into_iter()
            .filter(|pid| !before.contains(pid))
            .collect();
        if started.is_empty() {
            println!("memory: no new {WEB_CONTENT} process found");
        }
        let output = |program: &str, arguments: &[&str]| {
            Command::new(program)
                .args(arguments)
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default()
        };
        for pid in started {
            let pid = pid.to_string();
            let rss = output("ps", &["-o", "rss=", "-p", &pid]);
            let top = output("top", &["-l", "1", "-pid", &pid, "-stats", "pid,mem"]);
            let footprint = top
                .lines()
                .last()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("?");
            println!(
                "memory of {WEB_CONTENT} {pid} on the park page: footprint {footprint}, rss {} KB",
                rss.trim()
            );
        }
    }

    /// A tiny HTTP server with the pages above. One request per connection.
    fn serve(tag: String) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let tag = tag.clone();
                std::thread::spawn(move || answer(stream, port, &tag));
            }
        });
        port
    }

    fn answer(mut stream: TcpStream, port: u16, tag: &str) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).is_err() {
            return;
        }
        let mut cookie = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("Cookie:") {
                cookie = value.trim().to_owned();
            }
        }
        let path = request_line.split_whitespace().nth(1).unwrap_or("/");
        let (kind, extra, body) = match path {
            "/app" => {
                std::thread::sleep(FIRST_PAGE_DELAY);
                (
                    "text/html",
                    format!("Set-Cookie: kept_{tag}=K{tag}; Max-Age=7776000; HttpOnly; Path=/\r\n"),
                    "<!doctype html><title>app</title><p>app</p>".to_owned(),
                )
            }
            "/" => (
                "text/html",
                "Set-Cookie: served=1; HttpOnly; Path=/\r\n".to_owned(),
                "<!doctype html><title>probe</title><p>hello</p>".to_owned(),
            ),
            "/frame" => (
                "text/html",
                String::new(),
                format!(
                    "<!doctype html><title>frame</title>\
                     <iframe src=\"http://localhost:{port}/inner\"></iframe>"
                ),
            ),
            "/inner" => (
                "text/html",
                String::new(),
                "<!doctype html><script>\
                 window.webkit.messageHandlers.__probe.postMessage('from-frame');\
                 </script>"
                    .to_owned(),
            ),
            "/login" => (
                "text/html",
                String::new(),
                "<!doctype html><title>sign in</title><p>sign in</p>".to_owned(),
            ),
            "/echo" => ("text/plain", String::new(), cookie),
            burst if burst.starts_with("/burst?n=") => (
                "text/plain",
                format!(
                    "Set-Cookie: burst_{tag}=B{tag}-{}; Max-Age=7776000; Path=/\r\n",
                    &burst["/burst?n=".len()..]
                ),
                String::new(),
            ),
            "/robots.txt" => (
                "text/plain",
                String::new(),
                "User-agent: *\nDisallow: /\n".to_owned(),
            ),
            _ => ("text/plain", String::new(), String::new()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
    }
}
