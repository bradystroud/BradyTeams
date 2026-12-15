//! The built-in WebKit view as the Teams session browser on macOS 26 and later (ADR 0043). The
//! page runs in the app's own `WKWebView` with a memory-only store, in a window that shows only
//! while Microsoft asks the user to sign in; the splash and banner follow it as they follow the
//! managed Chrome window. The session survives restarts as a sealed snapshot in the account's
//! data folder.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use app_base::account_context::TeamsContext;
use session::App;
use tokio::sync::watch;
use webkit::{HostState, WebKitTransport};

use super::{
    BrowserHost, GUEST_RENEW_GAP, GUEST_SIGN_IN_MAX_TRIES, LoginLaunch, login_hint, unix_millis,
};
use crate::browser_sign_in::BrowserSignInState;

/// How long a guest sign-in that shows no window may take to bring the guest org's token.
const QUIET_GUEST_SIGN_IN_WAIT: Duration = Duration::from_secs(120);
const GUEST_TOKEN_POLL: Duration = Duration::from_secs(3);
const GUEST_TOKEN_CHECK_WAIT: Duration = Duration::from_secs(5);
/// How often the view checks whether local storage, where MSAL keeps its tokens, changed since
/// the last snapshot. A quit loses at most this much of its changes.
const STORAGE_CHECK: Duration = Duration::from_secs(60);

impl BrowserHost {
    pub(super) fn webkit(&self) -> Option<Arc<WebKitTransport>> {
        self.0.webkit.get().cloned()
    }

    pub(super) fn start_webkit(&self, store: Arc<store::Store>) -> Arc<dyn session::Transport> {
        let (account, context) = (&self.0.account, self.0.context);
        let app = primary_app(context);
        let typed_email = self.0.typed_email.clone();
        let chosen = account
            .data_local_dir()
            .ok_or_else(|| "the account has no data folder".to_owned())
            .and_then(|data_dir| {
                crate::webkit_store::generation_in(&data_dir)
                    .map(|generation| (data_dir, generation))
                    .map_err(|error| error.to_string())
            });
        let (data_dir, generation) = match chosen {
            Ok(chosen) => chosen,
            Err(error) => {
                let reason = format!("the sign-in view's session cannot be chosen: {error}");
                app_base::diagnostics::record(format!("sign-in view: {reason}"));
                self.publish_sign_in(BrowserSignInState::Failed(reason.clone()));
                return Arc::new(super::NoBrowser { reason });
            }
        };
        let data_store = crate::webkit_store::store_id(account, context, generation);
        // Per store: a new store after a sign-out learns the proxy again.
        let mcas_key = format!("webkit.mcas.{data_store}");
        let behind_mcas = store.meta(&mcas_key).ok().flatten().as_deref() == Some("1");
        let mcas_store = store.clone();
        let transport = webkit::start(webkit::HostConfig {
            vault: Arc::new(crate::webkit_store::snapshot_vault(&data_dir, &data_store)),
            // An earlier build kept the session in persistent stores, whose local storage may
            // hold a plain-text refresh token.
            legacy_stores: crate::webkit_store::store_ids(account, generation).to_vec(),
            legacy_removed: Arc::new(|stores| crate::webkit_store::forget_legacy_cookies(&stores)),
            storage_check: STORAGE_CHECK,
            apps: match context {
                TeamsContext::Work => &App::ALL,
                TeamsContext::Personal => &App::PERSONAL,
            },
            window_title: format!(
                "{} - {}",
                app_base::app_name(),
                app_base::ui_locale::tr("auth.sign_in")
            ),
            pages: webkit::Pages::Teams,
            load_start_pages: true,
            show_window: true,
            // Personal Teams Free has never run parked on macOS.
            park: (context == TeamsContext::Work).then_some(crate::linux_park::PARK_DELAY),
            rules: webkit::Rules::default(),
            open_external: Arc::new(open_in_default_browser),
            login_hint: Arc::new(move || login_hint(&|key: &str| store.meta(key), &typed_email)),
            behind_mcas,
            remember_mcas: Arc::new(move |behind| {
                if let Err(error) = mcas_store.set_meta(&mcas_key, if behind { "1" } else { "0" }) {
                    app_base::diagnostics::record(format!(
                        "sign-in view: the MCAS proxy cannot be remembered: {error}"
                    ));
                }
            }),
            log: |line| app_base::diagnostics::record(line),
        });
        let _ = self.0.webkit.set(transport.clone());
        self.publish_sign_in(BrowserSignInState::Opening);
        app_base::runtime::handle().spawn(self.clone().follow_webkit(transport.state(), app));
        transport
    }

    /// Publishes the window's state to the splash and banner for as long as the view runs.
    async fn follow_webkit(self, mut state: watch::Receiver<HostState>, app: App) {
        let mut previous = HostState::default();
        let mut shown_host = None;
        loop {
            let current = state.borrow_and_update().clone();
            if let Some(sign_in) = sign_in_change(&previous, &current, app) {
                if sign_in == BrowserSignInState::Finishing {
                    self.webkit_sign_in_finished();
                }
                self.publish_sign_in(sign_in);
            }
            self.publish_sign_in_host(&mut shown_host, current.sign_in_host(app));
            previous = current;
            if state.changed().await.is_err() {
                return;
            }
        }
    }

    fn webkit_sign_in_finished(&self) {
        if self.guest_sign_in_tenant().is_some()
            && let Ok(mut slot) = self.0.guest_signed_in_at.lock()
        {
            *slot = Some(std::time::Instant::now());
        }
        self.set_guest_sign_in_tenant(None);
        self.set_guest_sign_in_since(None);
        self.set_login_launch(LoginLaunch::Idle);
        self.trigger_live_retry();
    }

    /// Opens the guest org's Teams in the view, which shows its sign-in (e.g. MFA) in the window:
    /// as with Chrome, a limited number of times per run. `false` when used up.
    pub(super) fn webkit_guest_sign_in(
        &self,
        webkit: &Arc<WebKitTransport>,
        tenant_id: &str,
    ) -> bool {
        let Some(url) = browser::tenant_start_url(tenant_id) else {
            return false;
        };
        if webkit.state().borrow().window_visible {
            return true;
        }
        let renew = self
            .0
            .guest_signed_in_at
            .lock()
            .ok()
            .is_some_and(|mut slot| {
                slot.take_if(|signed_in| signed_in.elapsed() >= GUEST_RENEW_GAP)
                    .is_some()
            });
        let tries = &self.0.guest_sign_in_tries;
        if renew {
            tries.store(0, Ordering::SeqCst);
        }
        let tried = tries.load(Ordering::SeqCst);
        if tried >= GUEST_SIGN_IN_MAX_TRIES {
            return false;
        }
        tries.store(tried + 1, Ordering::SeqCst);
        let since = unix_millis();
        self.set_guest_sign_in_tenant(Some(tenant_id.to_owned()));
        self.set_guest_sign_in_since(Some(since));
        webkit.sign_in_at(url);
        app_base::runtime::handle().spawn(self.clone().finish_quiet_guest_sign_in(
            webkit.clone(),
            tenant_id.to_owned(),
            since,
        ));
        true
    }

    /// A guest org whose Teams signs in by itself never shows the window, so no window closes
    /// on Teams to finish the sign-in. It finishes once the page holds a token the refused
    /// guest call can use, the test the Chrome window uses, and a later one may renew it.
    async fn finish_quiet_guest_sign_in(
        self,
        webkit: Arc<WebKitTransport>,
        tenant: String,
        since_ms: u64,
    ) {
        let Some(expression) = browser::guest_sign_in_expression(&tenant, since_ms) else {
            return;
        };
        let deadline = Instant::now() + QUIET_GUEST_SIGN_IN_WAIT;
        while Instant::now() < deadline {
            tokio::time::sleep(GUEST_TOKEN_POLL).await;
            let same_sign_in = self.guest_sign_in_tenant().as_deref() == Some(tenant.as_str())
                && self.guest_sign_in_since_ms() == since_ms;
            if !same_sign_in {
                return;
            }
            if webkit.state().borrow().window_visible {
                continue;
            }
            if guest_token_ready(&webkit, &expression).await {
                app_base::diagnostics::record("sign-in view: guest org signed in by itself");
                self.webkit_sign_in_finished();
                return;
            }
        }
    }
}

/// Whether the Teams page holds the guest token `expression` looks for. No page of the app,
/// e.g. a sign-in page, is not ready.
async fn guest_token_ready(webkit: &WebKitTransport, expression: &str) -> bool {
    use session::Transport;
    let Ok(Some((tab, _))) = webkit.open(App::Teams, false).await else {
        return false;
    };
    tab.evaluate_within(expression, GUEST_TOKEN_CHECK_WAIT)
        .await
        .is_ok_and(|value| browser::guest_sign_in_ready(&value))
}

fn primary_app(context: TeamsContext) -> App {
    match context {
        TeamsContext::Work => App::Teams,
        TeamsContext::Personal => App::Personal,
    }
}

/// The view's links out of the sign-in are web pages only (`webkit::Rules`), which `open`
/// hands to the default browser.
fn open_in_default_browser(url: &str) {
    if let Err(error) = std::process::Command::new("/usr/bin/open").arg(url).spawn() {
        app_base::diagnostics::record(format!("sign-in window: cannot open a link: {error}"));
    }
}

/// What the splash and banner show when the view's state changes: the window open is a sign-in
/// awaited; closing on Teams finishes it, closing anywhere else leaves the sign-in to the
/// banner's button.
fn sign_in_change(
    previous: &HostState,
    current: &HostState,
    app: App,
) -> Option<BrowserSignInState> {
    if !current.ready {
        return current
            .failure
            .as_ref()
            .filter(|reason| previous.failure.as_ref() != Some(*reason))
            .map(|reason| BrowserSignInState::Failed(reason.clone()));
    }
    match (previous.window_visible, current.window_visible) {
        (false, true) => Some(BrowserSignInState::AwaitingSignIn),
        (true, false) => {
            let on_teams = current
                .urls
                .get(&app)
                .is_some_and(|url| app.is_app_url(url));
            Some(if on_teams {
                BrowserSignInState::Finishing
            } else {
                BrowserSignInState::Idle
            })
        }
        (false, false) if !previous.ready => Some(BrowserSignInState::Idle),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(ready: bool, visible: bool, url: &str) -> HostState {
        HostState {
            ready,
            failure: None,
            urls: [(App::Teams, url.to_owned())].into_iter().collect(),
            window_visible: visible,
        }
    }

    const TEAMS: &str = "https://teams.cloud.microsoft/";
    const LOGIN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";

    #[test]
    fn a_view_that_starts_without_a_sign_in_leaves_the_splash_alone() {
        let starting = HostState::default();
        assert_eq!(
            sign_in_change(&starting, &state(true, false, TEAMS), App::Teams),
            Some(BrowserSignInState::Idle)
        );
        assert_eq!(
            sign_in_change(
                &state(true, false, TEAMS),
                &state(true, false, LOGIN),
                App::Teams
            ),
            None
        );
    }

    #[test]
    fn the_window_open_awaits_the_sign_in_and_closing_on_teams_finishes_it() {
        let shown = state(true, true, LOGIN);
        assert_eq!(
            sign_in_change(&state(true, false, LOGIN), &shown, App::Teams),
            Some(BrowserSignInState::AwaitingSignIn)
        );
        assert_eq!(
            sign_in_change(&shown, &state(true, false, TEAMS), App::Teams),
            Some(BrowserSignInState::Finishing)
        );
        assert_eq!(
            sign_in_change(&shown, &state(true, false, LOGIN), App::Teams),
            Some(BrowserSignInState::Idle)
        );
    }

    #[test]
    fn a_view_that_cannot_start_fails_once() {
        let failed = HostState {
            failure: Some("no data store".into()),
            ..HostState::default()
        };
        assert_eq!(
            sign_in_change(&HostState::default(), &failed, App::Teams),
            Some(BrowserSignInState::Failed("no data store".into()))
        );
        assert_eq!(sign_in_change(&failed, &failed, App::Teams), None);
    }
}
