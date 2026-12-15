//! The persistent cookies of the view's data store, kept in the keychain instead of WebKit's
//! cookie file, which holds every persistent cookie in the clear. The store keeps each cookie as
//! a session cookie, which WebKit never writes to disk; this set knows which of them persist and
//! until when, and brings them back on the next start. Pure, so it is tested on every platform.

use std::collections::{BTreeMap, BTreeSet};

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

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.cookies.len()
    }

    /// The cookies to put back, as session cookies, into a store that holds `store` at start.
    /// One the store still holds as a persistent cookie is newer than the kept one: it was set
    /// after the last save, and [`Vault::sync`] takes it over next.
    pub(crate) fn restore(&self, store: &[CookieFacts]) -> Vec<CookieFacts> {
        let persistent: Vec<Key> = store
            .iter()
            .filter(|cookie| cookie.expires.is_some())
            .map(key_of)
            .collect();
        self.cookies
            .iter()
            .filter(|(key, _)| !persistent.contains(key))
            .map(|(_, kept)| session_cookie(kept))
            .collect()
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
        assert_eq!(read.restore(&[]), [cookie("a", "1", None)]);
        assert_eq!(Vault::read("not json", NOW).len(), 0);
    }

    #[test]
    fn a_newer_persistent_cookie_in_the_store_is_not_overwritten_at_start() {
        let mut vault = Vault::default();
        vault.sync(&[cookie("a", "old", Some(LATER))], NOW);
        assert!(
            vault
                .restore(&[cookie("a", "new", Some(LATER + 5.0))])
                .is_empty()
        );
        assert_eq!(
            vault.restore(&[cookie("a", "stale", None)]),
            [cookie("a", "old", None)]
        );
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
