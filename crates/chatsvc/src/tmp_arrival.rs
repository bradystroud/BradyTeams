//! TEMPORARY arrival timing diagnostic. Remove before any commit.
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const PATH: &str = "/private/tmp/claude-501/s/986260857036/scratchpad/arrival-timing.json";

static EVENTS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A short stable tag for an id, so the log holds no account data.
pub fn tag(id: &str) -> String {
    let mut hash: u64 = 1469598103934665603;
    for byte in id.bytes() {
        hash = (hash ^ byte as u64).wrapping_mul(1099511628211);
    }
    format!("{:08x}", hash as u32)
}

pub fn record(event: &str, message_id: &str, mut extra: Value) {
    extra["event"] = json!(event);
    extra["msg"] = json!(tag(message_id));
    extra["at_ms"] = json!(now_ms());
    let mut events = EVENTS.lock().unwrap();
    events.push(extra);
    if events.len() > 2000 {
        events.remove(0);
    }
    let _ = std::fs::write(PATH, serde_json::to_string_pretty(&*events).unwrap_or_default());
}
