//! Which orgs other instances on this machine show, so a toast for an org is not shown twice.
//!
//! The same Microsoft account can run in two instances (`--account`, ADR 0030), each with
//! another org open. Every instance watches the orgs it does not show (ADR 0017). Without this,
//! a message in an org that one window shows would also toast from the other window.
//!
//! The instance that shows an org holds a shared lock on a file named after the org and the
//! user. The OS releases it when the process ends, also after a crash, so no stale state stays.
//! A watcher that cannot take the lock exclusively knows another instance shows that org.
use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;

use sha2::{Digest, Sha256};

const PREFIX: &str = "rusty-teams-open-org";

/// Held while this instance shows the org; dropping it releases the lock.
#[derive(Debug)]
pub struct OpenOrgClaim {
    _file: File,
}

/// Marks the org as shown by this instance. `None` when the lock file cannot be used; toasts
/// of other instances then stay as they were.
pub fn claim(tenant_id: &str, user_id: &str) -> Option<OpenOrgClaim> {
    let path = lock_path(tenant_id, user_id);
    if let Some(folder) = path.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    // Owner-only, also where the folder falls back to a temp folder that users share.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(&path)
        .map_err(|error| {
            crate::diagnostics::record(format!("orgs: open org lock not created: {error}"))
        })
        .ok()?;
    // Blocks only while a watcher's check holds the lock, which it releases at once.
    match file.lock_shared() {
        Ok(()) => Some(OpenOrgClaim { _file: file }),
        Err(error) => {
            crate::diagnostics::record(format!("orgs: open org lock not taken: {error}"));
            None
        }
    }
}

/// Whether another instance shows this org for this user.
pub fn shown_elsewhere(tenant_id: &str, user_id: &str) -> bool {
    let Ok(file) = File::open(lock_path(tenant_id, user_id)) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// The same for every account of this user, so every instance finds it. The ids are
/// hashed: only GUIDs are expected, but nothing from the server goes into a file name.
fn lock_path(tenant_id: &str, user_id: &str) -> PathBuf {
    let digest = Sha256::digest(format!(
        "{}\n{}",
        tenant_id.to_ascii_lowercase(),
        user_id.to_ascii_lowercase()
    ));
    let key: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // Folders of this user only: in a temp folder that other users share, one of them could make
    // the file first and hold its lock.
    let directory = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.cache_dir().to_path_buf()))
        .unwrap_or_else(std::env::temp_dir);
    directory.join(format!("{PREFIX}-{}-{key}.lock", user_name()))
}

fn user_name() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique(name: &str) -> String {
        format!(
            "{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        )
    }

    #[test]
    fn an_org_is_shown_elsewhere_only_while_a_claim_holds_it() {
        let tenant = unique("tenant");
        assert!(!shown_elsewhere(&tenant, "user"));
        // A second file description stands in for the other instance: locks are per open file.
        let claim = claim(&tenant, "user").expect("claimed");
        assert!(shown_elsewhere(&tenant, "user"));
        assert!(!shown_elsewhere(&tenant, "another user"));
        assert!(!shown_elsewhere(&unique("other tenant"), "user"));
        drop(claim);
        assert!(!shown_elsewhere(&tenant, "user"));
        let _ = std::fs::remove_file(lock_path(&tenant, "user"));
    }

    #[test]
    fn two_instances_can_show_the_same_org() {
        let tenant = unique("shared");
        let first = claim(&tenant, "user").expect("first");
        let second = claim(&tenant, "user").expect("second");
        drop(first);
        assert!(shown_elsewhere(&tenant, "user"));
        drop(second);
        assert!(!shown_elsewhere(&tenant, "USER"));
        let _ = std::fs::remove_file(lock_path(&tenant, "user"));
    }
}
