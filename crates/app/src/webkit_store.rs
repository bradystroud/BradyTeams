//! Where the built-in view keeps an account's session on macOS (ADR 0043): a WebKit data store
//! per context, and the store's persistent cookies in a keychain item, never in WebKit's cookie
//! file.
//!
//! A store is named by the account, the context and a generation. A sign-out moves the account
//! to another generation before it removes the old stores, so a store WebKit would not remove
//! is never opened again.

use std::path::Path;

use app_base::account_context::TeamsContext;
use store::account::Account;
use uuid::Uuid;

/// In the account's data folder. A sign-out keeps it: the next sign-in gets a new store.
pub(crate) const GENERATION_FILE: &str = "webkit-store-generation";
const CONTEXTS: [TeamsContext; 2] = [TeamsContext::Work, TeamsContext::Personal];

/// The generation whose stores the account uses now. With no data folder there is nothing a
/// sign-out could have retired.
pub(crate) fn generation(account: &Account) -> u64 {
    account
        .data_local_dir()
        .map(|data_dir| generation_in(&data_dir))
        .unwrap_or_default()
}

/// A missing file is the first generation. A damaged one could hide a retired generation, so
/// the account moves to a random new one and signs in again.
pub(crate) fn generation_in(data_dir: &Path) -> u64 {
    match std::fs::read_to_string(data_dir.join(GENERATION_FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        read => match read.ok().and_then(|text| text.trim().parse().ok()) {
            Some(generation) => generation,
            None => {
                let fresh = Uuid::new_v4().as_u64_pair().0;
                let _ = write_generation(data_dir, fresh);
                fresh
            }
        },
    }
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

/// The stores of both contexts in `generation`, used or not.
pub(crate) fn store_ids(account: &Account, generation: u64) -> [Uuid; 2] {
    CONTEXTS.map(|context| store_id(account, context, generation))
}

/// The keychain item of one store, in the app's keyring service.
pub(crate) struct KeychainVault {
    entry: String,
}

impl KeychainVault {
    pub(crate) fn new(store: &Uuid) -> Self {
        KeychainVault {
            entry: webkit::vault_entry(store),
        }
    }
}

impl webkit::CookieVault for KeychainVault {
    fn load(&self) -> Result<Option<String>, String> {
        store::load_secret_entry(&self.entry).map_err(|error| error.to_string())
    }

    fn save(&self, cookies: &str) -> Result<(), String> {
        store::save_secret_entry(&self.entry, cookies).map_err(|error| error.to_string())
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
        assert_eq!(generation_in(folder.path()), 0);
        retire(folder.path(), 0).unwrap();
        assert_eq!(generation_in(folder.path()), 1);
        retire(folder.path(), 1).unwrap();
        assert_eq!(generation_in(folder.path()), 2);
    }

    #[test]
    fn a_damaged_generation_never_falls_back_to_an_old_one() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(GENERATION_FILE), "junk").unwrap();
        let fresh = generation_in(folder.path());
        assert!(fresh > 2, "{fresh}");
        assert_eq!(generation_in(folder.path()), fresh);
    }
}
