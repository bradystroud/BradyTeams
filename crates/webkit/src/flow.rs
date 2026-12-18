//! What the built-in view does when its pages move, the session asks for something or a timer
//! fires: when the sign-in window shows and hides, when the page reloads, parks or waits for its
//! first page. Pure, so it is tested on every platform; the host carries out the actions.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use session::{App, is_mcas_url};

use crate::pages::Pages;
use crate::park::{ParkDecision, ParkGate};

/// A sign-in page that only flashes past during single sign-on never shows the window.
pub(crate) const LOGIN_SHOW_DELAY: Duration = Duration::from_secs(4);
/// A page that committed this recently is still loading or finishing a sign-in, with MSAL
/// storing its tokens: a wake leaves it alone instead of reloading it under MSAL.
pub(crate) const SETTLE_TIME: Duration = Duration::from_secs(15);
/// How long a start page that could not load waits before the next try.
pub(crate) const START_RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    /// The app's start page, through the MCAS proxy or not.
    Start {
        mcas: bool,
    },
    /// A guest org's Teams.
    Guest(String),
    Park {
        mcas: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Show(App),
    /// Hides the window and closes the sign-in popups.
    Hide,
    /// Calls [`Flow::show_due`] after [`LOGIN_SHOW_DELAY`].
    ShowLater {
        app: App,
        generation: u64,
    },
    Load(App, Destination),
    Reload(App),
    /// Calls [`Flow::park_due`] after `delay`.
    ParkLater {
        app: App,
        generation: u64,
        delay: Duration,
    },
    ClosePopups,
    /// The first page committed: the evaluations that waited for it run.
    RunWaiting(App),
    /// The first page did not load: the evaluations that waited for it fail.
    FailWaiting(App),
    /// Calls [`Flow::start_retry_due`] after [`START_RETRY_DELAY`].
    RetryStartLater(App),
    /// The app runs behind the MCAS proxy (`true`) or on its own host (`false`): later starts,
    /// in this run and the next, go there.
    RememberMcas(bool),
    /// The session is online, so the view holds a session whose token works: it may replace a
    /// saved one, and is saved now. No page sequence proves that: a sign-in page that returns
    /// to the app with an error looks like one that signed in.
    SaveSession,
}

pub(crate) struct Flow {
    pages: Pages,
    primary: Option<App>,
    /// Off in tests that must not put a window on screen.
    can_show: bool,
    /// How long a loaded app runs before it moves to its park page; `None` never parks.
    park_delay: Option<Duration>,
    visible: bool,
    /// Like a closed sign-in browser, a window the user closed opens again only when asked
    /// to, or once the session was online again.
    closed_by_user: bool,
    /// The next sign-in page shows at once, not after [`LOGIN_SHOW_DELAY`].
    show_on_login: bool,
    /// A sign-in page loaded: back on the app, the window may hide.
    login_seen: bool,
    /// The guest org's Teams, which a wake keeps instead of the home org's until the page is
    /// back from that sign-in.
    guest_start: Option<String>,
    login_generation: u64,
    park_generations: HashMap<App, u64>,
    /// Apps whose first page has not committed: the view still holds an empty document, where
    /// the page's storage is out of reach.
    before_first_page: HashSet<App>,
    retry_pending: HashSet<App>,
    committed_at: HashMap<App, Instant>,
    gate: ParkGate,
    /// The app ran behind the MCAS proxy, where a proxied tenant's MSAL cache lives: a start
    /// from anywhere but an app page goes there too.
    behind_mcas: bool,
}

impl Flow {
    pub(crate) fn new(
        pages: Pages,
        apps: &[App],
        loads_start_pages: bool,
        can_show: bool,
        park_delay: Option<Duration>,
    ) -> Self {
        Flow {
            pages,
            primary: apps.first().copied(),
            can_show,
            park_delay,
            visible: false,
            closed_by_user: false,
            show_on_login: false,
            login_seen: false,
            guest_start: None,
            login_generation: 0,
            park_generations: HashMap::new(),
            before_first_page: if loads_start_pages {
                apps.iter().copied().collect()
            } else {
                HashSet::new()
            },
            retry_pending: HashSet::new(),
            committed_at: HashMap::new(),
            gate: ParkGate::default(),
            behind_mcas: false,
        }
    }

    /// Starts behind the MCAS proxy, as the last run of this store ended.
    pub(crate) fn behind_mcas(mut self, behind: bool) -> Self {
        self.behind_mcas = behind;
        self
    }

    #[cfg(test)]
    pub(crate) fn visible(&self) -> bool {
        self.visible
    }

    pub(crate) fn gate(&mut self) -> &mut ParkGate {
        &mut self.gate
    }

    pub(crate) fn primary(&self) -> Option<App> {
        self.primary
    }

    /// Whether an evaluation for `app` waits for its first page.
    pub(crate) fn waits_for_first_page(&self, app: App) -> bool {
        self.before_first_page.contains(&app)
    }

    /// Where `app` starts again on the origin of `like`: the guest org while its sign-in runs.
    pub(crate) fn start(&self, app: App, like: &str) -> Destination {
        match &self.guest_start {
            Some(guest) if Some(app) == self.primary => Destination::Guest(guest.clone()),
            _ if self.pages.is_app_url(app, like) => Destination::Start {
                mcas: is_mcas_url(like),
            },
            _ => Destination::Start {
                mcas: self.behind_mcas,
            },
        }
    }

    /// A main-frame document of `app` committed.
    pub(crate) fn commit(&mut self, app: App, url: &str, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        self.gate.page_changed(app);
        self.committed_at.insert(app, now);
        if self.before_first_page.remove(&app) {
            actions.push(Action::RunWaiting(app));
        }
        if self.pages.is_sign_in_page(app, url) {
            self.login_seen = true;
            if std::mem::take(&mut self.show_on_login) && !self.closed_by_user {
                actions.extend(self.show(app, url));
            } else {
                actions.push(self.show_later(app));
            }
        } else if self.pages.is_app_url(app, url) {
            if is_mcas_url(url) && !std::mem::replace(&mut self.behind_mcas, true) {
                actions.push(Action::RememberMcas(true));
            }
            let back_from_sign_in = std::mem::take(&mut self.login_seen);
            if back_from_sign_in || !self.is_guest_start(app, url) {
                self.show_on_login = false;
                if Some(app) == self.primary {
                    self.guest_start = None;
                }
            }
            if back_from_sign_in {
                actions.push(self.hide());
            }
        }
        actions
    }

    /// A main-frame document of `app` finished loading.
    pub(crate) fn finish(&mut self, app: App, url: &str) -> Vec<Action> {
        if !self.pages.is_running_app(app, url) {
            return Vec::new();
        }
        self.park_later(app).into_iter().collect()
    }

    /// A main-frame load of `app` failed, not by a cancellation.
    pub(crate) fn load_failed(&mut self, app: App) -> Vec<Action> {
        if !self.before_first_page.contains(&app) {
            return Vec::new();
        }
        let mut actions = vec![Action::FailWaiting(app)];
        if self.retry_pending.insert(app) {
            actions.push(Action::RetryStartLater(app));
        }
        actions
    }

    pub(crate) fn start_retry_due(&mut self, app: App) -> Vec<Action> {
        self.retry_pending.remove(&app);
        if !self.before_first_page.contains(&app) {
            return Vec::new();
        }
        vec![Action::Load(app, self.start(app, ""))]
    }

    /// The page process of `app` ended; `url` is the view's last URL.
    pub(crate) fn process_ended(&mut self, app: App, url: &str) -> Vec<Action> {
        self.gate.page_changed(app);
        let committed = url::Url::parse(url).is_ok_and(|url| url.scheme() != "about");
        if self.before_first_page.contains(&app) || !committed {
            return vec![Action::Load(app, self.start(app, url))];
        }
        vec![Action::Reload(app)]
    }

    pub(crate) fn show_due(&mut self, app: App, generation: u64, url: &str) -> Vec<Action> {
        if generation != self.login_generation
            || !self.pages.is_sign_in_page(app, url)
            || self.visible
            || self.closed_by_user
        {
            return Vec::new();
        }
        self.show(app, url).into_iter().collect()
    }

    pub(crate) fn park_due(&mut self, app: App, generation: u64, url: &str) -> Vec<Action> {
        if self.park_generations.get(&app) != Some(&generation)
            || !self.pages.is_running_app(app, url)
        {
            return Vec::new();
        }
        if self.visible {
            return self.park_later(app).into_iter().collect();
        }
        match self.gate.decide(app) {
            ParkDecision::Park => {
                let mut actions = vec![
                    Action::ClosePopups,
                    Action::Load(
                        app,
                        Destination::Park {
                            mcas: is_mcas_url(url),
                        },
                    ),
                ];
                // The app ran here until its park: on its own host, it needs no proxy.
                if !is_mcas_url(url) && std::mem::take(&mut self.behind_mcas) {
                    actions.push(Action::RememberMcas(false));
                }
                actions
            }
            ParkDecision::Wait => self.park_later(app).into_iter().collect(),
        }
    }

    /// The session needs a working app page: reload or load the app, unless a sign-in is under
    /// way or the page only just loaded. `loading` is the view loading a page right now.
    pub(crate) fn wake(&mut self, app: App, url: &str, loading: bool, now: Instant) -> Vec<Action> {
        if self.pages.is_sign_in_page(app, url) {
            if self.visible || self.closed_by_user {
                return Vec::new();
            }
            return vec![self.show_later(app)];
        }
        if self.before_first_page.contains(&app) {
            // A first load that was cancelled (a -999 or a policy change) is not retried by
            // anything else.
            return if loading {
                Vec::new()
            } else {
                vec![Action::Load(app, self.start(app, url))]
            };
        }
        if self.pages.is_running_app(app, url) {
            let settling = self
                .committed_at
                .get(&app)
                .is_some_and(|at| now.saturating_duration_since(*at) < SETTLE_TIME);
            return if settling {
                Vec::new()
            } else {
                vec![Action::Reload(app)]
            };
        }
        vec![Action::Load(app, self.start(app, url))]
    }

    /// `force` is the user asking for the window; without it a closed window stays closed and a
    /// sign-in page shows only once it stays longer than single sign-on takes. `url` is the
    /// first app's.
    pub(crate) fn show_sign_in(&mut self, force: bool, url: &str) -> Vec<Action> {
        let Some(app) = self.primary else {
            return Vec::new();
        };
        if force {
            self.closed_by_user = false;
        } else if self.closed_by_user {
            return Vec::new();
        }
        if self.pages.is_sign_in_page(app, url) {
            return if force {
                self.show(app, url).into_iter().collect()
            } else {
                vec![self.show_later(app)]
            };
        }
        if !force {
            return Vec::new();
        }
        let mut actions: Vec<Action> = self.show(app, url).into_iter().collect();
        if !self.pages.is_running_app(app, url) {
            actions.push(Action::Load(app, self.start(app, url)));
        }
        actions
    }

    /// Opens a guest org's Teams in the first app, showing its sign-in at once.
    pub(crate) fn sign_in_at(&mut self, url: &str) -> Vec<Action> {
        let Some(app) = self.primary else {
            return Vec::new();
        };
        self.closed_by_user = false;
        self.show_on_login = true;
        self.guest_start = Some(url.to_owned());
        vec![Action::Load(app, Destination::Guest(url.to_owned()))]
    }

    /// The session is online: the window may open by itself again, and hides unless it shows a
    /// sign-in still going on, e.g. a guest org's. `url` is the first app's.
    pub(crate) fn signed_in(&mut self, url: &str) -> Vec<Action> {
        self.closed_by_user = false;
        match self.primary {
            Some(app) if self.pages.is_sign_in_page(app, url) => vec![Action::SaveSession],
            _ => vec![Action::SaveSession, self.hide()],
        }
    }

    pub(crate) fn closed_by_user(&mut self) -> Vec<Action> {
        self.closed_by_user = true;
        vec![self.hide()]
    }

    fn show(&mut self, app: App, url: &str) -> Option<Action> {
        if !self.can_show {
            return None;
        }
        if !self.visible {
            self.visible = true;
            self.login_seen = self.pages.is_sign_in_page(app, url);
        }
        Some(Action::Show(app))
    }

    fn hide(&mut self) -> Action {
        self.visible = false;
        self.login_seen = false;
        self.show_on_login = false;
        Action::Hide
    }

    fn show_later(&mut self, app: App) -> Action {
        self.login_generation += 1;
        Action::ShowLater {
            app,
            generation: self.login_generation,
        }
    }

    fn park_later(&mut self, app: App) -> Option<Action> {
        let delay = self.park_delay?;
        let generation = self.park_generations.entry(app).or_default();
        *generation += 1;
        Some(Action::ParkLater {
            app,
            generation: *generation,
            delay,
        })
    }

    fn is_guest_start(&self, app: App, url: &str) -> bool {
        Some(app) == self.primary
            && self
                .guest_start
                .as_deref()
                .is_some_and(|guest| url::Url::parse(guest).ok() == url::Url::parse(url).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEAMS: &str = "https://teams.cloud.microsoft/v2/";
    const PARK: &str = "https://teams.cloud.microsoft/robots.txt";
    const LOGIN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
    const GUEST: &str = "https://teams.cloud.microsoft/?tenantId=guest";
    const PARK_DELAY: Duration = Duration::from_secs(60);

    fn flow() -> Flow {
        Flow::new(Pages::Teams, &App::ALL, true, true, Some(PARK_DELAY))
    }

    /// A flow whose first page is on Teams.
    fn running(now: Instant) -> Flow {
        let mut flow = flow();
        flow.commit(App::Teams, TEAMS, now);
        flow
    }

    fn shown_later(actions: &[Action]) -> Option<u64> {
        actions.iter().find_map(|action| match action {
            Action::ShowLater { generation, .. } => Some(*generation),
            _ => None,
        })
    }

    fn park_generation(actions: &[Action]) -> Option<u64> {
        actions.iter().find_map(|action| match action {
            Action::ParkLater { generation, .. } => Some(*generation),
            _ => None,
        })
    }

    #[test]
    fn evaluations_wait_for_the_first_page_and_run_when_it_commits() {
        let mut flow = flow();
        assert!(flow.waits_for_first_page(App::Teams));
        let actions = flow.commit(App::Teams, TEAMS, Instant::now());
        assert_eq!(actions, [Action::RunWaiting(App::Teams)]);
        assert!(!flow.waits_for_first_page(App::Teams));
        assert!(
            !Flow::new(Pages::Teams, &App::ALL, false, true, None).waits_for_first_page(App::Teams)
        );
    }

    #[test]
    fn a_start_page_that_fails_answers_the_waiting_calls_and_tries_again() {
        let mut flow = flow();
        assert_eq!(
            flow.load_failed(App::Teams),
            [
                Action::FailWaiting(App::Teams),
                Action::RetryStartLater(App::Teams)
            ]
        );
        // A second failure before the retry answers the newer calls but plans no second retry.
        assert_eq!(
            flow.load_failed(App::Teams),
            [Action::FailWaiting(App::Teams)]
        );
        assert!(flow.waits_for_first_page(App::Teams));
        assert_eq!(
            flow.start_retry_due(App::Teams),
            [Action::Load(App::Teams, Destination::Start { mcas: false })]
        );
        flow.commit(App::Teams, TEAMS, Instant::now());
        assert!(flow.start_retry_due(App::Teams).is_empty());
        assert!(flow.load_failed(App::Teams).is_empty());
    }

    #[test]
    fn a_page_process_that_ended_before_a_page_loads_the_start_page() {
        let mut flow = flow();
        assert_eq!(
            flow.process_ended(App::Teams, ""),
            [Action::Load(App::Teams, Destination::Start { mcas: false })]
        );
        let mut flow = running(Instant::now());
        assert_eq!(
            flow.process_ended(App::Teams, TEAMS),
            [Action::Reload(App::Teams)]
        );
        assert_eq!(
            flow.process_ended(App::Teams, "about:blank"),
            [Action::Load(App::Teams, Destination::Start { mcas: false })]
        );
    }

    #[test]
    fn a_sign_in_page_shows_the_window_only_after_the_delay() {
        let now = Instant::now();
        let mut flow = running(now);
        let generation = shown_later(&flow.commit(App::Teams, LOGIN, now)).expect("a later show");
        assert!(!flow.visible());
        assert!(flow.show_due(App::Teams, generation - 1, LOGIN).is_empty());
        assert!(flow.show_due(App::Teams, generation, TEAMS).is_empty());
        assert_eq!(
            flow.show_due(App::Teams, generation, LOGIN),
            [Action::Show(App::Teams)]
        );
        assert!(flow.visible());
        assert_eq!(flow.commit(App::Teams, TEAMS, now), [Action::Hide]);
        assert!(!flow.visible());
    }

    #[test]
    fn a_wake_on_a_sign_in_page_waits_like_a_new_one() {
        let now = Instant::now();
        let mut flow = running(now);
        flow.commit(App::Teams, LOGIN, now);
        let actions = flow.wake(App::Teams, LOGIN, false, now);
        assert!(!actions.contains(&Action::Show(App::Teams)), "{actions:?}");
        let generation = shown_later(&actions).expect("a later show");
        assert_eq!(
            flow.show_due(App::Teams, generation, LOGIN),
            [Action::Show(App::Teams)]
        );
        assert!(flow.wake(App::Teams, LOGIN, false, now).is_empty());
    }

    #[test]
    fn a_page_that_just_committed_is_not_reloaded_by_a_wake() {
        let now = Instant::now();
        let mut flow = running(now);
        assert!(
            flow.wake(App::Teams, TEAMS, false, now + Duration::from_secs(2))
                .is_empty()
        );
        assert_eq!(
            flow.wake(App::Teams, TEAMS, false, now + SETTLE_TIME),
            [Action::Reload(App::Teams)]
        );
        assert_eq!(
            flow.wake(App::Teams, PARK, false, now + Duration::from_secs(1)),
            [Action::Load(App::Teams, Destination::Start { mcas: false })]
        );
        let mut starting = Flow::new(Pages::Teams, &App::ALL, true, true, None);
        assert!(starting.wake(App::Teams, "", true, now).is_empty());
    }

    #[test]
    fn a_wake_before_the_first_page_loads_it_when_nothing_loads() {
        // The first load was cancelled; nothing else tries again.
        let now = Instant::now();
        let mut flow = flow();
        assert_eq!(
            flow.wake(App::Teams, "", false, now),
            [Action::Load(App::Teams, Destination::Start { mcas: false })]
        );
        flow.sign_in_at(GUEST);
        assert_eq!(
            flow.wake(App::Teams, "", false, now),
            [Action::Load(App::Teams, Destination::Guest(GUEST.into()))]
        );
        assert!(flow.wake(App::Teams, "", true, now).is_empty());
    }

    #[test]
    fn a_closed_window_opens_again_only_when_asked_or_after_sign_in() {
        let now = Instant::now();
        let mut flow = running(now);
        flow.commit(App::Teams, LOGIN, now);
        assert_eq!(flow.show_sign_in(true, LOGIN), [Action::Show(App::Teams)]);
        assert_eq!(flow.closed_by_user(), [Action::Hide]);
        let generation = shown_later(&flow.commit(App::Teams, LOGIN, now)).unwrap();
        assert!(flow.show_due(App::Teams, generation, LOGIN).is_empty());
        assert!(flow.show_sign_in(false, LOGIN).is_empty());
        assert!(flow.wake(App::Teams, LOGIN, false, now).is_empty());
        assert_eq!(flow.show_sign_in(true, LOGIN), [Action::Show(App::Teams)]);
        flow.closed_by_user();
        assert_eq!(flow.signed_in(TEAMS), [Action::SaveSession, Action::Hide]);
        let generation = shown_later(&flow.commit(App::Teams, LOGIN, now)).unwrap();
        assert_eq!(
            flow.show_due(App::Teams, generation, LOGIN),
            [Action::Show(App::Teams)]
        );
    }

    #[test]
    fn only_the_session_online_saves_the_session() {
        let now = Instant::now();
        let mut flow = running(now);
        let saves = |actions: &[Action]| actions.contains(&Action::SaveSession);
        assert!(!saves(&flow.commit(App::Teams, LOGIN, now)));
        // The identity provider sends the user back to the app with an error, signed out.
        let error = "https://teams.cloud.microsoft/v2/#error=access_denied";
        assert!(!saves(&flow.commit(App::Teams, error, now)));
        assert!(!saves(&flow.finish(App::Teams, error)));
        assert!(saves(&flow.signed_in(TEAMS)));
        // Single sign-on with no sign-in page, and a session online while a sign-in shows.
        assert!(saves(&running(now).signed_in(TEAMS)));
        assert!(saves(&running(now).signed_in(LOGIN)));
    }

    #[test]
    fn asking_for_the_window_on_a_parked_page_loads_teams() {
        let mut flow = running(Instant::now());
        assert_eq!(
            flow.show_sign_in(true, PARK),
            [
                Action::Show(App::Teams),
                Action::Load(App::Teams, Destination::Start { mcas: false })
            ]
        );
        assert!(flow.show_sign_in(false, PARK).is_empty());
    }

    #[test]
    fn a_guest_sign_in_shows_at_once_and_ends_back_on_teams() {
        let now = Instant::now();
        let mut flow = running(now);
        assert_eq!(
            flow.sign_in_at(GUEST),
            [Action::Load(App::Teams, Destination::Guest(GUEST.into()))]
        );
        // The guest org's own page comes first; it keeps the guest state.
        assert!(flow.commit(App::Teams, GUEST, now).is_empty());
        assert_eq!(
            flow.start(App::Teams, TEAMS),
            Destination::Guest(GUEST.into())
        );
        assert_eq!(
            flow.commit(App::Teams, LOGIN, now),
            [Action::Show(App::Teams)]
        );
        assert_eq!(flow.commit(App::Teams, TEAMS, now), [Action::Hide]);
        assert_eq!(
            flow.start(App::Teams, TEAMS),
            Destination::Start { mcas: false }
        );
        // The next sign-in page waits again.
        assert!(shown_later(&flow.commit(App::Teams, LOGIN, now)).is_some());
    }

    #[test]
    fn the_app_on_its_own_page_ends_a_guest_sign_in_that_never_asked() {
        let now = Instant::now();
        let mut flow = running(now);
        flow.sign_in_at(GUEST);
        flow.commit(App::Teams, TEAMS, now);
        assert_eq!(
            flow.start(App::Teams, TEAMS),
            Destination::Start { mcas: false }
        );
        assert!(shown_later(&flow.commit(App::Teams, LOGIN, now)).is_some());
    }

    #[test]
    fn a_loaded_app_parks_after_the_delay() {
        let now = Instant::now();
        let mut flow = running(now);
        let actions = flow.finish(App::Teams, TEAMS);
        assert_eq!(
            actions,
            [Action::ParkLater {
                app: App::Teams,
                generation: 1,
                delay: PARK_DELAY
            }]
        );
        assert_eq!(
            flow.park_due(App::Teams, 1, TEAMS),
            [
                Action::ClosePopups,
                Action::Load(App::Teams, Destination::Park { mcas: false })
            ]
        );
        assert!(flow.finish(App::Teams, PARK).is_empty());
        assert!(
            Flow::new(Pages::Teams, &App::ALL, true, true, None)
                .finish(App::Teams, TEAMS)
                .is_empty()
        );
    }

    #[test]
    fn the_mcas_proxy_is_kept_until_the_app_ran_on_its_own_host() {
        const PROXIED: &str = "https://teams.cloud.microsoft.mcas.ms/v2/";
        let now = Instant::now();
        // A store that ran behind the proxy starts there, from anywhere but an app page.
        let behind = flow().behind_mcas(true);
        assert_eq!(
            behind.start(App::Teams, ""),
            Destination::Start { mcas: true }
        );
        assert_eq!(
            behind.start(App::Teams, LOGIN),
            Destination::Start { mcas: true }
        );
        assert_eq!(
            behind.start(App::Teams, TEAMS),
            Destination::Start { mcas: false }
        );

        let mut flow = running(now);
        assert_eq!(
            flow.start(App::Teams, LOGIN),
            Destination::Start { mcas: false }
        );
        let remember =
            |actions: Vec<Action>, behind: bool| actions.contains(&Action::RememberMcas(behind));
        assert!(remember(flow.commit(App::Teams, PROXIED, now), true));
        assert!(!remember(flow.commit(App::Teams, PROXIED, now), true));
        assert_eq!(
            flow.start(App::Teams, LOGIN),
            Destination::Start { mcas: true }
        );

        // Parked on the proxy it stays; parked on its own host, which then works, it goes.
        let generation = park_generation(&flow.finish(App::Teams, PROXIED)).unwrap();
        assert!(!remember(
            flow.park_due(App::Teams, generation, PROXIED),
            false
        ));
        flow.commit(App::Teams, TEAMS, now);
        let generation = park_generation(&flow.finish(App::Teams, TEAMS)).unwrap();
        assert!(remember(
            flow.park_due(App::Teams, generation, TEAMS),
            false
        ));
        assert_eq!(
            flow.start(App::Teams, ""),
            Destination::Start { mcas: false }
        );
    }

    #[test]
    fn a_park_while_the_window_shows_is_planned_again() {
        let now = Instant::now();
        let mut flow = running(now);
        flow.show_sign_in(true, TEAMS);
        let generation = park_generation(&flow.finish(App::Teams, TEAMS)).unwrap();
        let again =
            park_generation(&flow.park_due(App::Teams, generation, TEAMS)).expect("planned again");
        flow.signed_in(TEAMS);
        assert!(flow.park_due(App::Teams, generation, TEAMS).is_empty());
        assert!(
            flow.park_due(App::Teams, again, TEAMS)
                .contains(&Action::ClosePopups)
        );
    }

    #[test]
    fn a_new_page_forgets_the_evaluations_of_the_old_one_for_the_park() {
        let now = Instant::now();
        let mut flow = running(now);
        flow.gate().command_started(App::Teams);
        let generation = park_generation(&flow.finish(App::Teams, TEAMS)).unwrap();
        assert!(park_generation(&flow.park_due(App::Teams, generation, TEAMS)).is_some());
        flow.commit(App::Teams, TEAMS, now);
        let generation = park_generation(&flow.finish(App::Teams, TEAMS)).unwrap();
        assert!(
            flow.park_due(App::Teams, generation, TEAMS)
                .contains(&Action::ClosePopups)
        );
    }

    #[test]
    fn without_a_window_nothing_shows() {
        let now = Instant::now();
        let mut flow = Flow::new(Pages::Teams, &App::ALL, true, false, None);
        flow.commit(App::Teams, TEAMS, now);
        let generation = shown_later(&flow.commit(App::Teams, LOGIN, now)).unwrap();
        assert!(flow.show_due(App::Teams, generation, LOGIN).is_empty());
        assert!(flow.show_sign_in(true, LOGIN).is_empty());
        assert!(!flow.visible());
    }
}
