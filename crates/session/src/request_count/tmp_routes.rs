//! TEMPORARY diagnostic: which routes the app requests, to find a background loop. Remove when found.
//! Writes the time, the family and the route shape of each request (ids and query values left out).
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const PATH: &str = "/private/tmp/claude-501/s/986260857036/scratchpad/request-routes.json";
const KEEP: usize = 5000;
const WRITE_EVERY_SECS: u64 = 5;

static EVENTS: Mutex<Vec<Value>> = Mutex::new(Vec::new());
static LAST_WRITE: Mutex<Option<Instant>> = Mutex::new(None);

pub(crate) fn note(family: &str, url: &str) {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let snapshot = {
        let mut events = EVENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        events.push(json!({"t": millis, "family": family, "route": shape(url)}));
        let excess = events.len().saturating_sub(KEEP);
        events.drain(..excess);
        let mut last = LAST_WRITE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.is_some_and(|at| at.elapsed().as_secs() < WRITE_EVERY_SECS) {
            return;
        }
        *last = Some(Instant::now());
        Value::Array(events.clone())
    };
    let _ = std::fs::write(PATH, snapshot.to_string());
}

/// Host and path with every segment that may be an id replaced by `*`, plus the query keys.
fn shape(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return "unparsed".to_owned();
    };
    let path: Vec<&str> = parsed
        .path_segments()
        .into_iter()
        .flatten()
        .map(|segment| {
            let id_like = segment.contains('%')
                || segment.contains(':')
                || segment.contains('@')
                || segment.len() > 24
                || segment.chars().filter(char::is_ascii_digit).count() > 3;
            if id_like { "*" } else { segment }
        })
        .collect();
    let mut keys: Vec<String> = parsed
        .query_pairs()
        .map(|(key, _)| key.into_owned())
        .collect();
    keys.sort();
    keys.dedup();
    format!(
        "{}/{}{}",
        parsed.host_str().unwrap_or_default(),
        path.join("/"),
        if keys.is_empty() {
            String::new()
        } else {
            format!("?{}", keys.join("&"))
        }
    )
}
