//! Where the built-in view keeps an account's session on macOS (ADR 0043): a sealed snapshot of
//! its memory-only WebKit store per context, in a file in the account's data folder, with its
//! key in a Keychain item.
//!
//! A session is named by the account, the context and a generation. A sign-out moves the account
//! to another generation before it removes the old snapshots and keys, so nothing it could not
//! remove is ever opened again.

use std::path::Path;
use std::time::{Duration, Instant};

use app_base::account_context::TeamsContext;
use store::account::Account;
use uuid::Uuid;

/// In the account's data folder. A sign-out keeps it: the next sign-in gets a new store.
pub(crate) const GENERATION_FILE: &str = "webkit-store-generation";
const CONTEXTS: [TeamsContext; 2] = [TeamsContext::Work, TeamsContext::Personal];
/// How long a start waits for WebKit to list and remove the data stores of earlier builds.
const EARLIER_STORES_WAIT: Duration = Duration::from_secs(5);

/// A missing file is the first generation. A damaged one could hide a retired generation, so
/// the account moves to a random new one, kept in the file, and signs in again. A file that
/// cannot be read may name a retired generation all the same: no store is used then.
pub(crate) fn generation_in(data_dir: &Path) -> std::io::Result<u64> {
    let text = match std::fs::read_to_string(data_dir.join(GENERATION_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    if let Ok(generation) = text.trim().parse() {
        return Ok(generation);
    }
    let fresh = Uuid::new_v4().as_u64_pair().0;
    write_generation(data_dir, fresh)?;
    Ok(fresh)
}

/// Moves the account past `retired`, whose stores are then never opened again.
pub(crate) fn retire(data_dir: &Path, retired: u64) -> std::io::Result<()> {
    write_generation(data_dir, retired.wrapping_add(1))
}

/// Written whole or not at all: a half-written file would read as damaged.
fn write_generation(data_dir: &Path, generation: u64) -> std::io::Result<()> {
    let partial = data_dir.join(format!("{GENERATION_FILE}.partial"));
    std::fs::write(&partial, generation.to_string())?;
    std::fs::rename(&partial, data_dir.join(GENERATION_FILE))
}

pub(crate) fn store_id(account: &Account, context: TeamsContext, generation: u64) -> Uuid {
    let context = match context {
        TeamsContext::Work => "work",
        TeamsContext::Personal => "personal",
    };
    webkit::data_store_id(context, account.name(), generation)
}

/// The sessions of both contexts in `generation`, used or not.
pub(crate) fn store_ids(account: &Account, generation: u64) -> [Uuid; 2] {
    CONTEXTS.map(|context| store_id(account, context, generation))
}

/// The sealed snapshot of the session `store`, in the account's data folder.
pub(crate) fn snapshot_vault(data_dir: &Path, store: &Uuid) -> webkit::SealedFile {
    webkit::SealedFile::new(
        data_dir.join(webkit::snapshot_file(store)),
        std::sync::Arc::new(KeychainSlot {
            entry: webkit::snapshot_key_entry(store),
        }),
    )
}

/// The Keychain item with the key of one snapshot, in the app's keyring service.
struct KeychainSlot {
    entry: String,
}

impl webkit::KeySlot for KeychainSlot {
    fn load(&self) -> Result<Option<String>, String> {
        store::load_secret_entry(&self.entry).map_err(|error| error.to_string())
    }

    fn save(&self, key: &str) -> Result<(), String> {
        store::save_secret_entry(&self.entry, key).map_err(|error| error.to_string())
    }
}

/// Removes the persistent data stores in which earlier builds kept a session, of every account
/// and id scheme, with the Keychain items that held their cookies. Runs at every start on the
/// main thread, before the view starts, whether or not this Mac runs the view: earlier builds
/// used it on macOS 14 and 15 too. A store WebKit refuses stays for the next start.
///
/// WebKit keeps the stores per executable, so a development build cleans only its own.
pub(crate) fn remove_earlier_stores() {
    let started = Instant::now();
    let found = match webkit::remove_all_data_stores(EARLIER_STORES_WAIT) {
        Ok(Some(found)) => found,
        Ok(None) => return,
        Err(error) => {
            app_base::diagnostics::record(format!(
                "sign-in view: the data stores of earlier builds were not removed: {error}"
            ));
            return;
        }
    };
    if found.removed.is_empty() && found.refused.is_empty() {
        return;
    }
    app_base::diagnostics::record(format!(
        "sign-in view: removed {} on-disk data stores of earlier builds, which may hold a plain-text refresh token, in {} ms{}",
        found.removed.len(),
        started.elapsed().as_millis(),
        if found.refused.is_empty() {
            String::new()
        } else {
            format!(
                "; {} not removed: {}",
                found.refused.len(),
                found
                    .refused
                    .iter()
                    .map(|(store, error)| format!("{store}: {error}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        }
    ));
    if !found.removed.is_empty() {
        // A Keychain call may wait for the user, so the start does not.
        std::thread::spawn(move || forget_legacy_cookies(&found.removed));
    }
}

/// Removes the Keychain items in which an earlier build kept the persistent cookies of `stores`,
/// once their on-disk stores are gone. One that is still there is removed at the next sign-out.
fn forget_legacy_cookies(stores: &[Uuid]) {
    for store in stores {
        if let Err(error) = store::delete_secret_entry(&webkit::legacy_vault_entry(store)) {
            app_base::diagnostics::record(format!(
                "sign-in view: an earlier build's cookie item was not removed: {error}"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_account_context_and_generation_has_a_store_of_its_own() {
        let first = Account::default();
        let second = Account::named("second").unwrap();
        let ids = [
            store_ids(&first, 0),
            store_ids(&first, 1),
            store_ids(&second, 0),
        ]
        .concat();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), ids.len());
        assert_eq!(store_id(&first, TeamsContext::Work, 0), ids[0]);
        assert_eq!(store_id(&first, TeamsContext::Personal, 0), ids[1]);
    }

    #[test]
    fn retiring_a_generation_moves_the_account_past_it() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(generation_in(folder.path()).unwrap(), 0);
        retire(folder.path(), 0).unwrap();
        assert_eq!(generation_in(folder.path()).unwrap(), 1);
        retire(folder.path(), 1).unwrap();
        assert_eq!(generation_in(folder.path()).unwrap(), 2);
    }

    #[test]
    fn a_damaged_generation_never_falls_back_to_an_old_one() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(GENERATION_FILE), "junk").unwrap();
        let fresh = generation_in(folder.path()).unwrap();
        assert!(fresh > 2, "{fresh}");
        assert_eq!(generation_in(folder.path()).unwrap(), fresh);
    }

    #[test]
    fn a_generation_that_cannot_be_read_names_no_store() {
        let folder = tempfile::tempdir().unwrap();
        // Reading a folder fails without the file being missing.
        std::fs::create_dir(folder.path().join(GENERATION_FILE)).unwrap();
        assert!(generation_in(folder.path()).is_err());
        assert!(folder.path().join(GENERATION_FILE).is_dir());
    }
}
