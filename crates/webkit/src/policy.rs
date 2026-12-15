//! What the built-in view may load, which pages may call a binding, and how it presents itself.
//! Pure, so it is tested on every platform.

use session::App;
use session::trusted_url::{MICROSOFT_HOSTS, is_trusted_https_url};
use url::Url;
use uuid::Uuid;

/// Namespace of the data store identifiers; the name inside it is the account's store name.
const DATA_STORE_NAMESPACE: Uuid = Uuid::from_u128(0x6f1d_4c2e_9a7b_4e0f_b3d8_52c1_7e90_a4b6);
/// The Safari version reported when the installed Safari cannot be read.
const FALLBACK_SAFARI_VERSION: &str = "26.0";
/// Safari's WebKit build token: frozen in every Safari user agent since Safari 11.
const SAFARI_BUILD: &str = "605.1.15";

/// The fixed identifier of an account's persistent `WKWebsiteDataStore`: the same on every start,
/// different for every account and context, and never Safari's default store.
pub fn data_store_id(store_name: &str) -> Uuid {
    Uuid::new_v5(&DATA_STORE_NAMESPACE, store_name.as_bytes())
}

/// What WebKit appends to its own user agent, so the view reads as the desktop Safari of this
/// Mac: Teams web supports Safari and calls a bare WebKit view an unsupported browser.
pub fn safari_application_name(installed_version: Option<&str>) -> String {
    let version = installed_version
        .map(str::trim)
        .filter(|version| {
            !version.is_empty()
                && version
                    .chars()
                    .all(|character| character.is_ascii_digit() || character == '.')
        })
        .unwrap_or(FALLBACK_SAFARI_VERSION);
    format!("Version/{version} Safari/{SAFARI_BUILD}")
}

/// The app's start page, naming the account to sign in when it is known: Teams passes
/// `login_hint` on to Microsoft's sign-in, which then skips asking for the user name.
pub(crate) fn start_url(app: App, mcas: bool, login_hint: Option<&str>) -> String {
    let start = app.start_url(mcas);
    let hint = login_hint.map(str::trim).filter(|hint| hint.contains('@'));
    match (hint, Url::parse(start)) {
        (Some(hint), Ok(mut url)) => {
            url.query_pairs_mut().append_pair("login_hint", hint);
            url.into()
        }
        _ => start.to_owned(),
    }
}

/// Which pages may load in the view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rules {
    /// Plain HTTP to 127.0.0.1 or localhost: only for tests against a local page.
    pub allow_loopback_http: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Navigation {
    Allow,
    Cancel,
    /// Leaves the sign-in: the user's default browser opens it, the view stays where it is.
    OpenExternally(String),
}

/// A navigation of the view or one of its frames. Federated sign-in may pass through any HTTPS
/// identity provider in the same window, so HTTPS stays allowed; a link the user clicks to a
/// host outside Microsoft opens in the default browser instead. Files and app schemes never load.
pub(crate) fn navigation(
    url: &str,
    main_frame: bool,
    link_click: bool,
    rules: Rules,
) -> Navigation {
    let Ok(parsed) = Url::parse(url) else {
        return Navigation::Cancel;
    };
    match parsed.scheme() {
        "https" => {
            if main_frame && link_click && !is_microsoft(url) {
                Navigation::OpenExternally(parsed.to_string())
            } else {
                Navigation::Allow
            }
        }
        "http" if rules.allow_loopback_http && is_loopback(&parsed) => Navigation::Allow,
        "http" if main_frame && link_click => Navigation::OpenExternally(parsed.to_string()),
        "about" if url == "about:blank" || url == "about:srcdoc" => Navigation::Allow,
        "blob" | "data" if !main_frame => Navigation::Allow,
        _ => Navigation::Cancel,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Popup {
    /// Opens in a small window of its own, sharing the view's session: Microsoft sign-in popups.
    Embed,
    OpenExternally(String),
    Refuse,
}

/// A `window.open` or `target=_blank` of the view. A sign-in popup may start blank and navigate
/// afterwards; its later navigations go through [`navigation`] like the view's own.
pub(crate) fn popup(url: &str, rules: Rules) -> Popup {
    if url.is_empty() || url == "about:blank" {
        return Popup::Embed;
    }
    let Ok(parsed) = Url::parse(url) else {
        return Popup::Refuse;
    };
    match parsed.scheme() {
        "https" if is_microsoft(url) => Popup::Embed,
        "http" if rules.allow_loopback_http && is_loopback(&parsed) => Popup::Embed,
        "https" | "http" => Popup::OpenExternally(parsed.to_string()),
        _ => Popup::Refuse,
    }
}

fn is_microsoft(url: &str) -> bool {
    is_trusted_https_url(url, &MICROSOFT_HOSTS)
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

/// The origin of a frame as a URL, from the parts `WKSecurityOrigin` reports. Port 0 is the
/// scheme's default port.
pub(crate) fn origin_url(protocol: &str, host: &str, port: i64) -> String {
    match port {
        0 => format!("{protocol}://{host}"),
        port => format!("{protocol}://{host}:{port}"),
    }
}

/// Whether a binding call from a main frame of `origin` reaches the session: only Microsoft pages
/// over plain HTTPS, by the same host rules that decide where tokens may go.
pub fn trusted_binding_origin(origin: &str) -> bool {
    is_microsoft(origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRODUCTION: Rules = Rules {
        allow_loopback_http: false,
    };
    const LOCAL_TEST: Rules = Rules {
        allow_loopback_http: true,
    };

    #[test]
    fn every_account_and_context_has_its_own_fixed_store() {
        let work = data_store_id("rusty-teams-webkit");
        assert_eq!(work, data_store_id("rusty-teams-webkit"));
        assert_ne!(work, data_store_id("rusty-teams-webkit-personal"));
        assert_ne!(work, data_store_id("rusty-teams-webkit-second"));
        assert!(!work.is_nil());
        assert_eq!(work.get_version_num(), 5);
    }

    #[test]
    fn the_user_agent_names_the_installed_safari() {
        assert_eq!(
            safari_application_name(Some("26.2\n")),
            "Version/26.2 Safari/605.1.15"
        );
        assert_eq!(
            safari_application_name(None),
            "Version/26.0 Safari/605.1.15"
        );
        assert_eq!(
            safari_application_name(Some("26.2 (beta)")),
            "Version/26.0 Safari/605.1.15"
        );
    }

    #[test]
    fn the_start_page_names_a_known_user() {
        assert_eq!(
            start_url(App::Teams, false, Some(" ada@contoso.example ")),
            "https://teams.cloud.microsoft/?login_hint=ada%40contoso.example"
        );
        assert_eq!(
            start_url(App::Teams, true, None),
            "https://teams.cloud.microsoft.mcas.ms/"
        );
        assert_eq!(
            start_url(App::Personal, false, Some("not an address")),
            "https://teams.live.com/"
        );
    }

    #[test]
    fn sign_in_may_pass_through_any_https_provider() {
        for url in [
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://adfs.contoso.example/adfs/ls/",
            "https://teams.cloud.microsoft/robots.txt",
        ] {
            assert_eq!(navigation(url, true, false, PRODUCTION), Navigation::Allow);
        }
    }

    #[test]
    fn a_clicked_link_out_of_microsoft_opens_in_the_default_browser() {
        assert_eq!(
            navigation("https://contoso.example/help", true, true, PRODUCTION),
            Navigation::OpenExternally("https://contoso.example/help".into())
        );
        assert_eq!(
            navigation(
                "https://go.microsoft.com/fwlink/?linkid=1",
                true,
                true,
                PRODUCTION
            ),
            Navigation::Allow
        );
        assert_eq!(
            navigation("https://contoso.example/frame", false, true, PRODUCTION),
            Navigation::Allow
        );
    }

    #[test]
    fn files_app_schemes_and_plain_http_never_load() {
        for url in [
            "file:///etc/passwd",
            "msteams:/l/chat/0/0",
            "ms-outlook://x",
            "javascript:alert(1)",
            "http://teams.cloud.microsoft/",
            "data:text/html,<script>1</script>",
            "blob:https://teams.cloud.microsoft/1",
            "about:config",
            "not a url",
        ] {
            assert_eq!(
                navigation(url, true, false, PRODUCTION),
                Navigation::Cancel,
                "{url}"
            );
        }
        assert_eq!(
            navigation("http://127.0.0.1:8080/", true, false, PRODUCTION),
            Navigation::Cancel
        );
        assert_eq!(
            navigation("http://127.0.0.1:8080/", true, false, LOCAL_TEST),
            Navigation::Allow
        );
    }

    #[test]
    fn frames_may_use_blob_and_data_documents() {
        for url in [
            "blob:https://teams.cloud.microsoft/1",
            "data:text/html,x",
            "about:srcdoc",
        ] {
            assert_eq!(
                navigation(url, false, false, PRODUCTION),
                Navigation::Allow,
                "{url}"
            );
        }
        assert_eq!(
            navigation("file:///tmp/x", false, false, PRODUCTION),
            Navigation::Cancel
        );
    }

    #[test]
    fn only_microsoft_or_blank_popups_stay_in_the_app() {
        assert_eq!(popup("", PRODUCTION), Popup::Embed);
        assert_eq!(popup("about:blank", PRODUCTION), Popup::Embed);
        assert_eq!(
            popup(
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?x=1",
                PRODUCTION
            ),
            Popup::Embed
        );
        assert_eq!(
            popup("https://www.example.com/terms", PRODUCTION),
            Popup::OpenExternally("https://www.example.com/terms".into())
        );
        assert_eq!(
            popup(
                "https://login.microsoftonline.com.evil.example/",
                PRODUCTION
            ),
            Popup::OpenExternally("https://login.microsoftonline.com.evil.example/".into())
        );
        assert_eq!(popup("file:///etc/passwd", PRODUCTION), Popup::Refuse);
        assert_eq!(popup("msteams:/l/chat/0/0", PRODUCTION), Popup::Refuse);
    }

    #[test]
    fn bindings_answer_only_microsoft_https_origins() {
        assert!(trusted_binding_origin(&origin_url(
            "https",
            "teams.cloud.microsoft",
            0
        )));
        assert!(trusted_binding_origin(&origin_url(
            "https",
            "teams.cloud.microsoft.mcas.ms",
            0
        )));
        for origin in [
            origin_url("https", "teams.cloud.microsoft", 8443),
            origin_url("http", "teams.cloud.microsoft", 0),
            origin_url("https", "teams.cloud.microsoft.evil.example", 0),
            origin_url("https", "", 0),
            origin_url("file", "", 0),
        ] {
            assert!(!trusted_binding_origin(&origin), "{origin}");
        }
    }
}
