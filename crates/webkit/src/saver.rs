//! Reads and saves the session snapshot on a thread of its own: a Keychain call may wait for the
//! user, and only the newest snapshot matters.
//!
//! A snapshot is written only after a read succeeded. A Keychain that could not be read (locked,
//! or the user refused or did not answer its prompt) may still hold the key of a valid session,
//! which an unread write would replace: the snapshots wait, and the vault is read again now and
//! then. A read that then finds a saved session keeps it until the session is online
//! ([`SnapshotSaver::signed_in`]): the view started without it, so until a token from it works,
//! it may hold only a sign-in page's cookies, which must not replace a good session.
//!
//! A snapshot like the one written last is not written again; one whose write failed is.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sealed::{LoadError, SessionVault};

const FLUSH_POLL: Duration = Duration::from_millis(20);

/// What the first read found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Loaded {
    Saved(Vec<u8>),
    /// No snapshot, or one that cannot be opened ([`LoadError::Discarded`]).
    Nothing,
    /// The Keychain did not answer with the key; the snapshot may still be good.
    Unreadable,
}

/// Gets the first read, once.
pub(crate) type OnLoaded = Box<dyn FnOnce(Loaded) + Send>;

pub(crate) struct SnapshotSaver {
    sender: Mutex<Option<Sender<Vec<u8>>>>,
    /// Snapshots sent and not yet written, held back or replaced by a newer one.
    pending: Arc<AtomicUsize>,
    /// The newest snapshot taken was not saved: its write failed, or it is held back.
    unsaved: Arc<AtomicBool>,
    /// The session got a working token from the view in this run.
    signed_in: Arc<AtomicBool>,
}

impl SnapshotSaver {
    /// Starts the thread: it reads the saved snapshot first, then writes the ones [`Self::save`]
    /// gives it. While one waits after an unreadable read, it reads again every `retry`.
    /// `loaded` gets the saver before the thread starts.
    pub(crate) fn spawn(
        vault: Arc<dyn SessionVault>,
        log: fn(&str),
        retry: Duration,
        loaded: impl FnOnce(&Arc<SnapshotSaver>) -> OnLoaded,
    ) -> Arc<Self> {
        let (sender, saves) = channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let unsaved = Arc::new(AtomicBool::new(false));
        let signed_in = Arc::new(AtomicBool::new(false));
        let saver = Arc::new(SnapshotSaver {
            sender: Mutex::new(Some(sender)),
            pending: pending.clone(),
            unsaved: unsaved.clone(),
            signed_in: signed_in.clone(),
        });
        let loaded = loaded(&saver);
        let progress = Progress {
            pending,
            unsaved,
            signed_in,
        };
        std::thread::Builder::new()
            .name("webkit-session-snapshot".into())
            .spawn(move || run(vault.as_ref(), saves, &progress, log, retry, loaded))
            .expect("a thread for the session snapshot");
        saver
    }

    pub(crate) fn save(&self, snapshot: Vec<u8>) {
        let Ok(sender) = self.sender.lock() else {
            return;
        };
        if let Some(sender) = sender.as_ref() {
            self.pending.fetch_add(1, Ordering::SeqCst);
            if sender.send(snapshot).is_err() {
                self.pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Waits up to `wait` for the snapshots sent so far to be written. `true` only when the
    /// newest one was saved: `false` while one is still being written, or when the newest write
    /// failed or is held back because the Keychain could not be read.
    pub(crate) fn flush(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while self.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(FLUSH_POLL);
        }
        !self.unsaved.load(Ordering::SeqCst)
    }

    /// The session is online, with a token from the view: the view's session is newer than any
    /// saved one, read late or not. The snapshots sent from now on may replace it.
    pub(crate) fn signed_in(&self) {
        self.signed_in.store(true, Ordering::SeqCst);
    }

    /// No snapshot is accepted after this; the thread ends once it wrote the last one.
    pub(crate) fn close(&self) {
        if let Ok(mut sender) = self.sender.lock() {
            sender.take();
        }
    }
}

/// What [`SnapshotSaver::flush`] reads of the thread's work.
struct Progress {
    pending: Arc<AtomicUsize>,
    unsaved: Arc<AtomicBool>,
    signed_in: Arc<AtomicBool>,
}

/// One read of the vault: `None` when it could not be read.
fn read(vault: &dyn SessionVault, log: fn(&str)) -> Option<Loaded> {
    let started = Instant::now();
    match vault.load() {
        Ok(Some(snapshot)) => {
            log(&format!(
                "webkit: session snapshot read, {} bytes in {} ms",
                snapshot.len(),
                started.elapsed().as_millis()
            ));
            Some(Loaded::Saved(snapshot))
        }
        Ok(None) => Some(Loaded::Nothing),
        Err(LoadError::Discarded(reason)) => {
            log(&format!(
                "webkit: the session snapshot cannot be opened, so the view signs in again: {reason}"
            ));
            Some(Loaded::Nothing)
        }
        Err(LoadError::Unreadable(error)) => {
            log(&format!(
                "webkit: the session snapshot's key cannot be read; nothing is saved until it can: {error}"
            ));
            None
        }
    }
}

fn run(
    vault: &dyn SessionVault,
    saves: Receiver<Vec<u8>>,
    progress: &Progress,
    log: fn(&str),
    retry: Duration,
    loaded: OnLoaded,
) {
    let first = read(vault, log);
    let mut readable = first.is_some();
    loaded(first.unwrap_or(Loaded::Unreadable));
    // A saved session this run found only after it started without it.
    let mut guarded = false;
    let mut held: Option<Vec<u8>> = None;
    let mut written: Option<u64> = None;
    let mut next_read = Instant::now() + retry;
    loop {
        let received = match (&held, readable) {
            (Some(_), false) => {
                saves.recv_timeout(next_read.saturating_duration_since(Instant::now()))
            }
            _ => saves.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let mut taken = 0;
        match received {
            Ok(mut snapshot) => {
                taken = 1;
                while let Ok(newer) = saves.try_recv() {
                    snapshot = newer;
                    taken += 1;
                }
                held = Some(snapshot);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if !readable && held.is_some() && Instant::now() >= next_read {
            match read(vault, log) {
                None => next_read = Instant::now() + retry,
                Some(found) => {
                    readable = true;
                    guarded = matches!(found, Loaded::Saved(_));
                    log(if guarded {
                        "webkit: the session snapshot's key is readable again; the saved session stays until this run signs in"
                    } else {
                        "webkit: the session snapshot's key is readable again"
                    });
                }
            }
        }
        if readable && (!guarded || progress.signed_in.load(Ordering::SeqCst)) {
            if let Some(snapshot) = held.take() {
                let saved = write_if_new(vault, &snapshot, &mut written, log);
                progress.unsaved.store(!saved, Ordering::SeqCst);
            }
        } else if held.is_some() {
            progress.unsaved.store(true, Ordering::SeqCst);
        }
        progress.pending.fetch_sub(taken, Ordering::SeqCst);
    }
    if held.is_some() {
        log("webkit: the newest session snapshot was held back and is not saved");
    }
}

/// Writes `snapshot` unless it is the one written last. Whether it is saved.
fn write_if_new(
    vault: &dyn SessionVault,
    snapshot: &[u8],
    written: &mut Option<u64>,
    log: fn(&str),
) -> bool {
    let mut hasher = DefaultHasher::new();
    snapshot.hash(&mut hasher);
    let hash = hasher.finish();
    if *written == Some(hash) {
        return true;
    }
    let saved = write(vault, snapshot, log);
    if saved {
        *written = Some(hash);
    }
    saved
}

/// Whether the snapshot was saved.
fn write(vault: &dyn SessionVault, snapshot: &[u8], log: fn(&str)) -> bool {
    let started = Instant::now();
    match vault.save(snapshot) {
        Ok(()) => {
            log(&format!(
                "webkit: session snapshot saved, {} bytes in {} ms",
                snapshot.len(),
                started.elapsed().as_millis()
            ));
            true
        }
        Err(error) => {
            log(&format!("webkit: session snapshot not saved: {error}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::mpsc::Receiver;

    use super::*;

    /// A vault that answers reads from a script, then with what was saved.
    #[derive(Default)]
    struct FakeVault {
        reads: Mutex<VecDeque<Result<Option<Vec<u8>>, LoadError>>>,
        saved: Mutex<Vec<Vec<u8>>>,
        /// Saves fail while this is set, as with a Keychain that refuses the write.
        refusing: AtomicBool,
    }

    impl FakeVault {
        fn reading(reads: Vec<Result<Option<&str>, LoadError>>) -> Arc<Self> {
            let reads = reads
                .into_iter()
                .map(|read| read.map(|saved| saved.map(|text| text.as_bytes().to_vec())))
                .collect();
            Arc::new(FakeVault {
                reads: Mutex::new(reads),
                saved: Mutex::default(),
                refusing: AtomicBool::new(false),
            })
        }

        fn saved(&self) -> Vec<String> {
            self.saved
                .lock()
                .unwrap()
                .iter()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .collect()
        }
    }

    impl SessionVault for FakeVault {
        fn load(&self) -> Result<Option<Vec<u8>>, LoadError> {
            let scripted = self.reads.lock().unwrap().pop_front();
            scripted.unwrap_or_else(|| Ok(self.saved.lock().unwrap().last().cloned()))
        }

        fn save(&self, snapshot: &[u8]) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(2));
            if self.refusing.load(Ordering::SeqCst) {
                return Err("refused".into());
            }
            self.saved.lock().unwrap().push(snapshot.to_vec());
            Ok(())
        }
    }

    fn locked() -> LoadError {
        LoadError::Unreadable("locked".into())
    }

    fn start(vault: &Arc<FakeVault>, retry: Duration) -> (Arc<SnapshotSaver>, Receiver<Loaded>) {
        let (loaded, first) = channel();
        let saver = SnapshotSaver::spawn(
            vault.clone(),
            |_| {},
            retry,
            |_| Box::new(move |found| loaded.send(found).unwrap()),
        );
        (saver, first)
    }

    fn save(saver: &SnapshotSaver, text: &str) {
        saver.save(text.as_bytes().to_vec());
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn the_newest_snapshot_is_written_and_a_flush_waits_for_it() {
        let vault = FakeVault::reading(vec![Ok(None)]);
        let (saver, first) = start(&vault, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Nothing));
        for number in 0..20 {
            save(&saver, &number.to_string());
        }
        assert!(saver.flush(WAIT));
        assert_eq!(vault.saved().last().map(String::as_str), Some("19"));
        saver.close();
        save(&saver, "after");
        assert!(saver.flush(Duration::from_secs(1)));
        assert_eq!(vault.saved().last().map(String::as_str), Some("19"));
    }

    fn wait_for_saves(vault: &FakeVault) {
        let started = Instant::now();
        while vault.saved().is_empty() && started.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_unreadable_key_is_never_written_over() {
        // Locked at start and at the first retry; the next read finds no snapshot.
        let vault = FakeVault::reading(vec![Err(locked()), Err(locked()), Ok(None)]);
        let (saver, first) = start(&vault, Duration::from_millis(30));
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Unreadable));
        save(&saver, "one");
        // Held back: a flush does not wait for it, and says it is not saved.
        assert!(!saver.flush(WAIT));
        save(&saver, "two");
        wait_for_saves(&vault);
        assert_eq!(vault.saved(), ["two"]);
        assert!(saver.flush(WAIT));
    }

    #[test]
    fn a_saved_session_read_late_stays_until_the_session_is_online() {
        // The Keychain prompt was refused at start, so the view started signed out.
        let vault = FakeVault::reading(vec![Err(locked()), Ok(Some("good"))]);
        let (saver, first) = start(&vault, Duration::from_millis(30));
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Unreadable));
        save(&saver, "sign-in page");
        std::thread::sleep(Duration::from_millis(200));
        save(&saver, "sign-in page, later");
        // The key reads now, but the good session is not replaced by a signed-out one, not even
        // once the identity provider sent the view back to the app with an error.
        assert!(!saver.flush(Duration::from_millis(300)));
        save(&saver, "the app, back from the sign-in with an error");
        assert!(!saver.flush(Duration::from_millis(300)));
        assert!(vault.saved().is_empty());
        saver.signed_in();
        save(&saver, "online");
        assert!(saver.flush(WAIT));
        assert_eq!(vault.saved(), ["online"]);
    }

    #[test]
    fn a_snapshot_like_the_last_is_written_only_if_its_write_failed() {
        let vault = FakeVault::reading(vec![Ok(None)]);
        let (saver, first) = start(&vault, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Nothing));
        vault.refusing.store(true, Ordering::SeqCst);
        save(&saver, "same");
        assert!(!saver.flush(WAIT));
        vault.refusing.store(false, Ordering::SeqCst);
        save(&saver, "same");
        assert!(saver.flush(WAIT));
        save(&saver, "same");
        assert!(saver.flush(WAIT));
        assert_eq!(vault.saved(), ["same"]);
    }

    #[test]
    fn a_flush_says_so_when_the_vault_refused_the_newest_snapshot() {
        let vault = FakeVault::reading(vec![Ok(None)]);
        let (saver, first) = start(&vault, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Nothing));
        vault.refusing.store(true, Ordering::SeqCst);
        save(&saver, "refused");
        assert!(!saver.flush(WAIT));
        assert!(vault.saved().is_empty());
        vault.refusing.store(false, Ordering::SeqCst);
        save(&saver, "written");
        assert!(saver.flush(WAIT));
        assert_eq!(vault.saved(), ["written"]);
    }

    #[test]
    fn a_snapshot_that_cannot_be_opened_is_nothing_and_is_replaced() {
        let vault = FakeVault::reading(vec![Err(LoadError::Discarded("damaged".into()))]);
        let (saver, first) = start(&vault, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Nothing));
        save(&saver, "new");
        assert!(saver.flush(WAIT));
        assert_eq!(vault.saved(), ["new"]);
    }

    #[test]
    fn the_first_read_hands_over_the_saved_snapshot() {
        let vault = FakeVault::reading(vec![Ok(Some("saved"))]);
        let (_saver, first) = start(&vault, WAIT);
        assert_eq!(
            first.recv_timeout(WAIT),
            Ok(Loaded::Saved(b"saved".to_vec()))
        );
    }
}
