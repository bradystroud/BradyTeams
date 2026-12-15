//! Drives a real `WKWebView` against a page served from 127.0.0.1: evaluation, a script at
//! document start, a binding round trip, navigation events, cookies including HttpOnly ones,
//! and the removal of the data store. WebKit needs the main thread, which libtest keeps for
//! itself, so this test has its own `main`. It touches no Microsoft page and opens no window
//! unless `WEBKIT_LIVE_WINDOW` is set.
//!
//! Run with `cargo test -p webkit --test live -- --ignored`.

#[cfg(target_os = "macos")]
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    if let Some(store) = arguments
        .iter()
        .skip_while(|arg| *arg != macos::REMOVE)
        .nth(1)
    {
        macos::remove(store);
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
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use objc2::MainThreadMarker;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSRunLoop};
    use serde_json::{Value, json};
    use session::{App, TabControl, TabEvents, Transport};
    use uuid::Uuid;
    use webkit::{HostConfig, Rules};

    const WAIT: Duration = Duration::from_secs(20);
    /// Set to also check that the sign-in window shows; it appears on screen for a few seconds.
    const SHOW_WINDOW: &str = "WEBKIT_LIVE_WINDOW";
    const WEB_CONTENT: &str = "com.apple.WebKit.WebContent";

    pub fn run() {
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        let show_window = std::env::var_os(SHOW_WINDOW).is_some();
        app.setActivationPolicy(if show_window {
            NSApplicationActivationPolicy::Accessory
        } else {
            NSApplicationActivationPolicy::Prohibited
        });

        let port = serve();
        let origin = format!("http://127.0.0.1:{port}");
        let store = Uuid::new_v4();
        // A sign-out removes the stores of both contexts, used or not.
        webkit::remove_data_stores(&[Uuid::new_v4()], Duration::from_secs(10))
            .expect("a store that was never made counts as removed");
        println!("removing a store that never existed: ok");
        let before = web_content_processes();
        let transport = webkit::start(HostConfig {
            data_store: store,
            apps: &App::ALL,
            window_title: "live test".into(),
            load_start_pages: false,
            show_window,
            park: false,
            rules: Rules {
                allow_loopback_http: true,
            },
            trusted_origin: |origin| origin.starts_with("http://127.0.0.1:"),
            open_external: Arc::new(|url| panic!("opened {url} outside the view")),
            login_hint: Arc::new(|| None),
            log: |line| println!("{line}"),
        });

        let scenario = std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(scenario(transport, origin, before, show_window))
        });
        while !scenario.is_finished() {
            spin(0.05);
        }
        let outcome = scenario.join();

        autoreleasepool(|_| webkit::shut_down());
        // As at a sign-out, the store goes at the start of a process that has no view yet:
        // WebKit keeps a store in use while its cached page processes live.
        let removed = Command::new(std::env::current_exe().unwrap())
            .args([REMOVE, &store.to_string()])
            .status()
            .is_ok_and(|status| status.success());
        match (outcome.is_ok(), removed) {
            (true, true) => println!("live WebKit test passed"),
            _ => std::process::exit(1),
        }
    }

    pub const REMOVE: &str = "--remove-store";

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSApp: *mut objc2::runtime::AnyObject;
    }

    /// Runs where the app's sign-out does: before anything made the application object, which
    /// GPUI creates itself as its own subclass.
    pub fn remove(store: &str) {
        let store: Uuid = store.parse().expect("a store identifier");
        let removed = webkit::remove_data_stores(&[store], Duration::from_secs(20));
        let application_made = !unsafe { NSApp }.is_null();
        match removed {
            Ok(()) if !application_made => {
                println!("data store removed in a fresh process, no NSApplication made: ok")
            }
            Ok(()) => {
                eprintln!("removing the data store made the NSApplication");
                std::process::exit(1);
            }
            Err(error) => {
                eprintln!("data store removal: {error}");
                std::process::exit(1);
            }
        }
    }

    /// One turn of the run loop, with the autorelease pool an app's event loop would drain.
    fn spin(seconds: f64) {
        autoreleasepool(|_| {
            let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
            unsafe { NSRunLoop::currentRunLoop().runMode_beforeDate(NSDefaultRunLoopMode, &until) };
        });
    }

    async fn scenario(
        transport: Arc<webkit::WebKitTransport>,
        origin: String,
        before: Vec<u32>,
        show_window: bool,
    ) {
        transport.check().await.expect("host starts");
        let (tab, events) = transport
            .open(App::Teams, true)
            .await
            .unwrap()
            .expect("a tab");
        let mut events = events.expect("events");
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
        let served = find_cookie(&cookies, "served").expect("the server's cookie");
        assert_eq!(served["httpOnly"], json!(true), "{served}");
        assert_eq!(served["session"], json!(true), "{served}");
        let expires = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 3600.;
        call(
            &tab,
            "Storage.setCookies",
            json!({"cookies": [{
                "name": "written",
                "value": "v1",
                "url": format!("{origin}/"),
                "httpOnly": true,
                "expires": expires,
            }]}),
        )
        .await;
        let cookies = call(&tab, "Storage.getCookies", json!({})).await;
        let written = find_cookie(&cookies, "written").expect("the written cookie");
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
            sent.contains("written=v1") && sent.contains("served=1"),
            "{sent}"
        );
        println!("cookies (get, set, HttpOnly, sent to the server): ok");

        if show_window {
            // The test pages are not Teams, so to the view they are a sign-in that needs the user.
            let state = transport.state();
            let shown = tokio::time::timeout(WAIT, async {
                let mut state = state.clone();
                state.wait_for(|state| state.window_visible).await.is_ok()
            });
            assert!(shown.await.unwrap_or(false), "the sign-in window shows");
            println!("sign-in window shows for a page that is not Teams: ok");
        }

        let park = format!("{origin}/robots.txt");
        call(&tab, "Page.navigate", json!({"url": park})).await;
        navigated(&mut events, &park).await;
        wait_for_load(&tab).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        report_memory(&before);

        let refused = tab
            .call("Network.enable", json!({}))
            .await
            .expect_err("untranslated methods are refused");
        println!("untranslated method refused: {refused}");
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
    fn serve() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || answer(stream, port));
            }
        });
        port
    }

    fn answer(mut stream: TcpStream, port: u16) {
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
            "/" => (
                "text/html",
                "Set-Cookie: served=1; HttpOnly; Path=/\r\n",
                "<!doctype html><title>probe</title><p>hello</p>".to_owned(),
            ),
            "/frame" => (
                "text/html",
                "",
                format!(
                    "<!doctype html><title>frame</title>\
                     <iframe src=\"http://localhost:{port}/inner\"></iframe>"
                ),
            ),
            "/inner" => (
                "text/html",
                "",
                "<!doctype html><script>\
                 window.webkit.messageHandlers.__probe.postMessage('from-frame');\
                 </script>"
                    .to_owned(),
            ),
            "/echo" => ("text/plain", "", cookie),
            "/robots.txt" => ("text/plain", "", "User-agent: *\nDisallow: /\n".to_owned()),
            _ => ("text/plain", "", String::new()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
    }
}
