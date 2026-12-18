//! Which pages of the view are its app, its park page and its start page: Teams in the app, a
//! page served from the loopback interface in the live test. Pure, so it is tested everywhere.

use session::{App, MCAS_SUFFIX};
use url::Url;

use crate::policy;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Pages {
    #[default]
    Teams,
    /// Every page of this origin (`http://127.0.0.1:<port>`) is the app, `/app` its start page
    /// and `/robots.txt` its park page; any other web page is a sign-in. Only for tests against
    /// a local server.
    Local(String),
}

impl Pages {
    pub(crate) fn is_app_url(&self, app: App, url: &str) -> bool {
        match self {
            Pages::Teams => app.is_app_url(url),
            Pages::Local(origin) => origin_of(url).as_deref() == Some(origin.as_str()),
        }
    }

    pub(crate) fn is_park_url(&self, app: App, url: &str) -> bool {
        match self {
            Pages::Teams => app.is_park_url(url),
            Pages::Local(origin) => url == format!("{origin}/robots.txt"),
        }
    }

    pub(crate) fn is_running_app(&self, app: App, url: &str) -> bool {
        self.is_app_url(app, url) && !self.is_park_url(app, url)
    }

    /// The view only ever loads its app; any other web page in it is part of a sign-in,
    /// Microsoft's or that of the identity provider the tenant federates to.
    pub(crate) fn is_sign_in_page(&self, app: App, url: &str) -> bool {
        Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "https" | "http"))
            && !self.is_app_url(app, url)
    }

    pub(crate) fn start_url(&self, app: App, mcas: bool, login_hint: Option<&str>) -> String {
        match self {
            Pages::Teams => policy::start_url(app, mcas, login_hint),
            Pages::Local(origin) => format!("{origin}/app"),
        }
    }

    pub(crate) fn park_url(&self, app: App, mcas: bool) -> String {
        match self {
            Pages::Teams => app.park_url(mcas).to_owned(),
            Pages::Local(origin) => format!("{origin}/robots.txt"),
        }
    }

    /// The origins of the app's main frame, directly or through the MCAS proxy: an evaluation
    /// anywhere else fails as if there were no app tab.
    pub(crate) fn app_origins(&self, app: App) -> Vec<String> {
        match self {
            Pages::Teams => app
                .origins()
                .iter()
                .flat_map(|origin| [(*origin).to_owned(), format!("{origin}{MCAS_SUFFIX}")])
                .collect(),
            Pages::Local(origin) => vec![origin.clone()],
        }
    }

    /// Whether a binding call from a main frame of `origin` reaches the session: only the app's
    /// own origin over HTTPS on its default port, as `WKSecurityOrigin` reports it.
    pub(crate) fn trusted_binding_origin(&self, app: App, origin: &str) -> bool {
        match self {
            Pages::Teams => {
                Url::parse(origin).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.port().is_none()
                        && url.path() == "/"
                        && origin.trim_end_matches('/') == url.origin().ascii_serialization()
                }) && app.is_app_url(origin)
            }
            Pages::Local(local) => origin == local,
        }
    }
}

fn origin_of(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::origin_url;

    #[test]
    fn bindings_answer_only_the_apps_own_https_origin() {
        let teams = Pages::Teams;
        for host in [
            "teams.cloud.microsoft",
            "teams.microsoft.com",
            "teams.cloud.microsoft.mcas.ms",
        ] {
            assert!(
                teams.trusted_binding_origin(App::Teams, &origin_url("https", host, 0)),
                "{host}"
            );
        }
        for origin in [
            origin_url("https", "teams.cloud.microsoft", 8443),
            origin_url("http", "teams.cloud.microsoft", 0),
            origin_url("https", "teams.cloud.microsoft.evil.example", 0),
            origin_url("https", "login.microsoftonline.com", 0),
            origin_url("https", "teams.live.com", 0),
            origin_url("https", "", 0),
            origin_url("file", "", 0),
        ] {
            assert!(
                !teams.trusted_binding_origin(App::Teams, &origin),
                "{origin}"
            );
        }
        assert!(teams.trusted_binding_origin(App::Personal, "https://teams.live.com"));
        assert!(!teams.trusted_binding_origin(App::Personal, "https://teams.cloud.microsoft"));
    }

    #[test]
    fn evaluations_run_only_on_the_apps_origins() {
        assert_eq!(
            Pages::Teams.app_origins(App::Teams),
            [
                "https://teams.cloud.microsoft",
                "https://teams.cloud.microsoft.mcas.ms",
                "https://teams.microsoft.com",
                "https://teams.microsoft.com.mcas.ms",
            ]
        );
        assert_eq!(
            Pages::Teams.app_origins(App::Personal),
            ["https://teams.live.com", "https://teams.live.com.mcas.ms"]
        );
    }

    #[test]
    fn a_local_test_origin_stands_in_for_teams() {
        let local = Pages::Local("http://127.0.0.1:9".into());
        assert!(local.is_running_app(App::Teams, "http://127.0.0.1:9/app"));
        assert!(local.is_park_url(App::Teams, "http://127.0.0.1:9/robots.txt"));
        assert!(!local.is_running_app(App::Teams, "http://127.0.0.1:9/robots.txt"));
        assert!(local.is_sign_in_page(App::Teams, "http://localhost:9/login"));
        assert!(!local.is_sign_in_page(App::Teams, "about:blank"));
        assert_eq!(
            local.start_url(App::Teams, false, Some("a@b.example")),
            "http://127.0.0.1:9/app"
        );
        assert!(local.trusted_binding_origin(App::Teams, "http://127.0.0.1:9"));
        assert!(!local.trusted_binding_origin(App::Teams, "http://localhost:9"));
    }
}
