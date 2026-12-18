//! The organizations of the signed-in account and which one the window shows.
//!
//! Lives in its own file beside the caches, because it decides which cache to open.
//! The home tenant keeps `cache.sqlite3`; a guest tenant gets `cache-<tenant id>.sqlite3`.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const ORGS_FILE: &str = "orgs.json";
/// Start flag that opens one chat once the app has loaded it.
pub const OPEN_CONVERSATION_FLAG: &str = "--open-conversation";
/// Start flag older versions passed when they restarted after a refused guest org; it is dropped.
pub const REFUSED_ORG_FLAG: &str = "--refused-org";
/// Start flag that opens an org by tenant id or name: `teams --account client --org Contoso`.
pub const ORG_FLAG: &str = "--org";
pub const HOME_DATABASE: &str = "cache.sqlite3";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Org {
    pub id: String,
    pub name: String,
    pub guest: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orgs {
    /// Tenant id of the org the window shows; `None` is the home tenant.
    pub active: Option<String>,
    pub list: Vec<Org>,
    /// An org asked for with [`ORG_FLAG`] that the list did not know yet, for example at the
    /// first start of a new account. Kept until the list arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
    /// The account's org list arrived in this run. Until then the list is the one saved last
    /// time, which may not have a new org yet, so a request waits instead of failing.
    #[serde(skip)]
    pub loaded: bool,
}

/// What became of an org asked for with [`ORG_FLAG`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgRequest {
    /// Nothing was asked for, or the list is not known yet.
    None,
    Opened(Org),
    /// The account has no org with this id or name.
    Unknown(String),
}

impl Orgs {
    pub fn path(account: &store::account::Account) -> Option<PathBuf> {
        account
            .data_local_dir()
            .map(|folder| folder.join(ORGS_FILE))
    }

    /// A missing or unreadable file is the home tenant with no known orgs.
    pub fn load(path: &Path) -> Orgs {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)
    }

    /// The active org when it is a guest tenant, the only case that needs its own tokens and cache.
    pub fn active_guest(&self) -> Option<&Org> {
        let active = self.active.as_deref()?;
        self.list
            .iter()
            .find(|org| org.guest && org.id == active && is_tenant_id(&org.id))
    }

    /// The org this list marks active: the open guest org, else the home org.
    pub fn current(&self) -> Option<&Org> {
        self.active_guest()
            .or_else(|| self.list.iter().find(|org| !org.guest))
    }

    pub fn is_active(&self, org: &Org) -> bool {
        match self.active_guest() {
            Some(active) => active.id == org.id,
            None => !org.guest,
        }
    }

    /// The app opens guest orgs and the home org, the first one that is not a guest. An account
    /// can be a member of more orgs, but the app has no tokens or cache of its own for those, so
    /// opening one shows the home org.
    pub fn can_open(&self, org: &Org) -> bool {
        org.guest || self.list.iter().find(|org| !org.guest) == Some(org)
    }

    pub fn database_file(&self) -> String {
        match self.active_guest() {
            Some(org) => format!("cache-{}.sqlite3", org.id),
            None => HOME_DATABASE.to_owned(),
        }
    }

    /// Takes the account's current org list; an active org that is gone falls back to home.
    pub fn replace_list(&mut self, list: Vec<Org>) {
        self.list = list;
        if self.active_guest().is_none() {
            self.active = None;
        }
    }

    pub fn activate(&mut self, org: &Org) {
        self.active = org.guest.then(|| org.id.clone());
    }

    /// The org with this tenant id or name, case ignored.
    pub fn find(&self, wanted: &str) -> Option<&Org> {
        let wanted = wanted.trim();
        self.list
            .iter()
            .find(|org| org.id.eq_ignore_ascii_case(wanted))
            .or_else(|| {
                self.list
                    .iter()
                    .find(|org| org.name.trim().eq_ignore_ascii_case(wanted))
            })
    }

    /// Asks for an org by tenant id or name. It opens at once when the list knows it, else when
    /// [`Orgs::take_request`] finds it in the list.
    pub fn request(&mut self, wanted: &str) -> OrgRequest {
        self.requested = Some(wanted.trim().to_owned());
        self.take_request()
    }

    /// Settles the open request against the list and activates the org it names.
    pub fn take_request(&mut self) -> OrgRequest {
        if self.list.is_empty() {
            return OrgRequest::None;
        }
        let Some(wanted) = self.requested.take() else {
            return OrgRequest::None;
        };
        match self.find(&wanted).cloned() {
            Some(org) => {
                self.activate(&org);
                OrgRequest::Opened(org)
            }
            None => OrgRequest::Unknown(wanted),
        }
    }
}

/// Tenant ids are GUIDs; anything else must not end up in a file name.
fn is_tenant_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org(id: &str, guest: bool) -> Org {
        Org {
            id: id.into(),
            name: id.into(),
            guest,
        }
    }

    #[test]
    fn only_the_first_member_org_and_the_guest_orgs_can_be_opened() {
        let orgs = Orgs {
            list: vec![
                org("home", false),
                org("other-member", false),
                org("guest", true),
            ],
            ..Orgs::default()
        };
        assert!(orgs.can_open(&org("home", false)));
        assert!(!orgs.can_open(&org("other-member", false)));
        assert!(orgs.can_open(&org("guest", true)));
    }

    #[test]
    fn a_guest_org_gets_its_own_cache_and_home_keeps_the_old_one() {
        let mut orgs = Orgs {
            active: None,
            list: vec![org("aaaa-01", false), org("bbbb-02", true)],
            requested: None,
            loaded: false,
        };
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        assert!(orgs.is_active(&orgs.list[0].clone()));
        orgs.activate(&orgs.list[1].clone());
        assert_eq!(orgs.database_file(), "cache-bbbb-02.sqlite3");
        assert!(orgs.is_active(&orgs.list[1].clone()));
        orgs.activate(&orgs.list[0].clone());
        assert_eq!(orgs.active, None);
    }

    #[test]
    fn an_unknown_or_unsafe_active_org_is_the_home_tenant() {
        let mut orgs = Orgs {
            active: Some("../evil".into()),
            list: vec![org("../evil", true)],
            requested: None,
            loaded: false,
        };
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        orgs.active = Some("bbbb-02".into());
        orgs.replace_list(vec![org("aaaa-01", false)]);
        assert_eq!(orgs.active, None);
    }

    #[test]
    fn a_requested_org_opens_by_id_or_name_once_the_list_knows_it() {
        let mut orgs = Orgs::default();
        assert_eq!(orgs.request(" Guest Org "), OrgRequest::None);
        assert_eq!(orgs.requested.as_deref(), Some("Guest Org"));
        orgs.replace_list(vec![
            org("aaaa-01", false),
            Org {
                id: "bbbb-02".into(),
                name: "Guest Org".into(),
                guest: true,
            },
        ]);
        let guest = orgs.list[1].clone();
        assert_eq!(orgs.take_request(), OrgRequest::Opened(guest));
        assert_eq!(orgs.database_file(), "cache-bbbb-02.sqlite3");
        assert_eq!(orgs.requested, None);

        let home = orgs.list[0].clone();
        assert_eq!(orgs.request("AAAA-01"), OrgRequest::Opened(home));
        assert_eq!(orgs.active, None);
        assert_eq!(orgs.requested, None);
    }

    #[test]
    fn an_org_the_account_does_not_have_is_reported_and_forgotten() {
        let mut orgs = Orgs {
            active: None,
            list: vec![org("aaaa-01", false)],
            requested: None,
            loaded: false,
        };
        assert_eq!(
            orgs.request("nowhere"),
            OrgRequest::Unknown("nowhere".into())
        );
        assert_eq!(orgs.requested, None);
        assert_eq!(orgs.take_request(), OrgRequest::None);
    }

    #[test]
    fn an_orgs_file_without_a_request_still_loads() {
        let orgs: Orgs = serde_json::from_str(r#"{"active":null,"list":[]}"#).unwrap();
        assert_eq!(orgs.requested, None);
        assert!(!serde_json::to_string(&orgs).unwrap().contains("requested"));
    }

    #[test]
    fn the_current_org_is_the_open_guest_org_else_home() {
        let mut orgs = Orgs {
            active: None,
            list: vec![org("bbbb-02", true), org("aaaa-01", false)],
            requested: None,
            loaded: false,
        };
        assert_eq!(orgs.current(), Some(&org("aaaa-01", false)));
        orgs.activate(&org("bbbb-02", true));
        assert_eq!(orgs.current(), Some(&org("bbbb-02", true)));
        assert_eq!(Orgs::default().current(), None);
    }
}
