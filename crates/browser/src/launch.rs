use std::net::{Ipv4Addr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;

use crate::config::{Config, Engine, Platform};
use crate::error::BrowserError;

#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub headless: bool,
    pub start_urls: Vec<String>,
}

/// A Chromium started with its DevTools on a pipe pair instead of a debugging port.
pub struct PipedBrowser {
    /// What the browser writes.
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    /// What the browser reads. The browser quits when this end closes.
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// Turns true once the browser process is gone.
    pub exited: watch::Receiver<bool>,
}

pub trait Launcher: Send + Sync {
    fn spawn(&self, request: &LaunchRequest) -> Result<(), BrowserError>;
    fn kill_listener(&self, port: u16) -> Result<(), BrowserError>;

    /// Starts a Chromium that takes DevTools commands from this process only: it opens no
    /// debugging port. Called on the runtime.
    fn spawn_piped(&self, _request: &LaunchRequest) -> Result<PipedBrowser, BrowserError> {
        Err(BrowserError::Cdp(
            "a browser on a DevTools pipe cannot be started here".into(),
        ))
    }

    /// Stops every browser still running on this profile and returns once they are gone.
    fn stop_profile_browsers(&self) -> Result<(), BrowserError> {
        Ok(())
    }

    /// Lets the browser on `port` quit cleanly and returns once it is gone.
    fn terminate_listener(&self, port: u16) -> Result<(), BrowserError> {
        self.kill_listener(port)
    }

    /// The PID of the browser on `port`, when this launcher can signal it by PID.
    fn browser_pid(&self, _port: u16) -> Option<String> {
        None
    }

    /// Gives `pid` until `term_at` to quit by itself, then SIGTERM, and waits until `give_up`.
    fn stop_pid(
        &self,
        _pid: &str,
        _term_at: std::time::Instant,
        _give_up: std::time::Instant,
    ) -> Result<(), BrowserError> {
        Ok(())
    }

    /// Who listens on `port`; `None` when that cannot be told.
    fn runs_own_profile(&self, _port: u16) -> Option<Owner> {
        None
    }

    /// Whether `pid` still runs as this user, told without starting a program. `false` when
    /// that cannot be told, which makes the caller check the port's owner again.
    fn alive(&self, _pid: u32) -> bool {
        false
    }
}

/// The program listening on the debugging port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Another user's program or a browser of another profile.
    Other,
    /// The browser of this profile, as process `pid`.
    This { pid: u32 },
}

const LISTEN_PROBE: Duration = Duration::from_millis(200);

/// Of `candidates`, the port where this profile's browser already runs, else the first one
/// nothing listens on. A port held by another user or profile is never chosen; one whose
/// owner cannot be told is taken as this profile's.
pub fn own_port(launcher: &dyn Launcher, candidates: &[u16]) -> Option<u16> {
    candidates
        .iter()
        .copied()
        .find(|port| listening(*port) && launcher.runs_own_profile(*port) != Some(Owner::Other))
        .or_else(|| candidates.iter().copied().find(|port| !listening(*port)))
}

/// [`own_port`] of `candidates`, but this profile's browser already running on a `fallbacks`
/// port wins, and when every candidate is held by another profile the first free fallback is
/// taken. A fallback port is adopted only when its listener is known to run this profile.
pub fn own_port_with_fallbacks(
    launcher: &dyn Launcher,
    candidates: &[u16],
    fallbacks: &[u16],
) -> Option<u16> {
    fallbacks
        .iter()
        .copied()
        .find(|port| {
            listening(*port) && matches!(launcher.runs_own_profile(*port), Some(Owner::This { .. }))
        })
        .or_else(|| own_port(launcher, candidates))
        .or_else(|| fallbacks.iter().copied().find(|port| !listening(*port)))
}

pub(crate) fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), LISTEN_PROBE).is_ok()
}

/// [`listening`] without blocking a runtime thread.
pub(crate) async fn answers(port: u16) -> bool {
    let connect = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    matches!(tokio::time::timeout(LISTEN_PROBE, connect).await, Ok(Ok(_)))
}

pub struct ArgumentSpec<'a> {
    /// DevTools on the pipe the browser inherits; `port` is then unused.
    pub pipe: bool,
    pub port: u16,
    pub profile: &'a str,
    pub headless: bool,
    pub user_agent: &'a str,
    pub start_urls: &'a [String],
}

const HEADLESS_MEMORY_FLAGS: [&str; 10] = [
    "--disable-features=Translate,MediaRouter,OptimizationHints,WebUIOmniboxPopup,WebUIOmniboxAimPopup",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-component-extensions-with-background-pages",
    "--disable-default-apps",
    "--disable-sync",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-extensions",
    "--disable-gpu",
];

pub fn chrome_arguments(spec: &ArgumentSpec) -> Vec<String> {
    let debugging = if spec.pipe {
        "--remote-debugging-pipe".to_owned()
    } else {
        format!("--remote-debugging-port={}", spec.port)
    };
    let mut arguments = vec![
        debugging,
        format!("--user-data-dir={}", spec.profile),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
    ];
    if spec.headless {
        arguments.extend([
            "--headless=new".into(),
            format!("--user-agent={}", spec.user_agent),
            "--window-size=1400,1000".into(),
        ]);
        arguments.extend(HEADLESS_MEMORY_FLAGS.iter().map(|flag| (*flag).to_owned()));
    }
    arguments.extend(spec.start_urls.iter().cloned());
    arguments
}

/// Firefox keeps its own user agent: headless Firefox does not mark itself, so Microsoft accepts it.
pub fn firefox_arguments(spec: &ArgumentSpec) -> Vec<String> {
    let mut arguments = vec![
        format!("--remote-debugging-port={}", spec.port),
        "--profile".into(),
        spec.profile.into(),
        "--no-remote".into(),
    ];
    if spec.headless {
        arguments.extend(["--headless".into(), "--window-size=1400,1000".into()]);
    }
    arguments.extend(spec.start_urls.iter().cloned());
    arguments
}

/// Prefs for the app's own Firefox profile: no first-run pages, no restored tabs, no quit prompts,
/// no Safe Mode, and no shutdown clearing.
const FIREFOX_PREFS: &str = r#"user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.warnOnQuit", false);
user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
// A browser the app stopped hard counts as a startup crash; Safe Mode would hang a headless start.
user_pref("toolkit.startup.max_resumed_crashes", -1);
user_pref("zen.welcome-screen.seen", true);
// The profile is the app's session store: Teams keeps its MSAL token cache in localStorage and
// the cache key in a cookie. LibreWolf and other hardened Firefox builds clear cookies and site
// storage on shutdown by default, which throws that cache away and asks for sign-in on every run.
user_pref("privacy.sanitize.sanitizeOnShutdown", false);
user_pref("privacy.clearOnShutdown_v2.cookiesAndStorage", false);
user_pref("privacy.clearOnShutdown.cookies", false);
user_pref("privacy.clearOnShutdown.offlineApps", false);
"#;

fn write_firefox_prefs(profile: &str) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.create(profile)?;
        // Tighten profiles created by earlier versions too.
        if let Err(error) =
            std::fs::set_permissions(profile, std::fs::Permissions::from_mode(0o700))
        {
            log::warn!("could not restrict Firefox profile permissions: {error}");
        }
    }
    #[cfg(not(unix))]
    builder.create(profile)?;
    std::fs::write(Path::new(profile).join("user.js"), FIREFOX_PREFS)
}

pub fn user_agent(platform: Platform, major: u32) -> String {
    let system = match platform {
        Platform::Linux => "X11; Linux x86_64",
        Platform::Macos => "Macintosh; Intel Mac OS X 10_15_7",
        Platform::Windows | Platform::Wsl => "Windows NT 10.0; Win64; x64",
    };
    format!(
        "Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    )
}

pub(crate) fn major_from_directory_names<'a>(names: impl Iterator<Item = &'a str>) -> Option<u32> {
    names
        .filter_map(|name| {
            let parts: Vec<&str> = name.split('.').collect();
            let numeric = parts.len() == 4 && parts.iter().all(|part| part.parse::<u32>().is_ok());
            numeric.then(|| parts[0].parse::<u32>().ok())?
        })
        .max()
}

/// The Chromium major from `--version`. Forks print their own version first, as in
/// "Helium 0.21.3.1 (Chromium 157.0.8103.78)", so the highest major wins.
pub(crate) fn major_from_version_output(output: &str) -> Option<u32> {
    output
        .split(|character: char| character.is_whitespace() || character == '(' || character == ')')
        .filter(|word| word.contains('.'))
        .filter_map(|word| word.split('.').next()?.parse::<u32>().ok())
        .max()
}

const FALLBACK_MAJOR: u32 = 150;

/// Marker directory used by `app_base::linux_fonts::hide_system_color_emoji`.
/// Only that app-generated conf must be cleared for Chrome; a user-provided
/// `FONTCONFIG_FILE` / `FONTCONFIG_PATH` stays inherited.
const APP_EMOJI_FONTCONFIG_MARKER: &str = "fontconfig-emoji";

fn is_app_emoji_fontconfig(value: &std::ffi::OsStr) -> bool {
    std::path::Path::new(value)
        .components()
        .any(|component| component.as_os_str() == APP_EMOJI_FONTCONFIG_MARKER)
}

fn strip_app_fontconfig(command: &mut Command) {
    for key in app_fontconfig_keys(|key| std::env::var_os(key)) {
        command.env_remove(key);
    }
}

fn app_fontconfig_keys(lookup: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<&'static str> {
    ["FONTCONFIG_FILE", "FONTCONFIG_PATH"]
        .into_iter()
        .filter(|key| lookup(key).is_some_and(|value| is_app_emoji_fontconfig(&value)))
        .collect()
}

fn chrome_major(platform: Platform, executable: &Path) -> u32 {
    let detected = match platform {
        Platform::Linux | Platform::Macos => {
            let mut command = crate::host::command(executable);
            strip_app_fontconfig(&mut command);
            command.arg("--version").output().ok().and_then(|output| {
                major_from_version_output(&String::from_utf8_lossy(&output.stdout))
            })
        }
        Platform::Windows | Platform::Wsl => executable
            .parent()
            .and_then(|parent| std::fs::read_dir(parent).ok())
            .and_then(|entries| {
                let names: Vec<String> = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                major_from_directory_names(names.iter().map(String::as_str))
            }),
    };
    detected.unwrap_or(FALLBACK_MAJOR)
}

pub struct SystemLauncher {
    config: Config,
}

impl SystemLauncher {
    pub fn new(config: Config) -> SystemLauncher {
        SystemLauncher { config }
    }
}

impl SystemLauncher {
    /// The browser's command line, not yet started. `pipe` is for Chromium only.
    fn command(&self, request: &LaunchRequest, pipe: bool) -> Result<Command, BrowserError> {
        let executable = self.config.executable()?;
        let arguments = match self.config.engine {
            Engine::Chromium => {
                let agent = user_agent(
                    self.config.platform,
                    chrome_major(self.config.platform, &executable),
                );
                chrome_arguments(&ArgumentSpec {
                    pipe,
                    port: self.config.port,
                    profile: &self.config.profile,
                    headless: request.headless,
                    user_agent: &agent,
                    start_urls: &request.start_urls,
                })
            }
            Engine::Firefox => {
                write_firefox_prefs(&self.config.profile)?;
                firefox_arguments(&ArgumentSpec {
                    pipe: false,
                    port: self.config.port,
                    profile: &self.config.profile,
                    headless: request.headless,
                    user_agent: "",
                    start_urls: &request.start_urls,
                })
            }
        };
        let mut command = crate::host::command(&executable);
        strip_app_fontconfig(&mut command);
        command
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if self.config.platform == Platform::Wsl {
            command.current_dir("/mnt/c");
        }
        detach(&mut command);
        Ok(command)
    }
}

/// Next to the profile folder: the file an app process locks while it drives that profile.
#[cfg(unix)]
const PROFILE_CLAIM_SUFFIX: &str = ".claim";
/// A process that just quit (restart, sign-out) may hold its claim a moment longer.
#[cfg(unix)]
const PROFILE_CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(unix)]
const PROFILE_CLAIM_POLL: std::time::Duration = std::time::Duration::from_millis(100);
/// The profiles this process has claimed, with the locked files. Kept until the process
/// exits: the lock is the claim.
#[cfg(unix)]
static PROFILE_CLAIMS: std::sync::Mutex<Vec<(String, std::fs::File)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(unix)]
impl SystemLauncher {
    /// Takes the profile for this process. A browser on a DevTools pipe is never shared:
    /// every app process stops the browsers it finds on the profile and starts its own, so
    /// two processes on one profile would end each other's browser for as long as both run.
    /// The second one gets an error instead.
    fn claim_profile(&self) -> Result<(), BrowserError> {
        use std::os::fd::AsRawFd as _;

        let path = format!("{}{PROFILE_CLAIM_SUFFIX}", self.config.profile);
        let mut claims = PROFILE_CLAIMS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if claims.iter().any(|(claimed, _)| *claimed == path) {
            return Ok(());
        }
        if let Some(parent) = std::path::Path::new(&path).parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let give_up = std::time::Instant::now() + PROFILE_CLAIM_WAIT;
        // SAFETY: `file` is open for the whole call; flock only takes its descriptor.
        while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() != std::io::ErrorKind::WouldBlock {
                return Err(error.into());
            }
            if std::time::Instant::now() >= give_up {
                return Err(BrowserError::Launch(std::io::Error::other(
                    "another running instance of the app uses this sign-in browser profile",
                )));
            }
            std::thread::sleep(PROFILE_CLAIM_POLL);
        }
        claims.push((path, file));
        Ok(())
    }
}

impl Launcher for SystemLauncher {
    fn spawn(&self, request: &LaunchRequest) -> Result<(), BrowserError> {
        let mut child = self.command(request, false)?.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    #[cfg(unix)]
    fn spawn_piped(&self, request: &LaunchRequest) -> Result<PipedBrowser, BrowserError> {
        self.claim_profile()?;
        let mut command = self.command(request, true)?;
        // macOS has no pipe2: a pipe end is inheritable for a moment after it is made. Two
        // browsers started at once could each take the other's ends and keep it alive.
        let one_at_a_time = debug_pipe::SPAWNING.lock();
        let pipes = debug_pipe::Pipes::new()?;
        pipes.hand_to(&mut command);
        let mut child = command.spawn()?;
        let (gone, exited) = watch::channel(false);
        std::thread::spawn(move || {
            let _ = child.wait();
            gone.send_replace(true);
        });
        let (reader, writer) = pipes.into_app_ends()?;
        drop(one_at_a_time);
        Ok(PipedBrowser {
            reader: Box::new(reader),
            writer: Box::new(writer),
            exited,
        })
    }

    fn stop_profile_browsers(&self) -> Result<(), BrowserError> {
        #[cfg(unix)]
        self.claim_profile()?;
        crate::process::stop_profile_browsers(self.config.platform, &self.config.profile)
    }

    fn kill_listener(&self, port: u16) -> Result<(), BrowserError> {
        crate::process::kill_listener(self.config.platform, port)
    }

    fn terminate_listener(&self, port: u16) -> Result<(), BrowserError> {
        crate::process::terminate_listener(self.config.platform, port)
    }

    fn browser_pid(&self, port: u16) -> Option<String> {
        crate::process::browser_pid(self.config.platform, port)
    }

    fn stop_pid(
        &self,
        pid: &str,
        term_at: std::time::Instant,
        give_up: std::time::Instant,
    ) -> Result<(), BrowserError> {
        crate::process::stop_pid(self.config.platform, pid, term_at, give_up)
    }

    fn alive(&self, pid: u32) -> bool {
        crate::process::alive(pid)
    }

    fn runs_own_profile(&self, port: u16) -> Option<Owner> {
        crate::process::listener_runs_profile(
            self.config.platform,
            port,
            self.config.engine,
            &self.config.profile,
        )
    }
}

#[cfg(unix)]
mod debug_pipe {
    //! The two pipes of `--remote-debugging-pipe`: Chromium reads commands on file descriptor
    //! 3 and writes answers on 4.

    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use tokio::net::unix::pipe::{Receiver, Sender};

    const BROWSER_READS: i32 = 3;
    const BROWSER_WRITES: i32 = 4;

    pub(super) struct Pipes {
        app_reads: OwnedFd,
        app_writes: OwnedFd,
        browser_reads: OwnedFd,
        browser_writes: OwnedFd,
    }

    /// A copy of `descriptor` numbered above the two the browser reads and writes on, so
    /// moving one of them into place in the child cannot overwrite the other. Closes on exec.
    fn clear_of_targets(descriptor: OwnedFd) -> io::Result<OwnedFd> {
        // SAFETY: `descriptor` is open; F_DUPFD_CLOEXEC only makes a new descriptor for it.
        let copy = unsafe {
            libc::fcntl(
                descriptor.as_raw_fd(),
                libc::F_DUPFD_CLOEXEC,
                BROWSER_WRITES + 1,
            )
        };
        if copy < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `copy` was just made and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(copy) })
    }

    /// Held while a browser's pipe ends exist outside close-on-exec.
    pub(super) static SPAWNING: SpawnTurn = SpawnTurn(std::sync::Mutex::new(()));

    pub(super) struct SpawnTurn(std::sync::Mutex<()>);

    impl SpawnTurn {
        pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
            self.0.lock().unwrap_or_else(|error| error.into_inner())
        }
    }

    impl Pipes {
        /// Every end closes on exec, so no other child of the app inherits one.
        pub(super) fn new() -> io::Result<Pipes> {
            let (browser_reads, app_writes) = io::pipe()?;
            let (app_reads, browser_writes) = io::pipe()?;
            Ok(Pipes {
                app_reads: app_reads.into(),
                app_writes: app_writes.into(),
                browser_reads: clear_of_targets(browser_reads.into())?,
                browser_writes: clear_of_targets(browser_writes.into())?,
            })
        }

        /// Makes the child of `command` start with the browser's ends on 3 and 4.
        pub(super) fn hand_to(&self, command: &mut Command) {
            let reads = self.browser_reads.as_raw_fd();
            let writes = self.browser_writes.as_raw_fd();
            // SAFETY: the closure runs in the forked child before exec and only calls dup2,
            // which is async-signal-safe. `Pipes` outlives the spawn, so both descriptors are
            // open in the child. dup2 clears close-on-exec on the copies.
            unsafe {
                command.pre_exec(move || {
                    if libc::dup2(reads, BROWSER_READS) == -1
                        || libc::dup2(writes, BROWSER_WRITES) == -1
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        /// The app's ends, after the spawn. The browser's ends close here: the app's read end
        /// then sees the end of the stream as soon as the browser is gone.
        pub(super) fn into_app_ends(self) -> io::Result<(Receiver, Sender)> {
            Ok((
                Receiver::from_owned_fd(self.app_reads)?,
                Sender::from_owned_fd(self.app_writes)?,
            ))
        }
    }

    #[cfg(test)]
    mod tests {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        use super::*;

        #[test]
        fn the_browsers_ends_never_sit_on_the_numbers_they_move_to() {
            let pipes = Pipes::new().unwrap();
            assert!(pipes.browser_reads.as_raw_fd() > BROWSER_WRITES);
            assert!(pipes.browser_writes.as_raw_fd() > BROWSER_WRITES);
        }

        /// `cat <&3 >&4` stands in for the browser: what the app writes comes back, and the
        /// stream ends when the app lets go of its write end.
        #[tokio::test]
        async fn a_child_reads_on_3_and_writes_on_4() {
            let pipes = Pipes::new().unwrap();
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "cat <&3 >&4"]);
            pipes.hand_to(&mut command);
            let mut child = command.spawn().unwrap();
            let (mut reader, mut writer) = pipes.into_app_ends().unwrap();
            writer.write_all(b"{\"id\":1}\0").await.unwrap();
            let mut answer = [0u8; 9];
            reader.read_exact(&mut answer).await.unwrap();
            assert_eq!(&answer, b"{\"id\":1}\0");
            drop(writer);
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty());
            assert!(child.wait().unwrap().success());
        }
    }
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Owners(Vec<(u16, bool)>);

    impl Launcher for Owners {
        fn spawn(&self, _request: &LaunchRequest) -> Result<(), BrowserError> {
            Ok(())
        }

        fn kill_listener(&self, _port: u16) -> Result<(), BrowserError> {
            Ok(())
        }

        fn runs_own_profile(&self, port: u16) -> Option<Owner> {
            self.0
                .iter()
                .find(|(owned, _)| *owned == port)
                .map(|(_, own)| {
                    if *own {
                        Owner::This { pid: 1 }
                    } else {
                        Owner::Other
                    }
                })
        }
    }

    fn listeners(count: usize) -> Vec<std::net::TcpListener> {
        (0..count)
            .map(|_| std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
            .collect()
    }

    fn free_port() -> u16 {
        listeners(1)[0].local_addr().unwrap().port()
    }

    #[test]
    fn own_port_skips_a_browser_of_another_profile_for_a_free_port() {
        let held = listeners(1);
        let taken = held[0].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(taken, false)]);
        assert_eq!(own_port(&launcher, &[taken, free]), Some(free));
    }

    #[test]
    fn own_port_finds_its_browser_after_a_free_port() {
        let held = listeners(2);
        let taken = held[0].local_addr().unwrap().port();
        let own = held[1].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(taken, false), (own, true)]);
        assert_eq!(own_port(&launcher, &[taken, free, own]), Some(own));
    }

    #[test]
    fn own_port_never_picks_a_port_of_another_profile() {
        let held = listeners(1);
        let taken = held[0].local_addr().unwrap().port();
        assert_eq!(own_port(&Owners(vec![(taken, false)]), &[taken]), None);
    }

    #[test]
    fn a_fallback_is_used_only_when_another_profile_holds_the_port() {
        let held = listeners(2);
        let primary = held[0].local_addr().unwrap().port();
        let unknown = held[1].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(primary, false)]);
        assert_eq!(
            own_port_with_fallbacks(&launcher, &[primary], &[unknown, free]),
            Some(free)
        );
        assert_eq!(
            own_port_with_fallbacks(&Owners(Vec::new()), &[free], &[unknown]),
            Some(free)
        );
        assert_eq!(
            own_port_with_fallbacks(&launcher, &[primary], &[unknown]),
            None
        );
    }

    #[test]
    fn its_browser_on_a_fallback_wins_over_a_free_port() {
        let held = listeners(1);
        let own = held[0].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(own, true)]);
        assert_eq!(
            own_port_with_fallbacks(&launcher, &[free], &[own]),
            Some(own)
        );
    }

    #[test]
    fn own_port_keeps_a_browser_whose_owner_cannot_be_told() {
        let held = listeners(1);
        let unknown = held[0].local_addr().unwrap().port();
        let free = free_port();
        assert_eq!(
            own_port(&Owners(Vec::new()), &[free, unknown]),
            Some(unknown)
        );
    }

    fn spec<'a>(headless: bool, urls: &'a [String]) -> ArgumentSpec<'a> {
        ArgumentSpec {
            pipe: false,
            port: 9222,
            profile: r"C:\p\rusty-teams-chrome",
            headless,
            user_agent: "UA",
            start_urls: urls,
        }
    }

    #[test]
    fn headless_arguments() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        let arguments = chrome_arguments(&spec(true, &urls));
        assert_eq!(
            &arguments[..7],
            [
                "--remote-debugging-port=9222",
                r"--user-data-dir=C:\p\rusty-teams-chrome",
                "--no-first-run",
                "--no-default-browser-check",
                "--headless=new",
                "--user-agent=UA",
                "--window-size=1400,1000",
            ]
        );
        assert_eq!(&arguments[7..17], HEADLESS_MEMORY_FLAGS);
        assert_eq!(arguments[17], "https://teams.cloud.microsoft/");
        assert!(
            !arguments
                .iter()
                .any(|argument| argument == "--process-per-site")
        );
    }

    #[test]
    fn visible_arguments_have_no_headless_flags_and_all_urls() {
        let urls = vec!["https://a/".to_owned(), "https://b/".to_owned()];
        let arguments = chrome_arguments(&spec(false, &urls));
        assert!(
            !arguments
                .iter()
                .any(|argument| argument.contains("headless") || argument.contains("user-agent"))
        );
        assert_eq!(&arguments[4..], ["https://a/", "https://b/"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_another_process_holds_is_refused_and_ones_own_is_taken_once() {
        use std::os::fd::AsRawFd as _;

        let folder = tempfile::tempdir().unwrap();
        let launcher = |name: &str| {
            let mut config = crate::config::Config::detect().unwrap();
            config.profile = folder.path().join(name).display().to_string();
            SystemLauncher::new(config)
        };
        // Another open of the file stands in for another process: flock is per open.
        let held = folder.path().join(format!("held{PROFILE_CLAIM_SUFFIX}"));
        let other = std::fs::File::create(&held).unwrap();
        // SAFETY: `other` is open; flock only takes its descriptor.
        assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);
        let refused = launcher("held").claim_profile().unwrap_err();
        assert!(refused.to_string().contains("another running instance"));
        drop(other);
        launcher("held").claim_profile().unwrap();

        launcher("free").claim_profile().unwrap();
        launcher("free").claim_profile().unwrap();
    }

    #[test]
    fn a_piped_chromium_gets_no_debugging_port() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        for headless in [true, false] {
            let arguments = chrome_arguments(&ArgumentSpec {
                pipe: true,
                ..spec(headless, &urls)
            });
            assert_eq!(arguments[0], "--remote-debugging-pipe");
            assert!(
                !arguments
                    .iter()
                    .any(|argument| argument.contains("remote-debugging-port"))
            );
            assert_eq!(arguments[1], r"--user-data-dir=C:\p\rusty-teams-chrome");
        }
    }

    #[test]
    fn firefox_arguments_use_bidi_port_own_profile_and_no_user_agent() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        let headless = firefox_arguments(&spec(true, &urls));
        assert_eq!(
            headless,
            [
                "--remote-debugging-port=9222",
                "--profile",
                r"C:\p\rusty-teams-chrome",
                "--no-remote",
                "--headless",
                "--window-size=1400,1000",
                "https://teams.cloud.microsoft/",
            ]
        );
        let visible = firefox_arguments(&spec(false, &urls));
        assert!(!visible.iter().any(|argument| argument.contains("headless")));
    }

    #[cfg(unix)]
    #[test]
    fn firefox_profile_is_private_including_existing_profiles() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("firefox");
        write_firefox_prefs(profile.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o700
        );
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_firefox_prefs(profile.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::read_to_string(profile.join("user.js")).unwrap(),
            FIREFOX_PREFS
        );
    }

    #[test]
    fn the_firefox_profile_keeps_cookies_and_storage_on_shutdown() {
        for pref in [
            r#"user_pref("privacy.sanitize.sanitizeOnShutdown", false);"#,
            r#"user_pref("privacy.clearOnShutdown_v2.cookiesAndStorage", false);"#,
            r#"user_pref("privacy.clearOnShutdown.cookies", false);"#,
        ] {
            assert!(FIREFOX_PREFS.contains(pref), "missing {pref}");
        }
    }

    #[test]
    fn user_agents_per_platform() {
        assert!(user_agent(Platform::Wsl, 154).contains("Windows NT 10.0; Win64; x64"));
        assert!(user_agent(Platform::Windows, 154).contains("Chrome/154.0.0.0"));
        assert!(user_agent(Platform::Linux, 140).contains("X11; Linux x86_64"));
        assert!(user_agent(Platform::Macos, 154).contains("Macintosh; Intel Mac OS X 10_15_7"));
        assert!(user_agent(Platform::Macos, 154).contains("Chrome/154.0.0.0"));
        assert!(!user_agent(Platform::Macos, 154).contains("Windows NT"));
    }

    #[test]
    fn major_from_version_directories() {
        let names = [
            "154.0.8037.98",
            "153.0.1.2",
            "Dictionaries",
            "chrome.exe",
            "1.2.3",
        ];
        assert_eq!(major_from_directory_names(names.into_iter()), Some(154));
        assert_eq!(major_from_directory_names(["x"].into_iter()), None);
    }

    #[test]
    fn major_from_version_text() {
        assert_eq!(
            major_from_version_output("Google Chrome 154.0.8037.98 \n"),
            Some(154)
        );
        assert_eq!(
            major_from_version_output("Chromium 131.0.6778.85 snap"),
            Some(131)
        );
        assert_eq!(
            major_from_version_output("Helium 0.21.3.1 (Chromium 157.0.8103.78)\n"),
            Some(157)
        );
        assert_eq!(major_from_version_output("nothing"), None);
    }

    #[test]
    fn chrome_drops_only_app_emoji_fontconfig() {
        let keys = app_fontconfig_keys(|key| match key {
            "FONTCONFIG_FILE" => Some("/tmp/cache/fontconfig-emoji/fonts.conf".into()),
            "FONTCONFIG_PATH" => Some("/etc/fonts".into()),
            _ => None,
        });
        assert_eq!(keys, vec!["FONTCONFIG_FILE"]);
        assert!(app_fontconfig_keys(|_| None).is_empty());
    }
}
