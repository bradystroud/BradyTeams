//! Saves the persistent cookies on a thread of their own: a keychain write may wait for the user,
//! and only the newest set matters.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::vault::CookieVault;

const FLUSH_POLL: Duration = Duration::from_millis(20);

pub(crate) struct VaultSaver {
    sender: Mutex<Option<Sender<String>>>,
    /// Sets sent and not yet written or replaced by a newer one.
    pending: Arc<AtomicUsize>,
}

impl VaultSaver {
    pub(crate) fn spawn(vault: Arc<dyn CookieVault>, log: fn(&str)) -> Arc<Self> {
        let (sender, saves) = channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let counted = pending.clone();
        std::thread::Builder::new()
            .name("webkit-cookie-vault".into())
            .spawn(move || write_all(vault.as_ref(), saves, &counted, log))
            .expect("a thread for the cookie vault");
        Arc::new(VaultSaver {
            sender: Mutex::new(Some(sender)),
            pending,
        })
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

    /// Waits up to `wait` for the sets sent so far; `false` when one is still being written.
    pub(crate) fn flush(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while self.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(FLUSH_POLL);
        }
        true
    }

    /// No set is accepted after this; the thread ends once it wrote the last one.
    pub(crate) fn close(&self) {
        if let Ok(mut sender) = self.sender.lock() {
            sender.take();
        }
    }
}

fn write_all(
    vault: &dyn CookieVault,
    saves: Receiver<String>,
    pending: &AtomicUsize,
    log: fn(&str),
) {
    while let Ok(mut cookies) = saves.recv() {
        let mut taken = 1;
        while let Ok(newer) = saves.try_recv() {
            cookies = newer;
            taken += 1;
        }
        if let Err(error) = vault.save(&cookies) {
            log(&format!(
                "webkit: cookies not saved to the keychain: {error}"
            ));
        }
        pending.fetch_sub(taken, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory {
        saved: Mutex<Vec<String>>,
    }

    impl CookieVault for Memory {
        fn load(&self) -> Result<Option<String>, String> {
            Ok(self.saved.lock().unwrap().last().cloned())
        }

        fn save(&self, cookies: &str) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(5));
            self.saved.lock().unwrap().push(cookies.to_owned());
            Ok(())
        }
    }

    #[test]
    fn the_newest_set_is_written_and_a_flush_waits_for_it() {
        let vault = Arc::new(Memory::default());
        let saver = VaultSaver::spawn(vault.clone(), |_| {});
        for number in 0..20 {
            saver.save(number.to_string());
        }
        assert!(saver.flush(Duration::from_secs(5)));
        assert_eq!(vault.load().unwrap().as_deref(), Some("19"));
        assert!(vault.saved.lock().unwrap().len() <= 20);
        saver.close();
        saver.save("after".into());
        assert!(saver.flush(Duration::from_secs(1)));
        assert_eq!(vault.load().unwrap().as_deref(), Some("19"));
    }
}
