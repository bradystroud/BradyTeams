//! The session snapshot at rest: sealed with AES-256-GCM under a random key of its own, which
//! sits in the Keychain, and written to a file only the user can read. The file alone opens
//! nothing, and the key alone holds no session.
//!
//! The file is `RTWKSNAP`, a format version byte, a 12-byte nonce, then the sealed snapshot and
//! its tag; the magic and version are the additional data, so another version never opens.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};

const MAGIC: &[u8; 8] = b"RTWKSNAP";
/// Every change to this file's layout or to the snapshot's JSON (`crate::snapshot`) must bump
/// it: a build opens only its own version, and treats any other as no snapshot.
const VERSION: u8 = 1;
const HEADER_LEN: usize = MAGIC.len() + 1;
const KEY_LEN: usize = 32;

/// Where the app keeps the key of one snapshot, as text. Called off the main thread; a call may
/// wait for a Keychain prompt.
pub trait KeySlot: Send + Sync {
    /// The key saved last, or `None` when there is none.
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, key: &str) -> Result<(), String>;
}

/// Why a saved snapshot did not come back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// The key or the file could not be read (a locked Keychain, a refused prompt, a file the
    /// process may not read). The snapshot may still be good, so nothing may replace it until a
    /// read succeeds.
    Unreadable(String),
    /// The snapshot cannot be opened: damaged, of another version, or its key is gone or wrong.
    /// The view starts signed out, and its next snapshot replaces this one.
    Discarded(String),
}

/// Where the view keeps its session between runs. Called off the main thread.
pub trait SessionVault: Send + Sync {
    /// The snapshot saved last, or `None` when there is none.
    fn load(&self) -> Result<Option<Vec<u8>>, LoadError>;
    fn save(&self, snapshot: &[u8]) -> Result<(), String>;
}

/// A [`SessionVault`] in one file, sealed with a key from a [`KeySlot`].
pub struct SealedFile {
    path: PathBuf,
    slot: Arc<dyn KeySlot>,
    /// The key once read or made, so a save does not go to the Keychain each time.
    key: Mutex<Option<[u8; KEY_LEN]>>,
}

impl SealedFile {
    pub fn new(path: PathBuf, slot: Arc<dyn KeySlot>) -> Self {
        SealedFile {
            path,
            slot,
            key: Mutex::new(None),
        }
    }

    fn remember(&self, key: [u8; KEY_LEN]) {
        if let Ok(mut slot) = self.key.lock() {
            *slot = Some(key);
        }
    }

    fn remembered(&self) -> Option<[u8; KEY_LEN]> {
        self.key.lock().ok().and_then(|slot| *slot)
    }

    /// The key to seal with: the one in the slot, or a new one saved there when the slot has
    /// none, or only a damaged one. A slot that cannot be read is never written over: it may
    /// hold the key of a good snapshot.
    fn key_for_saving(&self) -> Result<[u8; KEY_LEN], String> {
        if let Some(key) = self.remembered() {
            return Ok(key);
        }
        let key = match self.slot.load()?.as_deref().and_then(decode_key) {
            Some(key) => key,
            None => {
                let mut key = [0u8; KEY_LEN];
                SystemRandom::new()
                    .fill(&mut key)
                    .map_err(|_| "no random key".to_owned())?;
                self.slot.save(&STANDARD.encode(key))?;
                key
            }
        };
        self.remember(key);
        Ok(key)
    }
}

impl SessionVault for SealedFile {
    fn load(&self) -> Result<Option<Vec<u8>>, LoadError> {
        let sealed = match std::fs::read(&self.path) {
            Ok(sealed) => sealed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(LoadError::Unreadable(format!(
                    "the snapshot file is not readable: {error}"
                )));
            }
        };
        let key = match self.slot.load() {
            Err(error) => return Err(LoadError::Unreadable(error)),
            Ok(None) => {
                return Err(LoadError::Discarded(
                    "its key is not in the keychain".into(),
                ));
            }
            Ok(Some(text)) => decode_key(&text)
                .ok_or_else(|| LoadError::Discarded("its key is damaged".into()))?,
        };
        self.remember(key);
        open(&key, &sealed).map(Some).map_err(LoadError::Discarded)
    }

    fn save(&self, snapshot: &[u8]) -> Result<(), String> {
        let key = self.key_for_saving()?;
        let sealed = seal(&key, snapshot)?;
        write_atomically(&self.path, &sealed).map_err(|error| error.to_string())
    }
}

fn decode_key(text: &str) -> Option<[u8; KEY_LEN]> {
    STANDARD.decode(text.trim()).ok()?.try_into().ok()
}

fn header() -> [u8; HEADER_LEN] {
    let mut header = [0u8; HEADER_LEN];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    header[MAGIC.len()] = VERSION;
    header
}

fn aead_key(key: &[u8; KEY_LEN]) -> Result<LessSafeKey, String> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| "the key does not fit AES-256-GCM".to_owned())
}

fn seal(key: &[u8; KEY_LEN], plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| "no random nonce".to_owned())?;
    let header = header();
    let mut body = plain.to_vec();
    aead_key(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(header),
            &mut body,
        )
        .map_err(|_| "the snapshot could not be sealed".to_owned())?;
    let mut sealed = Vec::with_capacity(HEADER_LEN + NONCE_LEN + body.len());
    sealed.extend_from_slice(&header);
    sealed.extend_from_slice(&nonce);
    sealed.extend_from_slice(&body);
    Ok(sealed)
}

fn open(key: &[u8; KEY_LEN], sealed: &[u8]) -> Result<Vec<u8>, String> {
    if sealed.len() < HEADER_LEN + NONCE_LEN + AES_256_GCM.tag_len() || !sealed.starts_with(MAGIC) {
        return Err("not a session snapshot".into());
    }
    let version = sealed[MAGIC.len()];
    if version != VERSION {
        return Err(format!(
            "format version {version}, this build reads {VERSION}"
        ));
    }
    let nonce: [u8; NONCE_LEN] = sealed[HEADER_LEN..HEADER_LEN + NONCE_LEN]
        .try_into()
        .map_err(|_| "no nonce".to_owned())?;
    let mut body = sealed[HEADER_LEN + NONCE_LEN..].to_vec();
    let plain = aead_key(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(header()),
            &mut body,
        )
        .map_err(|_| "it does not open with its key: damaged, or sealed with another".to_owned())?;
    Ok(plain.to_vec())
}

/// Writes the whole file or leaves the old one: a half-written snapshot would never open. Only
/// the user may read it.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".partial");
    let partial = path.with_file_name(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&partial)?;
    // A partial file left by an earlier run keeps the mode it was made with.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keychain item that answers from a script.
    #[derive(Default)]
    struct FakeSlot {
        key: Mutex<Option<String>>,
        unreadable: std::sync::atomic::AtomicBool,
        saves: std::sync::atomic::AtomicUsize,
    }

    impl KeySlot for FakeSlot {
        fn load(&self) -> Result<Option<String>, String> {
            if self.unreadable.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("locked".into());
            }
            Ok(self.key.lock().unwrap().clone())
        }

        fn save(&self, key: &str) -> Result<(), String> {
            self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *self.key.lock().unwrap() = Some(key.to_owned());
            Ok(())
        }
    }

    fn sealed_file(folder: &Path, slot: &Arc<FakeSlot>) -> SealedFile {
        SealedFile::new(folder.join("webkit-session"), slot.clone())
    }

    #[test]
    fn a_snapshot_comes_back_through_a_new_file_handle_and_is_sealed_at_rest() {
        let folder = tempfile::tempdir().unwrap();
        let slot = Arc::new(FakeSlot::default());
        let file = sealed_file(folder.path(), &slot);
        assert_eq!(file.load(), Ok(None));
        file.save(b"secret session one").unwrap();
        file.save(b"secret session two").unwrap();
        assert_eq!(slot.saves.load(std::sync::atomic::Ordering::SeqCst), 1);
        let on_disk = std::fs::read(folder.path().join("webkit-session")).unwrap();
        assert!(on_disk.starts_with(MAGIC));
        assert!(!on_disk.windows(6).any(|window| window == b"secret"));
        assert!(!folder.path().join("webkit-session.partial").exists());
        let again = sealed_file(folder.path(), &slot);
        assert_eq!(again.load(), Ok(Some(b"secret session two".to_vec())));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(folder.path().join("webkit-session"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_damaged_snapshot_of_another_version_or_without_its_key_is_discarded() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("webkit-session");
        let slot = Arc::new(FakeSlot::default());
        sealed_file(folder.path(), &slot).save(b"session").unwrap();
        let good = std::fs::read(&path).unwrap();
        let discarded = |bytes: &[u8], slot: &Arc<FakeSlot>| {
            std::fs::write(&path, bytes).unwrap();
            matches!(
                sealed_file(folder.path(), slot).load(),
                Err(LoadError::Discarded(_))
            )
        };
        let mut tampered = good.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(discarded(&tampered, &slot), "a changed byte");
        let mut next_version = good.clone();
        next_version[MAGIC.len()] = VERSION + 1;
        assert!(discarded(&next_version, &slot), "another version");
        assert!(discarded(b"RTWK", &slot), "a cut-off file");
        let other_key = Arc::new(FakeSlot::default());
        other_key.save(&STANDARD.encode([7u8; KEY_LEN])).unwrap();
        assert!(discarded(&good, &other_key), "another key");
        assert!(
            discarded(&good, &Arc::new(FakeSlot::default())),
            "no key at all"
        );
        let damaged_key = Arc::new(FakeSlot::default());
        damaged_key.save("not a key").unwrap();
        assert!(discarded(&good, &damaged_key), "a damaged key");
    }

    #[test]
    fn an_unreadable_key_is_never_written_over() {
        let folder = tempfile::tempdir().unwrap();
        let slot = Arc::new(FakeSlot::default());
        sealed_file(folder.path(), &slot).save(b"session").unwrap();
        let key = slot.key.lock().unwrap().clone();
        slot.unreadable
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let file = sealed_file(folder.path(), &slot);
        assert!(matches!(file.load(), Err(LoadError::Unreadable(_))));
        assert!(file.save(b"newer").is_err());
        assert_eq!(*slot.key.lock().unwrap(), key);
        slot.unreadable
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(file.load(), Ok(Some(b"session".to_vec())));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_unreadable_not_discarded() {
        let folder = tempfile::tempdir().unwrap();
        // A folder in the file's place: reading it fails with an error other than NotFound.
        std::fs::create_dir(folder.path().join("webkit-session")).unwrap();
        let slot = Arc::new(FakeSlot::default());
        let file = sealed_file(folder.path(), &slot);
        assert!(matches!(file.load(), Err(LoadError::Unreadable(_))));
    }

    #[test]
    fn a_snapshot_whose_key_is_gone_is_replaced_under_a_new_key() {
        let folder = tempfile::tempdir().unwrap();
        let slot = Arc::new(FakeSlot::default());
        sealed_file(folder.path(), &slot).save(b"old").unwrap();
        *slot.key.lock().unwrap() = None;
        let file = sealed_file(folder.path(), &slot);
        assert!(matches!(file.load(), Err(LoadError::Discarded(_))));
        file.save(b"new").unwrap();
        assert_eq!(
            sealed_file(folder.path(), &slot).load(),
            Ok(Some(b"new".to_vec()))
        );
    }
}
