//! Against a real browser, headless, on a throwaway profile. No account is signed in: the
//! Teams start URL ends on Microsoft's sign-in page.
//! Run with `cargo test -p browser --test live_chrome -- --ignored --nocapture --test-threads=1`.

use std::time::Duration;

use browser::{Browser, Config, LoginState, Mode};

const TEST_PORT: u16 = 9444;

fn throwaway(directory: &tempfile::TempDir) -> Config {
    let mut config = Config::detect().unwrap().with_port(TEST_PORT);
    config.profile = directory.path().join("profile").display().to_string();
    config.mode_file = directory.path().join("profile.mode");
    config
}

#[tokio::test]
#[ignore = "starts a real browser with a throwaway profile; on a debugging port it uses 9444"]
async fn start_status_stop_on_a_separate_profile() {
    let directory = tempfile::tempdir().unwrap();
    let config = throwaway(&directory);
    let piped = config.debug_pipe();
    let browser = Browser::new(config);
    assert!(!browser.is_running().await, "port {TEST_PORT} is in use");

    let outcome = async {
        browser.ensure_running().await.unwrap();
        let status = browser.status().await.unwrap();
        assert!(status.running);
        assert_eq!(status.mode, Mode::Headless);
        assert!(!status.tabs.is_empty());
        tokio::time::sleep(Duration::from_secs(5)).await;
        let status = browser.status().await.unwrap();
        println!("login state after load: {:?}", status.login_state);
        assert_ne!(status.login_state, LoginState::Unknown);
        if piped {
            assert!(
                !listens_on(TEST_PORT),
                "a browser on a pipe opened the debugging port"
            );
        }
        browser.stop().await.unwrap();
        assert!(!browser.is_running().await);
    }
    .await;

    let _ = browser.stop().await;
    outcome
}

/// A browser left on the profile with an open debugging port, as a version before the pipe
/// started it, is stopped and replaced: the app neither joins it nor leaves its port open.
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "starts a real Chromium twice with a throwaway profile, once on port 9444"]
async fn a_browser_left_on_the_profile_with_a_port_is_replaced_by_one_on_a_pipe() {
    let directory = tempfile::tempdir().unwrap();
    let config = throwaway(&directory);
    assert!(config.debug_pipe(), "needs a Chromium browser");
    let executable = config.executable().unwrap();
    let mut left_over = std::process::Command::new(&executable)
        .args([
            &format!("--remote-debugging-port={TEST_PORT}"),
            &format!("--user-data-dir={}", config.profile),
            "--no-first-run",
            "--headless=new",
            "about:blank",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Reaped as soon as it exits, as launchd does for a browser the app left behind: a
    // process nobody waits for still counts as running.
    let pid = left_over.id().to_string();
    let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reaped = gone.clone();
    std::thread::spawn(move || {
        let _ = left_over.wait();
        reaped.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let gone = move || gone.load(std::sync::atomic::Ordering::SeqCst);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !listens_on(TEST_PORT) {
        assert!(
            std::time::Instant::now() < deadline,
            "the left-over browser did not open its port"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let browser = Browser::new(config);
    assert!(
        !browser.is_running().await,
        "a browser found by its port counts as running"
    );
    let outcome = async {
        browser.ensure_running().await.unwrap();
        assert!(browser.is_running().await);
        assert!(!listens_on(TEST_PORT), "the debugging port is still open");
        assert!(gone(), "the left-over browser still runs");
        assert!(browser.status().await.unwrap().running);
        browser.stop().await.unwrap();
    }
    .await;

    let _ = browser.stop().await;
    if !gone() {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .output();
    }
    outcome
}

fn listens_on(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &(std::net::Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(200),
    )
    .is_ok()
}
