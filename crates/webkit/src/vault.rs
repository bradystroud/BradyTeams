//! The persistent cookies of the view's data store, kept in the keychain instead of WebKit's
//! cookie file, which holds every persistent cookie in the clear. The store keeps each cookie as
//! a session cookie, which WebKit never writes to disk; this set knows which of them persist and
//! until when, and brings them back on the next start. Pure, so it is tested on every platform.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cookies::{CookieFacts, CookieSpec, CookieTarget, SameSite};

/// Where the app keeps a store's persistent cookies. Called off the main thread; a call may
/// wait for a keychain prompt.
pub trait CookieVault: Send + Sync {
    /// The set saved last, or `None` when there is none.
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, cookies: &str) -> Result<(), String>;
}

/// A cookie is the same cookie when these match, as in RFC 6265.
type Key = (String, String, String);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Kept {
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

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    cookies: Vec<Kept>,
}

/// What a look at the store found to do.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Changes {
    /// Persistent cookies to store again as session cookies, now that the set keeps them.
    pub session: Vec<CookieFacts>,
    /// Cookies whose kept expiry passed while the app ran: they leave the store.
    pub expired: Vec<CookieFacts>,
    /// The set changed and is saved again.
    pub changed: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Vault {
    cookies: BTreeMap<Key, Kept>,
}

impl Vault {
    /// The saved set, without the cookies that expired meanwhile. A damaged one is empty.
    pub(crate) fn read(text: &str, now: f64) -> Vault {
        let saved: Saved = serde_json::from_str(text).unwrap_or_default();
        Vault {
            cookies: saved
                .cookies
                .into_iter()
                .filter(|cookie| cookie.expires > now)
                .map(|cookie| (key(&cookie.domain, &cookie.path, &cookie.name), cookie))
                .collect(),
        }
    }

    pub(crate) fn write(&self) -> String {
        let saved = Saved {
            cookies: self.cookies.values().cloned().collect(),
        };
        serde_json::to_string(&saved).unwrap_or_default()
    }

    pub(crate) fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Every kept cookie, as the session cookie the store holds it as. At start it replaces any
    /// copy WebKit read from its cookie file: that copy is at least as old as the kept one.
    pub(crate) fn restore(&self) -> Vec<CookieFacts> {
        self.cookies.values().map(session_cookie).collect()
    }

    /// Takes over the persistent cookies of `store` whose keys the set does not hold, e.g. from
    /// the cookie file of a store that had no set yet. Returns how many it took.
    pub(crate) fn adopt(&mut self, store: &[CookieFacts]) -> usize {
        let mut adopted = 0;
        for cookie in store {
            let Some(expires) = cookie.expires else {
                continue;
            };
            if let std::collections::btree_map::Entry::Vacant(slot) =
                self.cookies.entry(key_of(cookie))
            {
                slot.insert(kept(cookie, expires));
                adopted += 1;
            }
        }
        adopted
    }

    /// Takes a saved set read late, after the store already ran without it: the cookies of
    /// `saved` that neither the set nor `store` holds, returned as the session cookies the store
    /// should get. What the store or the set holds now is newer and stays.
    ///
    /// A store with a cookie for Microsoft's sign-in has been there since, and its session now
    /// (signed in again, signed out, or not yet) is newer than the saved one. What it lacks of
    /// the saved set may be a cookie that a sign-out deleted, or that a new sign-in never set,
    /// as without "stay signed in"; putting it back would undo the user's choice. A missing
    /// cookie does not say which it is, so the saved set is then dropped whole, and `None`
    /// returned.
    pub(crate) fn take_late(
        &mut self,
        saved: Vault,
        store: &[CookieFacts],
    ) -> Option<Vec<CookieFacts>> {
        if store.iter().any(goes_to_sign_in) {
            return None;
        }
        let held: BTreeSet<Key> = store.iter().map(key_of).collect();
        let mut added = Vec::new();
        for (key, kept) in saved.cookies {
            if held.contains(&key) {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = self.cookies.entry(key) {
                added.push(session_cookie(&kept));
                slot.insert(kept);
            }
        }
        Some(added)
    }

    /// Takes over the persistent cookies of `store`, the whole cookie store, and forgets those the
    /// store no longer holds or holds with another value as a session cookie (the server or the
    /// page replaced it).
    pub(crate) fn sync(&mut self, store: &[CookieFacts], now: f64) -> Changes {
        let mut changes = Changes::default();
        let mut seen = BTreeSet::new();
        for cookie in store {
            let key = key_of(cookie);
            seen.insert(key.clone());
            match cookie.expires {
                Some(expires) => {
                    let kept = kept(cookie, expires);
                    if self.cookies.get(&key) != Some(&kept) {
                        self.cookies.insert(key, kept);
                        changes.changed = true;
                    }
                    changes.session.push(CookieFacts {
                        expires: None,
                        ..cookie.clone()
                    });
                }
                None => match self.cookies.get(&key) {
                    Some(kept) if kept.value != cookie.value => {
                        self.cookies.remove(&key);
                        changes.changed = true;
                    }
                    Some(kept) if kept.expires <= now => {
                        self.cookies.remove(&key);
                        changes.expired.push(cookie.clone());
                        changes.changed = true;
                    }
                    _ => {}
                },
            }
        }
        let before = self.cookies.len();
        self.cookies.retain(|key, _| seen.contains(key));
        changes.changed |= self.cookies.len() != before;
        changes
    }

    /// The expiry the set keeps for this session cookie of the store, as CDP should report it.
    pub(crate) fn expiry(&self, cookie: &CookieFacts) -> Option<f64> {
        self.cookies
            .get(&key_of(cookie))
            .filter(|kept| kept.value == cookie.value)
            .map(|kept| kept.expires)
    }

    /// A cookie the session writes (`Storage.setCookies`): kept when it has an expiry, else a
    /// session cookie the set forgets. Returns whether the set changed.
    pub(crate) fn write_spec(&mut self, spec: &CookieSpec) -> bool {
        let domain = match &spec.target {
            CookieTarget::Host { host, .. } => host.clone(),
            CookieTarget::Domain(domain) => domain.clone(),
        };
        let key = key(&domain, &spec.path, &spec.name);
        let Some(expires) = spec.expires else {
            return self.cookies.remove(&key).is_some();
        };
        let kept = Kept {
            name: spec.name.clone(),
            value: spec.value.clone(),
            domain,
            path: spec.path.clone(),
            secure: spec.secure,
            http_only: spec.http_only,
            same_site: spec.same_site,
            expires,
        };
        self.cookies.insert(key, kept.clone()) != Some(kept)
    }
}

/// How long the store must be quiet before a look: a look writes the session copies a moment
/// after it read the store, and a response that sets the same cookie in between would lose to
/// the older copy. A redirect chain sets its cookies in quick succession; WebKit itself writes
/// its cookie file only after about 2 seconds without a change, so a look after this much
/// quiet still comes first.
pub(crate) const LOOK_QUIET: Duration = Duration::from_millis(400);
/// A store that never goes quiet is looked at after this long anyway, so the set stays fresh.
pub(crate) const LOOK_AT_THE_LATEST: Duration = Duration::from_secs(10);

/// When the next look at the store is due, from the changes it reported.
#[derive(Debug, Default)]
pub(crate) struct LookTimer {
    first_change: Option<Instant>,
    last_change: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LookDue {
    Now,
    /// Ask again after this long.
    Later(Duration),
    /// No change waits for a look.
    Idle,
}

impl LookTimer {
    /// A change waits for its look.
    pub(crate) fn waiting(&self) -> bool {
        self.first_change.is_some()
    }

    /// How long the oldest change has waited for its look.
    pub(crate) fn waited(&self, now: Instant) -> Option<Duration> {
        self.first_change
            .map(|first| now.saturating_duration_since(first))
    }

    /// A change came; returns whether a timer must be set, after how long, because none runs.
    pub(crate) fn changed(&mut self, now: Instant) -> Option<Duration> {
        let waiting = self.first_change.is_some();
        self.first_change.get_or_insert(now);
        self.last_change = Some(now);
        (!waiting).then_some(LOOK_QUIET)
    }

    /// The timer fired: look now, or set it again.
    pub(crate) fn due(&mut self, now: Instant) -> LookDue {
        let (Some(first), Some(last)) = (self.first_change, self.last_change) else {
            return LookDue::Idle;
        };
        let quiet = now.saturating_duration_since(last);
        let waited = now.saturating_duration_since(first);
        if quiet >= LOOK_QUIET || waited >= LOOK_AT_THE_LATEST {
            *self = LookTimer::default();
            return LookDue::Now;
        }
        LookDue::Later((LOOK_QUIET - quiet).min(LOOK_AT_THE_LATEST - waited))
    }
}

/// Microsoft's sign-in hosts, for work or school and for personal accounts; the same hosts as
/// `session::is_login_url`.
const SIGN_IN_HOSTS: [&str; 2] = ["login.microsoftonline.com", "login.live.com"];

/// Whether a request to Microsoft's sign-in carries `cookie`, by the domain matching of RFC 6265:
/// a host-only cookie goes to its own host, a domain cookie to that domain and its subdomains.
fn goes_to_sign_in(cookie: &CookieFacts) -> bool {
    let domain = cookie.domain.to_ascii_lowercase();
    SIGN_IN_HOSTS
        .iter()
        .any(|host| match domain.strip_prefix('.') {
            Some(parent) => host
                .strip_suffix(parent)
                .is_some_and(|sub| sub.is_empty() || sub.ends_with('.')),
            None => *host == domain,
        })
}

fn key(domain: &str, path: &str, name: &str) -> Key {
    (domain.to_owned(), path.to_owned(), name.to_owned())
}

fn key_of(cookie: &CookieFacts) -> Key {
    key(&cookie.domain, &cookie.path, &cookie.name)
}

fn kept(cookie: &CookieFacts, expires: f64) -> Kept {
    Kept {
        name: cookie.name.clone(),
        value: cookie.value.clone(),
        domain: cookie.domain.clone(),
        path: cookie.path.clone(),
        secure: cookie.secure,
        http_only: cookie.http_only,
        same_site: cookie.same_site,
        expires,
    }
}

fn session_cookie(kept: &Kept) -> CookieFacts {
    CookieFacts {
        name: kept.name.clone(),
        value: kept.value.clone(),
        domain: kept.domain.clone(),
        path: kept.path.clone(),
        secure: kept.secure,
        http_only: kept.http_only,
        same_site: kept.same_site,
        expires: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000.0;
    const LATER: f64 = NOW + 86_400.0 * 90.0;

    fn cookie(name: &str, value: &str, expires: Option<f64>) -> CookieFacts {
        CookieFacts {
            name: name.into(),
            value: value.into(),
            domain: ".login.microsoftonline.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: Some(SameSite::None),
            expires,
        }
    }

    #[test]
    fn a_persistent_cookie_is_kept_and_goes_back_as_a_session_cookie() {
        let mut vault = Vault::default();
        let sync = vault.sync(
            &[
                cookie("ESTSAUTHPERSISTENT", "p1", Some(LATER)),
                cookie("ESTSAUTH", "s1", None),
            ],
            NOW,
        );
        assert!(sync.changed);
        assert_eq!(sync.session, [cookie("ESTSAUTHPERSISTENT", "p1", None)]);
        assert_eq!(vault.len(), 1);
        assert_eq!(
            vault.expiry(&cookie("ESTSAUTHPERSISTENT", "p1", None)),
            Some(LATER)
        );
        assert_eq!(vault.expiry(&cookie("ESTSAUTH", "s1", None)), None);
        // Its own session copy changes nothing.
        let again = vault.sync(&[cookie("ESTSAUTHPERSISTENT", "p1", None)], NOW);
        assert_eq!(again, Changes::default());
    }

    #[test]
    fn a_cookie_the_store_lost_or_replaced_is_forgotten() {
        let mut vault = Vault::default();
        vault.sync(
            &[cookie("a", "1", Some(LATER)), cookie("b", "1", Some(LATER))],
            NOW,
        );
        let sync = vault.sync(&[cookie("a", "2", None)], NOW);
        assert!(sync.changed);
        assert!(sync.session.is_empty());
        assert_eq!(vault.len(), 0);
    }

    #[test]
    fn a_renewed_cookie_replaces_the_kept_one() {
        let mut vault = Vault::default();
        vault.sync(&[cookie("a", "1", Some(LATER))], NOW);
        let sync = vault.sync(&[cookie("a", "2", Some(LATER + 60.0))], NOW);
        assert!(sync.changed);
        assert_eq!(vault.expiry(&cookie("a", "2", None)), Some(LATER + 60.0));
        assert_eq!(vault.expiry(&cookie("a", "1", None)), None);
    }

    #[test]
    fn a_cookie_that_expired_while_the_app_ran_leaves_the_store() {
        let mut vault = Vault::default();
        vault.sync(&[cookie("a", "1", Some(NOW + 10.0))], NOW);
        let sync = vault.sync(&[cookie("a", "1", None)], NOW + 11.0);
        assert_eq!(sync.expired, [cookie("a", "1", None)]);
        assert_eq!(vault.len(), 0);
    }

    #[test]
    fn the_saved_set_comes_back_without_expired_cookies() {
        let mut vault = Vault::default();
        vault.sync(
            &[
                cookie("a", "1", Some(LATER)),
                cookie("b", "1", Some(NOW + 10.0)),
            ],
            NOW,
        );
        let read = Vault::read(&vault.write(), NOW + 11.0);
        assert_eq!(read.len(), 1);
        assert_eq!(read.restore(), [cookie("a", "1", None)]);
        assert_eq!(Vault::read("not json", NOW).len(), 0);
    }

    #[test]
    fn the_set_wins_over_an_older_copy_in_the_cookie_file() {
        // A stall let WebKit write v1; the renewal v2 reached only the set.
        let mut vault = Vault::default();
        vault.sync(&[cookie("a", "v2", Some(LATER))], NOW);
        assert_eq!(vault.restore(), [cookie("a", "v2", None)]);
        let on_disk = [
            cookie("a", "v1", Some(LATER - 60.0)),
            cookie("b", "1", Some(LATER)),
        ];
        assert_eq!(vault.adopt(&on_disk), 1);
        assert_eq!(vault.expiry(&cookie("a", "v2", None)), Some(LATER));
        assert_eq!(vault.expiry(&cookie("a", "v1", None)), None);
        assert_eq!(vault.expiry(&cookie("b", "1", None)), Some(LATER));
        // Session cookies in the store are never taken.
        assert_eq!(vault.adopt(&[cookie("c", "1", None)]), 0);
    }

    fn on(domain: &str, cookie: CookieFacts) -> CookieFacts {
        CookieFacts {
            domain: domain.into(),
            ..cookie
        }
    }

    #[test]
    fn a_set_read_late_adds_only_what_the_store_lacks() {
        let app = |name, value, expires| on("teams.cloud.microsoft", cookie(name, value, expires));
        let mut vault = Vault::default();
        vault.sync(&[app("a", "new", Some(LATER))], NOW);
        let mut saved = Vault::default();
        saved.sync(
            &[
                app("a", "old", Some(LATER)),
                cookie("b", "1", Some(LATER)),
                app("c", "old", Some(LATER)),
            ],
            NOW,
        );
        // The store set `c` again this run, as a session cookie, and has not been to sign-in.
        let store = [app("a", "new", None), app("c", "new", None)];
        assert_eq!(
            vault.take_late(saved, &store),
            Some(vec![cookie("b", "1", None)])
        );
        assert_eq!(vault.expiry(&app("a", "new", None)), Some(LATER));
        assert_eq!(vault.expiry(&app("c", "old", None)), None);
        assert_eq!(vault.len(), 2);
    }

    #[test]
    fn a_set_read_late_is_dropped_once_the_store_has_been_to_sign_in() {
        let mut saved = Vault::default();
        saved.sync(&[cookie("session", "old", Some(LATER))], NOW);
        // A sign-in page, a sign-out or a sign-in without "stay signed in" leaves cookies for the
        // sign-in host, of either kind of account, but not the saved session cookie.
        for at_sign_in in [
            cookie("seen", "1", None),
            on("login.microsoftonline.com", cookie("seen", "1", None)),
            on(".microsoftonline.com", cookie("seen", "1", None)),
            on(".live.com", cookie("seen", "1", None)),
            on("login.live.com", cookie("seen", "1", None)),
        ] {
            let mut vault = Vault::default();
            vault.sync(
                &[on("teams.cloud.microsoft", cookie("a", "1", Some(LATER)))],
                NOW,
            );
            let store = [
                on("teams.cloud.microsoft", cookie("a", "1", None)),
                at_sign_in.clone(),
            ];
            let saved = Vault::read(&saved.write(), NOW);
            assert_eq!(
                vault.take_late(saved, &store),
                None,
                "{}",
                at_sign_in.domain
            );
            assert_eq!(vault.len(), 1);
        }
        // Cookies that a request to the sign-in hosts does not carry.
        for elsewhere in [
            "teams.cloud.microsoft",
            ".cloud.microsoft",
            "microsoftonline.com",
            ".ive.com",
            "live.com",
            ".login.microsoftonline.com.evil.example",
        ] {
            let mut vault = Vault::default();
            let store = [on(elsewhere, cookie("seen", "1", None))];
            let saved = Vault::read(&saved.write(), NOW);
            assert_eq!(
                vault.take_late(saved, &store),
                Some(vec![cookie("session", "old", None)]),
                "{elsewhere}"
            );
        }
    }

    #[test]
    fn a_look_waits_until_the_store_is_quiet() {
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        let mut timer = LookTimer::default();
        assert_eq!(timer.due(at(0)), LookDue::Idle);
        assert!(!timer.waiting());
        // A redirect chain sets the same cookie three times, 150 ms apart.
        assert_eq!(timer.changed(at(0)), Some(LOOK_QUIET));
        assert!(timer.waiting());
        assert_eq!(timer.changed(at(150)), None);
        assert_eq!(timer.changed(at(300)), None);
        assert_eq!(
            timer.due(at(400)),
            LookDue::Later(Duration::from_millis(300))
        );
        assert_eq!(timer.due(at(700)), LookDue::Now);
        assert!(!timer.waiting());
        assert_eq!(timer.due(at(800)), LookDue::Idle);
        assert_eq!(timer.changed(at(900)), Some(LOOK_QUIET));
    }

    #[test]
    fn a_store_that_never_goes_quiet_is_looked_at_anyway() {
        let start = Instant::now();
        let mut timer = LookTimer::default();
        let mut now = start;
        timer.changed(now);
        loop {
            now += Duration::from_millis(300);
            timer.changed(now);
            match timer.due(now) {
                LookDue::Now => break,
                LookDue::Later(wait) => assert!(wait <= LOOK_QUIET),
                LookDue::Idle => panic!("a change waits"),
            }
        }
        assert!(now.duration_since(start) >= LOOK_AT_THE_LATEST);
        assert!(now.duration_since(start) < LOOK_AT_THE_LATEST + LOOK_QUIET);
    }

    #[test]
    fn the_sessions_own_cookies_go_to_the_set_by_their_expiry() {
        let mut vault = Vault::default();
        let mut spec = CookieSpec {
            name: "msal.cache.encryption".into(),
            value: "k".into(),
            target: CookieTarget::Host {
                origin_url: "https://teams.cloud.microsoft/".into(),
                host: "teams.cloud.microsoft".into(),
            },
            path: "/".into(),
            secure: true,
            http_only: false,
            same_site: Some(SameSite::None),
            expires: Some(LATER),
        };
        assert!(vault.write_spec(&spec));
        assert!(!vault.write_spec(&spec));
        let stored = CookieFacts {
            name: spec.name.clone(),
            value: "k".into(),
            domain: "teams.cloud.microsoft".into(),
            path: "/".into(),
            secure: true,
            http_only: false,
            same_site: Some(SameSite::None),
            expires: None,
        };
        assert_eq!(vault.expiry(&stored), Some(LATER));
        assert_eq!(
            vault.sync(std::slice::from_ref(&stored), NOW),
            Changes::default()
        );
        spec.expires = None;
        assert!(vault.write_spec(&spec));
        assert_eq!(vault.expiry(&stored), None);
    }
}
