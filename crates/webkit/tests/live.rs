//! Drives a real `WKWebView` against pages served from 127.0.0.1: the wait for the first page,
//! evaluation and its guard, a script at document start, a binding round trip, navigation
//! events, cookies including HttpOnly ones, the park, and the removal of data stores.
//!
//! The store is memory-only, and the session survives restarts as a sealed snapshot: further
//! processes get a rotating cookie the strict server still accepts, and MSAL-like local storage
//! of the app's origin and of a second origin, as behind the MCAS proxy, from the snapshot
//! alone, back before the first page loads. The MSAL key each origin's page made comes back too,
//! the second one's though it was a session cookie, so a value sealed with it still opens. A
//! tampered snapshot, one of another format version and one whose key is gone each start a
//! clean sign-in. Local storage is checked only once an hour, so the snapshots that carry the
//! cookie changes prove that the memory-only store reports them; a cookie that keeps changing
//! gets a snapshot every 5 seconds, not one per change. At start every persistent
//! store of the program goes, as earlier builds kept sessions in
//! them; one in use stays, and the start goes on. A sign-out removes what the app's sign-out
//! lists. At the end no file on disk holds any of the session's values, in UTF-8 or UTF-16:
//! the test's WebKit folder, the snapshot's folder, and every file under `~/Library` and the
//! user's temporary folders that changed during the run.
//!
//! The Keychain items use a service of their own and are deleted at the end. WebKit needs the
//! main thread, which libtest keeps for itself, so this test has its own `main`. It touches no
//! Microsoft page and opens no window unless `WEBKIT_LIVE_WINDOW` is set.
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
    if let [held, removed, other, ..] = after(macos::REMOVE_ALL).as_slice() {
        macos::remove_all(held, removed, other);
        return;
    }
    if let [store, ..] = after(macos::HOLD).as_slice() {
        macos::hold(store);
        return;
    }
    if let [tag, stores @ ..] = after(macos::LEGACY).as_slice() {
        macos::legacy(tag, stores);
        return;
    }
    if let [folder, store, port, tag, case, ..] = after(macos::RESTART).as_slice() {
        macos::restart(folder, store, port, tag, case);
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
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation::{
        NSArray, NSDate, NSDefaultRunLoopMode, NSDictionary, NSHTTPCookie, NSHTTPCookieDomain,
        NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieValue, NSPoint,
        NSRect, NSRunLoop, NSSize, NSString, NSUUID,
    };
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};
    use serde_json::{Value, json};
    use session::{App, Error, TabControl, TabEvents, Transport};
    use uuid::Uuid;
    use webkit::{HostConfig, KeySlot, Pages, Rules, SealedFile, SessionVault};

    const WAIT: Duration = Duration::from_secs(20);
    /// Set to also check that the sign-in window shows; it appears on screen for a few seconds.
    const SHOW_WINDOW: &str = "WEBKIT_LIVE_WINDOW";
    const WEB_CONTENT: &str = "com.apple.WebKit.WebContent";
    /// The Keychain service of this test only, never the app's.
    const KEYCHAIN_SERVICE: &str = "rusty-teams.webkit-live-test";
    const PARK_DELAY: Duration = Duration::from_secs(2);
    /// The server holds the first page of the run back this long, so the first calls come
    /// before it.
    const FIRST_PAGE_DELAY: Duration = Duration::from_millis(1500);
    /// Longer than the run, so no snapshot comes from the host's check of local storage: one
    /// that holds a cookie change comes from the store's report of it.
    const STORAGE_CHECK: Duration = Duration::from_secs(3600);
    /// How long a snapshot may take to show a change on disk: up to the host's 5 seconds after
    /// the snapshot before, then its read and write.
    const SNAPSHOT_SEEN: Duration = Duration::from_secs(10);
    /// Longer than the host's 5 seconds between snapshots and its wait for a quiet store, so a
    /// change is saved before a quit.
    const SNAPSHOT_SETTLE: Duration = Duration::from_millis(6500);
    /// A cookie that changes this often, as an MFA prompt's polls change one, for this long.
    const POLL_EVERY_MS: u32 = 250;
    const POLLS: u32 = 24;
    /// The most snapshots those changes may cause, 5 seconds apart, with room for slow polls.
    const POLL_SNAPSHOTS: usize = 3;
    /// WebKit writes a persistent store's cookie file about two seconds after a change.
    const COOKIE_FILE_SETTLE: f64 = 4.0;
    /// Larger changed files are counted and left out of the search for the session's values.
    const SEARCH_LIMIT: u64 = 512 * 1024 * 1024;
    /// Folders under `~/Library` the search leaves out: other apps' data that macOS guards with
    /// a permission prompt, and the folders of the app itself, whose data this test never uses.
    const NOT_SEARCHED: [&str; 20] = [
        "Containers",
        "Group Containers",
        "Daemon Containers",
        "Mail",
        "Messages",
        "Safari",
        "Calendars",
        "Reminders",
        "HomeKit",
        "Suggestions",
        "Biome",
        "IdentityServices",
        "Accounts",
        "Metadata/CoreSpotlight",
        "Application Support/com.apple.TCC",
        "Application Support/AddressBook",
        "Application Support/CallHistoryDB",
        "Application Support/Knowledge",
        "Application Support/rusty-teams-chrome",
        "WebKit/teams",
    ];
    /// A prefix of the app's data folders under `~/Library/Application Support`.
    const APP_DATA_PREFIX: &str = "RustyTeams";
    /// How each restart begins: from the snapshot, or from one that must not open.
    const RESTORED: &str = "restored";
    const TAMPERED: &str = "tampered";
    const NEXT_VERSION: &str = "next-version";
    const KEY_GONE: &str = "key-gone";

    pub const REMOVE: &str = "--remove-store";
    pub const REMOVE_ALL: &str = "--remove-all-stores";
    pub const HOLD: &str = "--hold-store";
    /// No store, in the arguments of [`REMOVE_ALL`].
    const NONE: &str = "-";
    pub const LEGACY: &str = "--legacy-stores";
    pub const RESTART: &str = "--restart";

    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn log_line(line: &str) {
        println!("{line}");
        LOG.lock().unwrap().push(line.to_owned());
    }

    fn logged(part: &str) -> Option<String> {
        LOG.lock()
            .unwrap()
            .iter()
            .find(|line| line.contains(part))
            .cloned()
    }

    pub fn run() {
        let since = SystemTime::now();
        let show_window = std::env::var_os(SHOW_WINDOW).is_some();
        application(show_window);
        let tag = Uuid::new_v4().simple().to_string()[..12].to_owned();
        let port = serve(tag.clone());
        let origin = format!("http://127.0.0.1:{port}");
        let folder = tempfile::Builder::new()
            .prefix("webkit-live-")
            .tempdir()
            .unwrap();
        let store = Uuid::new_v4();
        let mut passed = true;

        // A sign-out removes the stores of both contexts, used or not.
        assert!(
            webkit::remove_data_stores(&[Uuid::new_v4()], Duration::from_secs(10)).is_empty(),
            "a store that was never made counts as removed"
        );
        println!("removing a store that never existed: ok");

        // Persistent stores of earlier builds, under ids no build of today would make.
        let legacy = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let mut arguments = vec![LEGACY, tag.as_str()];
        let legacy_names: Vec<String> = legacy.iter().map(Uuid::to_string).collect();
        arguments.extend(legacy_names.iter().map(String::as_str));
        passed &= child(&arguments);
        // As at the app's start, in a fresh process: every store goes but the one this process
        // uses, which is emptied, and the start goes on. The third goes too, though another
        // process uses it, as an earlier build that still runs would.
        let holder = holding(&legacy[2]);
        passed &= child(&[
            REMOVE_ALL,
            &legacy_names[1],
            &legacy_names[0],
            &legacy_names[2],
        ]);
        release(holder);
        // As at a sign-out: the store goes at the start of a process that has no view yet.
        passed &= child(&[REMOVE, &legacy_names[1]]);
        // What every start pays once nothing is left, after it removes what the holder kept.
        passed &= child(&[REMOVE_ALL, NONE, NONE, NONE]);
        passed &= child(&[REMOVE_ALL, NONE, NONE, NONE]);
        passed &= no_store_left(&legacy);

        let before = web_content_processes();
        let config = config(folder.path(), store, &origin, show_window, Some(PARK_DELAY));
        let transport = webkit::start(config);
        let scenario = {
            let (origin, tag) = (origin.clone(), tag.clone());
            let saved = folder.path().to_path_buf();
            std::thread::spawn(move || {
                runtime().block_on(scenario(
                    transport,
                    origin,
                    port,
                    tag,
                    before,
                    show_window,
                    (saved, store),
                ))
            })
        };
        while !scenario.is_finished() {
            spin(0.05);
        }
        let outcome = scenario.join();
        autoreleasepool(|_| webkit::shut_down());
        passed &= outcome.is_ok();
        passed &= sealed_at_rest(folder.path(), &store);

        // New processes with the same snapshot and key, against the same server: the origins,
        // and so their local storage, are the same.
        for _ in 0..2 {
            passed &= restart_with(folder.path(), &store, port, &tag, RESTORED);
        }
        passed &= damaged_snapshots_sign_in_again(folder.path(), &store, port, &tag);

        let folders = [folder.path().to_path_buf()];
        passed &= nothing_on_disk(&tag, since, &folders);
        passed &= signed_out(folder.path(), &store);
        match passed {
            true => println!("live WebKit test passed"),
            false => std::process::exit(1),
        }
    }

    /// The snapshot the run saved: in the data folder, sealed, readable by its owner alone.
    fn sealed_at_rest(folder: &Path, store: &Uuid) -> bool {
        let saved = logged("webkit: session snapshot saved,");
        let path = folder.join(webkit::snapshot_file(store));
        let bytes = std::fs::read(&path).unwrap_or_default();
        let mode = std::fs::metadata(&path)
            .map(|metadata| metadata.permissions().mode() & 0o777)
            .unwrap_or_default();
        match (saved, bytes.starts_with(b"RTWKSNAP"), mode) {
            (Some(saved), true, 0o600) => {
                println!("the session is in a sealed file of mode 600 ({saved}): ok");
                true
            }
            (saved, sealed, mode) => {
                eprintln!("snapshot: saved {saved:?}, sealed {sealed}, mode {mode:o}");
                false
            }
        }
    }

    fn no_store_left(stores: &[Uuid]) -> bool {
        let left: Vec<&Uuid> = stores
            .iter()
            .filter(|store| store_folder(store).exists())
            .collect();
        match left.as_slice() {
            [] => {
                println!("no store of an earlier build is left on disk: ok");
                true
            }
            left => {
                eprintln!("stores of an earlier build still on disk: {left:?}");
                false
            }
        }
    }

    /// A tampered snapshot, one of another format version and one whose key is gone: each
    /// process starts signed out and does not crash. Each gets a copy of the snapshot.
    fn damaged_snapshots_sign_in_again(folder: &Path, store: &Uuid, port: u16, tag: &str) -> bool {
        let name = webkit::snapshot_file(store);
        let sealed = std::fs::read(folder.join(&name)).expect("the snapshot");
        let mut passed = true;
        for case in [TAMPERED, NEXT_VERSION, KEY_GONE] {
            let copy = tempfile::Builder::new()
                .prefix("webkit-live-")
                .tempdir()
                .unwrap();
            let mut bytes = sealed.clone();
            match case {
                TAMPERED => {
                    let last = bytes.len() - 20;
                    bytes[last] ^= 0x01;
                }
                NEXT_VERSION => bytes[8] += 1,
                _ => {
                    let slot = TestSlot::new(webkit::snapshot_key_entry(store));
                    slot.delete().expect("the key removed");
                }
            }
            std::fs::write(copy.path().join(&name), &bytes).unwrap();
            passed &= restart_with(copy.path(), store, port, tag, case);
        }
        passed
    }

    /// What the app's sign-out removes, from the list it uses: the snapshot, a write of it that
    /// did not finish, its key and an earlier build's cookie item go, and nothing opens again.
    fn signed_out(folder: &Path, store: &Uuid) -> bool {
        let partial = folder.join(format!("{}.partial", webkit::snapshot_file(store)));
        std::fs::write(&partial, b"a write that did not finish").unwrap();
        let legacy_item = TestSlot::new(webkit::legacy_vault_entry(store));
        legacy_item
            .save("an earlier build's cookies")
            .expect("a Keychain item");
        let items = webkit::session_items(&[*store], folder);
        let mut failed: Vec<String> = items
            .secrets
            .iter()
            .filter_map(|entry| TestSlot::new(entry.clone()).delete().err())
            .collect();
        for file in &items.files {
            match std::fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => failed.push(format!("{}: {error}", file.display())),
            }
        }
        failed.extend(
            webkit::remove_data_stores(&[*store], Duration::from_secs(10))
                .into_iter()
                .map(|(store, error)| format!("{store}: {error}")),
        );
        let loaded = sealed(folder, store).load();
        let key = TestSlot::new(webkit::snapshot_key_entry(store)).load();
        let left = std::fs::read_dir(folder).map_or(0, Iterator::count);
        match (failed.as_slice(), loaded, key, legacy_item.load(), left) {
            ([], Ok(None), Ok(None), Ok(None), 0) => {
                println!(
                    "a sign-out removes the snapshot, its partial file, its key and an earlier \
                     build's item: ok"
                );
                true
            }
            (failed, loaded, key, legacy, left) => {
                eprintln!(
                    "sign-out: failed {failed:?}, snapshot {:?}, key {key:?}, earlier item \
                     {legacy:?}, files {left}",
                    loaded.map(|found| found.map(|bytes| bytes.len()))
                );
                false
            }
        }
    }

    fn restart_with(folder: &Path, store: &Uuid, port: u16, tag: &str, case: &str) -> bool {
        child(&[
            RESTART,
            &folder.display().to_string(),
            &store.to_string(),
            &port.to_string(),
            tag,
            case,
        ])
    }

    /// A new process with the snapshot in `folder`, against the first process's server.
    pub fn restart(folder: &str, store: &str, port: &str, tag: &str, case: &str) {
        application(false);
        let store: Uuid = store.parse().expect("a store identifier");
        let port: u16 = port.parse().expect("a port");
        let origin = format!("http://127.0.0.1:{port}");
        http_get(port, FIRST_LOAD_RESET);
        let transport = webkit::start(config(Path::new(folder), store, &origin, false, None));
        let scenario = {
            let (tag, case) = (tag.to_owned(), case.to_owned());
            std::thread::spawn(move || runtime().block_on(restarted(transport, port, tag, case)))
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
        let on_disk = stores.iter().any(|store| store_folder(store).exists());
        match (failed.as_slice(), application_made, on_disk) {
            ([], false, false) => {
                println!("an earlier build's store removed in a fresh process: ok")
            }
            (failed, application_made, on_disk) => {
                eprintln!(
                    "removal: failed {failed:?}, application made {application_made}, \
                     still on disk {on_disk}"
                );
                std::process::exit(1);
            }
        }
    }

    /// Runs where the app removes the stores of earlier builds, at start before the application
    /// object exists. `held` is in use by a web view of this process: it must stay, emptied.
    /// `removed` must go, and so must `other`, which another process uses.
    pub fn remove_all(held: &str, removed: &str, other: &str) {
        let store = |id: &str| (id != NONE).then(|| id.parse::<Uuid>().expect("a store"));
        let (held, removed, other) = (store(held), store(removed), store(other));
        let in_use = held.map(|store| in_use(&store));
        if let Some((data, _)) = &in_use {
            let before = cookie_names(data).unwrap_or_default();
            assert!(before.contains(&"in_use".to_owned()), "{before:?}");
        }
        let started = Instant::now();
        let found = webkit::remove_all_data_stores(WAIT)
            .expect("the stores listed")
            .expect("macOS 14 or later");
        println!(
            "removing every store of the program at start: {} removed, {} not removed, in {} ms",
            found.removed.len(),
            found.refused.len(),
            started.elapsed().as_millis()
        );
        let refused = |store: &Uuid| {
            found
                .refused
                .iter()
                .find(|(id, _)| id == store)
                .map(|(_, error)| error.clone())
        };
        let mut passed = true;
        if let Some(store) = removed {
            passed &= found.removed.contains(&store) && !store_folder(&store).exists();
        }
        if let (Some(store), Some((data, _))) = (held, &in_use) {
            let reason = refused(&store);
            let left = cookie_names(data);
            passed &= reason.is_some()
                && store_folder(&store).exists()
                && left.as_ref().is_some_and(Vec::is_empty);
            println!(
                "a store a web view of this process uses stays ({reason:?}), emptied (cookies \
                 left: {left:?}), and the start goes on"
            );
        }
        if let Some(store) = other {
            let gone = found.removed.contains(&store) && !store_folder(&store).exists();
            passed &= gone;
            println!(
                "a store another process uses is removed all the same: {gone} ({:?})",
                refused(&store)
            );
        }
        if held.is_none() {
            passed &= found.refused.is_empty();
        }
        if !passed {
            eprintln!("removal at start: {found:?}");
            std::process::exit(1);
        }
    }

    /// The names of the cookies in `data`, as WebKit answers; `None` without an answer.
    fn cookie_names(data: &WKWebsiteDataStore) -> Option<Vec<String>> {
        let answer: Rc<Cell<Option<Vec<String>>>> = Rc::default();
        let slot = answer.clone();
        let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
            let names = unsafe { cookies.as_ref() }
                .iter()
                .map(|cookie| cookie.name().to_string())
                .collect();
            slot.set(Some(names));
        });
        unsafe { data.httpCookieStore().getAllCookies(&block) };
        let started = Instant::now();
        loop {
            if let Some(names) = answer.take() {
                return Some(names);
            }
            if started.elapsed() > WAIT {
                return None;
            }
            spin(0.05);
        }
    }

    /// A web view on the store `store`, which keeps it in use while it lives.
    fn in_use(store: &Uuid) -> (Retained<WKWebsiteDataStore>, Retained<WKWebView>) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let data = data_store(store);
        set_cookie(&data, "in_use", "1", Some(86_400.));
        let configuration = unsafe { WKWebViewConfiguration::new(mtm) };
        unsafe { configuration.setWebsiteDataStore(&data) };
        let view = unsafe {
            WKWebView::initWithFrame_configuration(
                mtm.alloc(),
                NSRect::new(NSPoint::new(0., 0.), NSSize::new(100., 100.)),
                &configuration,
            )
        };
        unsafe { view.loadHTMLString_baseURL(&NSString::from_str("<p>in use</p>"), None) };
        spin(1.0);
        (data, view)
    }

    /// Another process with a web view on `store`, as an earlier build that still runs. It
    /// holds the store until [`release`].
    fn holding(store: &Uuid) -> Child {
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args([HOLD, &store.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("a holder");
        let mut ready = String::new();
        let _ = BufReader::new(holder.stdout.take().unwrap()).read_line(&mut ready);
        assert_eq!(ready.trim(), "holding", "the holder did not start");
        holder
    }

    fn release(mut holder: Child) {
        drop(holder.stdin.take());
        let _ = holder.wait();
    }

    pub fn hold(store: &str) {
        application(false);
        let store: Uuid = store.parse().expect("a store identifier");
        let _in_use = in_use(&store);
        println!("holding");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
    }

    /// Persistent stores as an earlier build kept them, each with a cookie in its cookie file.
    pub fn legacy(tag: &str, stores: &[String]) {
        application(false);
        let stores: Vec<Uuid> = stores
            .iter()
            .map(|store| store.parse().expect("a store identifier"))
            .collect();
        let value = format!("L{tag}");
        let opened: Vec<_> = stores.iter().map(data_store).collect();
        for data in &opened {
            set_cookie(data, &format!("legacy_{tag}"), &value, Some(86_400.));
        }
        let started = Instant::now();
        while !stores.iter().all(|store| file_holds(store, &value)) && started.elapsed() < WAIT {
            spin(0.1);
        }
        spin(COOKIE_FILE_SETTLE);
        if !stores.iter().all(|store| file_holds(store, &value)) {
            eprintln!("the earlier build's stores did not write their cookies");
            std::process::exit(1);
        }
        println!("two persistent stores of an earlier build, with a cookie on disk: ok");
    }

    fn application(show_window: bool) {
        let mtm = MainThreadMarker::new().expect("main thread");
        NSApplication::sharedApplication(mtm).setActivationPolicy(if show_window {
            NSApplicationActivationPolicy::Accessory
        } else {
            NSApplicationActivationPolicy::Prohibited
        });
    }

    fn sealed(folder: &Path, store: &Uuid) -> SealedFile {
        SealedFile::new(
            folder.join(webkit::snapshot_file(store)),
            Arc::new(TestSlot::new(webkit::snapshot_key_entry(store))),
        )
    }

    fn config(
        folder: &Path,
        store: Uuid,
        origin: &str,
        show_window: bool,
        park: Option<Duration>,
    ) -> HostConfig {
        HostConfig {
            vault: Arc::new(sealed(folder, &store)),
            storage_check: STORAGE_CHECK,
            apps: &App::ALL,
            window_title: "live test".into(),
            pages: Pages::Local(origin.to_owned()),
            load_start_pages: true,
            show_window,
            park,
            rules: Rules {
                allow_loopback_http: true,
            },
            open_external: Arc::new(|url| panic!("opened {url} outside the view")),
            login_hint: Arc::new(|| None),
            behind_mcas: false,
            remember_mcas: Arc::new(|_| {}),
            log: log_line,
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

    /// A Keychain item of the test's own service.
    struct TestSlot {
        entry: String,
    }

    impl TestSlot {
        fn new(entry: String) -> Self {
            TestSlot { entry }
        }

        fn item(&self) -> keyring::Result<keyring::Entry> {
            keyring::Entry::new(KEYCHAIN_SERVICE, &self.entry)
        }

        fn delete(&self) -> Result<(), String> {
            match self.item().and_then(|item| item.delete_credential()) {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        }
    }

    impl KeySlot for TestSlot {
        fn load(&self) -> Result<Option<String>, String> {
            match self.item().and_then(|item| item.get_password()) {
                Ok(key) => Ok(Some(key)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }

        fn save(&self, key: &str) -> Result<(), String> {
            self.item()
                .and_then(|item| item.set_password(key))
                .map_err(|error| error.to_string())
        }
    }

    /// Sets `name` in a store the host does not run.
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

    /// The value of the cookie `name` in the saved snapshot, read as the next start reads it,
    /// once it is `expected` or after [`SNAPSHOT_SEEN`].
    async fn saved_cookie(saved: &(PathBuf, Uuid), name: &str, expected: &str) -> Option<String> {
        let started = Instant::now();
        loop {
            let value = sealed(&saved.0, &saved.1)
                .load()
                .ok()
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|snapshot| {
                    let cookie = snapshot["cookies"]
                        .as_array()?
                        .iter()
                        .find(|cookie| cookie["name"] == name)?
                        .clone();
                    cookie["value"].as_str().map(str::to_owned)
                });
            if value.as_deref() == Some(expected) || started.elapsed() > SNAPSHOT_SEEN {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn data_store(store: &Uuid) -> Retained<WKWebsiteDataStore> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let id = NSUUID::from_string(&NSString::from_str(&store.to_string())).unwrap();
        unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&id, mtm) }
    }

    fn file_holds(store: &Uuid, secret: &str) -> bool {
        std::fs::read(store_folder(store).join("Cookies/Cookies.binarycookies"))
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(secret))
    }

    fn home() -> PathBuf {
        std::env::var_os("HOME").map(PathBuf::from).unwrap()
    }

    /// WebKit's folder of this test program, named after it.
    fn webkit_folder() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        home().join("Library/WebKit").join(name)
    }

    fn store_folder(store: &Uuid) -> PathBuf {
        webkit_folder()
            .join("WebsiteDataStore")
            .join(store.to_string().to_uppercase())
    }

    fn unix_now() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    }

    /// No file holds the run's tag, which every cookie value, every local storage value and
    /// the server's pages carry, in UTF-8 or in the UTF-16 WebKit keeps local storage in. The
    /// test's WebKit folder and `folders` are searched whole; `~/Library` and the user's
    /// temporary folders for files changed since `since`. Two control files hold the tag, one
    /// in each encoding, in the first of `folders` and in `~/Library/Caches`: the search must
    /// find them, and nothing else.
    fn nothing_on_disk(tag: &str, since: SystemTime, folders: &[PathBuf]) -> bool {
        let library = home().join("Library");
        let marker = Uuid::new_v4().simple().to_string();
        let controls = [
            (
                folders[0].join("control-utf16"),
                format!("x{tag}x")
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            ),
            (
                library
                    .join("Caches")
                    .join(format!("webkit-live-control-{marker}")),
                format!("x{tag}x").into_bytes(),
            ),
        ];
        for (path, bytes) in &controls {
            std::fs::write(path, bytes).expect("a control file");
        }
        let mut search = Search {
            needles: vec![
                tag.as_bytes().to_vec(),
                tag.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            ],
            skipped: NOT_SEARCHED.iter().map(|path| library.join(path)).collect(),
            app_support: library.join("Application Support"),
            hits: Vec::new(),
            searched: 0,
            too_large: 0,
        };
        let started = Instant::now();
        search.walk(&webkit_folder(), None);
        for folder in folders {
            search.walk(folder, None);
        }
        search.walk(&library, Some(since));
        for name in ["DARWIN_USER_CACHE_DIR", "DARWIN_USER_TEMP_DIR"] {
            let folder = Command::new("getconf")
                .arg(name)
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap_or_default();
            if !folder.is_empty() {
                search.walk(Path::new(&folder), Some(since));
            }
        }
        for (path, _) in &controls {
            let _ = std::fs::remove_file(path);
        }
        search.hits.sort();
        search.hits.dedup();
        println!(
            "searched {} files in {} s ({} larger than {} MB left out)",
            search.searched,
            started.elapsed().as_secs(),
            search.too_large,
            SEARCH_LIMIT / 1024 / 1024
        );
        let found = controls
            .iter()
            .all(|(control, _)| search.hits.contains(control));
        search
            .hits
            .retain(|hit| !controls.iter().any(|(control, _)| control == hit));
        match (found, search.hits.is_empty()) {
            (true, true) => {
                println!(
                    "no file on disk holds a value of the session, in UTF-8 or UTF-16, and the \
                     search found both control files: ok"
                );
                true
            }
            (found, _) => {
                if !found {
                    eprintln!("the search missed a control file");
                }
                for hit in &search.hits {
                    eprintln!("a value of the session is on disk in {}", hit.display());
                }
                false
            }
        }
    }

    struct Search {
        needles: Vec<Vec<u8>>,
        skipped: Vec<PathBuf>,
        app_support: PathBuf,
        hits: Vec<PathBuf>,
        searched: usize,
        too_large: usize,
    }

    impl Search {
        /// Every file under `folder`, or those changed since `since`. Links are not followed.
        fn walk(&mut self, folder: &Path, since: Option<SystemTime>) {
            if self.skipped.iter().any(|skipped| skipped == folder)
                || (folder.parent() == Some(self.app_support.as_path())
                    && folder
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(APP_DATA_PREFIX)))
            {
                return;
            }
            let Ok(entries) = std::fs::read_dir(folder) else {
                return;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    self.walk(&path, since);
                    continue;
                }
                if !kind.is_file() {
                    continue;
                }
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if since
                    .is_some_and(|since| metadata.modified().is_ok_and(|modified| modified < since))
                {
                    continue;
                }
                if metadata.len() > SEARCH_LIMIT {
                    self.too_large += 1;
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                self.searched += 1;
                if self.needles.iter().any(|needle| {
                    bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_slice())
                }) {
                    self.hits.push(path);
                }
            }
        }
    }

    async fn scenario(
        transport: Arc<webkit::WebKitTransport>,
        origin: String,
        port: u16,
        tag: String,
        before: Vec<u32>,
        show_window: bool,
        saved: (PathBuf, Uuid),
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
        let sent = evaluate(&tab, ECHO).await;
        let sent = sent.as_str().unwrap_or_default();
        assert!(
            sent.contains(&format!("written_{tag}=W{tag}"))
                && sent.contains(&format!("kept_{tag}=K{tag}"))
                && sent.contains("served=1"),
            "the cookies sent to the server"
        );
        println!("cookies (get, set, HttpOnly, sent to the server): ok");

        // A cookie the server replaces on every use, as Microsoft rotates its session: it
        // accepts only the newest value.
        for _ in 0..3 {
            assert_eq!(evaluate(&tab, ROTATE).await, json!("rotated"));
        }
        assert_eq!(evaluate(&tab, CHECK).await, json!("accepted"));
        println!("a rotating cookie the strict server accepts: ok");
        // Nothing else takes a snapshot here: no sign-in, no MSAL cache yet, no park, and the
        // storage check waits an hour.
        let newest = format!("R{tag}-3");
        let rotating = saved_cookie(&saved, &format!("rotating_{tag}"), &newest).await;
        assert_eq!(rotating.as_deref(), Some(newest.as_str()));
        println!(
            "the memory-only store reports its cookie changes: the snapshot holds the newest \
             rotation: ok"
        );
        // MSAL's cache as Teams keeps it after "Keep me signed in": plain tokens.
        evaluate(&tab, &msal_cache(&tag)).await;
        println!("MSAL-like tokens in the app origin's local storage: ok");

        // A cookie that keeps changing gets snapshots a gap apart, not one per change.
        let saves = || {
            LOG.lock()
                .unwrap()
                .iter()
                .filter(|line| line.starts_with("webkit: session snapshot saved"))
                .count()
        };
        let (saved_before, started) = (saves(), Instant::now());
        evaluate(
            &tab,
            &format!(
                "(async () => {{ for (let n = 1; n <= {POLLS}; n++) {{ \
                 await fetch('/burst?n=' + n); \
                 await new Promise((done) => setTimeout(done, {POLL_EVERY_MS})); }} }})()"
            ),
        )
        .await;
        let during = saves() - saved_before;
        assert!(during <= POLL_SNAPSHOTS, "{during} snapshots");
        println!(
            "{POLLS} changes of a cookie in {} ms, snapshots saved meanwhile: {during}: ok",
            started.elapsed().as_millis()
        );

        // A burst of renewals of one cookie: the snapshot waits until the store is quiet, and
        // the saved one holds the last value.
        evaluate(
            &tab,
            "(async () => { for (let n = 1; n <= 8; n++) { await fetch('/burst?n=' + n); \
             await new Promise((done) => setTimeout(done, 60)); } })()",
        )
        .await;
        let last = format!("B{tag}-8");
        let burst = saved_cookie(&saved, &format!("burst_{tag}"), &last).await;
        assert_eq!(burst.as_deref(), Some(last.as_str()));
        println!("after a burst of renewals the snapshot holds the last value: ok");

        // MSAL's cache key on the app's origin, a session cookie as MSAL.js sets it, made
        // lasting through the session's own calls, as the app does once its page works.
        evaluate(
            &tab,
            &format!("{SET_MSAL_KEY}({{id: 'A{tag}', key: 'KA{tag}'}})"),
        )
        .await;
        let cookies = call(&tab, "Storage.getCookies", json!({})).await;
        let lasting = session::msal_key::persisted_key_cookies(&cookies, unix_now() as u64)
            .expect("the app origin's key cookie");
        call(&tab, "Storage.setCookies", lasting).await;

        // Another origin is a sign-in page to the view: evaluations do not run there. Its own
        // script keeps a value in its local storage, as Teams does behind the MCAS proxy, and
        // makes a new MSAL key, a session cookie of that origin, that seals a value there.
        let sign_in = format!("http://localhost:{port}/login");
        call(&tab, "Page.navigate", json!({"url": sign_in})).await;
        navigated(&mut events, &sign_in).await;
        let started = Instant::now();
        while logged("webkit: MSAL key cookie on localhost made lasting").is_none() {
            assert!(
                started.elapsed() < SNAPSHOT_SEEN,
                "the second origin's MSAL key was not made lasting"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!("the MSAL key the second origin made is lasting in the next snapshot: ok");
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

    /// The cookies of the run's first request for the app page and the local storage its page
    /// saw, on two lines, once both are known; read once.
    const FIRST_LOAD: &str = "/first-load";
    const FIRST_LOAD_RESET: &str = "/first-load?reset";
    const ECHO: &str = "fetch('/echo').then((answer) => answer.text())";
    const ROTATE: &str = "fetch('/rotate').then((answer) => answer.text())";
    const CHECK: &str = "fetch('/check').then((answer) => answer.text())";
    /// The refresh token's entry in the MSAL-like cache.
    const REFRESH_TOKEN_KEY: &str = "home.tenant-login.windows.net-refreshtoken-client----";
    /// Sets the page's MSAL key as MSAL.js does: a session cookie of the page's own host.
    const SET_MSAL_KEY: &str = "((key) => { document.cookie = 'msal.cache.encryption=' + \
                                encodeURIComponent(JSON.stringify(key)) + '; path=/'; })";
    /// The `key` of the page's MSAL key cookie, or null.
    const MSAL_KEY_OF_PAGE: &str = "(() => { const pair = document.cookie.split('; ').find(\
                                    (pair) => pair.startsWith('msal.cache.encryption=')); \
                                    return pair ? JSON.parse(decodeURIComponent(\
                                    pair.slice(pair.indexOf('=') + 1))).key : null; })()";

    /// An MSAL-like cache with plain tokens of each kind and one sealed entry. The names and
    /// values are made up.
    fn msal_cache(tag: &str) -> String {
        let entries = json!({
            "msal.token.keys.client": {"refreshToken": [REFRESH_TOKEN_KEY]},
            REFRESH_TOKEN_KEY: {"credentialType": "RefreshToken", "clientId": "client", "secret": format!("S{tag}")},
            "home.tenant-login.windows.net-accesstoken-client-tenant-scope--": {"credentialType": "AccessToken", "secret": format!("A{tag}")},
            "home.tenant-login.windows.net-idtoken-client-tenant---": {"credentialType": "IdToken", "secret": format!("I{tag}")},
            "msal.sealed": {"id": "sealed", "nonce": "nonce", "data": format!("D{tag}")},
        });
        format!(
            "Object.entries({entries}).forEach(([key, value]) => \
             localStorage.setItem(key, JSON.stringify(value)))"
        )
    }

    /// A restart: from the snapshot, the server still accepts the session and both origins have
    /// their local storage back; from one that must not open, the view starts signed out.
    async fn restarted(
        transport: Arc<webkit::WebKitTransport>,
        port: u16,
        tag: String,
        case: String,
    ) {
        transport.check().await.expect("host starts");
        let (tab, events) = open(&transport, true).await;
        let mut events = events.expect("events");
        wait_for_load(&tab).await;
        let restored = case == RESTORED;
        let refresh_token =
            format!("JSON.parse(localStorage.getItem('{REFRESH_TOKEN_KEY}'))?.secret ?? null");
        // What the first page had as it loaded: the request's cookies and its local storage.
        let started = Instant::now();
        let first_load = loop {
            let report = http_get(port, FIRST_LOAD);
            if let Some((cookies, storage)) = report.split_once('\n') {
                break (cookies.to_owned(), storage.to_owned());
            }
            assert!(started.elapsed() < WAIT, "the first page did not report");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let written = format!("written_{tag}=W{tag}");
        if restored {
            assert!(
                first_load.0.contains(&written),
                "{case}: the first request's cookies"
            );
            assert_eq!(
                first_load.1,
                format!("S{tag}"),
                "{case}: the first page's storage"
            );
            println!(
                "the first page loaded with the cookies and local storage of the snapshot: ok"
            );
            assert!(logged("webkit: session restored,").is_some(), "restored");
            assert_eq!(evaluate(&tab, CHECK).await, json!("accepted"));
            let sent = evaluate(&tab, ECHO).await;
            let sent = sent.as_str().unwrap_or_default();
            assert!(
                sent.contains(&format!("kept_{tag}=K{tag}"))
                    && sent.contains(&format!("written_{tag}=W{tag}"))
                    && sent.contains(&format!("burst_{tag}=B{tag}-8")),
                "the persistent cookies are back"
            );
            assert!(
                !sent.contains("served=1"),
                "a session cookie ends with the process"
            );
            assert_eq!(
                evaluate(&tab, &refresh_token).await,
                json!(format!("S{tag}"))
            );
            assert_eq!(
                evaluate(&tab, MSAL_KEY_OF_PAGE).await,
                json!(format!("KA{tag}")),
                "the app origin's MSAL key"
            );
            println!(
                "after a restart the strict server accepts the rotated cookie, and the app \
                 origin's local storage and MSAL key are back: ok"
            );
            let started = Instant::now();
            let counted = loop {
                if let Some(line) = logged("webkit: MSAL credentials in local storage") {
                    break line;
                }
                assert!(started.elapsed() < WAIT, "no MSAL count");
                tokio::time::sleep(Duration::from_millis(100)).await;
            };
            assert!(
                counted.ends_with("plain 1 access, 1 refresh, 1 id; 1 sealed"),
                "{counted}"
            );
            println!("the MSAL count sees the plain tokens: ok");
            // The session moves on; the next restart must get the newest value.
            assert_eq!(evaluate(&tab, ROTATE).await, json!("rotated"));
            assert_eq!(evaluate(&tab, CHECK).await, json!("accepted"));
        } else {
            assert!(
                !first_load.0.contains(&written),
                "{case}: the first request's cookies"
            );
            assert_eq!(first_load.1, "none", "{case}: the first page's storage");
            let discarded = logged("cannot be opened, so the view signs in again");
            assert!(discarded.is_some(), "{case}: the snapshot is not used");
            assert!(logged("webkit: session restored,").is_none(), "{case}");
            assert_eq!(evaluate(&tab, CHECK).await, json!("rejected"));
            assert_eq!(evaluate(&tab, &refresh_token).await, Value::Null);
            assert_eq!(evaluate(&tab, MSAL_KEY_OF_PAGE).await, Value::Null);
        }
        // The second origin, as behind the MCAS proxy: its page reports its local storage.
        let report = format!("http://localhost:{port}/report");
        call(&tab, "Page.navigate", json!({"url": report})).await;
        navigated(&mut events, &report).await;
        let started = Instant::now();
        let seen = loop {
            let seen = http_get(port, "/seen");
            if !seen.is_empty() {
                break seen;
            }
            assert!(started.elapsed() < WAIT, "the second origin did not report");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        if restored {
            assert_eq!(
                seen,
                format!("M{tag}.V{tag}"),
                "the second origin's local storage, and its value sealed with the MSAL key it \
                 made as a session cookie"
            );
            println!(
                "the second origin's local storage and MSAL key are back, and the value sealed \
                 with that key opens: ok"
            );
        } else {
            assert_eq!(
                seen, "none.none",
                "{case}: the second origin's local storage"
            );
            println!("{case}: a clean sign-in, no crash: ok");
        }
        tokio::time::sleep(SNAPSHOT_SETTLE).await;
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

    /// What the server keeps between requests: the rotating cookie's newest value, and what
    /// the second origin last reported.
    #[derive(Default)]
    struct Server {
        rotation: u32,
        first_page_served: bool,
        seen: Option<String>,
        app_cookies: Option<String>,
        app_storage: Option<String>,
    }

    /// A tiny HTTP server with the pages above. One request per connection.
    fn serve(tag: String) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(Server::default()));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (tag, state) = (tag.clone(), state.clone());
                std::thread::spawn(move || answer(stream, port, &tag, &state));
            }
        });
        port
    }

    /// The body of a plain GET, as a process without a view asks.
    fn http_get(port: u16, path: &str) -> String {
        let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
            return String::new();
        };
        let _ = write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        );
        let mut text = String::new();
        let _ = stream.read_to_string(&mut text);
        text.split_once("\r\n\r\n")
            .map(|(_, body)| body.to_owned())
            .unwrap_or_default()
    }

    fn answer(mut stream: TcpStream, port: u16, tag: &str, state: &Mutex<Server>) {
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
        let holds_newest = |rotation: u32| {
            rotation > 0
                && cookie
                    .split("; ")
                    .any(|pair| pair == format!("rotating_{tag}=R{tag}-{rotation}"))
        };
        let (kind, extra, body) = match path {
            "/app" => {
                let first = {
                    let mut state = state.lock().unwrap();
                    state.app_cookies.get_or_insert_with(|| cookie.clone());
                    !std::mem::replace(&mut state.first_page_served, true)
                };
                if first {
                    std::thread::sleep(FIRST_PAGE_DELAY);
                }
                (
                    "text/html",
                    format!("Set-Cookie: kept_{tag}=K{tag}; Max-Age=7776000; HttpOnly; Path=/\r\n"),
                    format!(
                        "<!doctype html><title>app</title><p>app</p><script>\
                         fetch('/loaded?storage=' + encodeURIComponent(\
                         JSON.parse(localStorage.getItem('{REFRESH_TOKEN_KEY}'))?.secret \
                         ?? 'none'));</script>"
                    ),
                )
            }
            loaded if loaded.starts_with("/loaded?storage=") => {
                let storage = loaded["/loaded?storage=".len()..].to_owned();
                state.lock().unwrap().app_storage.get_or_insert(storage);
                ("text/plain", String::new(), String::new())
            }
            FIRST_LOAD => {
                let mut state = state.lock().unwrap();
                let body = match (&state.app_cookies, &state.app_storage) {
                    (Some(cookies), Some(storage)) => format!("{cookies}\n{storage}"),
                    _ => String::new(),
                };
                if !body.is_empty() {
                    state.app_cookies = None;
                    state.app_storage = None;
                }
                ("text/plain", String::new(), body)
            }
            FIRST_LOAD_RESET => {
                let mut state = state.lock().unwrap();
                state.app_cookies = None;
                state.app_storage = None;
                ("text/plain", String::new(), String::new())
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
            // A new MSAL key of this origin seals a value with a stand-in for MSAL's cipher.
            "/login" => (
                "text/html",
                String::new(),
                format!(
                    "<!doctype html><title>sign in</title><p>sign in</p><script>\
                     localStorage.setItem('mcas_{tag}', 'M{tag}');\
                     const key = Array.from(crypto.getRandomValues(new Uint8Array(16)));\
                     {SET_MSAL_KEY}({{id: 'B{tag}', key}});\
                     localStorage.setItem('sealed_{tag}', JSON.stringify(Array.from('V{tag}', \
                     (letter, n) => letter.charCodeAt(0) ^ key[n % key.length])));\
                     </script>"
                ),
            ),
            // Reports this origin's value, and the sealed one as its MSAL key opens it.
            "/report" => (
                "text/html",
                String::new(),
                format!(
                    "<!doctype html><title>report</title><script>\
                     const key = {MSAL_KEY_OF_PAGE};\
                     const sealed = JSON.parse(localStorage.getItem('sealed_{tag}') || '[]');\
                     const opened = key ? String.fromCharCode(...sealed.map(\
                     (byte, n) => byte ^ key[n % key.length])) : '';\
                     fetch('/report?seen=' + encodeURIComponent(\
                     (localStorage.getItem('mcas_{tag}') || 'none') + '.' + (opened || 'none')));\
                     </script>"
                ),
            ),
            reported if reported.starts_with("/report?seen=") => {
                let seen = reported["/report?seen=".len()..].to_owned();
                state.lock().unwrap().seen = Some(seen);
                ("text/plain", String::new(), String::new())
            }
            "/seen" => (
                "text/plain",
                String::new(),
                state.lock().unwrap().seen.take().unwrap_or_default(),
            ),
            "/rotate" => {
                let mut state = state.lock().unwrap();
                if state.rotation == 0 || holds_newest(state.rotation) {
                    state.rotation += 1;
                    (
                        "text/plain",
                        format!(
                            "Set-Cookie: rotating_{tag}=R{tag}-{}; Max-Age=7776000; HttpOnly; \
                             Path=/\r\n",
                            state.rotation
                        ),
                        "rotated".to_owned(),
                    )
                } else {
                    ("text/plain", String::new(), "rejected".to_owned())
                }
            }
            "/check" => {
                let rotation = state.lock().unwrap().rotation;
                let verdict = if holds_newest(rotation) {
                    "accepted"
                } else {
                    "rejected"
                };
                ("text/plain", String::new(), verdict.to_owned())
            }
            "/echo" => ("text/plain", String::new(), cookie.clone()),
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
