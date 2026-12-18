//! Secrets that belong to a database but are kept in the OS keyring, not in it.
//!
//! The database is a private file, yet a backup, a support request or a copied folder carries
//! everything in it. A secret here leaves only two things in the database: the random
//! namespace that tells this database's keyring entries from another org's, and the names of
//! its secrets. Whoever removes the database (sign-out) reads [`Store::secret_entries`] first
//! and removes those entries with [`delete_secret_entry`].
//!
//! A database in memory (demo, tests) keeps its secrets in memory and never touches the keyring.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use rusqlite::OptionalExtension as _;

use crate::error::{Error, Result};
use crate::store::Store;

const SERVICE: &str = "rusty-teams.secrets";
const NAMESPACE_KEY: &str = "secrets.namespace";
const NAMES_KEY: &str = "secrets.names";

/// Where a store keeps its secrets.
pub(crate) enum Backend {
    Keyring,
    Memory(Mutex<HashMap<String, String>>),
    /// Every call fails, as on a system without a keyring.
    Unavailable,
}

impl Backend {
    pub(crate) fn memory() -> Self {
        Backend::Memory(Mutex::new(HashMap::new()))
    }

    fn load(&self, entry: &str) -> Result<Option<String>> {
        match self {
            Backend::Keyring => {
                with_keyring_entry(SERVICE, entry, |entry| match entry.get_password() {
                    Ok(secret) => Ok(Some(secret)),
                    Err(keyring::Error::NoEntry) => Ok(None),
                    Err(error) => Err(error),
                })
                .map_err(|()| Error::Keyring)
            }
            Backend::Memory(secrets) => Ok(lock(secrets)?.get(entry).cloned()),
            Backend::Unavailable => Err(Error::Keyring),
        }
    }

    fn save(&self, entry: &str, secret: &str) -> Result<()> {
        match self {
            Backend::Keyring => {
                with_keyring_entry(SERVICE, entry, |entry| entry.set_password(secret))
                    .map_err(|()| Error::Keyring)
            }
            Backend::Memory(secrets) => {
                lock(secrets)?.insert(entry.to_owned(), secret.to_owned());
                Ok(())
            }
            Backend::Unavailable => Err(Error::Keyring),
        }
    }

    fn delete(&self, entry: &str) -> Result<()> {
        match self {
            Backend::Keyring => delete_secret_entry(entry),
            Backend::Memory(secrets) => {
                lock(secrets)?.remove(entry);
                Ok(())
            }
            Backend::Unavailable => Err(Error::Keyring),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    mutex.lock().map_err(|_| Error::Poisoned)
}

/// One keyring call on a thread of its own. Secret Service's synchronous API drives its own
/// async runtime and must not be nested in a caller's Tokio runtime; this also keeps every
/// platform keyring access off that runtime.
pub(crate) fn with_keyring_entry<T: Send>(
    service: &str,
    user: &str,
    operation: impl FnOnce(keyring::Entry) -> std::result::Result<T, keyring::Error> + Send,
) -> std::result::Result<T, ()> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                // Never wait: sync and UI-thread callers land here, and a merge that already
                // holds the turn calls in from this other thread. Take the turn only if free.
                let _turn = crate::try_keyring_lock();
                keyring::Entry::new(service, user)
                    .and_then(operation)
                    .map_err(|_| ())
            })
            .join()
            .unwrap_or(Err(()))
    })
}

/// Reads a keyring entry that no database names, such as the built-in view's cookies; `None`
/// when it was never saved.
pub fn load_secret_entry(entry: &str) -> Result<Option<String>> {
    Backend::Keyring.load(entry)
}

/// Saves a keyring entry that no database names. Its owner removes it with
/// [`delete_secret_entry`].
pub fn save_secret_entry(entry: &str, secret: &str) -> Result<()> {
    Backend::Keyring.save(entry, secret)
}

/// Removes one keyring entry named by [`Store::secret_entries`] or saved with
/// [`save_secret_entry`]. One that is already gone counts as removed.
pub fn delete_secret_entry(entry: &str) -> Result<()> {
    with_keyring_entry(SERVICE, entry, |entry| match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    })
    .map_err(|()| Error::Keyring)
}

impl Store {
    /// The secret `name`, or `None` when none was saved. A name that was never saved is
    /// answered from the database alone, and a secret is read from the keyring once per run:
    /// each keyring read can show the user an unlock or permission prompt.
    pub fn secret(&self, name: &str) -> Result<Option<String>> {
        if let Some(secret) = lock(&self.secret_cache)?.get(name) {
            return Ok(Some(secret.clone()));
        }
        if !self.secret_names()?.contains(name) {
            return Ok(None);
        }
        let secret = self.secrets.load(&self.secret_entry(name)?)?;
        if let Some(secret) = &secret {
            lock(&self.secret_cache)?.insert(name.to_owned(), secret.clone());
        }
        Ok(secret)
    }

    /// Saves the secret `name`. On an error nothing was saved.
    pub fn set_secret(&self, name: &str, secret: &str) -> Result<()> {
        if lock(&self.secret_cache)?.get(name).map(String::as_str) == Some(secret) {
            return Ok(());
        }
        let entry = self.secret_entry(name)?;
        let mut names = self.secret_names()?;
        // Named before it is written: an entry the database does not name would stay in the
        // keyring when the database is removed.
        let named_before = !names.insert(name.to_owned());
        if !named_before {
            self.set_secret_names(&names)?;
        }
        if let Err(error) = self.secrets.save(&entry, secret) {
            if !named_before {
                names.remove(name);
                self.set_secret_names(&names)?;
            }
            return Err(error);
        }
        lock(&self.secret_cache)?.insert(name.to_owned(), secret.to_owned());
        Ok(())
    }

    /// Removes the secret `name`; one that was never saved counts as removed.
    pub fn delete_secret(&self, name: &str) -> Result<()> {
        let mut names = self.secret_names()?;
        if !names.contains(name) {
            return Ok(());
        }
        self.secrets.delete(&self.secret_entry(name)?)?;
        lock(&self.secret_cache)?.remove(name);
        names.remove(name);
        self.set_secret_names(&names)
    }

    /// The names of the secrets this database has saved.
    pub fn secret_names(&self) -> Result<BTreeSet<String>> {
        Ok(self
            .meta(NAMES_KEY)?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
    }

    /// The keyring entries of this database's secrets, for [`delete_secret_entry`] once the
    /// database is gone.
    pub fn secret_entries(&self) -> Result<Vec<String>> {
        let names = self.secret_names()?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        names.iter().map(|name| self.secret_entry(name)).collect()
    }

    fn set_secret_names(&self, names: &BTreeSet<String>) -> Result<()> {
        let json = serde_json::to_string(names).unwrap_or_else(|_| "[]".to_owned());
        self.set_meta(NAMES_KEY, &json)
    }

    /// The keyring entry of the secret `name`: the database's namespace, then the name.
    fn secret_entry(&self, name: &str) -> Result<String> {
        let namespace = match self.meta(NAMESPACE_KEY)? {
            Some(namespace) if !namespace.is_empty() => namespace,
            _ => {
                let connection = self.lock()?;
                connection.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, lower(hex(randomblob(16)))) \
                     ON CONFLICT (key) DO NOTHING",
                    [NAMESPACE_KEY],
                )?;
                connection
                    .query_row(
                        "SELECT value FROM meta WHERE key = ?1",
                        [NAMESPACE_KEY],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .unwrap_or_default()
            }
        };
        Ok(format!("{namespace}/{name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn saved(store: &Store) -> HashMap<String, String> {
        match &store.secrets {
            Backend::Memory(secrets) => secrets.lock().unwrap().clone(),
            _ => panic!("a store in memory keeps its secrets in memory"),
        }
    }

    #[test]
    fn a_secret_round_trips_and_leaves_only_its_name_in_the_database() {
        let store = store();
        assert_eq!(store.secret("mcp.token").unwrap(), None);
        store.set_secret("mcp.token", "s3cret-value").unwrap();
        assert_eq!(
            store.secret("mcp.token").unwrap().as_deref(),
            Some("s3cret-value")
        );
        assert_eq!(
            store.meta(NAMES_KEY).unwrap().as_deref(),
            Some(r#"["mcp.token"]"#)
        );
        let namespace = store.meta(NAMESPACE_KEY).unwrap().unwrap();
        assert_eq!(namespace.len(), 32);
        assert_eq!(
            store.secret_entries().unwrap(),
            [format!("{namespace}/mcp.token")]
        );
        assert_eq!(
            saved(&store)
                .get(&format!("{namespace}/mcp.token"))
                .map(String::as_str),
            Some("s3cret-value")
        );
    }

    #[test]
    fn two_databases_do_not_share_entries() {
        let (first, second) = (store(), store());
        first.set_secret("mcp.token", "one").unwrap();
        second.set_secret("mcp.token", "two").unwrap();
        assert_ne!(
            first.secret_entries().unwrap(),
            second.secret_entries().unwrap()
        );
    }

    #[test]
    fn a_secret_is_read_from_the_backend_once() {
        let store = store();
        store.set_secret("agent.one.api_key", "first").unwrap();
        lock(&store.secret_cache).unwrap().clear();
        assert_eq!(
            store.secret("agent.one.api_key").unwrap().as_deref(),
            Some("first")
        );
        // The backend changes behind the store's back; the store keeps what it read.
        if let Backend::Memory(secrets) = &store.secrets {
            secrets.lock().unwrap().clear();
        }
        assert_eq!(
            store.secret("agent.one.api_key").unwrap().as_deref(),
            Some("first")
        );
    }

    #[test]
    fn a_name_that_was_never_saved_does_not_reach_the_backend() {
        let store = store();
        let namespace_before = store.meta(NAMESPACE_KEY).unwrap();
        assert_eq!(store.secret("mcp.token").unwrap(), None);
        store.delete_secret("mcp.token").unwrap();
        assert!(store.secret_entries().unwrap().is_empty());
        assert_eq!(store.meta(NAMESPACE_KEY).unwrap(), namespace_before);
    }

    #[test]
    fn a_deleted_secret_is_gone_from_the_backend_and_the_names() {
        let store = store();
        store.set_secret("mcp.token", "value").unwrap();
        store.set_secret("agent.one.api_key", "key").unwrap();
        store.delete_secret("mcp.token").unwrap();
        assert_eq!(store.secret("mcp.token").unwrap(), None);
        assert_eq!(
            store
                .secret_names()
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["agent.one.api_key"]
        );
        assert_eq!(saved(&store).len(), 1);
    }

    #[test]
    fn a_secret_the_backend_refuses_is_not_named() {
        let store = Store::open_in_memory_without_keyring().unwrap();
        assert!(store.set_secret("mcp.token", "value").is_err());
        assert!(store.secret_names().unwrap().is_empty());
        assert_eq!(store.secret("mcp.token").unwrap(), None);
    }

    #[test]
    fn saving_again_replaces_the_secret() {
        let store = store();
        store.set_secret("mcp.token", "old").unwrap();
        store.set_secret("mcp.token", "new").unwrap();
        assert_eq!(store.secret("mcp.token").unwrap().as_deref(), Some("new"));
        assert_eq!(saved(&store).len(), 1);
    }
}
