---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0043: macOS signs in through a built-in WebKit view

## Context

The app borrows its tokens from a Teams web page (ADR 0003). On Windows that page runs in an embedded WebView2 in the app's own process. On Linux and macOS it ran in a managed profile of Chrome or Firefox (ADR 0041), which has these costs on macOS:

- the user needs Chrome or a Firefox-based browser installed, and the app finds and drives it;
- a second browser process tree runs next to the app for as long as it runs, shown in the Dock while a sign-in is open;
- the app has to stop that browser on quit and on sign-out, and its profile lock, pipe or port have to be managed (ADR 0030, ADR 0041).

macOS ships a browser engine every app can embed: `WKWebView`. It runs the page in WebKit's own helper processes and gives the app the calls the session needs, with no debugging protocol to open.

## Decision

- On macOS, Automatic in Settings → General → Teams session browser is now the built-in view. Picking Chrome or a Firefox-based browser there keeps the managed-browser path of ADR 0041 unchanged. A picked browser that is no longer installed falls back to the built-in view. `browser::uses_built_in_view` decides.
- The `webkit` crate implements `session::Transport` on `WKWebView`. The session's CDP calls are translated, not passed through (`supports_cdp` is false):
  - `Runtime.evaluate` runs through `callAsyncJavaScript` in the page world. The expression's value is awaited and serialised in the page, and a thrown error comes back as `exceptionDetails`. A source added with `Page.addScriptToEvaluateOnNewDocument` runs as a script through `evaluateJavaScript`.
  - `Page.addScriptToEvaluateOnNewDocument` and `Page.removeScriptToEvaluateOnNewDocument` become `WKUserScript`s at document start, main frame only.
  - `Runtime.addBinding` becomes a `WKScriptMessageHandler` plus a global that posts to it. A message becomes `Runtime.bindingCalled` for the channels that added the binding.
  - Main-frame commits from `WKNavigationDelegate` become `Page.frameNavigated` without a `parentId`.
  - `Storage.getCookies` and `Storage.setCookies` use the view's `WKHTTPCookieStore`, HttpOnly cookies included, so the MSAL key cookie keeps its expiry as with Chrome.
  - Any other method is refused by name.
- WebKit runs on the main thread, which GPUI owns. The transport keeps the async interface: each call is posted to the libdispatch main queue, and its answer comes back on a channel. Large answers are parsed on a background queue.
- Each account and context has its own persistent store from `WKWebsiteDataStore dataStoreForIdentifier:`. The identifier is a UUID v5 of the account-scoped name (`rusty-teams-webkit`, `rusty-teams-webkit-personal`), so the sign-in survives restarts and accounts that run side by side (ADR 0030) never share one. Safari's data and the app's default WebKit store are never used.
- The page sits in a 560 × 720 window that is hidden while Teams runs:
  - Any page that is not Teams counts as part of a sign-in: Microsoft's, or the identity provider the tenant federates to.
  - The window shows when such a page stays for 4 seconds (single sign-on passes faster), and hides when the page is back on Teams or the session is online.
  - Closing the window hides it. Like a closed Chrome login window, it opens again only from the banner's Sign in button, or after the session was online again.
  - The splash and banner follow the window as they follow Chrome's.
- The view parks as on Windows: 60 seconds after Teams loads, the Work page moves to `robots.txt` on its origin unless a call holds it. Personal Teams Free does not park.
- Security:
  - A binding message counts only from the main frame, and only when that frame's origin is a Microsoft HTTPS origin by `session::trusted_url`.
  - Web Inspector (`isInspectable`) is on in debug builds only.
  - The view loads HTTPS, and `blob:`, `data:` and `about:` documents in frames. It never loads `file:` URLs or app schemes.
  - A link the user clicks to a host outside Microsoft opens in the default browser. A popup to a Microsoft host, or a blank one, opens in a small window sharing the session; any other popup goes to the default browser.
  - No script bridge exists besides the bindings the session adds.
- The user agent is WebKit's own plus `Version/<installed Safari> Safari/605.1.15`: the Safari of this Mac.
- A sign-out removes both stores with `removeDataStoreForIdentifier:` at the next start, on the main thread, before the view starts. A failure keeps the sign-out marker and is retried like a locked file (up to three starts).

## Consequences

- A Mac needs no other browser to sign in. Existing macOS users on Automatic move to the built-in view on update and sign in once more there; their Chrome or Firefox profile stays and is used again if they pick that browser.
- The page runs in WebKit's processes, not a browser of its own: one `com.apple.WebKit.WebContent` per view, plus WebKit's shared networking process. Parked on a text page, the WebContent process of the view measured 19 MB physical footprint (36 to 41 MB resident) in the live test (`crates/webkit/tests/live.rs`, read with `top -stats mem` and `ps -o rss`).
- No local program can attach to the page through a debugging port or pipe. Release builds cannot be inspected with Safari's Web Inspector.
- Signing in in the view differs from Safari or Chrome:
  - **Conditional access.** Policies that need a compliant or hybrid-joined device check it through the Microsoft Enterprise SSO plug-in or a Workplace Join certificate. The view presents no client certificate, so such a policy blocks the sign-in ("You can't get there from here").
  - **Enterprise SSO plug-in.** The plug-in answers sign-ins in apps that use Apple's networking only when the MDM profile lists the app in `AppAllowList` (or allows all apps). Otherwise the view gets no single sign-on, and the user types their password and MFA in the window.
  - **Passkeys and security keys.** WebAuthn in a `WKWebView` needs the browser entitlement or associated domains, which the app does not have. A sign-in that offers only a passkey or FIDO2 key fails. Authenticator push, codes and passwords work.
  - Safari extensions, such as password managers, do not run in the view. Password managers that fill through the system, such as 1Password's universal autofill, do.

  In each of these cases, the fix is to pick Chrome or a Firefox-based browser in Settings.
- The translated subset is all the session calls today. A new CDP method in the session needs a translation in `crates/webkit/src/command.rs`, or it is refused on macOS.
- The live test drives a real view against a local page: `cargo test -p webkit --test live -- --ignored`. It needs macOS and a logged-in user session, so CI does not run it.
