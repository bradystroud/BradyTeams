//! The CDP methods the session layer sends, read as WebKit operations, and the CDP answers built
//! from what WebKit returns. Pure, so it is tested on every platform.

use serde_json::{Value, json};
use session::{App, Error, Result};

use crate::cookies::{self, CookieSpec};

/// What the guard of [`expression_body`] throws when the main frame is not the app.
const NOT_APP_PAGE: &str = "rusty-teams: the main frame is not the app";

/// One CDP method as the web view host carries it out.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Operation {
    /// Domains that are always on in a web view: enabling or disabling them changes nothing.
    Acknowledge,
    Evaluate(Evaluation),
    AddBinding(String),
    AddScript(String),
    RemoveScript(String),
    Navigate(String),
    Reload,
    NavigationHistory,
    GetCookies,
    SetCookies(Vec<CookieSpec>),
    Targets,
}

/// How a `Runtime.evaluate` runs. The session evaluates expressions, except right after it
/// injects a script, when it runs that script's source once in the current document.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Evaluation {
    /// An expression, awaited when it is a promise, answered as its JSON value.
    Expression(String),
    /// A whole script, run like a `<script>` element; its completion value is not reported.
    Script(String),
}

/// Reads one CDP command. `injected` says whether `source` was registered on this channel through
/// `Page.addScriptToEvaluateOnNewDocument`, which makes its evaluation a script run.
pub(crate) fn operation(
    method: &str,
    params: &Value,
    injected: impl Fn(&str) -> bool,
) -> Result<Operation> {
    let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
    Ok(match method {
        "Runtime.enable" | "Runtime.disable" | "Page.enable" | "Page.disable" => {
            Operation::Acknowledge
        }
        "Runtime.evaluate" => {
            let expression = text("expression");
            Operation::Evaluate(if injected(&expression) {
                Evaluation::Script(expression)
            } else {
                Evaluation::Expression(expression)
            })
        }
        "Runtime.addBinding" => {
            let name = text("name");
            if !is_binding_name(&name) {
                return Err(Error::Cdp(format!("invalid binding name {name:?}")));
            }
            Operation::AddBinding(name)
        }
        "Page.addScriptToEvaluateOnNewDocument" => Operation::AddScript(text("source")),
        "Page.removeScriptToEvaluateOnNewDocument" => Operation::RemoveScript(text("identifier")),
        "Page.navigate" => Operation::Navigate(text("url")),
        "Page.reload" => Operation::Reload,
        "Page.getNavigationHistory" => Operation::NavigationHistory,
        "Storage.getCookies" => Operation::GetCookies,
        "Storage.setCookies" => Operation::SetCookies(
            params["cookies"]
                .as_array()
                .into_iter()
                .flatten()
                .map(cookies::spec)
                .collect::<Result<_>>()?,
        ),
        "Target.getTargets" => Operation::Targets,
        other => {
            return Err(Error::Cdp(format!(
                "{other} is not available in the built-in WebKit view"
            )));
        }
    })
}

/// A binding becomes a message handler name and a global: plain identifier characters only.
fn is_binding_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '$'))
        && !name.starts_with(|character: char| character.is_ascii_digit())
}

/// The body of the async function that `callAsyncJavaScript` runs for an expression. The value is
/// serialised in the page and wrapped in an array, so `undefined` and values JSON cannot carry
/// come back as `null`, as CDP's `returnByValue` reports them.
///
/// It first throws unless the main frame is on one of `app_origins`: the session's calls are
/// meant for the app, as the Chrome path finds the app's tab first, never for a sign-in page.
/// `location` cannot be shadowed by a page, and plain string comparisons cannot be patched.
pub(crate) fn expression_body(expression: &str, app_origins: &[String]) -> String {
    let mut expression = expression.trim_end();
    while let Some(rest) = expression.strip_suffix(';') {
        expression = rest.trim_end();
    }
    let elsewhere = app_origins
        .iter()
        .map(|origin| format!("location.origin !== {}", Value::from(origin.as_str())))
        .collect::<Vec<_>>()
        .join(" && ");
    let elsewhere = if elsewhere.is_empty() {
        "true".to_owned()
    } else {
        elsewhere
    };
    let thrown = Value::from(NOT_APP_PAGE);
    format!(
        "if ({elsewhere}) throw new Error({thrown});\n\
         return JSON.stringify([await (\n{expression}\n)]);"
    )
}

/// Whether a thrown message is the guard of [`expression_body`].
pub(crate) fn is_not_app_page(message: &str) -> bool {
    message.contains(NOT_APP_PAGE)
}

/// The value inside the array [`expression_body`] returns.
pub(crate) fn expression_value(serialised: Option<&str>) -> Result<Value> {
    let Some(serialised) = serialised else {
        return Ok(Value::Null);
    };
    let parsed: Value = serde_json::from_str(serialised)
        .map_err(|error| Error::Cdp(format!("unreadable page answer: {error}")))?;
    Ok(parsed.get(0).cloned().unwrap_or(Value::Null))
}

/// The CDP answer to `Runtime.evaluate`: the value, or the exception the page threw.
pub(crate) fn evaluate_answer(outcome: std::result::Result<Value, String>) -> Value {
    match outcome {
        Ok(value) => json!({"result": {"value": value}}),
        Err(text) => json!({
            "result": {"type": "object", "subtype": "error"},
            "exceptionDetails": {"text": text, "exception": {"description": text}},
        }),
    }
}

/// Installs the CDP binding `name` as a global that posts its string payload to the message
/// handler of the same name, as `Runtime.addBinding` does in Chromium.
pub(crate) fn binding_source(name: &str) -> String {
    let name = Value::from(name);
    format!(
        "(() => {{ const name = {name}; globalThis[name] = (payload) => \
         window.webkit.messageHandlers[name].postMessage(String(payload)); }})();"
    )
}

pub(crate) fn binding_called(name: &str, payload: &str) -> session::TabEvent {
    session::TabEvent {
        method: "Runtime.bindingCalled".into(),
        params: json!({"name": name, "payload": payload, "executionContextId": 1}),
    }
}

/// `Page.frameNavigated` for the main frame: no `parentId`, which is how the session tells it
/// apart from a subframe.
pub(crate) fn frame_navigated(app: App, url: &str) -> session::TabEvent {
    session::TabEvent {
        method: "Page.frameNavigated".into(),
        params: json!({"frame": {"id": app.to_string(), "url": url}, "type": "Navigation"}),
    }
}

pub(crate) fn navigation_history(url: &str, title: &str) -> Value {
    json!({"currentIndex": 0, "entries": [{"id": 0, "url": url, "userTypedURL": url, "title": title}]})
}

pub(crate) fn targets(app: App, url: &str, title: &str) -> Value {
    json!({"targetInfos": [{
        "targetId": app.to_string(), "type": "page", "url": url, "title": title,
        "attached": true, "canAccessOpener": false,
    }]})
}

pub(crate) fn navigated(app: App) -> Value {
    json!({"frameId": app.to_string()})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(method: &str, params: Value) -> Result<Operation> {
        operation(method, &params, |source| source == "injected();")
    }

    #[test]
    fn domain_switches_are_acknowledged() {
        for method in [
            "Runtime.enable",
            "Runtime.disable",
            "Page.enable",
            "Page.disable",
        ] {
            assert_eq!(read(method, json!({})).unwrap(), Operation::Acknowledge);
        }
    }

    #[test]
    fn an_injected_source_runs_as_a_script_and_everything_else_as_an_expression() {
        assert_eq!(
            read("Runtime.evaluate", json!({"expression": "injected();"})).unwrap(),
            Operation::Evaluate(Evaluation::Script("injected();".into()))
        );
        assert_eq!(
            read(
                "Runtime.evaluate",
                json!({"expression": "1 + 1", "awaitPromise": true})
            )
            .unwrap(),
            Operation::Evaluate(Evaluation::Expression("1 + 1".into()))
        );
    }

    #[test]
    fn page_and_storage_methods_map_to_their_operation() {
        assert_eq!(
            read(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": "x"})
            )
            .unwrap(),
            Operation::AddScript("x".into())
        );
        assert_eq!(
            read(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier": "3"})
            )
            .unwrap(),
            Operation::RemoveScript("3".into())
        );
        assert_eq!(
            read(
                "Page.navigate",
                json!({"url": "https://teams.cloud.microsoft/"})
            )
            .unwrap(),
            Operation::Navigate("https://teams.cloud.microsoft/".into())
        );
        assert_eq!(
            read("Page.reload", json!({"ignoreCache": false})).unwrap(),
            Operation::Reload
        );
        assert_eq!(
            read("Storage.getCookies", json!({})).unwrap(),
            Operation::GetCookies
        );
        assert_eq!(
            read("Page.getNavigationHistory", json!({})).unwrap(),
            Operation::NavigationHistory
        );
        assert_eq!(
            read("Target.getTargets", json!({})).unwrap(),
            Operation::Targets
        );
        let set = read(
            "Storage.setCookies",
            json!({"cookies": [{"name": "k", "value": "v", "url": "https://teams.cloud.microsoft/"}]}),
        )
        .unwrap();
        assert!(matches!(set, Operation::SetCookies(cookies) if cookies.len() == 1));
    }

    #[test]
    fn other_methods_are_refused_by_name() {
        for method in ["Browser.close", "Fetch.enable", "Network.getCookies"] {
            let error = read(method, json!({})).unwrap_err().to_string();
            assert!(error.contains(method), "{error}");
        }
    }

    #[test]
    fn a_binding_name_must_be_a_plain_identifier() {
        assert_eq!(
            read("Runtime.addBinding", json!({"name": "__chatsvcRealtime_2"})).unwrap(),
            Operation::AddBinding("__chatsvcRealtime_2".into())
        );
        for name in ["", "a b", "a'b", "a.b", "9lives", "x\u{2028}y"] {
            assert!(
                read("Runtime.addBinding", json!({"name": name})).is_err(),
                "{name:?}"
            );
        }
    }

    fn origins() -> Vec<String> {
        vec![
            "https://teams.cloud.microsoft".into(),
            "https://teams.microsoft.com".into(),
        ]
    }

    #[test]
    fn an_expression_is_awaited_and_its_trailing_semicolons_go() {
        assert!(
            expression_body("(() => 1)();  ;\n", &origins())
                .ends_with("\nreturn JSON.stringify([await (\n(() => 1)()\n)]);")
        );
        // A comment on the last line must not swallow the closing parenthesis.
        assert!(expression_body("x // note", &origins()).ends_with("x // note\n)]);"));
    }

    #[test]
    fn an_expression_runs_only_on_the_apps_origins() {
        let body = expression_body("1", &origins());
        assert!(body.starts_with(
            "if (location.origin !== \"https://teams.cloud.microsoft\" && \
             location.origin !== \"https://teams.microsoft.com\") throw new Error("
        ));
        assert!(is_not_app_page(&format!("Error: {NOT_APP_PAGE}")));
        assert!(!is_not_app_page("Error: boom"));
        assert!(expression_body("1", &[]).starts_with("if (true) throw"));
    }

    #[test]
    fn the_wrapped_value_is_unwrapped() {
        assert_eq!(expression_value(Some("[42]")).unwrap(), json!(42));
        assert_eq!(
            expression_value(Some(r#"[{"a":[1,"b"]}]"#)).unwrap(),
            json!({"a": [1, "b"]})
        );
        assert_eq!(expression_value(Some("[null]")).unwrap(), Value::Null);
        assert_eq!(expression_value(None).unwrap(), Value::Null);
        assert!(expression_value(Some("not json")).is_err());
    }

    #[test]
    fn evaluate_answers_have_the_cdp_shape_the_session_reads() {
        let value = evaluate_answer(Ok(json!({"token": "t"})));
        assert_eq!(value.pointer("/result/value"), Some(&json!({"token": "t"})));
        assert!(value.get("exceptionDetails").is_none());
        let null = evaluate_answer(Ok(Value::Null));
        assert_eq!(null.pointer("/result/value"), Some(&Value::Null));
        let thrown = evaluate_answer(Err("Error: boom".into()));
        assert_eq!(
            thrown.pointer("/exceptionDetails/exception/description"),
            Some(&json!("Error: boom"))
        );
    }

    #[test]
    fn the_binding_global_posts_to_its_own_handler() {
        assert_eq!(
            binding_source("sink"),
            "(() => { const name = \"sink\"; globalThis[name] = (payload) => \
             window.webkit.messageHandlers[name].postMessage(String(payload)); })();"
        );
        let event = binding_called("sink", "{}");
        assert_eq!(event.binding_payload("sink"), Some("{}"));
    }

    #[test]
    fn a_navigation_event_is_a_main_frame_one() {
        let event = frame_navigated(App::Teams, "https://teams.cloud.microsoft/v2/");
        assert_eq!(event.method, "Page.frameNavigated");
        assert!(event.params.pointer("/frame/parentId").is_none());
        assert_eq!(
            event.params.pointer("/frame/url"),
            Some(&json!("https://teams.cloud.microsoft/v2/"))
        );
    }
}
