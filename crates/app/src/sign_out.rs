//! Sign out from the account menu, as in Teams.
//!
//! The session lives in the sign-in browser profile (ADR 0003), on macOS also in the built-in
//! view's sealed snapshot and its Keychain key (ADR 0043), and the account's chats, drafts and
//! local settings live in the cache databases. None of them can be removed while this process
//! holds them, so signing out leaves a marker file and restarts. The next start removes the
//! profile and the account's files before it opens anything, then shows the sign-in as on a
//! first start. During a call the app hangs up first, like quitting does.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::*;
use store::account::Account;

use crate::app_state::AppState;

/// Left in the data folder by a sign-out; the next start removes the account and then this file.
const MARKER_FILE: &str = "sign-out-pending";
/// The keyring secrets a sign-out could not remove yet. The databases that name them go with
/// the account, so the next start reads them here. It holds kinds and ids, never a secret.
const CREDENTIALS_FILE: &str = "sign-out-credentials.json";
/// Account files and folders in the data folder, besides the cache databases. Both contexts are
/// covered: a personal sign-in keeps its images and its `account-context.json` too.
const ACCOUNT_ENTRIES: [&str; 7] = [
    app_base::orgs::ORGS_FILE,
    app_base::account_context::CONTEXT_FILE,
    app_base::account_context::OS_SSO_REFUSED_FILE,
    "images",
    "images-personal",
    "banners",
    crate::notify::native::PICTURE_FOLDER,
];
/// The WebView2 profiles of both contexts, in the data folder (Windows has no managed
/// Chromium profile). Must match `WEBVIEW_FOLDER` in `crates/app/src/main.rs`.
#[cfg(windows)]
const WEBVIEW_FOLDERS: [&str; 2] = ["WebView2", "WebView2-personal"];
/// Every org's cache: `cache.sqlite3`, `cache-<tenant id>.sqlite3` and their `-wal`/`-shm`.
const CACHE_PREFIX: &str = "cache";
const CACHE_EXTENSION: &str = ".sqlite3";
/// Start flags that point the app at a session or cache other than the default ones, which a
/// sign-out does not know how to remove.
const CUSTOM_SESSION_FLAGS: [&str; 2] = ["--database", "--endpoint"];
/// How long a sign-out waits for the call to end before it restarts anyway.
const HANG_UP_WAIT: Duration = Duration::from_secs(3);
const HANG_UP_POLL: Duration = Duration::from_millis(100);
/// Files of the previous process may stay locked a moment after it exits (WebView2 on Windows).
/// One budget for all files, so a locked folder cannot hold the start for long.
const REMOVE_WAIT: Duration = Duration::from_secs(10);
const REMOVE_POLL: Duration = Duration::from_millis(250);
/// The OS keyring may wait on an unlock prompt; the start does not wait longer than this.
const KEYRING_WAIT: Duration = Duration::from_secs(5);
/// A start that cannot finish the sign-out tries again on the next start, at most this often,
/// so a file that never goes does not remove every new sign-in after it.
const MAX_ATTEMPTS: u32 = 3;
/// The browser gets this long to close by itself before it is killed.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BROWSER_CLOSE_WAIT: Duration = Duration::from_secs(4);
/// Close, kill, wait for the port and the profile lock: the whole stop.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BROWSER_STOP_WAIT: Duration = Duration::from_secs(15);

/// Asks before signing out; the dialog says what goes away and that a call ends.
pub fn confirm(state: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let unavailable = if state.read(cx).mode.demo {
        Some("sign_out.demo")
    } else if custom_session(std::env::args()) {
        Some("sign_out.custom_session")
    } else {
        None
    };
    if let Some(key) = unavailable {
        state.update(cx, |state, cx| state.raise_notice(tr(key), None, cx));
        return;
    }
    let state = state.clone();
    let app = [("app", app_base::APP_NAME)];
    let mut description = tr_with("sign_out.body", &app);
    if state.read(cx).in_call() {
        description = format!("{description}\n\n{}", tr("sign_out.in_call"));
    }
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let cancel = Button::new("sign-out-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let sign_out = Button::new("sign-out-confirm")
            .label(tr("status_menu.sign_out"))
            .danger()
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                start(state.clone(), cx);
            });
        alert
            .title(tr("sign_out.title"))
            .description(description.clone())
            .footer(DialogFooter::new().child(cancel).child(sign_out))
            .on_ok(|_, _, _| false)
    });
}

fn custom_session(arguments: impl IntoIterator<Item = String>) -> bool {
    arguments
        .into_iter()
        .any(|argument| CUSTOM_SESSION_FLAGS.contains(&argument.as_str()))
}

/// Hangs up a running call and waits for it to end, then restarts into the sign-out.
fn start(state: Entity<AppState>, cx: &mut App) {
    if !state.read(cx).in_call() {
        restart(&state, cx);
        return;
    }
    state.update(cx, |state, cx| state.hang_up_all(cx));
    let started = Instant::now();
    cx.spawn(async move |cx| {
        loop {
            let waiting = cx.update(|cx| {
                let state = state.read(cx);
                state.in_call() || state.call_reports_awaiting_diagnostics()
            });
            if !waiting || started.elapsed() >= HANG_UP_WAIT {
                break;
            }
            cx.background_executor().timer(HANG_UP_POLL).await;
        }
        cx.update(|cx| restart(&state, cx));
    })
    .detach();
}

fn restart(state: &Entity<AppState>, cx: &mut App) {
    let result = marker_path(&state.read(cx).account)
        .ok_or_else(|| std::io::Error::other("no data folder"))
        .and_then(|marker| {
            if let Some(parent) = marker.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&marker, b"")?;
            let spawned = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .args(app_base::start_flags::current_restart_arguments(None))
                    .env(
                        app_base::updater::RELAUNCH_ENV,
                        std::process::id().to_string(),
                    )
                    .spawn()
            });
            // Without the new process nobody would finish the sign-out, and the next manual
            // start would remove the account unasked: take the marker back.
            if spawned.is_err() {
                let _ = std::fs::remove_file(&marker);
            }
            spawned.map(|_| ())
        });
    match result {
        Ok(()) => {
            // Senders, chat titles and message texts would stay in Notification Center.
            #[cfg(target_os = "macos")]
            app_base::notify::platform::remove_all_delivered("sign-out");
            cx.quit()
        }
        Err(error) => {
            app_base::diagnostics::record(format!("sign-out: restart failed: {error}"));
            let text = tr("notice.generic_detail").replace("%{detail}", &error.to_string());
            state.update(cx, |state, cx| state.raise_notice(text, None, cx));
        }
    }
}

fn marker_path(account: &Account) -> Option<PathBuf> {
    account
        .data_local_dir()
        .map(|folder| folder.join(MARKER_FILE))
}

/// Runs at start, before the store, the orgs and the sign-in browser open: after a sign-out,
/// removes the session and the account's files of both contexts. Linux and macOS find their
/// sign-in browser profiles themselves, Windows the WebView2 folders. macOS also removes the
/// built-in view's data stores, which WebKit allows only while no view uses them: on the main
/// thread, before the view starts.
///
/// When something cannot be removed the marker stays, so the next start tries again (up to
/// [`MAX_ATTEMPTS`] starts). Returns the text key of the notice the window shows then.
pub fn finish_pending(account: &Account) -> Option<&'static str> {
    let marker = marker_path(account).filter(|marker| marker.exists())?;
    let data_dir = marker.parent()?;
    let mut pending = read_pending(&std::fs::read_to_string(&marker).unwrap_or_default());
    pending.attempt += 1;
    #[cfg(target_os = "macos")]
    let retired = retired_generation(&mut pending, data_dir);
    // Counted before the try, so a start that crashes in it still uses up an attempt.
    let counted = write_pending(&marker, &pending);
    if let Err(error) = &counted {
        app_base::diagnostics::record(format!("sign-out: marker not updated: {error}"));
    }
    #[cfg(target_os = "macos")]
    let retire_failed = retired
        .and_then(|retired| retire_webkit_generation(data_dir, retired))
        .err();
    let attempt = pending.attempt;
    app_base::diagnostics::record(format!("sign-out: finishing, attempt {attempt}"));
    // Again, for a sign-out whose process ended before it could.
    #[cfg(target_os = "macos")]
    app_base::notify::platform::remove_all_delivered("sign-out");
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut failed = remove_account(account, data_dir, &pending, attempt >= MAX_ATTEMPTS);
    #[cfg(target_os = "macos")]
    failed.extend(retire_failed);
    if failed.is_empty() {
        let _ = std::fs::remove_file(&marker);
        app_base::diagnostics::record("sign-out: account removed from this device");
        return None;
    }
    let failed = failed.join("; ");
    if attempt < MAX_ATTEMPTS && counted.is_ok() {
        app_base::diagnostics::record(format!("sign-out: tries again on the next start: {failed}"));
        return Some("sign_out.incomplete");
    }
    let _ = std::fs::remove_file(&marker);
    // Without the marker nothing reads the list again, and a later sign-in must not find it.
    let _ = std::fs::remove_file(data_dir.join(CREDENTIALS_FILE));
    app_base::diagnostics::record(format!("sign-out: given up: {failed}"));
    Some("sign_out.given_up")
}

/// What the marker keeps between the starts that try to finish one sign-out.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Pending {
    /// The starts that tried so far.
    #[serde(default)]
    attempt: u32,
    /// The built-in view's store generation this sign-out retires (macOS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webkit_generation: Option<u64>,
}

/// The sign-out writes an empty marker; a marker from before the JSON form holds the count.
fn read_pending(marker_text: &str) -> Pending {
    serde_json::from_str(marker_text).unwrap_or_else(|_| Pending {
        attempt: marker_text.trim().parse().unwrap_or(0),
        webkit_generation: None,
    })
}

fn write_pending(marker: &Path, pending: &Pending) -> std::io::Result<()> {
    let json = serde_json::to_vec(pending).map_err(std::io::Error::other)?;
    std::fs::write(marker, json)
}

/// The built-in view's store generation this sign-out retires: the one the marker names, else
/// the account's current one, which the marker names from now on.
#[cfg(target_os = "macos")]
fn retired_generation(pending: &mut Pending, data_dir: &Path) -> Result<u64, String> {
    if let Some(generation) = pending.webkit_generation {
        return Ok(generation);
    }
    let generation = crate::webkit_store::generation_in(data_dir).map_err(|error| {
        format!("built-in sign-in view: store generation not readable: {error}")
    })?;
    pending.webkit_generation = Some(generation);
    Ok(generation)
}

/// Moves the account off the retired generation, so its stores are never opened again even
/// when WebKit will not remove them. Done on every try: the marker names `retired` first.
#[cfg(target_os = "macos")]
fn retire_webkit_generation(data_dir: &Path, retired: u64) -> Result<(), String> {
    let current = crate::webkit_store::generation_in(data_dir).map_err(|error| {
        format!("built-in sign-in view: store generation not readable: {error}")
    })?;
    if current != retired {
        return Ok(());
    }
    crate::webkit_store::retire(data_dir, retired)
        .map_err(|error| format!("built-in sign-in view: store generation not moved on: {error}"))
}

/// Removes the session, the account's files of both contexts and its secrets in the OS
/// keyring. Returns what could not be removed.
///
/// A cache whose list of calendar accounts cannot be read stays for the next start, since
/// only it names their secrets. On the `last_try` it goes anyway: the chats in it matter
/// more than a secret left in the keyring.
fn remove_account(
    account: &Account,
    data_dir: &Path,
    pending: &Pending,
    last_try: bool,
) -> Vec<String> {
    #[cfg(windows)]
    let _ = account;
    #[cfg(not(target_os = "macos"))]
    let _ = pending;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let running = stop_sign_in_browsers(account);
        if !running.is_empty() {
            // A running browser keeps the old session and signs the app back in, so removing
            // the caches now would only lose them again: leave everything for the next start.
            return running
                .into_iter()
                .map(|error| format!("sign-in browser still running: {error}"))
                .collect();
        }
    }
    #[cfg(target_os = "macos")]
    let webkit_stores: Vec<uuid::Uuid> = pending
        .webkit_generation
        .map(|generation| crate::webkit_store::store_ids(account, generation).to_vec())
        .unwrap_or_default();
    #[cfg(target_os = "macos")]
    let (also, webkit_files) = webkit_session_items(&webkit_stores, data_dir);
    #[cfg(not(target_os = "macos"))]
    let also = Vec::new();
    let (mut failed, unreadable) =
        remove_credentials(data_dir, also, delete_credential, KEYRING_WAIT);
    // Listed after the caches were read: opening one may have left its journal files.
    let mut targets = account_paths(data_dir);
    if !last_try {
        targets.retain(|path| !unreadable.iter().any(|cache| belongs_to_cache(path, cache)));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    targets.extend(browser_profiles(account));
    #[cfg(windows)]
    targets.extend(WEBVIEW_FOLDERS.map(|name| data_dir.join(name)));
    #[cfg(target_os = "macos")]
    targets.extend(webkit_files);
    failed.extend(
        remove_all(&targets, Instant::now() + REMOVE_WAIT)
            .into_iter()
            .map(|(path, error)| format!("{}: {error}", path.display())),
    );
    #[cfg(target_os = "macos")]
    failed.extend(
        webkit::remove_data_stores(&webkit_stores, REMOVE_WAIT)
            .into_iter()
            .map(|(store, error)| format!("built-in sign-in view store {store}: {error}")),
    );
    failed
}

/// What the built-in view keeps of the sessions `stores`: the Keychain keys of their snapshots
/// and the items an earlier build kept their cookies in, and the snapshot files in `data_dir`.
/// Without its key a snapshot cannot be opened, so removing the key shreds it.
#[cfg(target_os = "macos")]
fn webkit_session_items(stores: &[uuid::Uuid], data_dir: &Path) -> (Vec<Credential>, Vec<PathBuf>) {
    let credentials = stores
        .iter()
        .flat_map(|store| {
            [
                webkit::snapshot_key_entry(store),
                webkit::legacy_vault_entry(store),
            ]
        })
        .map(Credential::Secret)
        .collect();
    let files = stores
        .iter()
        .flat_map(webkit::snapshot_files)
        .map(|name| data_dir.join(name))
        .collect();
    (credentials, files)
}

/// Whether `path` is the cache database `cache` or one of its journal files.
fn belongs_to_cache(path: &Path, cache: &Path) -> bool {
    path.parent() == cache.parent()
        && match (path.file_name(), cache.file_name()) {
            (Some(name), Some(cache)) => name
                .to_string_lossy()
                .starts_with(cache.to_string_lossy().as_ref()),
            _ => false,
        }
}

/// The account's files and folders in the data folder. Logs, crash reports and caches that
/// are not the account's (sounds, backgrounds) stay.
fn account_paths(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(is_account_entry))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

fn is_account_entry(name: &str) -> bool {
    ACCOUNT_ENTRIES.contains(&name) || cache_suffix(name).is_some()
}

/// For an org cache file, what follows `.sqlite3`: empty for the database itself.
fn cache_suffix(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(CACHE_PREFIX)?;
    let index = rest.find(CACHE_EXTENSION)?;
    let (org, suffix) = (&rest[..index], &rest[index + CACHE_EXTENSION.len()..]);
    ((org.is_empty() || org.starts_with('-'))
        && matches!(suffix, "" | "-wal" | "-shm" | "-journal"))
    .then_some(suffix)
}

/// A secret of the account in the OS keyring, by the id its keyring entry is stored under.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
enum Credential {
    /// The app password of a CalDAV account.
    Caldav(String),
    /// The refresh token of a Google Calendar account.
    Google(String),
    /// A keyring entry of the app's service: one a cache database names
    /// (`Store::secret_entries`), such as the MCP token or an agent's API key, or the key of the
    /// built-in view's session snapshot.
    Secret(String),
}

fn delete_credential(credential: &Credential) -> Result<(), String> {
    match credential {
        Credential::Caldav(id) => crate::caldav_credentials::delete_password(id),
        Credential::Google(id) => {
            store::delete_google_refresh_token(id).map_err(|error| error.to_string())
        }
        Credential::Secret(entry) => {
            store::delete_secret_entry(entry).map_err(|error| error.to_string())
        }
    }
}

/// Removes the account's secrets from the OS keyring: `also`, those the caches in `data_dir`
/// name and those an earlier start left in the retry list. The ones still there are written to
/// the retry list before the caches go.
///
/// Returns what could not be removed, and the caches whose secrets could not be listed.
fn remove_credentials(
    data_dir: &Path,
    also: Vec<Credential>,
    delete: impl Fn(&Credential) -> Result<(), String> + Send + 'static,
    wait: Duration,
) -> (Vec<String>, Vec<PathBuf>) {
    let retry_list = data_dir.join(CREDENTIALS_FILE);
    let (mut credentials, unreadable) = listed_credentials(&account_paths(data_dir));
    credentials.extend(also);
    credentials.extend(read_retry_list(&retry_list));
    credentials.sort();
    credentials.dedup();
    let left = delete_credentials(credentials, delete, wait);
    let mut failed: Vec<String> = unreadable
        .iter()
        .map(|cache| format!("{}: calendar accounts not readable", cache.display()))
        .collect();
    if let Some((_, reason)) = left.first() {
        failed.push(format!(
            "{} keyring secrets not removed: {reason}",
            left.len()
        ));
    }
    let left: Vec<Credential> = left.into_iter().map(|(credential, _)| credential).collect();
    if let Err(error) = write_retry_list(&retry_list, &left) {
        failed.push(format!("{}: {error}", retry_list.display()));
    }
    (failed, unreadable)
}

/// The keyring secrets every org's cache names, and the caches that could not be read.
fn listed_credentials(targets: &[PathBuf]) -> (Vec<Credential>, Vec<PathBuf>) {
    let mut credentials = Vec::new();
    let mut unreadable = Vec::new();
    let caches = targets.iter().filter(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(cache_suffix)
            == Some("")
    });
    for cache in caches {
        // Only the ids are read, so an account whose other fields do not parse still gives
        // up its secret.
        let listed = store::Store::open(cache)
            .and_then(|store| {
                let accounts = store.meta(store::CALENDAR_ACCOUNTS_KEY)?;
                Ok((accounts, store.secret_entries()?))
            })
            .map_err(|error| error.to_string())
            .and_then(|(json, entries)| {
                serde_json::from_str::<serde_json::Value>(json.as_deref().unwrap_or("{}"))
                    .map(|accounts| (accounts, entries))
                    .map_err(|error| error.to_string())
            });
        let Ok((accounts, entries)) = listed else {
            unreadable.push(cache.clone());
            continue;
        };
        credentials.extend(entries.into_iter().map(Credential::Secret));
        let ids = |list: &str| -> Vec<String> {
            let accounts = accounts[list].as_array().into_iter().flatten();
            accounts
                .filter_map(|account| account["id"].as_str().map(str::to_owned))
                .collect()
        };
        credentials.extend(ids("caldav_accounts").into_iter().map(Credential::Caldav));
        credentials.extend(ids("google_accounts").into_iter().map(Credential::Google));
    }
    (credentials, unreadable)
}

/// Deletes each secret; one that is already gone counts as deleted. Returns those still there
/// with the reason. The OS keyring may wait on an unlock prompt, so the secrets it has not
/// answered for within `wait` count as still there.
fn delete_credentials(
    credentials: Vec<Credential>,
    delete: impl Fn(&Credential) -> Result<(), String> + Send + 'static,
    wait: Duration,
) -> Vec<(Credential, String)> {
    if credentials.is_empty() {
        return Vec::new();
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let work = credentials.clone();
    std::thread::spawn(move || {
        for (index, credential) in work.iter().enumerate() {
            if sender.send((index, delete(credential))).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + wait;
    let mut outcomes: Vec<Option<Result<(), String>>> = vec![None; credentials.len()];
    while outcomes.iter().any(Option::is_none) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok((index, outcome)) = receiver.recv_timeout(remaining) else {
            break;
        };
        outcomes[index] = Some(outcome);
    }
    credentials
        .into_iter()
        .zip(outcomes)
        .filter_map(|(credential, outcome)| match outcome {
            Some(Ok(())) => None,
            Some(Err(reason)) => Some((credential, reason)),
            None => Some((credential, "the keyring did not answer".to_owned())),
        })
        .collect()
}

/// The secrets an earlier start could not remove. A missing or damaged list is an empty one.
fn read_retry_list(path: &Path) -> Vec<Credential> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Keeps `credentials` for the next start; with none left the list goes.
fn write_retry_list(path: &Path, credentials: &[Credential]) -> std::io::Result<()> {
    if credentials.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let json = serde_json::to_vec(credentials).map_err(std::io::Error::other)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, &json)
}

/// The managed sign-in browser profiles of both contexts (Chromium and Firefox), their mode
/// files and the MCAS marker of the old tenant. A Flatpak browser's profiles are in its own
/// data folder; every known one is cleared, since the user may have switched browsers.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn browser_profiles(account: &Account) -> Vec<PathBuf> {
    let Some(config) = crate::linux_browser::account_browser_config(
        account,
        app_base::account_context::TeamsContext::Work,
    ) else {
        return Vec::new();
    };
    let Some(parent) = config.mode_file.parent() else {
        return Vec::new();
    };
    let flatpak_folders = directories::BaseDirs::new()
        .map(|base| browser::flatpak_profile_folders(base.home_dir()))
        .unwrap_or_default();
    profile_paths(account, parent, &flatpak_folders)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn profile_paths(account: &Account, parent: &Path, flatpak_folders: &[PathBuf]) -> Vec<PathBuf> {
    use app_base::account_context::TeamsContext;
    [
        TeamsContext::Work.chrome_profile_name(),
        TeamsContext::Work.firefox_profile_name(),
        TeamsContext::Personal.chrome_profile_name(),
        TeamsContext::Personal.firefox_profile_name(),
    ]
    .into_iter()
    .map(|name| account.scoped(name).into_owned())
    .flat_map(|name| {
        let mut paths = vec![
            parent.join(&name),
            parent.join(format!("{name}.mode")),
            parent.join(format!("{name}.mcas")),
        ];
        paths.extend(flatpak_folders.iter().map(|folder| folder.join(&name)));
        paths
    })
    .collect()
}

/// The previous process stops its browser when it quits. A browser still running on the
/// profile would keep the old session in memory and write it back, so it is stopped first,
/// and killed when it does not close.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_sign_in_browsers(account: &Account) -> Vec<String> {
    use app_base::account_context::TeamsContext;
    let mut errors = Vec::new();
    for context in [TeamsContext::Work, TeamsContext::Personal] {
        let Some(config) = crate::linux_browser::account_browser_config(account, context) else {
            continue;
        };
        let launcher = std::sync::Arc::new(browser::SystemLauncher::new(config.clone()));
        let timeouts = browser::Timeouts {
            stop: BROWSER_CLOSE_WAIT,
            ..browser::Timeouts::default()
        };
        let browser = browser::Browser::with_launcher(config, launcher, timeouts);
        let result = app_base::runtime::handle().block_on(async move {
            match tokio::time::timeout(BROWSER_STOP_WAIT, browser.stop_or_kill()).await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(_) => Err("timed out".to_owned()),
            }
        });
        if let Err(error) = result {
            errors.push(error);
        }
    }
    errors
}

/// Removes every path, retrying the ones that fail until `deadline`. Returns what is left.
fn remove_all(targets: &[PathBuf], deadline: Instant) -> Vec<(PathBuf, std::io::Error)> {
    let mut remaining: Vec<PathBuf> = targets.to_vec();
    loop {
        let failed: Vec<(PathBuf, std::io::Error)> = remaining
            .into_iter()
            .filter_map(|path| remove(&path).err().map(|error| (path, error)))
            .collect();
        if failed.is_empty() || Instant::now() >= deadline {
            return failed;
        }
        std::thread::sleep(REMOVE_POLL);
        remaining = failed.into_iter().map(|(path, _)| path).collect();
    }
}

fn remove(path: &Path) -> std::io::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{
        CREDENTIALS_FILE, Credential, Pending, account_paths, belongs_to_cache, custom_session,
        delete_credentials, is_account_entry, read_pending, read_retry_list, remove, remove_all,
        remove_credentials, write_pending,
    };

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn the_secrets_a_cache_saved_in_the_keyring_are_listed_by_their_entries() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache.sqlite3");
        let store = store::Store::open(&cache).unwrap();
        // Only the names are written: saving a secret here would reach the real OS keyring.
        store
            .set_meta("secrets.namespace", "0123456789abcdef0123456789abcdef")
            .unwrap();
        store
            .set_meta(
                "secrets.names",
                r#"["agent.anthropic.api_key","mcp.token"]"#,
            )
            .unwrap();
        drop(store);
        let (credentials, unreadable) = super::listed_credentials(&[cache]);
        assert!(unreadable.is_empty());
        assert_eq!(
            credentials,
            [
                Credential::Secret(
                    "0123456789abcdef0123456789abcdef/agent.anthropic.api_key".to_owned()
                ),
                Credential::Secret("0123456789abcdef0123456789abcdef/mcp.token".to_owned()),
            ]
        );
        let json = serde_json::to_string(&credentials[1]).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"secret","id":"0123456789abcdef0123456789abcdef/mcp.token"}"#
        );
    }

    /// A cache database that names one CalDAV and one Google account.
    fn cache_with_calendar_accounts(folder: &Path, name: &str, caldav: &str, google: &str) {
        let accounts = serde_json::json!({
            "caldav_accounts": [{ "id": caldav }],
            "google_accounts": [{ "id": google }],
        });
        let store = store::Store::open(&folder.join(name)).unwrap();
        store
            .set_meta(store::CALENDAR_ACCOUNTS_KEY, &accounts.to_string())
            .unwrap();
    }

    fn caldav(id: &str) -> Credential {
        Credential::Caldav(id.to_owned())
    }

    fn google(id: &str) -> Credential {
        Credential::Google(id.to_owned())
    }

    #[test]
    fn the_secrets_of_every_org_are_removed_and_no_retry_list_stays() {
        let root = tempfile::tempdir().unwrap();
        cache_with_calendar_accounts(root.path(), "cache.sqlite3", "dav-1", "google-1");
        cache_with_calendar_accounts(root.path(), "cache-aaaa-01.sqlite3", "dav-2", "google-2");
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let seen = deleted.clone();
        let delete = move |credential: &Credential| {
            seen.lock().unwrap().push(credential.clone());
            Ok(())
        };
        let vault = Credential::Secret("webkit-cookies.store".to_owned());
        let (failed, unreadable) =
            remove_credentials(root.path(), vec![vault.clone()], delete, WAIT);
        assert!(failed.is_empty(), "{failed:?}");
        assert!(unreadable.is_empty());
        assert_eq!(
            *deleted.lock().unwrap(),
            [
                caldav("dav-1"),
                caldav("dav-2"),
                google("google-1"),
                google("google-2"),
                vault
            ]
        );
        assert!(!root.path().join(CREDENTIALS_FILE).exists());
    }

    #[test]
    fn a_secret_the_keyring_keeps_fails_the_sign_out_and_is_tried_again_without_the_cache() {
        let root = tempfile::tempdir().unwrap();
        cache_with_calendar_accounts(root.path(), "cache.sqlite3", "dav-1", "google-1");
        let refuse_google = |credential: &Credential| match credential {
            Credential::Google(_) => Err("keyring locked".to_owned()),
            _ => Ok(()),
        };
        let (failed, _) = remove_credentials(root.path(), Vec::new(), refuse_google, WAIT);
        assert_eq!(failed, ["1 keyring secrets not removed: keyring locked"]);
        let retry_list = root.path().join(CREDENTIALS_FILE);
        assert_eq!(read_retry_list(&retry_list), [google("google-1")]);
        let text = std::fs::read_to_string(&retry_list).unwrap();
        assert_eq!(text, r#"[{"kind":"google","id":"google-1"}]"#);

        // The account's files are gone by the next start; the list alone names the secret.
        for path in account_paths(root.path()) {
            remove(&path).unwrap();
        }
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let seen = deleted.clone();
        let delete = move |credential: &Credential| {
            seen.lock().unwrap().push(credential.clone());
            Ok(())
        };
        let (failed, _) = remove_credentials(root.path(), Vec::new(), delete, WAIT);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(*deleted.lock().unwrap(), [google("google-1")]);
        assert!(!retry_list.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_retry_list_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(CREDENTIALS_FILE);
        super::write_retry_list(&path, &[caldav("dav-1")]).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_keyring_that_does_not_answer_leaves_its_secrets_for_the_next_start() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let delete = move |credential: &Credential| {
            if *credential == google("slow") {
                let _ = held.recv();
            }
            Ok(())
        };
        let credentials = vec![caldav("quick"), google("slow"), google("never-reached")];
        let left = delete_credentials(credentials, delete, Duration::from_millis(100));
        drop(release);
        let left: Vec<(Credential, &str)> = left
            .iter()
            .map(|(credential, reason)| (credential.clone(), reason.as_str()))
            .collect();
        assert_eq!(
            left,
            [
                (google("slow"), "the keyring did not answer"),
                (google("never-reached"), "the keyring did not answer")
            ]
        );
    }

    #[test]
    fn a_cache_that_cannot_be_read_is_reported_and_kept_with_its_journal() {
        let root = tempfile::tempdir().unwrap();
        cache_with_calendar_accounts(root.path(), "cache.sqlite3", "dav-1", "google-1");
        let broken = root.path().join("cache-aaaa-01.sqlite3");
        std::fs::write(&broken, b"not a database").unwrap();
        let (failed, unreadable) = remove_credentials(root.path(), Vec::new(), |_| Ok(()), WAIT);
        assert_eq!(unreadable, std::slice::from_ref(&broken));
        assert_eq!(failed.len(), 1);
        assert!(failed[0].ends_with("calendar accounts not readable"));
        assert!(belongs_to_cache(&broken, &broken));
        assert!(belongs_to_cache(
            &root.path().join("cache-aaaa-01.sqlite3-wal"),
            &broken
        ));
        assert!(!belongs_to_cache(
            &root.path().join("cache.sqlite3"),
            &broken
        ));
        assert!(!belongs_to_cache(&root.path().join("orgs.json"), &broken));
    }

    #[test]
    fn a_damaged_retry_list_is_an_empty_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(CREDENTIALS_FILE);
        assert!(read_retry_list(&path).is_empty());
        std::fs::write(&path, b"{").unwrap();
        assert!(read_retry_list(&path).is_empty());
    }

    #[test]
    fn counts_the_starts_that_tried() {
        let count = |text: &str| read_pending(text).attempt;
        assert_eq!(count(""), 0);
        assert_eq!(count("2\n"), 2);
        assert_eq!(count("junk"), 0);
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("marker");
        let pending = Pending {
            attempt: 2,
            webkit_generation: Some(7),
        };
        write_pending(&marker, &pending).unwrap();
        assert_eq!(
            read_pending(&std::fs::read_to_string(&marker).unwrap()),
            pending
        );
    }

    #[test]
    fn every_org_cache_and_its_journal_belong_to_the_account() {
        for name in [
            "cache.sqlite3",
            "cache.sqlite3-wal",
            "cache.sqlite3-shm",
            "cache-aaaa-01.sqlite3",
            "cache-aaaa-01.sqlite3-wal",
            "cache-personal.sqlite3",
            "cache-personal.sqlite3-shm",
            "cache-personal-work.sqlite3",
            "orgs.json",
            "account-context.json",
            "images",
            "images-personal",
            "banners",
        ] {
            assert!(is_account_entry(name), "{name}");
        }
    }

    #[test]
    fn logs_and_shared_caches_stay() {
        for name in [
            "diagnostics.log",
            "crash.log",
            "native-dumps",
            "call-reports",
            "backgrounds",
            "agent-mcp",
            "cachex.sqlite3",
            "cache.sqlite3.bak",
            "sign-out-pending",
            "sign-out-credentials.json",
        ] {
            assert!(!is_account_entry(name), "{name}");
        }
    }

    #[test]
    fn lists_only_the_account_entries_of_the_folder() {
        let root = tempfile::tempdir().unwrap();
        for file in ["cache.sqlite3", "cache.sqlite3-wal", "diagnostics.log"] {
            std::fs::write(root.path().join(file), b"x").unwrap();
        }
        std::fs::create_dir(root.path().join("images")).unwrap();
        let names: Vec<String> = account_paths(root.path())
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["cache.sqlite3", "cache.sqlite3-wal", "images"]);
    }

    #[test]
    fn a_custom_cache_or_session_cannot_sign_out() {
        let arguments = |values: &[&str]| -> Vec<String> {
            values.iter().map(|value| (*value).to_owned()).collect()
        };
        assert!(custom_session(arguments(&[
            "teams",
            "--database",
            "/tmp/x"
        ])));
        assert!(custom_session(arguments(&["teams", "--endpoint", "x"])));
        assert!(!custom_session(arguments(&["teams", "--channels-tab"])));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn both_contexts_go_with_their_browser_profiles_and_mode_and_tenant_files() {
        let names: Vec<String> = super::profile_paths(
            &store::account::Account::default(),
            std::path::Path::new("/data"),
            &[],
        )
        .iter()
        .map(|path| path.display().to_string())
        .collect();
        let mut expected = Vec::new();
        for name in [
            "rusty-teams-chrome",
            "rusty-teams-firefox",
            "rusty-teams-chrome-personal",
            "rusty-teams-firefox-personal",
        ] {
            expected.extend([
                format!("/data/{name}"),
                format!("/data/{name}.mode"),
                format!("/data/{name}.mcas"),
            ]);
        }
        assert_eq!(names, expected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_sign_out_moves_the_built_in_view_to_a_store_it_never_used() {
        use crate::webkit_store::{GENERATION_FILE, generation_in};
        let root = tempfile::tempdir().unwrap();
        // Every try of the same sign-out retires the same generation, once.
        let mut pending = Pending::default();
        let retired = super::retired_generation(&mut pending, root.path()).unwrap();
        assert_eq!((retired, pending.webkit_generation), (0, Some(0)));
        super::retire_webkit_generation(root.path(), retired).unwrap();
        super::retire_webkit_generation(root.path(), retired).unwrap();
        assert_eq!(super::retired_generation(&mut pending, root.path()), Ok(0));
        assert_eq!(generation_in(root.path()).unwrap(), 1);
        // The generation outlives the sign-out that removes the account's files.
        assert!(!is_account_entry(GENERATION_FILE));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_sign_out_removes_the_snapshots_and_their_keys() {
        let root = tempfile::tempdir().unwrap();
        let store = webkit::data_store_id("work", None, 0);
        for name in webkit::snapshot_files(&store) {
            std::fs::write(root.path().join(name), b"sealed").unwrap();
        }
        let (credentials, files) = super::webkit_session_items(&[store], root.path());
        assert_eq!(
            credentials,
            [
                Credential::Secret(format!("webkit-session-key.{store}")),
                Credential::Secret(format!("webkit-cookies.{store}")),
            ]
        );
        assert!(remove_all(&files, Instant::now() + WAIT).is_empty());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_generation_that_cannot_be_read_keeps_the_sign_out_pending() {
        use crate::webkit_store::GENERATION_FILE;
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(GENERATION_FILE)).unwrap();
        let mut pending = Pending::default();
        assert!(super::retired_generation(&mut pending, root.path()).is_err());
        assert_eq!(pending.webkit_generation, None);
        assert!(super::retire_webkit_generation(root.path(), 0).is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn flatpak_browser_profiles_go_too() {
        let folders = browser::flatpak_profile_folders(std::path::Path::new("/home/joe"));
        let paths = super::profile_paths(
            &store::account::Account::default(),
            std::path::Path::new("/data"),
            &folders,
        );
        for profile in [
            "/home/joe/.var/app/org.chromium.Chromium/data/rusty-teams-chrome",
            "/home/joe/.var/app/org.mozilla.firefox/data/rusty-teams-firefox",
            "/home/joe/.var/app/org.mozilla.firefox/data/rusty-teams-firefox-personal",
        ] {
            assert!(
                paths.contains(&std::path::PathBuf::from(profile)),
                "{profile} is not removed"
            );
        }
        assert!(
            !paths
                .iter()
                .any(|path| path.starts_with("/home/joe/.var") && path.extension().is_some()),
            "mode and MCAS files stay next to the host profiles"
        );
    }

    #[test]
    fn removes_folders_and_files_and_ignores_missing_ones() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("profile");
        std::fs::create_dir_all(folder.join("Default")).unwrap();
        std::fs::write(folder.join("Default/Cookies"), b"x").unwrap();
        let file = root.path().join("orgs.json");
        std::fs::write(&file, b"{}").unwrap();
        remove(&folder).unwrap();
        remove(&file).unwrap();
        remove(&root.path().join("missing")).unwrap();
        assert!(!folder.exists() && !file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn reports_what_could_not_be_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let inside = locked.join("cache.sqlite3");
        std::fs::write(&inside, b"x").unwrap();
        let free = root.path().join("orgs.json");
        std::fs::write(&free, b"{}").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let left = remove_all(&[inside.clone(), free.clone()], Instant::now());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!free.exists());
        let left: Vec<_> = left.into_iter().map(|(path, _)| path).collect();
        assert_eq!(left, [inside]);
    }
}
