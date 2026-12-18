//! Finds the MCP server of the running app. The port is in the app's database and the token in
//! the OS keyring (or the database on a system without one), so the CLI needs no setup.
//!
//! The app keeps one database per context: `cache.sqlite3` for the home work org,
//! `cache-personal.sqlite3` for a personal account and `cache-<tenant>.sqlite3` for an active
//! guest org, each with its own MCP settings and token. Which one is open depends on state the
//! CLI cannot see, so it returns every candidate, the most recently written first, and the
//! caller uses the first one the server accepts.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mcp::McpEndpoint;
use store::Store;
use store::account::Account;

pub const PORT_ENV: &str = "BTEAMS_PORT";
pub const TOKEN_ENV: &str = "BTEAMS_TOKEN";

/// The names `mcp::settings` saves the token under. The second is the database fallback on a
/// system without a keyring.
const TOKEN_SECRET: &str = "mcp.token";
const TOKEN_META: &str = "agents.token";

#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub port: Option<u16>,
    pub token: Option<String>,
    pub account: Option<String>,
    pub database: Option<PathBuf>,
}

pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

pub fn candidates(overrides: &Overrides) -> Result<Vec<McpEndpoint>, String> {
    if let (Some(port), Some(token)) = (overrides.port, overrides.token.clone()) {
        return Ok(vec![McpEndpoint {
            url: url(port),
            token,
        }]);
    }
    let databases = match &overrides.database {
        Some(path) => vec![path.clone()],
        None => {
            let account = match &overrides.account {
                Some(name) => Account::named(name)?,
                None => Account::default(),
            };
            let folders = data_folders(&account);
            let found = databases_in(&folders);
            if found.is_empty() {
                let searched: Vec<String> = folders
                    .iter()
                    .map(|folder| folder.display().to_string())
                    .collect();
                return Err(format!(
                    "no BradyTeams data in {}: start the app once, or pass --port and --token",
                    searched.join(" or ")
                ));
            }
            found
        }
    };
    let mut endpoints: Vec<McpEndpoint> = Vec::new();
    let mut keyring_failed = false;
    for path in &databases {
        let store = Store::open_read_only(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let port = overrides
            .port
            .unwrap_or_else(|| mcp::load_policy(&store).port);
        let token = match &overrides.token {
            Some(token) => Some(token.clone()),
            None => match stored_token(&store) {
                Ok(token) => token,
                Err(()) => {
                    keyring_failed = true;
                    None
                }
            },
        };
        let Some(token) = token else {
            continue;
        };
        let endpoint = McpEndpoint {
            url: url(port),
            token,
        };
        if !endpoints.contains(&endpoint) {
            endpoints.push(endpoint);
        }
    }
    if endpoints.is_empty() {
        return Err(if keyring_failed {
            format!(
                "cannot read the MCP token from the OS keyring: allow access, or pass --token \
                 or set {TOKEN_ENV} (copy it from BradyTeams Settings > MCP)"
            )
        } else {
            "no MCP token yet: turn on the MCP server in BradyTeams Settings > MCP".to_owned()
        });
    }
    Ok(endpoints)
}

/// Releases before the local data folder kept the database in the roaming one, which differs
/// on Windows; the app still finds a database left there.
fn data_folders(account: &Account) -> Vec<PathBuf> {
    let Some(directories) = account.dirs() else {
        return Vec::new();
    };
    let mut folders = vec![directories.data_local_dir().to_path_buf()];
    if directories.data_dir() != directories.data_local_dir() {
        folders.push(directories.data_dir().to_path_buf());
    }
    folders
}

fn databases_in(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = folders
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_database(path))
        .map(|path| (last_write(&path), path))
        .collect();
    found.sort_by_key(|(written, _)| std::cmp::Reverse(*written));
    found.into_iter().map(|(_, path)| path).collect()
}

fn is_database(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("cache") && name.ends_with(".sqlite3"))
}

/// A running app writes to the WAL file, so its time beats the database file's.
fn last_write(path: &Path) -> SystemTime {
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
    };
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    modified(path)
        .into_iter()
        .chain(modified(Path::new(&wal)))
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// `Err` when the keyring holds the token but refused to give it.
fn stored_token(store: &Store) -> Result<Option<String>, ()> {
    let from_keyring = store.secret(TOKEN_SECRET);
    let from_database = store.meta(TOKEN_META).ok().flatten();
    match (from_keyring, from_database) {
        (Ok(Some(token)), _) if !token.is_empty() => Ok(Some(token)),
        (_, Some(token)) if !token.is_empty() => Ok(Some(token)),
        (Err(_), _) => Err(()),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_cache_databases_are_candidates() {
        assert!(is_database(Path::new("/d/cache.sqlite3")));
        assert!(is_database(Path::new("/d/cache-personal.sqlite3")));
        assert!(is_database(Path::new("/d/cache-0000-1111.sqlite3")));
        assert!(!is_database(Path::new("/d/cache.sqlite3-wal")));
        assert!(!is_database(Path::new("/d/images.sqlite3")));
    }

    #[test]
    fn the_most_recently_written_database_comes_first() {
        let directory = tempfile::tempdir().unwrap();
        let old = directory.path().join("cache.sqlite3");
        let new = directory.path().join("cache-personal.sqlite3");
        std::fs::write(&old, b"").unwrap();
        std::fs::write(&new, b"").unwrap();
        let earlier = SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        std::fs::write(directory.path().join("notes.txt"), b"").unwrap();
        let found = databases_in(&[directory.path().to_path_buf()]);
        assert_eq!(found, [new, old]);
    }

    #[test]
    fn a_port_and_token_need_no_database() {
        let found = candidates(&Overrides {
            port: Some(4000),
            token: Some("t".to_owned()),
            ..Overrides::default()
        })
        .unwrap();
        assert_eq!(found[0].url, "http://127.0.0.1:4000/mcp");
    }

    #[test]
    fn a_database_with_a_token_in_meta_gives_its_port() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let owner = Store::open(&path).unwrap();
        owner.set_meta(TOKEN_META, "from-meta").unwrap();
        drop(owner);
        let found = candidates(&Overrides {
            database: Some(path),
            ..Overrides::default()
        })
        .unwrap();
        assert_eq!(found[0].token, "from-meta");
        assert_eq!(found[0].url, url(mcp::DEFAULT_PORT));
    }
}
