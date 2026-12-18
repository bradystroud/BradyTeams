//! Removing the persistent data stores in which an earlier build kept a session: an account's
//! at sign-out, and all of them at start, since no build keeps one now. Main thread only.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{ClassType, MainThreadMarker, sel};
use objc2_foundation::{
    NSArray, NSBundle, NSDate, NSDefaultRunLoopMode, NSError, NSHomeDirectory, NSProcessInfo,
    NSRunLoop, NSString, NSUUID,
};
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

/// What [`remove_all_data_stores`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemovedStores {
    pub removed: Vec<Uuid>,
    /// The stores WebKit would not remove, such as one a web view uses, with the reason. Each
    /// was emptied as far as WebKit allows.
    pub refused: Vec<(Uuid, String)>,
}

/// Removes every persistent data store of this app, which WebKit keeps per app in
/// `~/Library/WebKit/<bundle id or process name>/WebsiteDataStore`: their cookies, local storage
/// and caches may hold a plain-text refresh token. No build keeps a session in one now, so any
/// store there is an earlier build's. A store WebKit refuses is emptied instead, as at a
/// sign-out, and the next start tries again. WebKit refuses only a store a web view of this
/// process uses: one another process uses goes all the same.
///
/// WebKit's first object sets WebKit up, which takes over 100 ms, so WebKit is asked only when
/// that folder holds something. `Ok(None)` before macOS 14, where WebKit cannot list the stores.
pub fn remove_all_data_stores(wait: Duration) -> Result<Option<RemovedStores>, String> {
    let mtm = MainThreadMarker::new()
        .ok_or("data stores are removed on the main thread only".to_owned())?;
    if !stores_on_disk() {
        return Ok(Some(RemovedStores::default()));
    }
    if !WKWebsiteDataStore::class()
        .metaclass()
        .responds_to(sel!(fetchAllDataStoreIdentifiers:))
    {
        return Ok(None);
    }
    let deadline = Instant::now() + wait;
    // WebKit sets up its own main run loop with its first object; see remove_data_stores.
    let _ = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
    let answer: Rc<Cell<Option<Vec<Uuid>>>> = Rc::new(Cell::new(None));
    let slot = answer.clone();
    let block = RcBlock::new(move |identifiers: std::ptr::NonNull<NSArray<NSUUID>>| {
        slot.set(Some(
            unsafe { identifiers.as_ref() }
                .iter()
                .filter_map(|id| id.UUIDString().to_string().parse().ok())
                .collect(),
        ));
    });
    unsafe { WKWebsiteDataStore::fetchAllDataStoreIdentifiers(&block, mtm) };
    let ids = wait_for(&answer, deadline).ok_or("WebKit did not list its data stores in time")?;
    let mut found = RemovedStores::default();
    for id in ids {
        match remove(mtm, &id, deadline) {
            Ok(()) => found.removed.push(id),
            Err(error) => {
                empty(mtm, &id, deadline);
                found.refused.push((id, error));
            }
        }
    }
    Ok(Some(found))
}

/// Whether WebKit's folder of persistent stores for this app holds anything, or cannot be read.
fn stores_on_disk() -> bool {
    let webkit = Path::new(&NSHomeDirectory().to_string()).join("Library/WebKit");
    let mut names = vec![NSProcessInfo::processInfo().processName().to_string()];
    // An executable outside an app bundle has no bundle identifier, and finding that out took a
    // quarter of a second next to the files of a cargo build.
    let in_app_bundle = std::env::current_exe().is_ok_and(|exe| {
        exe.ancestors().any(|folder| {
            folder
                .extension()
                .is_some_and(|extension| extension == "app")
        })
    });
    if let Some(bundle) = in_app_bundle
        .then(|| NSBundle::mainBundle().bundleIdentifier())
        .flatten()
    {
        names.push(bundle.to_string());
    }
    names.iter().any(
        |name| match std::fs::read_dir(webkit.join(name).join("WebsiteDataStore")) {
            Ok(mut entries) => entries.next().is_some(),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        },
    )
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
