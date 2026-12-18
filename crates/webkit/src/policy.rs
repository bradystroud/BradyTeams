//! What the built-in view may load, which pages may call a binding, and how it presents itself.
//! Pure, so it is tested on every platform.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use session::App;
use session::trusted_url::{MICROSOFT_HOSTS, is_trusted_https_url};
use url::Url;
use uuid::Uuid;

/// Namespace of the data store identifiers.
const DATA_STORE_NAMESPACE: Uuid = Uuid::from_u128(0x6f1d_4c2e_9a7b_4e0f_b3d8_52c1_7e90_a4b6);
/// Links the view opens in the default browser: at most this many within [`EXTERNAL_WINDOW`],
/// and never two within [`EXTERNAL_GAP`], so a page cannot flood the desktop with windows.
const EXTERNAL_LIMIT: usize = 5;
const EXTERNAL_WINDOW: Duration = Duration::from_secs(60);
const EXTERNAL_GAP: Duration = Duration::from_secs(1);
/// The Safari version reported when the installed Safari cannot be read.
const FALLBACK_SAFARI_VERSION: &str = "26.0";
/// Safari's WebKit build token: frozen in every Safari user agent since Safari 11.
const SAFARI_BUILD: &str = "605.1.15";

/// The identifier of an account's session for one context (`work`, `personal`): the same on
/// every start, different for every account and context. It names the session's snapshot file
/// and key, and the persistent `WKWebsiteDataStore` an earlier build kept the session in. Each
/// sign-out moves the account to the next `generation`, so nothing the sign-out could not remove
/// is ever opened again. The parts are joined with NUL, which no account name holds, so no two
/// accounts share a name.
pub fn data_store_id(context: &str, account: Option<&str>, generation: u64) -> Uuid {
    let name = format!(
        "webkit\0{context}\0{}\0{generation}",
        account.unwrap_or_default()
    );
    Uuid::new_v5(&DATA_STORE_NAMESPACE, name.as_bytes())
}

/// The file, in the account's data folder, with the sealed snapshot of the session `id`
/// ([`crate::SealedFile`]).
pub fn snapshot_file(id: &Uuid) -> String {
    format!("webkit-session-{id}")
}

/// Every file the session `id` may leave in the data folder: its snapshot, and the partial file
/// of a write that did not finish.
pub fn snapshot_files(id: &Uuid) -> [String; 2] {
    let file = snapshot_file(id);
    [format!("{file}.partial"), file]
}

/// The Keychain entry, in the app's secrets service, with the key of the session `id`'s
/// snapshot.
pub fn snapshot_key_entry(id: &Uuid) -> String {
    format!("webkit-session-key.{id}")
}

/// The Keychain entry in which an earlier build kept the persistent cookies of the store `id`.
/// Start removes it with the store, and sign-out with the account; nothing writes it.
pub fn legacy_vault_entry(id: &Uuid) -> String {
    format!("webkit-cookies.{id}")
}

/// What the built-in view keeps of the sessions of `stores`, for a sign-out to remove.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionItems {
    /// Entries of the app's secrets service: the key of each snapshot, and the item an earlier
    /// build kept the store's cookies in. Without its key a snapshot cannot be opened, so
    /// removing the key shreds it.
    pub secrets: Vec<String>,
    /// The snapshot files in the data folder.
    pub files: Vec<std::path::PathBuf>,
}

/// What a sign-out removes of the sessions of `stores`, whose snapshots are in `data_dir`.
pub fn session_items(stores: &[Uuid], data_dir: &std::path::Path) -> SessionItems {
    SessionItems {
        secrets: stores
            .iter()
            .flat_map(|store| [snapshot_key_entry(store), legacy_vault_entry(store)])
            .collect(),
        files: stores
            .iter()
            .flat_map(snapshot_files)
            .map(|name| data_dir.join(name))
            .collect(),
    }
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
/// identity provider in the same window, so HTTPS stays allowed; a link click to a host outside
/// Microsoft opens in the default browser instead. WebKit reports a page's scripted `click()` as
/// a link click too, so [`ExternalOpens`] limits them. Files and app schemes never load.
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

/// A `window.open` or `target=_blank` of the view or a popup. Only a main frame on a Microsoft
/// origin (`from_microsoft`) gets a popup of its own, which may start blank and navigate
/// afterwards ([`popup_navigation`]). A link the user clicked to another web page opens in the
/// default browser; anything else is refused.
pub(crate) fn popup(url: &str, from_microsoft: bool, link_click: bool, rules: Rules) -> Popup {
    let parsed = Url::parse(url).ok();
    let web = parsed
        .as_ref()
        .is_some_and(|url| matches!(url.scheme(), "https" | "http"));
    let blank = url.is_empty() || url == "about:blank";
    if from_microsoft && (blank || is_microsoft(url) || is_local(parsed.as_ref(), rules)) {
        return Popup::Embed;
    }
    match parsed {
        Some(parsed) if web && link_click => Popup::OpenExternally(parsed.to_string()),
        _ => Popup::Refuse,
    }
}

/// A main-frame navigation inside a popup. A popup shares the view's session and its single
/// sign-on, so it only shows Microsoft pages, as the Windows embed does.
pub(crate) fn popup_navigation(url: &str, link_click: bool, rules: Rules) -> Navigation {
    let parsed = Url::parse(url).ok();
    if url == "about:blank" || is_microsoft(url) || is_local(parsed.as_ref(), rules) {
        return Navigation::Allow;
    }
    match parsed {
        Some(parsed) if link_click && matches!(parsed.scheme(), "https" | "http") => {
            Navigation::OpenExternally(parsed.to_string())
        }
        _ => Navigation::Cancel,
    }
}

/// Whether a frame of this origin may open a popup that shares the session.
pub(crate) fn is_microsoft_origin(origin: &str, rules: Rules) -> bool {
    let parsed = Url::parse(origin).ok();
    is_local(parsed.as_ref(), rules)
        || parsed.is_some_and(|url| url.port().is_none()) && is_microsoft(origin)
}

fn is_microsoft(url: &str) -> bool {
    is_trusted_https_url(url, &MICROSOFT_HOSTS)
}

fn is_local(url: Option<&Url>, rules: Rules) -> bool {
    rules.allow_loopback_http && url.is_some_and(|url| url.scheme() == "http" && is_loopback(url))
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

/// Rations the links the view hands to the default browser.
#[derive(Debug, Default)]
pub(crate) struct ExternalOpens {
    recent: VecDeque<Instant>,
}

impl ExternalOpens {
    /// Whether a link may open now; counts it when it may.
    pub(crate) fn allow(&mut self, now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|opened| now.duration_since(*opened) >= EXTERNAL_WINDOW)
        {
            self.recent.pop_front();
        }
        let too_soon = self
            .recent
            .back()
            .is_some_and(|opened| now.duration_since(*opened) < EXTERNAL_GAP);
        if too_soon || self.recent.len() >= EXTERNAL_LIMIT {
            return false;
        }
        self.recent.push_back(now);
        true
    }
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
    fn every_account_context_and_generation_has_its_own_fixed_store() {
        let work = data_store_id("work", None, 0);
        assert_eq!(work, data_store_id("work", None, 0));
        assert_ne!(work, data_store_id("personal", None, 0));
        assert_ne!(work, data_store_id("work", Some("second"), 0));
        assert_ne!(work, data_store_id("work", None, 1));
        assert!(!work.is_nil());
        assert_eq!(work.get_version_num(), 5);
    }

    #[test]
    fn an_account_named_like_a_context_has_a_store_of_its_own() {
        assert_ne!(
            data_store_id("work", Some("personal"), 0),
            data_store_id("personal", None, 0)
        );
        assert_ne!(
            data_store_id("work", Some("1"), 0),
            data_store_id("work", None, 1)
        );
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

    const LOGIN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?x=1";

    #[test]
    fn only_a_microsoft_page_gets_a_popup_and_only_for_microsoft_or_blank() {
        assert_eq!(popup("", true, false, PRODUCTION), Popup::Embed);
        assert_eq!(popup("about:blank", true, false, PRODUCTION), Popup::Embed);
        assert_eq!(popup(LOGIN, true, false, PRODUCTION), Popup::Embed);
        assert_eq!(popup(LOGIN, false, false, PRODUCTION), Popup::Refuse);
        assert_eq!(popup("about:blank", false, true, PRODUCTION), Popup::Refuse);
        assert_eq!(
            popup(LOGIN, false, true, PRODUCTION),
            Popup::OpenExternally(LOGIN.into())
        );
        assert_eq!(
            popup(
                "https://login.microsoftonline.com.evil.example/",
                true,
                false,
                PRODUCTION
            ),
            Popup::Refuse
        );
        assert_eq!(
            popup("file:///etc/passwd", true, true, PRODUCTION),
            Popup::Refuse
        );
        assert_eq!(
            popup("msteams:/l/chat/0/0", true, true, PRODUCTION),
            Popup::Refuse
        );
    }

    #[test]
    fn a_link_opens_in_the_default_browser_only_when_the_user_clicked_it() {
        assert_eq!(
            popup("https://www.example.com/terms", true, true, PRODUCTION),
            Popup::OpenExternally("https://www.example.com/terms".into())
        );
        assert_eq!(
            popup("https://www.example.com/terms", true, false, PRODUCTION),
            Popup::Refuse
        );
    }

    #[test]
    fn a_popup_stays_on_microsoft_hosts() {
        assert_eq!(
            popup_navigation(LOGIN, false, PRODUCTION),
            Navigation::Allow
        );
        assert_eq!(
            popup_navigation("about:blank", false, PRODUCTION),
            Navigation::Allow
        );
        assert_eq!(
            popup_navigation("https://adfs.contoso.example/adfs/ls/", false, PRODUCTION),
            Navigation::Cancel
        );
        assert_eq!(
            popup_navigation("https://www.example.com/help", true, PRODUCTION),
            Navigation::OpenExternally("https://www.example.com/help".into())
        );
        assert_eq!(
            popup_navigation("http://127.0.0.1:9/p", false, PRODUCTION),
            Navigation::Cancel
        );
        assert_eq!(
            popup_navigation("http://127.0.0.1:9/p", false, LOCAL_TEST),
            Navigation::Allow
        );
    }

    #[test]
    fn popups_come_only_from_microsoft_origins() {
        assert!(is_microsoft_origin(
            &origin_url("https", "login.microsoftonline.com", 0),
            PRODUCTION
        ));
        assert!(!is_microsoft_origin(
            &origin_url("https", "login.microsoftonline.com", 8443),
            PRODUCTION
        ));
        assert!(!is_microsoft_origin(
            &origin_url("https", "adfs.contoso.example", 0),
            PRODUCTION
        ));
        assert!(!is_microsoft_origin(
            &origin_url("http", "127.0.0.1", 9),
            PRODUCTION
        ));
        assert!(is_microsoft_origin(
            &origin_url("http", "127.0.0.1", 9),
            LOCAL_TEST
        ));
    }

    #[test]
    fn links_to_the_default_browser_are_rationed() {
        let mut opens = ExternalOpens::default();
        let start = Instant::now();
        assert!(opens.allow(start));
        assert!(!opens.allow(start + Duration::from_millis(500)));
        for second in 1..EXTERNAL_LIMIT as u64 {
            assert!(opens.allow(start + Duration::from_secs(second)));
        }
        assert!(!opens.allow(start + Duration::from_secs(30)));
        assert!(opens.allow(start + EXTERNAL_WINDOW + Duration::from_secs(1)));
    }
}
