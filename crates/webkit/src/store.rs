//! Removing an account's data stores, at sign-out. Main thread only.

use std::cell::RefCell;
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

/// objc2's message check in debug builds rejects `initWithUUIDBytes:`, so the identifier goes
/// over as text.
pub(crate) fn ns_uuid(id: &Uuid) -> Retained<NSUUID> {
    NSUUID::from_string(&NSString::from_str(&id.to_string())).expect("a UUID's text parses")
}

/// Removes every store in `ids` with its cookies, storage and caches. WebKit refuses a store a
/// web view still uses; the error says so and the caller tries again later. A store that was
/// never created counts as removed.
pub fn remove_data_stores(ids: &[Uuid], wait: Duration) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err("data stores are removed on the main thread only".into());
    };
    let deadline = Instant::now() + wait;
    // WebKit sets up its own main run loop with its first object; a removal before that
    // crashes when it answers. A store that keeps nothing on disk is the cheapest such object.
    let _ = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
    for id in ids {
        let answer: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        let block = RcBlock::new(move |error: *mut NSError| {
            let outcome = match unsafe { error.as_ref() } {
                Some(error) => Err(error.localizedDescription().to_string()),
                None => Ok(()),
            };
            *slot.borrow_mut() = Some(outcome);
        });
        let identifier = ns_uuid(id);
        unsafe {
            WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(
                &identifier,
                &block,
                mtm,
            )
        };
        // The answer arrives on the main queue, which runs only while the run loop does.
        let run_loop = NSRunLoop::currentRunLoop();
        while answer.borrow().is_none() {
            if Instant::now() >= deadline {
                return Err("WebKit did not answer in time".into());
            }
            let until = NSDate::dateWithTimeIntervalSinceNow(RUN_LOOP_SLICE);
            unsafe { run_loop.runMode_beforeDate(NSDefaultRunLoopMode, &until) };
        }
        if let Some(Err(error)) = answer.borrow_mut().take() {
            return Err(error);
        }
    }
    Ok(())
}
