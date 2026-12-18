use app_base::orgs::{ORG_FLAG, Org, OrgRequest as FlagRequest, Orgs};
use gpui_kit::Context;
use store::account::Account;

use crate::app_state::{AppEvent, AppState};

/// What the window does for an org: show it, or leave it after Microsoft refused its sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgRequest {
    /// Show `org`, then open `open_conversation` once that org knows it.
    Show {
        org: Org,
        open_conversation: Option<String>,
    },
    /// Go back to the home org, stop the refused guest org and say so.
    Refused(String),
    /// An org answers a ring: the call another org holds ends first, as an answer ends the
    /// running call within one org.
    HangUpElsewhere,
}

/// Marks the account name of a window opened for one org: `org-<first 8 of the tenant id>`.
const ORG_WINDOW_MARK: &str = "org-";
const ORG_WINDOW_ID_LENGTH: usize = 8;
/// Shorter than the 32 an account name may have: the name goes into the single-instance socket
/// path, and macOS refuses socket paths over 104 bytes in its long temp folder.
const ORG_WINDOW_NAME_MAX: usize = 24;

/// What to do with an org that `--org` asked for.
#[derive(Debug, PartialEq)]
enum RequestStep {
    Nothing,
    /// This run has no org list yet; the saved one may not know a new org.
    Wait,
    Unknown(String),
    /// Switching happens in place, so it neither restarts the app nor ends a call.
    Show(Org),
}

fn request_step(orgs: &Orgs) -> RequestStep {
    if orgs.requested.is_none() {
        return RequestStep::Nothing;
    }
    if !orgs.loaded {
        return RequestStep::Wait;
    }
    let mut next = orgs.clone();
    match next.take_request() {
        FlagRequest::None => RequestStep::Nothing,
        FlagRequest::Unknown(wanted) => RequestStep::Unknown(wanted),
        FlagRequest::Opened(org) => RequestStep::Show(org),
    }
}

impl AppState {
    /// What the title bar shows for this window's account, `None` for the default account.
    pub fn window_label(&self) -> Option<String> {
        self.account
            .name()
            .map(|name| window_label(name, &self.orgs.list))
    }

    /// The account's org list, from this state's own sync or shared by the home org.
    pub fn take_org_list(&mut self, list: Vec<Org>) -> bool {
        if self.orgs.list == list {
            return false;
        }
        self.orgs.replace_list(list);
        if self.shown {
            self.save_orgs(&self.orgs);
        }
        true
    }

    /// The org list this run's sync fetched: an org that `--org` asked for can open now.
    pub(crate) fn take_fetched_org_list(&mut self, list: Vec<Org>, cx: &mut Context<Self>) -> bool {
        self.orgs.loaded = true;
        let changed = self.take_org_list(list);
        self.settle_org_request(cx);
        changed
    }

    /// `teams --org` for a running instance: opens the org by tenant id or name, as the account
    /// menu does. Before the org list has loaded, the request waits for it.
    pub fn open_requested_org(&mut self, wanted: &str, cx: &mut Context<Self>) {
        let wanted = wanted.trim();
        if wanted.is_empty() || self.mode.demo {
            return;
        }
        self.orgs.requested = Some(wanted.to_owned());
        self.settle_org_request(cx);
    }

    /// Opens the org that `--org` asked for once the list knows it, or says why it does not.
    fn settle_org_request(&mut self, cx: &mut Context<Self>) {
        let notice = match request_step(&self.orgs) {
            RequestStep::Nothing | RequestStep::Wait => return,
            RequestStep::Show(org) => {
                self.orgs.requested = None;
                if self.shown {
                    self.save_orgs(&self.orgs);
                }
                cx.emit(AppEvent::Org(OrgRequest::Show {
                    org,
                    open_conversation: None,
                }));
                return;
            }
            RequestStep::Unknown(wanted) => wanted,
        };
        self.orgs.requested = None;
        if self.shown {
            self.save_orgs(&self.orgs);
        }
        let text = app_base::ui_locale::tr("notice.org_unknown").replace("%{name}", &notice);
        self.raise_notice(text, None, cx);
    }

    /// Opens `org` in a window of its own: a second instance of this account (ADR 0030) that
    /// shows it. The same org always gets the same instance, so a second click raises it. The
    /// home org goes back to the account's own window when this window was opened for an org.
    pub fn open_org_in_new_window(&mut self, org: &Org, cx: &mut Context<Self>) {
        let current = self.account.name().unwrap_or_default();
        let base = without_org_mark(current);
        let account = if !org.guest && base != current {
            if base.is_empty() {
                Ok(Account::default())
            } else {
                Account::named(base)
            }
        } else {
            Account::named(&org_window_account(self.account.name(), &org.id))
        };
        let Ok(account) = account else {
            return;
        };
        if !self.mode.demo {
            prefill_sign_in(&account, &self.own_email);
        }
        self.start_instance(&account, Some(&org.id), cx);
    }

    /// Opens another Microsoft account in a window of its own (ADR 0030). The new window asks
    /// for its email and sign-in. The error is for the dialog that asked for the name.
    pub fn open_account_in_new_window(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let name = name.trim().to_ascii_lowercase();
        let name = name.as_str();
        let account = Account::named(name)
            .map_err(|_| app_base::ui_locale::tr("status_menu.add_account_invalid"))?;
        if self.account.name() == Some(name) {
            return Err(app_base::ui_locale::tr(
                "status_menu.add_account_this_window",
            ));
        }
        self.start_instance(&account, None, cx);
        Ok(())
    }

    fn start_instance(&mut self, account: &Account, org: Option<&str>, cx: &mut Context<Self>) {
        let mut arguments = account.arguments();
        if self.mode.demo {
            arguments.insert(0, "--demo".to_owned());
        }
        if let Some(org) = org {
            arguments.extend([ORG_FLAG.to_owned(), org.to_owned()]);
        }
        let started = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(&arguments)
                // Set when this process was relaunched: the new one would wait for this one to exit.
                .env_remove(app_base::updater::RELAUNCH_ENV)
                .spawn()
        });
        match started {
            Ok(mut child) => {
                crate::diagnostics::record("orgs: started an instance in a new window");
                // Reaps the instance when it exits before this one.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => {
                crate::diagnostics::record(format!("orgs: new window not started: {error}"));
                let text = app_base::ui_locale::tr("notice.generic_detail")
                    .replace("%{detail}", &crate::notice::short_error(&error));
                self.raise_notice(text, None, cx);
            }
        }
    }

    /// The org this state holds: its guest org, else the home org.
    pub fn org(&self) -> Option<&Org> {
        self.orgs.current()
    }

    /// A guest org has no calendar for the account, like in Teams.
    pub fn calendar_available(&self) -> bool {
        self.orgs.active_guest().is_none() && self.mode.capabilities().calendar()
    }

    /// Orgs to offer in the account menu; a single org needs no switcher, like Teams.
    pub fn switchable_orgs(&self) -> &[Org] {
        if self.orgs.list.len() > 1 {
            &self.orgs.list
        } else {
            &[]
        }
    }

    /// Chats with new messages in `org`, for the account menu; zero for this state's own org.
    pub fn org_unread_count(&self, org: &Org) -> usize {
        if self.orgs.is_active(org) {
            return 0;
        }
        self.org_unread.get(&org.id).map_or(0, |chats| chats.len())
    }

    /// Teams marks an org that needs the user to sign in again with a warning sign.
    pub fn org_needs_sign_in(&self, org: &Org) -> bool {
        !self.orgs.is_active(org) && self.org_sign_in.contains(&org.id)
    }

    /// Whether any org in the switcher needs the user to sign in again.
    pub fn any_org_needs_sign_in(&self) -> bool {
        self.switchable_orgs()
            .iter()
            .any(|org| self.org_needs_sign_in(org))
    }

    /// Switches the window to `org` in place. `open_conversation` opens that chat once the org has loaded.
    pub fn switch_org(
        &mut self,
        org: &Org,
        open_conversation: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.orgs.is_active(org) && open_conversation.is_none() {
            return;
        }
        // The user's pick wins over an org that `--org` asked for earlier.
        self.orgs.requested = None;
        cx.emit(AppEvent::Org(OrgRequest::Show {
            org: org.clone(),
            open_conversation: open_conversation.map(str::to_owned),
        }));
    }

    /// The banner's way out of a guest org that cannot connect, e.g. a sign-in the user cannot finish.
    pub fn leave_guest_org(&mut self, cx: &mut Context<Self>) {
        if self.orgs.active_guest().is_none() {
            return;
        }
        if let Some(home) = self.orgs.list.iter().find(|org| !org.guest).cloned() {
            self.switch_org(&home, None, cx);
        }
    }

    /// Microsoft refused the open guest org's tokens (e.g. MFA there) and its sign-in did not bring new ones,
    /// or cannot be shown, so the window goes back to the home org and says so.
    /// A running call is not cut: the backend repeats the event, and the window leaves once the call ended.
    pub(crate) fn leave_refused_guest_org(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        if self.call.is_some() {
            return;
        }
        cx.emit(AppEvent::Org(OrgRequest::Refused(tenant_id.to_owned())));
    }

    /// Told by the home org once it shows again after [`AppState::leave_refused_guest_org`]; the
    /// org stays marked until it works again.
    pub fn announce_refused_org(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        self.org_sign_in.insert(tenant_id.to_owned());
        let Some(org) = self.orgs.list.iter().find(|org| org.id == tenant_id) else {
            return;
        };
        // Only Linux and macOS open the guest org's own sign-in before leaving it.
        let key = if cfg!(any(target_os = "linux", target_os = "macos")) {
            "notice.refused_org"
        } else {
            "notice.refused_org_no_sign_in"
        };
        let text = app_base::ui_locale::tr(key).replace("%{name}", &org.name);
        self.raise_notice(text, None, cx);
        cx.emit(AppEvent::Status);
    }

    /// Marks this state as the one the window shows, and remembers its org for the next start.
    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
        if shown {
            // Another org may have changed the shared pauses while this one was hidden.
            self.weekly_pause = crate::notify::pause::WeeklyPause::load(&self.store);
            self.notifications_paused_until = crate::notify::pause::load(&self.store);
            self.save_orgs(&self.orgs);
        }
    }

    fn save_orgs(&self, orgs: &Orgs) -> bool {
        if self.mode.demo {
            return false;
        }
        let saved = Orgs::path(&self.account).map(|path| orgs.save(&path));
        if let Some(Err(error)) = &saved {
            crate::diagnostics::record(format!(
                "orgs: {} not saved: {error}",
                app_base::orgs::ORGS_FILE
            ));
        }
        matches!(saved, Some(Ok(())))
    }
}

/// The account name of the window that shows `tenant_id` beside the account `current`.
/// A window that was itself opened for an org keeps the name it came from as the base.
pub(crate) fn org_window_account(current: Option<&str>, tenant_id: &str) -> String {
    let suffix = format!("{ORG_WINDOW_MARK}{}", short_tenant_id(tenant_id));
    let base = current.map(without_org_mark).unwrap_or_default();
    if base.is_empty() {
        return suffix;
    }
    let room = ORG_WINDOW_NAME_MAX - suffix.len() - 1;
    let base: String = base.chars().take(room).collect();
    format!("{base}-{suffix}")
}

fn short_tenant_id(tenant_id: &str) -> String {
    tenant_id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(ORG_WINDOW_ID_LENGTH)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The title bar label for the account `name`. An org window shows the org it was opened for,
/// after the account it came from: `org-bbbb1111` is `Contoso`, `work-org-bbbb1111` is
/// `work · Contoso`. The name stays when the org is not in `orgs`.
pub(crate) fn window_label(name: &str, orgs: &[Org]) -> String {
    let base = without_org_mark(name);
    if base.len() == name.len() {
        return name.to_owned();
    }
    let mark = &name[name.len() - ORG_WINDOW_ID_LENGTH..];
    let Some(org) = orgs.iter().find(|org| short_tenant_id(&org.id) == mark) else {
        return name.to_owned();
    };
    if base.is_empty() {
        org.name.clone()
    } else {
        format!("{base} · {}", org.name)
    }
}

/// `name` without a trailing org mark: `org-bbbb1111` is empty, `work-org-bbbb1111` is `work`.
fn without_org_mark(name: &str) -> &str {
    let mark_length = ORG_WINDOW_MARK.len() + ORG_WINDOW_ID_LENGTH;
    let Some(at) = name.len().checked_sub(mark_length) else {
        return name;
    };
    let (head, mark) = name.split_at(at);
    let is_mark = mark
        .strip_prefix(ORG_WINDOW_MARK)
        .is_some_and(|id| id.chars().all(|character| character.is_ascii_hexdigit()));
    if !is_mark {
        return name;
    }
    if head.is_empty() {
        return head;
    }
    head.strip_suffix('-').unwrap_or(name)
}

/// The new window signs in as the same person: with the email saved, it skips the email prompt
/// and Microsoft's page has it filled in. A window that ran before keeps what it has.
fn prefill_sign_in(account: &Account, email: &str) {
    let Some(path) = app_base::account_context::AccountContext::path(account) else {
        return;
    };
    if path.exists() || !email.contains('@') {
        return;
    }
    app_base::account_context::adopt_work(account, email.trim());
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};
    use crate::backend::BackendEvent;

    const GUEST: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn an_org_window_is_labelled_with_its_org() {
        let org = |id: &str, name: &str| app_base::orgs::Org {
            id: id.into(),
            name: name.into(),
            guest: true,
        };
        let orgs = [
            org("aaaa0000-0000-0000-0000-000000000000", "Home"),
            org("BBBB1111-2222-3333-4444-555555555555", "Contoso"),
        ];
        assert_eq!(super::window_label("org-bbbb1111", &orgs), "Contoso");
        assert_eq!(
            super::window_label("work-org-bbbb1111", &orgs),
            "work · Contoso"
        );
        assert_eq!(super::window_label("work", &orgs), "work");
        assert_eq!(
            super::window_label("org-cccc2222", &orgs),
            "org-cccc2222",
            "an org the list does not know keeps the name"
        );
    }

    #[gpui_kit::test]
    fn an_org_that_refuses_its_session_is_marked_until_it_works_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let org = |id: &str, guest| app_base::orgs::Org {
                    id: id.into(),
                    name: id.into(),
                    guest,
                };
                state.orgs.list = vec![org("home", false), org(GUEST, true)];
                let guest = state.orgs.list[1].clone();
                assert!(!state.any_org_needs_sign_in());
                state.apply(
                    BackendEvent::OrgSignIn {
                        org_id: GUEST.into(),
                        needed: true,
                    },
                    cx,
                );
                assert!(state.org_needs_sign_in(&guest));
                assert!(state.any_org_needs_sign_in());
                state.apply(
                    BackendEvent::OrgSignIn {
                        org_id: GUEST.into(),
                        needed: false,
                    },
                    cx,
                );
                assert!(!state.any_org_needs_sign_in());
                // A guest org left because its sign-in was refused counts too.
                state.announce_refused_org(GUEST, cx);
                assert!(state.org_needs_sign_in(&guest));
                // The open org is never marked.
                state.orgs.active = Some(GUEST.into());
                assert!(!state.org_needs_sign_in(&guest));
            })
        });
    }

    #[test]
    fn an_org_window_gets_a_short_stable_account_name() {
        use super::org_window_account;
        let tenant = "BBBB1111-2222-3333-4444-555555555555";
        assert_eq!(org_window_account(None, tenant), "org-bbbb1111");
        assert_eq!(
            org_window_account(Some("work"), tenant),
            "work-org-bbbb1111"
        );
        // From a window opened for another org, the name goes back to its account.
        assert_eq!(
            org_window_account(Some("org-aaaa0000"), tenant),
            "org-bbbb1111"
        );
        assert_eq!(
            org_window_account(Some("work-org-aaaa0000"), tenant),
            "work-org-bbbb1111"
        );
        assert_eq!(
            org_window_account(Some("my-org"), tenant),
            "my-org-org-bbbb1111"
        );
        let long = org_window_account(Some(&"a".repeat(32)), tenant);
        assert_eq!(long.len(), 24);
        assert!(store::account::Account::named(&long).is_ok());
    }

    #[test]
    fn an_org_request_waits_for_this_runs_list() {
        use super::{RequestStep, request_step};
        use app_base::orgs::{Org, Orgs};
        let org = |id: &str, name: &str, guest| Org {
            id: id.into(),
            name: name.into(),
            guest,
        };
        let mut orgs = Orgs {
            active: None,
            list: vec![
                org("aaaa-01", "Home", false),
                org("bbbb-02", "Contoso", true),
            ],
            requested: Some("Contoso".into()),
            loaded: false,
        };
        assert_eq!(request_step(&orgs), RequestStep::Wait);
        orgs.loaded = true;
        assert_eq!(
            request_step(&orgs),
            RequestStep::Show(org("bbbb-02", "Contoso", true))
        );
        orgs.requested = Some("home".into());
        assert_eq!(
            request_step(&orgs),
            RequestStep::Show(org("aaaa-01", "Home", false))
        );
        orgs.requested = Some("Fabrikam".into());
        assert_eq!(request_step(&orgs), RequestStep::Unknown("Fabrikam".into()));
        orgs.requested = None;
        assert_eq!(request_step(&orgs), RequestStep::Nothing);
    }
}
