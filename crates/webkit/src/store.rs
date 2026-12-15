//! Removing the persistent data stores in which an earlier build kept an account's session, at
//! sign-out. Main thread only.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSError, NSRunLoop, NSString, NSUUID};
use objc2_web_kit::WKWebsiteDataStore;
use uuid::Uuid;

/// How long the run loop runs between checks for an answer.
const RUN_LOOP_SLICE: f64 = 0.05;
/// Emptying a store WebKit would not remove gets this long even when the removal used up the
/// caller's wait.
const EMPTY_WAIT: Duration = Duration::from_secs(2);

/// objc2's message check in debug builds rejects `initWithUUIDBytes:`, so the identifier goes
/// over as text.
pub(crate) fn ns_uuid(id: &Uuid) -> Retained<NSUUID> {
    NSUUID::from_string(&NSString::from_str(&id.to_string())).expect("a UUID's text parses")
}

/// Removes every store in `ids` with its cookies, storage and caches, and returns those that
/// could not go, with the reason. WebKit refuses a store a web view still uses; such a store
/// is emptied instead, as far as WebKit allows, and the caller tries again later. A store that
/// was never created counts as removed. All of them share the one `wait`.
pub fn remove_data_stores(ids: &[Uuid], wait: Duration) -> Vec<(Uuid, String)> {
    let Some(mtm) = MainThreadMarker::new() else {
        let reason = "data stores are removed on the main thread only";
        return ids.iter().map(|id| (*id, reason.to_owned())).collect();
    };
    let deadline = Instant::now() + wait;
    // WebKit sets up its own main run loop with its first object; a removal before that
    // crashes when it answers. A store that keeps nothing on disk is the cheapest such object.
    let _ = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
    let mut failed = Vec::new();
    for id in ids {
        if let Err(error) = remove(mtm, id, deadline) {
            empty(mtm, id, deadline);
            failed.push((*id, error));
        }
    }
    failed
}

fn remove(mtm: MainThreadMarker, id: &Uuid, deadline: Instant) -> Result<(), String> {
    let answer: Rc<Cell<Option<Result<(), String>>>> = Rc::new(Cell::new(None));
    let slot = answer.clone();
    let block = RcBlock::new(move |error: *mut NSError| {
        slot.set(Some(match unsafe { error.as_ref() } {
            Some(error) => Err(error.localizedDescription().to_string()),
            None => Ok(()),
        }));
    });
    let identifier = ns_uuid(id);
    unsafe {
        WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(&identifier, &block, mtm)
    };
    wait_for(&answer, deadline).unwrap_or_else(|| Err("WebKit did not answer in time".into()))
}

/// Deletes the data of a store WebKit would not remove, so a later start that opened it again
/// would find no session in it.
fn empty(mtm: MainThreadMarker, id: &Uuid, deadline: Instant) {
    let store = unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&ns_uuid(id), mtm) };
    let answer: Rc<Cell<Option<()>>> = Rc::new(Cell::new(None));
    let slot = answer.clone();
    let block = RcBlock::new(move || slot.set(Some(())));
    unsafe {
        store.removeDataOfTypes_modifiedSince_completionHandler(
            &WKWebsiteDataStore::allWebsiteDataTypes(mtm),
            &NSDate::distantPast(),
            &block,
        )
    };
    wait_for(&answer, deadline.max(Instant::now() + EMPTY_WAIT));
}

/// Runs the run loop until `answer` is set or the deadline passes: the answer arrives on the
/// main queue, which runs only while the run loop does.
fn wait_for<T>(answer: &Cell<Option<T>>, deadline: Instant) -> Option<T> {
    let run_loop = NSRunLoop::currentRunLoop();
    loop {
        if let Some(value) = answer.take() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        let until = NSDate::dateWithTimeIntervalSinceNow(RUN_LOOP_SLICE);
        unsafe { run_loop.runMode_beforeDate(NSDefaultRunLoopMode, &until) };
    }
}
