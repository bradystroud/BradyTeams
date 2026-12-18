//! CDP `Storage.getCookies` / `Storage.setCookies` in terms of `WKHTTPCookieStore`, whose cookies
//! include the HttpOnly ones the page cannot see. Pure, so it is tested on every platform.

use serde_json::{Map, Value, json};
use session::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum SameSite {
    Lax,
    Strict,
    None,
}

/// A cookie to store, read from one `Storage.setCookies` entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CookieSpec {
    pub name: String,
    pub value: String,
    pub target: CookieTarget,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<SameSite>,
    /// Seconds since the Unix epoch; `None` keeps it a session cookie.
    pub expires: Option<f64>,
}

/// Where a cookie applies. CDP names a host-only cookie by `url`, a domain cookie by `domain`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CookieTarget {
    /// Sent to this exact host only.
    Host { origin_url: String, host: String },
    /// Sent to the domain and its subdomains; keeps its leading dot.
    Domain(String),
}

/// What WebKit reports for one stored cookie.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CookieFacts {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<SameSite>,
    /// Seconds since the Unix epoch, `None` for a session cookie.
    pub expires: Option<f64>,
}

pub(crate) fn spec(cookie: &Value) -> Result<CookieSpec> {
    let name = cookie["name"].as_str().unwrap_or_default();
    if name.is_empty() {
        return Err(Error::Cdp("a cookie needs a name".into()));
    }
    let path = cookie["path"].as_str().filter(|path| path.starts_with('/'));
    let target = match (cookie["domain"].as_str(), cookie["url"].as_str()) {
        (Some(domain), _) if domain.starts_with('.') && domain.len() > 1 => {
            CookieTarget::Domain(domain.to_owned())
        }
        (Some(domain), None) if !domain.is_empty() => CookieTarget::Host {
            origin_url: format!("https://{domain}/"),
            host: domain.to_owned(),
        },
        (_, Some(url)) => {
            let parsed = url::Url::parse(url)
                .map_err(|error| Error::Cdp(format!("cookie {name}: bad url: {error}")))?;
            let host = parsed
                .host_str()
                .filter(|_| matches!(parsed.scheme(), "https" | "http"))
                .ok_or_else(|| Error::Cdp(format!("cookie {name}: url has no web host")))?;
            CookieTarget::Host {
                origin_url: url.to_owned(),
                host: host.to_owned(),
            }
        }
        _ => return Err(Error::Cdp(format!("cookie {name} has no domain or url"))),
    };
    let path = path.map(str::to_owned).unwrap_or_else(|| match &target {
        CookieTarget::Host { origin_url, .. } => default_path(origin_url),
        CookieTarget::Domain(_) => "/".to_owned(),
    });
    Ok(CookieSpec {
        name: name.to_owned(),
        value: cookie["value"].as_str().unwrap_or_default().to_owned(),
        target,
        path,
        secure: cookie["secure"].as_bool().unwrap_or(false),
        http_only: cookie["httpOnly"].as_bool().unwrap_or(false),
        same_site: cookie["sameSite"].as_str().and_then(same_site),
        expires: cookie["expires"].as_f64().filter(|seconds| *seconds > 0.0),
    })
}

/// RFC 6265 default path: the URL path up to, not including, its last slash.
fn default_path(url: &str) -> String {
    let path = url::Url::parse(url)
        .map(|url| url.path().to_owned())
        .unwrap_or_default();
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(end) => path[..end].to_owned(),
    }
}

fn same_site(text: &str) -> Option<SameSite> {
    match text.to_ascii_lowercase().as_str() {
        "lax" => Some(SameSite::Lax),
        "strict" => Some(SameSite::Strict),
        "none" => Some(SameSite::None),
        _ => None,
    }
}

/// One cookie in the shape CDP's `Storage.getCookies` answers, which `session::msal_key` reads.
pub(crate) fn cdp_cookie(facts: &CookieFacts) -> Value {
    let mut cookie = Map::new();
    cookie.insert("name".into(), json!(facts.name));
    cookie.insert("value".into(), json!(facts.value));
    cookie.insert("domain".into(), json!(facts.domain));
    cookie.insert("path".into(), json!(facts.path));
    cookie.insert("expires".into(), json!(facts.expires.unwrap_or(-1.0)));
    cookie.insert("size".into(), json!(facts.name.len() + facts.value.len()));
    cookie.insert("httpOnly".into(), json!(facts.http_only));
    cookie.insert("secure".into(), json!(facts.secure));
    cookie.insert("session".into(), json!(facts.expires.is_none()));
    if let Some(same_site) = facts.same_site {
        let text = match same_site {
            SameSite::Lax => "Lax",
            SameSite::Strict => "Strict",
            SameSite::None => "None",
        };
        cookie.insert("sameSite".into(), json!(text));
    }
    Value::Object(cookie)
}

pub(crate) fn cdp_cookies(cookies: &[CookieFacts]) -> Value {
    json!({"cookies": cookies.iter().map(cdp_cookie).collect::<Vec<_>>()})
}

/// MSAL's cache key cookies among `cookies` that are still session cookies, with the expiry
/// `session::msal_key` gives them, to be stored so. `cookies` gets the same expiries, so a
/// snapshot taken from it keeps them. The page can make a new key on any origin at any time (a
/// sign-in behind the MCAS proxy does), and a snapshot keeps only lasting cookies.
pub(crate) fn lasting_msal_keys(cookies: &mut [CookieFacts], now_secs: u64) -> Vec<CookieSpec> {
    let session: Vec<CookieFacts> = cookies
        .iter()
        .filter(|cookie| cookie.expires.is_none())
        .cloned()
        .collect();
    let Some(params) = session::msal_key::persisted_key_cookies(&cdp_cookies(&session), now_secs)
    else {
        return Vec::new();
    };
    let lasting: Vec<CookieSpec> = params["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cookie| spec(cookie).ok())
        .collect();
    for cookie in cookies.iter_mut().filter(|cookie| cookie.expires.is_none()) {
        if let Some(spec) = lasting.iter().find(|spec| spec.is(cookie)) {
            cookie.expires = spec.expires;
        }
    }
    lasting
}

impl CookieSpec {
    /// Whether this names the stored cookie `facts`: the store keeps one cookie per name,
    /// domain and path.
    fn is(&self, facts: &CookieFacts) -> bool {
        let domain = match &self.target {
            CookieTarget::Host { host, .. } => host,
            CookieTarget::Domain(domain) => domain,
        };
        self.name == facts.name && *domain == facts.domain && self.path == facts.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_msal_key_cookie_the_session_writes_becomes_a_host_only_cookie() {
        // The shape `session::msal_key::persisted_key_cookies` produces.
        let cdp = json!({
            "name": "msal.cache.encryption", "value": "{\"id\":\"k\"}",
            "url": "https://teams.cloud.microsoft/", "path": "/", "secure": true,
            "httpOnly": false, "sameSite": "None", "expires": 1_807_776_000u64,
            "priority": "Medium", "sourceScheme": "Secure", "sourcePort": 443,
        });
        let spec = spec(&cdp).unwrap();
        assert_eq!(
            spec.target,
            CookieTarget::Host {
                origin_url: "https://teams.cloud.microsoft/".into(),
                host: "teams.cloud.microsoft".into(),
            }
        );
        assert_eq!(spec.path, "/");
        assert!(spec.secure && !spec.http_only);
        assert_eq!(spec.same_site, Some(SameSite::None));
        assert_eq!(spec.expires, Some(1_807_776_000.0));
    }

    #[test]
    fn a_dotted_domain_stays_a_domain_cookie() {
        let spec =
            spec(&json!({"name": "k", "value": "v", "domain": ".microsoft.com", "httpOnly": true}))
                .unwrap();
        assert_eq!(spec.target, CookieTarget::Domain(".microsoft.com".into()));
        assert_eq!(spec.path, "/");
        assert!(spec.http_only);
        assert_eq!(spec.expires, None);
    }

    #[test]
    fn a_bare_domain_is_host_only() {
        let spec =
            spec(&json!({"name": "k", "value": "v", "domain": "teams.cloud.microsoft"})).unwrap();
        assert!(
            matches!(spec.target, CookieTarget::Host { ref host, .. } if host == "teams.cloud.microsoft")
        );
    }

    #[test]
    fn the_default_path_follows_the_url() {
        let spec =
            spec(&json!({"name": "k", "value": "v", "url": "https://a.example/x/y/page"})).unwrap();
        assert_eq!(spec.path, "/x/y");
    }

    #[test]
    fn a_cookie_without_a_target_or_name_is_refused() {
        assert!(spec(&json!({"name": "k", "value": "v"})).is_err());
        assert!(spec(&json!({"value": "v", "url": "https://a.example/"})).is_err());
        assert!(spec(&json!({"name": "k", "value": "v", "url": "file:///etc/passwd"})).is_err());
    }

    #[test]
    fn a_session_cookie_reads_like_cdp() {
        let facts = CookieFacts {
            name: "msal.cache.encryption".into(),
            value: "secret".into(),
            domain: "teams.cloud.microsoft".into(),
            path: "/".into(),
            secure: true,
            http_only: false,
            same_site: Some(SameSite::None),
            expires: None,
        };
        let cookie = cdp_cookie(&facts);
        assert_eq!(cookie["expires"], json!(-1.0));
        assert_eq!(cookie["session"], true);
        assert_eq!(cookie["sameSite"], "None");
        assert_eq!(cookie["size"], 27);
        let params =
            session::msal_key::persisted_key_cookies(&cdp_cookies(&[facts]), 1_800_000_000)
                .expect("the session finds its key cookie");
        let written = spec(&params["cookies"][0]).unwrap();
        assert_eq!(written.value, "secret");
        assert!(written.expires.is_some());
    }

    #[test]
    fn an_http_only_cookie_keeps_its_flag_and_expiry() {
        let cookie = cdp_cookie(&CookieFacts {
            name: "ESTSAUTH".into(),
            value: "x".into(),
            domain: ".login.microsoftonline.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: None,
            expires: Some(1_900_000_000.0),
        });
        assert_eq!(cookie["httpOnly"], true);
        assert_eq!(cookie["session"], false);
        assert_eq!(cookie["expires"], json!(1_900_000_000.0));
        assert!(cookie.get("sameSite").is_none());
    }

    fn key_cookie(domain: &str, value: &str, expires: Option<f64>) -> CookieFacts {
        CookieFacts {
            name: "msal.cache.encryption".into(),
            value: value.into(),
            domain: domain.into(),
            path: "/".into(),
            secure: true,
            http_only: false,
            same_site: Some(SameSite::None),
            expires,
        }
    }

    #[test]
    fn every_session_msal_key_becomes_lasting_on_each_origin() {
        const NOW: u64 = 1_800_000_000;
        let lasting_until = Some(1_900_000_000.0);
        let mut store = vec![
            key_cookie("teams.cloud.microsoft", "first", lasting_until),
            key_cookie("teams.cloud.microsoft.mcas.ms", "behind the proxy", None),
            key_cookie(".example.com", "on a domain", None),
            CookieFacts {
                name: "ESTSAUTH".into(),
                ..key_cookie(".login.microsoftonline.com", "session", None)
            },
        ];
        let lasting = lasting_msal_keys(&mut store, NOW);
        assert_eq!(lasting.len(), 2, "{lasting:?}");
        let proxy = &lasting[0];
        assert_eq!(proxy.value, "behind the proxy");
        assert_eq!(
            proxy.target,
            CookieTarget::Host {
                origin_url: "https://teams.cloud.microsoft.mcas.ms/".into(),
                host: "teams.cloud.microsoft.mcas.ms".into(),
            }
        );
        let expires = proxy.expires.expect("an expiry");
        assert!(expires > NOW as f64 + 86_400.0 * 30.0, "{expires}");
        assert_eq!(expires.fract(), 0.0, "whole seconds read back the same");
        assert_eq!(
            lasting[1].target,
            CookieTarget::Domain(".example.com".into())
        );
        assert_eq!(
            store[0].expires, lasting_until,
            "a lasting key keeps its expiry"
        );
        assert_eq!(store[1].expires, Some(expires));
        assert_eq!(store[2].expires, lasting[1].expires);
        assert_eq!(store[3].expires, None, "other session cookies stay so");
        assert!(
            lasting_msal_keys(&mut store, NOW).is_empty(),
            "nothing is left to do"
        );
    }
}
