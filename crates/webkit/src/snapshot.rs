//! What the view's memory-only store keeps across restarts: its persistent cookies with their own
//! expiries, and the local storage of every origin in WebKit's own serialisation
//! (`fetchDataOfTypes:`), which keeps each origin with its data. Session cookies end with the
//! process, as in a browser, but for MSAL's cache keys: the host makes those lasting before each
//! snapshot (`crate::cookies::lasting_msal_keys`), or the cache they seal could not be read after
//! a restart. Pure, so it is tested on every platform.

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::cookies::{CookieFacts, CookieSpec, CookieTarget, SameSite};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    same_site: Option<SameSite>,
    /// Seconds since the Unix epoch.
    expires: f64,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    cookies: Vec<SavedCookie>,
    /// Base64 of the local storage data.
    storage: String,
}

impl Snapshot {
    /// The persistent cookies of `cookies` that have not expired, in a fixed order so the same
    /// store gives the same bytes, and the store's local storage.
    pub(crate) fn take(cookies: &[CookieFacts], storage: &[u8], now: f64) -> Snapshot {
        let mut saved: Vec<SavedCookie> = cookies
            .iter()
            .filter_map(|cookie| {
                let expires = cookie.expires.filter(|expires| *expires > now)?;
                Some(SavedCookie {
                    name: cookie.name.clone(),
                    value: cookie.value.clone(),
                    domain: cookie.domain.clone(),
                    path: cookie.path.clone(),
                    secure: cookie.secure,
                    http_only: cookie.http_only,
                    same_site: cookie.same_site,
                    expires,
                })
            })
            .collect();
        saved.sort_by(|a, b| (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name)));
        Snapshot {
            cookies: saved,
            storage: STANDARD.encode(storage),
        }
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// A saved snapshot, without the cookies that expired meanwhile. The error says where the
    /// JSON broke, never what it holds: serde's own message may quote a value.
    pub(crate) fn read(bytes: &[u8], now: f64) -> Result<Snapshot, String> {
        let mut snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|error| {
            format!(
                "{:?} error at line {}, column {}",
                error.classify(),
                error.line(),
                error.column()
            )
        })?;
        snapshot.cookies.retain(|cookie| cookie.expires > now);
        Ok(snapshot)
    }

    /// The cookies to set, each with its expiry.
    pub(crate) fn cookies(&self) -> Vec<CookieSpec> {
        self.cookies
            .iter()
            .map(|cookie| CookieSpec {
                name: cookie.name.clone(),
                value: cookie.value.clone(),
                target: if cookie.domain.starts_with('.') {
                    CookieTarget::Domain(cookie.domain.clone())
                } else {
                    CookieTarget::Host {
                        origin_url: format!("https://{}/", cookie.domain),
                        host: cookie.domain.clone(),
                    }
                },
                path: cookie.path.clone(),
                secure: cookie.secure,
                http_only: cookie.http_only,
                same_site: cookie.same_site,
                expires: Some(cookie.expires),
            })
            .collect()
    }

    /// The local storage data for `restoreData:`.
    pub(crate) fn storage(&self) -> Result<Vec<u8>, String> {
        STANDARD
            .decode(&self.storage)
            .map_err(|_| "its local storage is not valid base64".to_owned())
    }
}

/// How long the store must be quiet before a snapshot: a redirect chain sets its cookies in
/// quick succession and gets one snapshot. A quit within this time of a change, or before
/// [`SNAPSHOT_GAP`] has passed since the snapshot before, loses that change: a quit cannot wait
/// for WebKit's answers.
pub(crate) const SNAPSHOT_QUIET: Duration = Duration::from_millis(100);
/// A store that never goes quiet gets a snapshot after this long anyway.
pub(crate) const SNAPSHOT_AT_THE_LATEST: Duration = Duration::from_secs(1);
/// A snapshot for a cookie change comes at least this long after the one before. A sign-in's
/// pages and an MFA prompt's polls change cookies about once a second, and each snapshot holds
/// the whole store and is written and synced. The snapshots of a sign-in, of the session going
/// online and of a park do not wait for it.
pub(crate) const SNAPSHOT_GAP: Duration = Duration::from_secs(5);

/// When the next snapshot is due, from the cookie changes the store reported.
#[derive(Debug, Default)]
pub(crate) struct SnapshotTimer {
    first_change: Option<Instant>,
    last_change: Option<Instant>,
    /// When the last snapshot began, whatever asked for it.
    last_snapshot: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Due {
    Now,
    /// Ask again after this long.
    Later(Duration),
    /// No change waits for a snapshot.
    Idle,
}

impl SnapshotTimer {
    /// A change waits for its snapshot.
    pub(crate) fn waiting(&self) -> bool {
        self.first_change.is_some()
    }

    /// A change came; returns whether a timer must be set, after how long, because none runs.
    pub(crate) fn changed(&mut self, now: Instant) -> Option<Duration> {
        let waiting = self.first_change.is_some();
        self.first_change.get_or_insert(now);
        self.last_change = Some(now);
        (!waiting).then_some(SNAPSHOT_QUIET)
    }

    /// A snapshot begins, for any reason: it holds every change reported so far.
    pub(crate) fn taken(&mut self, now: Instant) {
        self.first_change = None;
        self.last_change = None;
        self.last_snapshot = Some(now);
    }

    /// The timer fired: take the snapshot now, or set it again.
    pub(crate) fn due(&mut self, now: Instant) -> Due {
        let (Some(first), Some(last)) = (self.first_change, self.last_change) else {
            return Due::Idle;
        };
        let quiet = now.saturating_duration_since(last);
        let waited = now.saturating_duration_since(first);
        let settling = if quiet >= SNAPSHOT_QUIET || waited >= SNAPSHOT_AT_THE_LATEST {
            Duration::ZERO
        } else {
            (SNAPSHOT_QUIET - quiet).min(SNAPSHOT_AT_THE_LATEST - waited)
        };
        let gap = self.last_snapshot.map_or(Duration::ZERO, |at| {
            SNAPSHOT_GAP.saturating_sub(now.saturating_duration_since(at))
        });
        let wait = settling.max(gap);
        if !wait.is_zero() {
            return Due::Later(wait);
        }
        self.first_change = None;
        self.last_change = None;
        Due::Now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000.0;
    const LATER: f64 = NOW + 86_400.0 * 90.0;

    fn cookie(name: &str, domain: &str, expires: Option<f64>) -> CookieFacts {
        CookieFacts {
            name: name.into(),
            value: format!("{name}-value"),
            domain: domain.into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: Some(SameSite::None),
            expires,
        }
    }

    #[test]
    fn persistent_cookies_and_storage_come_back_with_their_expiry() {
        let store = [
            cookie(
                "ESTSAUTHPERSISTENT",
                ".login.microsoftonline.com",
                Some(LATER),
            ),
            cookie("ESTSAUTH", ".login.microsoftonline.com", None),
            cookie(
                "msal.cache.encryption",
                "teams.cloud.microsoft",
                Some(NOW + 60.0),
            ),
        ];
        let snapshot = Snapshot::take(&store, b"local storage", NOW);
        let read = Snapshot::read(&snapshot.to_bytes(), NOW).unwrap();
        assert_eq!(read, snapshot);
        assert_eq!(read.storage().unwrap(), b"local storage");
        let cookies = read.cookies();
        assert_eq!(cookies.len(), 2, "a session cookie ends with the process");
        assert_eq!(cookies[0].name, "ESTSAUTHPERSISTENT");
        assert_eq!(
            cookies[0].target,
            CookieTarget::Domain(".login.microsoftonline.com".into())
        );
        assert_eq!(cookies[0].expires, Some(LATER));
        assert!(cookies[0].http_only && cookies[0].secure);
        assert_eq!(
            cookies[1].target,
            CookieTarget::Host {
                origin_url: "https://teams.cloud.microsoft/".into(),
                host: "teams.cloud.microsoft".into()
            }
        );
    }

    #[test]
    fn expired_cookies_are_left_out_and_the_same_store_gives_the_same_bytes() {
        let a = cookie("a", "teams.cloud.microsoft", Some(LATER));
        let b = cookie("b", ".cloud.microsoft", Some(NOW + 10.0));
        let gone = cookie("c", "teams.cloud.microsoft", Some(NOW - 1.0));
        let one = Snapshot::take(&[a.clone(), b.clone(), gone.clone()], b"x", NOW);
        let other = Snapshot::take(&[gone, b, a], b"x", NOW);
        assert_eq!(one.to_bytes(), other.to_bytes());
        assert_eq!(one.cookies().len(), 2);
        let later = Snapshot::read(&one.to_bytes(), NOW + 11.0).unwrap();
        assert_eq!(later.cookies().len(), 1);
    }

    #[test]
    fn a_damaged_snapshot_is_an_error_that_quotes_no_value() {
        assert!(Snapshot::read(b"not json", NOW).is_err());
        // serde's own message would quote the string: invalid type: string "SECRET-VALUE".
        let wrong_type = br#"{"cookies":[{"name":"n","value":"v","domain":"d","path":"/",
            "secure":true,"http_only":true,"same_site":null,"expires":"SECRET-VALUE"}],
            "storage":""}"#;
        let error = Snapshot::read(wrong_type, NOW).unwrap_err();
        assert!(!error.contains("SECRET"), "{error}");
        let bad_storage = br#"{"cookies":[],"storage":"SECRET!"}"#;
        let error = Snapshot::read(bad_storage, NOW)
            .unwrap()
            .storage()
            .unwrap_err();
        assert!(!error.contains("SECRET"), "{error}");
    }

    #[test]
    fn a_snapshot_waits_until_the_store_is_quiet() {
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        let mut timer = SnapshotTimer::default();
        assert_eq!(timer.due(at(0)), Due::Idle);
        assert!(!timer.waiting());
        // A redirect chain sets cookies three times, 40 ms apart.
        assert_eq!(timer.changed(at(0)), Some(SNAPSHOT_QUIET));
        assert!(timer.waiting());
        assert_eq!(timer.changed(at(40)), None);
        assert_eq!(timer.changed(at(80)), None);
        assert_eq!(timer.due(at(100)), Due::Later(Duration::from_millis(80)));
        assert_eq!(timer.due(at(180)), Due::Now);
        assert!(!timer.waiting());
        assert_eq!(timer.due(at(200)), Due::Idle);
        assert_eq!(timer.changed(at(300)), Some(SNAPSHOT_QUIET));
    }

    #[test]
    fn a_store_that_never_goes_quiet_gets_a_snapshot_anyway() {
        let start = Instant::now();
        let mut timer = SnapshotTimer::default();
        let mut now = start;
        timer.changed(now);
        loop {
            now += Duration::from_millis(60);
            timer.changed(now);
            match timer.due(now) {
                Due::Now => break,
                Due::Later(wait) => assert!(wait <= SNAPSHOT_QUIET),
                Due::Idle => panic!("a change waits"),
            }
        }
        assert!(now.duration_since(start) >= SNAPSHOT_AT_THE_LATEST);
        assert!(now.duration_since(start) < SNAPSHOT_AT_THE_LATEST + SNAPSHOT_QUIET);
    }

    #[test]
    fn a_cookie_that_changes_every_second_gets_a_snapshot_every_gap() {
        let start = Instant::now();
        let mut timer = SnapshotTimer::default();
        let mut snapshots = Vec::new();
        for tick in 0..=6_000u64 {
            let now = start + Duration::from_millis(tick * 10);
            if tick % 100 == 0 {
                timer.changed(now);
            }
            if timer.due(now) == Due::Now {
                timer.taken(now);
                snapshots.push(now - start);
            }
        }
        assert_eq!(snapshots.len(), 12, "a minute of changes: {snapshots:?}");
        assert_eq!(
            snapshots[0], SNAPSHOT_QUIET,
            "the first waits only for quiet"
        );
        assert!(
            snapshots
                .windows(2)
                .all(|pair| pair[1] - pair[0] >= SNAPSHOT_GAP),
            "{snapshots:?}"
        );
    }

    #[test]
    fn a_snapshot_taken_at_once_holds_the_changes_and_starts_the_gap() {
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        let mut timer = SnapshotTimer::default();
        timer.changed(at(0));
        // The session goes online: its snapshot comes at once and holds the change.
        timer.taken(at(50));
        assert!(!timer.waiting());
        assert_eq!(timer.due(at(100)), Due::Idle);
        assert_eq!(timer.changed(at(1000)), Some(SNAPSHOT_QUIET));
        assert_eq!(timer.due(at(1100)), Due::Later(Duration::from_millis(3950)));
        assert_eq!(timer.due(at(5050)), Due::Now);
        assert!(!timer.waiting());
    }
}
