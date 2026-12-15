//! Reads and saves the persistent cookies on a thread of their own: a keychain call may wait for
//! the user, and only the newest set matters.
//!
//! A set is written only after a read succeeded. A keychain that could not be read (locked, or
//! the user refused or did not answer its prompt) may still hold a valid session, which an
//! unread write would replace: the sets wait, and the keychain is read again now and then.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::vault::CookieVault;

const FLUSH_POLL: Duration = Duration::from_millis(20);

/// What the first read found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Loaded {
    Saved(String),
    /// No set was ever saved for this store.
    Nothing,
    /// The keychain did not answer with the set; it may still hold one.
    Unreadable,
}

/// What the thread hands back to the host.
pub(crate) struct Answers {
    /// The first read, once.
    pub loaded: Box<dyn FnOnce(Loaded) + Send>,
    /// A read after an unreadable one found a saved set: the host merges it and saves again.
    pub recovered: Box<dyn Fn(String) + Send>,
}

pub(crate) struct VaultSaver {
    sender: Mutex<Option<Sender<String>>>,
    /// Sets sent and not yet written, held back or replaced by a newer one.
    pending: Arc<AtomicUsize>,
    /// The newest set taken did not reach the keychain: its write failed, or it is held back.
    unsaved: Arc<AtomicBool>,
}

impl VaultSaver {
    /// Starts the thread: it reads the saved set first, then writes the sets [`Self::save`]
    /// gives it. While a set waits after an unreadable read, it reads again every `retry`.
    /// `answers` gets the saver before the thread starts.
    pub(crate) fn spawn(
        vault: Arc<dyn CookieVault>,
        log: fn(&str),
        retry: Duration,
        answers: impl FnOnce(&Arc<VaultSaver>) -> Answers,
    ) -> Arc<Self> {
        let (sender, saves) = channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let unsaved = Arc::new(AtomicBool::new(false));
        let saver = Arc::new(VaultSaver {
            sender: Mutex::new(Some(sender)),
            pending: pending.clone(),
            unsaved: unsaved.clone(),
        });
        let answers = answers(&saver);
        let progress = Progress { pending, unsaved };
        std::thread::Builder::new()
            .name("webkit-cookie-vault".into())
            .spawn(move || run(vault.as_ref(), saves, &progress, log, retry, answers))
            .expect("a thread for the cookie vault");
        saver
    }

    pub(crate) fn save(&self, cookies: String) {
        let Ok(sender) = self.sender.lock() else {
            return;
        };
        if let Some(sender) = sender.as_ref() {
            self.pending.fetch_add(1, Ordering::SeqCst);
            if sender.send(cookies).is_err() {
                self.pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Waits up to `wait` for the sets sent so far to be written. `true` only when the newest
    /// one reached the keychain: `false` while one is still being written, or when the newest
    /// write failed or is held back because the keychain could not be read.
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

    /// No set is accepted after this; the thread ends once it wrote the last one.
    pub(crate) fn close(&self) {
        if let Ok(mut sender) = self.sender.lock() {
            sender.take();
        }
    }
}

/// What [`VaultSaver::flush`] reads of the thread's work.
struct Progress {
    pending: Arc<AtomicUsize>,
    unsaved: Arc<AtomicBool>,
}

fn run(
    vault: &dyn CookieVault,
    saves: Receiver<String>,
    progress: &Progress,
    log: fn(&str),
    retry: Duration,
    answers: Answers,
) {
    let mut readable = true;
    let loaded = match vault.load() {
        Ok(Some(cookies)) => Loaded::Saved(cookies),
        Ok(None) => Loaded::Nothing,
        Err(error) => {
            log(&format!(
                "webkit: saved cookies not readable, none are saved until they are: {error}"
            ));
            readable = false;
            Loaded::Unreadable
        }
    };
    (answers.loaded)(loaded);
    let mut held: Option<String> = None;
    let mut next_read = Instant::now() + retry;
    loop {
        let received = match (&held, readable) {
            (Some(_), false) => {
                saves.recv_timeout(next_read.saturating_duration_since(Instant::now()))
            }
            _ => saves.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(mut cookies) => {
                let mut taken = 1;
                while let Ok(newer) = saves.try_recv() {
                    cookies = newer;
                    taken += 1;
                }
                let saved = readable && write(vault, &cookies, log);
                if !readable {
                    held = Some(cookies);
                }
                progress.unsaved.store(!saved, Ordering::SeqCst);
                progress.pending.fetch_sub(taken, Ordering::SeqCst);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if readable || held.is_none() || Instant::now() < next_read {
            continue;
        }
        match vault.load() {
            Ok(None) => {
                log("webkit: saved cookies readable again, none were saved");
                readable = true;
                if let Some(cookies) = held.take() {
                    let saved = write(vault, &cookies, log);
                    progress.unsaved.store(!saved, Ordering::SeqCst);
                }
            }
            Ok(Some(saved)) => {
                log("webkit: saved cookies readable again");
                readable = true;
                held = None;
                (answers.recovered)(saved);
            }
            Err(error) => {
                log(&format!(
                    "webkit: saved cookies still not readable: {error}"
                ));
                next_read = Instant::now() + retry;
            }
        }
    }
    if held.is_some() {
        log("webkit: cookies not saved, the keychain could not be read");
    }
}

/// Whether the set reached the keychain.
fn write(vault: &dyn CookieVault, cookies: &str, log: fn(&str)) -> bool {
    match vault.save(cookies) {
        Ok(()) => true,
        Err(error) => {
            log(&format!(
                "webkit: cookies not saved to the keychain: {error}"
            ));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::mpsc::Receiver;

    use super::*;

    /// A keychain that answers reads from a script, then with what was saved.
    #[derive(Default)]
    struct FakeKeychain {
        reads: Mutex<VecDeque<Result<Option<String>, String>>>,
        saved: Mutex<Vec<String>>,
        /// Saves fail while this is set, as with a keychain that refuses the write.
        refusing: AtomicBool,
    }

    impl FakeKeychain {
        fn reading(reads: Vec<Result<Option<&str>, &str>>) -> Arc<Self> {
            let reads = reads
                .into_iter()
                .map(|read| {
                    read.map(|saved| saved.map(str::to_owned))
                        .map_err(str::to_owned)
                })
                .collect();
            Arc::new(FakeKeychain {
                reads: Mutex::new(reads),
                saved: Mutex::default(),
                refusing: AtomicBool::new(false),
            })
        }

        fn saved(&self) -> Vec<String> {
            self.saved.lock().unwrap().clone()
        }
    }

    impl CookieVault for FakeKeychain {
        fn load(&self) -> Result<Option<String>, String> {
            let scripted = self.reads.lock().unwrap().pop_front();
            scripted.unwrap_or_else(|| Ok(self.saved.lock().unwrap().last().cloned()))
        }

        fn save(&self, cookies: &str) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(2));
            if self.refusing.load(Ordering::SeqCst) {
                return Err("refused".into());
            }
            self.saved.lock().unwrap().push(cookies.to_owned());
            Ok(())
        }
    }

    fn start(
        keychain: &Arc<FakeKeychain>,
        retry: Duration,
    ) -> (Arc<VaultSaver>, Receiver<Loaded>, Receiver<String>) {
        let (loaded, first) = channel();
        let (recovered, late) = channel();
        let recovered = Mutex::new(recovered);
        let saver = VaultSaver::spawn(
            keychain.clone(),
            |_| {},
            retry,
            |_| Answers {
                loaded: Box::new(move |found| loaded.send(found).unwrap()),
                recovered: Box::new(move |saved| recovered.lock().unwrap().send(saved).unwrap()),
            },
        );
        (saver, first, late)
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn the_newest_set_is_written_and_a_flush_waits_for_it() {
        let keychain = FakeKeychain::reading(vec![Ok(None)]);
        let (saver, first, _) = start(&keychain, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Nothing));
        for number in 0..20 {
            saver.save(number.to_string());
        }
        assert!(saver.flush(WAIT));
        assert_eq!(keychain.saved().last().map(String::as_str), Some("19"));
        saver.close();
        saver.save("after".into());
        assert!(saver.flush(Duration::from_secs(1)));
        assert_eq!(keychain.saved().last().map(String::as_str), Some("19"));
    }

    #[test]
    fn an_unreadable_keychain_is_never_written_over() {
        // Locked at start; the next read finds the session it still held.
        let keychain = FakeKeychain::reading(vec![Err("locked"), Err("locked"), Ok(Some("old"))]);
        let (saver, first, late) = start(&keychain, Duration::from_millis(30));
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Unreadable));
        saver.save("empty".into());
        // Held back: a flush does not wait for it, and says it is not saved.
        assert!(!saver.flush(WAIT));
        assert_eq!(late.recv_timeout(WAIT).as_deref(), Ok("old"));
        assert!(keychain.saved().is_empty());
        // Once read, the host's merged set is written.
        saver.save("merged".into());
        assert!(saver.flush(WAIT));
        assert_eq!(keychain.saved(), ["merged"]);
    }

    #[test]
    fn a_flush_says_so_when_the_keychain_refused_the_newest_set() {
        let keychain = FakeKeychain::reading(vec![Ok(None)]);
        let (saver, first, _) = start(&keychain, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Nothing));
        keychain.refusing.store(true, Ordering::SeqCst);
        saver.save("refused".into());
        assert!(!saver.flush(WAIT));
        assert!(keychain.saved().is_empty());
        keychain.refusing.store(false, Ordering::SeqCst);
        saver.save("written".into());
        assert!(saver.flush(WAIT));
        assert_eq!(keychain.saved(), ["written"]);
    }

    #[test]
    fn a_keychain_found_empty_later_gets_the_held_set() {
        let keychain = FakeKeychain::reading(vec![Err("prompt refused"), Ok(None)]);
        let (saver, first, late) = start(&keychain, Duration::from_millis(30));
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Unreadable));
        saver.save("one".into());
        saver.save("two".into());
        let started = Instant::now();
        while keychain.saved().is_empty() && started.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(keychain.saved(), ["two"]);
        assert!(late.try_recv().is_err());
    }

    #[test]
    fn the_first_read_hands_over_the_saved_set() {
        let keychain = FakeKeychain::reading(vec![Ok(Some("saved"))]);
        let (_saver, first, _) = start(&keychain, WAIT);
        assert_eq!(first.recv_timeout(WAIT), Ok(Loaded::Saved("saved".into())));
    }
}
