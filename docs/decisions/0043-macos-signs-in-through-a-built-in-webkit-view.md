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
  - `Storage.getCookies` and `Storage.setCookies` use the view's `WKHTTPCookieStore`, HttpOnly cookies included. An expiry goes to the cookie vault (below), so the MSAL key cookie keeps its expiry as with Chrome without reaching WebKit's cookie file.
  - Any other method is refused by name.
- WebKit runs on the main thread, which GPUI owns. The transport keeps the async interface: each call is posted to the libdispatch main queue, and its answer comes back on a channel. Large answers are parsed on a background queue.
- Each account and context has its own persistent store from `WKWebsiteDataStore dataStoreForIdentifier:`. The identifier is a UUID v5 of `webkit`, the context, the account name and a store generation, joined by NUL characters, so no account name can pass for another context. The sign-in survives restarts, and accounts that run side by side (ADR 0030) never share a store. Safari's data and the app's default WebKit store are never used.
- No persistent cookie stays in WebKit's cookie file. WebKit writes persistent cookies in plain text to `~/Library/WebKit/<app>/WebsiteDataStore/<id>/Cookies/Cookies.binarycookies`, readable by every process of the user. ESTSAUTHPERSISTENT, which keeps the Microsoft session across restarts, and the MSAL key cookie are such cookies. Chrome, by contrast, encrypts its cookie database with a key in the Keychain. So:
  - The view keeps every cookie as a session cookie. WebKit never writes session cookies to disk.
  - The persistent ones, with their expiry, are a JSON set in one Keychain item per store: service `rusty-teams.secrets`, account `webkit-cookies.<store id>`.
  - A `WKHTTPCookieStoreObserver` sees each change. Once the store has been quiet for 0.4 seconds (10 seconds at the latest), the host looks at it: it moves any new persistent cookie into the set and stores it again without an expiry. The copy has the original's name, domain and path, so it replaces the original in one write and a request never finds the store without the cookie. A copy Foundation does not accept is logged by name and domain, never by value, and its original is deleted so that it does not stay persistent. A cookie the server or the page replaces or deletes leaves the set too. The look reads the store and writes its copies a moment later; waiting for quiet keeps a response that renews the same cookie in between, as in a redirect chain, from losing to the older copy. WebKit writes its file about 2 seconds after the last change, so the look still comes first.
  - When WebKit writes the file (measured, and checked by the live test): about 2 seconds after the last change in the store, from the persistent cookies it holds then. While the store is open it does not write the file again once no persistent cookie is left, so a cookie that became a session cookie stays in the file as it was. When the process ends, cleanly or killed, WebKit's networking process writes the file once more from the persistent cookies left, and removes it when there are none.
  - At start, before any page loads, the host reads the item on a background thread and puts its cookies back as session cookies, without the expired ones. The session's requests that come before that (a wake, a hold, the window, a guest org's sign-in) wait for it.
  - A store that starts with persistent cookies on disk, from a build without the vault or left by a crash (below), is swept before any page loads. The set's value wins for every cookie it holds; a cookie only the file has moves into the set. The store's cookie data is then removed with `removeDataOfTypes:`, which deletes the file, and the set's session copies go back. Converting the cookies alone would leave the file as it was.
  - Before the app ends, when the store changed since the last look, its cookie data goes with `removeDataOfTypes:`, without waiting for the answer. The session cookies end with the process anyway, the set keeps what the last look saw, and WebKit has no persistent cookie left to write.
  - `Storage.getCookies` reports the kept expiry, and `Storage.setCookies` sends an expiry to the set instead of WebKit.
  - Keychain writes run on a thread of their own, newest set only. Quitting waits up to 3 seconds for the last one.
  - A Keychain that does not answer with the set (locked, or its prompt refused) is not an empty one. The view starts without the saved cookies, and no set is written until a read succeeds, so the saved session is never replaced unread. While a set waits, the item is read again every 10 minutes. A read that then finds the saved set puts back its cookies the store has not got since, and saves the merged set, but only while the store holds no cookie for Microsoft's sign-in (one that a request to `login.microsoftonline.com` or `login.live.com` carries). A store that holds one has been to the sign-in since, and the session it has now, signed in again, signed out or not yet, is newer than the saved one. What it lacks of the saved set may be a cookie that a sign-out in the page deleted, or that a new sign-in without "stay signed in" never set, and putting that back would undo the user's choice. A missing cookie does not say which it is, so the saved set is then dropped whole and the current set saved in its place. The app's own sign-out needs none of this: it moves the account to a new store generation, whose Keychain item is a new one.
- The page sits in a 560 × 720 window that is hidden while Teams runs:
  - Any page that is not Teams counts as part of a sign-in: Microsoft's, or the identity provider the tenant federates to.
  - The window shows when such a page stays for 4 seconds (single sign-on passes faster), and hides when the page is back on Teams or the session is online.
  - Closing the window hides it. Like a closed Chrome login window, it opens again only from the banner's Sign in button, or after the session was online again.
  - The splash and banner follow the window as they follow Chrome's.
- The view parks as on Windows: 60 seconds after Teams loads, the Work page moves to `robots.txt` on its origin unless a call holds it. While the window is visible, the park waits another 60 seconds. Personal Teams Free does not park.
- Until the first page commits, the view holds an empty document. Evaluations wait for that page instead of failing. If it cannot load, they fail and the start page is tried again after 5 seconds. A page process that ends reloads the page, or loads the start page if nothing had committed. A wake before the first page loads the start page when the view is not loading one, e.g. after a cancelled first load. A wake reloads Teams unless the page committed within the last 15 seconds: MSAL may still be storing its tokens. On a sign-in page, a wake only schedules the window.
- The transport opens no tab while the view is not on the app, e.g. on a sign-in page, and the session treats `NoAppTab` from a tab it already holds as no tab. As on the Chrome path, a call made during a sign-in waits for the app instead of failing; a write is not reported as interrupted, since its script never ran.
- A guest org's sign-in loads that org's Teams in the view, and its sign-in page shows the window at once. One that needs no sign-in page shows no window, so no window closes on Teams to finish it: it finishes once the page holds a token the refused guest call can use, the test the Chrome window uses. Either way, a later renewal may open it again, as with Chrome.
- Security:
  - A binding message counts only from the main frame, and only when that frame's origin is HTTPS, has no port, and is the view's own app by `App::is_app_url` (Teams, or Teams Free for the personal view).
  - The session's evaluations run only on the app's page. The host checks the view's URL first, and the evaluated function starts with a check of `location.origin` against the app's origins, which throws before any of the session's code runs. Both become `NoAppTab`, as on the Chrome path.
  - Web Inspector (`isInspectable`) is on in debug builds only.
  - The view loads HTTPS, and `blob:`, `data:` and `about:` documents in frames. It never loads `file:` URLs or app schemes.
  - A page cannot open a window by itself (`javaScriptCanOpenWindowsAutomatically` is off). A popup opens only when the main frame on a Microsoft HTTPS origin asks for it, and only to a Microsoft host or a blank page. It shares the session, stays on Microsoft hosts, shows the page's host in its title, and closes when the window hides or the view parks.
  - A link opens in the default browser only after a click, a scripted one included, at most 5 a minute and 1 a second. WebKit reports a page's `a.click()` as a link click, so the limit is what holds a page back. Nothing else leaves the view.
  - The camera and microphone are always denied. Calls run natively.
  - No script bridge exists besides the bindings the session adds.
- The user agent is WebKit's own plus `Version/<installed Safari> Safari/605.1.15`: the Safari of this Mac.
- A sign-out finishes at the next start, on the main thread, before the view starts:
  - The marker records the attempt before each try, so a start that crashes still counts towards the three tries.
  - The account moves to a new store generation in `webkit-store-generation`, which the sign-out keeps. A store WebKit will not remove is never opened again. A file that does not parse gives a random new generation, written to the file, never an old one. A file that cannot be read gives no store at all: the view does not start and the splash shows why, and a sign-out keeps its marker and tries again on the next start.
  - The stores of both contexts in the retired generation go with `removeDataStoreForIdentifier:`. Each one is tried, even after a failure. A store that will not go is emptied with `removeDataOfTypes:` for every data type, and is tried again on the next start.
  - Their Keychain items go with the account's other keyring secrets, through the retry list when the keychain does not answer.

## Consequences

- A Mac needs no other browser to sign in. Existing macOS users on Automatic move to the built-in view on update and sign in once more there; their Chrome or Firefox profile stays and is used again if they pick that browser.
- The page runs in WebKit's processes, not a browser of its own: one `com.apple.WebKit.WebContent` per view, plus WebKit's shared networking process. Parked on a text page, the WebContent process of the view measured 19 MB physical footprint (36 to 41 MB resident) in the live test (`crates/webkit/tests/live.rs`, read with `top -stats mem` and `ps -o rss`).
- No local program can attach to the page through a debugging port or pipe. Release builds cannot be inspected with Safari's Web Inspector.
- The long-lived session cookies are protected like the app's other secrets. The MSAL token cache in the store's local storage is encrypted with the key cookie, which is now in the Keychain too.
  - Measured on macOS 27: WebKit writes its cookie file 2.0 to 2.2 seconds after the last change in the store. Each change starts that wait again; over 12 seconds of changes 0.3 seconds apart, it wrote nothing until the changes stopped. It never writes a session cookie. The host looks 0.4 seconds after the last change. In the live test the file of a store that got persistent cookies from a server, from `Storage.setCookies` and from a burst of eight renewals was never written, and was read every 5 ms for the whole run, including a second process that ended right after its page set a cookie. In the same run, a control store without the vault had its cookies in its file within 4 seconds.
  - What remains:
    - The look reads the store and writes its copies a few milliseconds later. A response that renews the same cookie in that gap still loses to the older value. Waiting for a quiet store makes this rare: a burst of changes ends before the look starts.
    - A clean quit less than 0.4 seconds after a cookie changed drops the store's cookies instead of writing them (above): a cookie set in those 0.4 seconds is lost, and the next start uses the set's older value, or signs in again for a new cookie.
    - If the main thread stalls for more than about 1.6 seconds right after a change, WebKit can write a persistent cookie to the file before the look. It stays there in plain text while the app runs, and goes when the process ends and WebKit writes the file again.
    - If the app is killed or crashes less than 0.4 seconds after a change, before the look, WebKit writes that cookie to the file as the process ends. It stays there in plain text until the next start sweeps it. Only a cookie the set does not hold moves in then; for one it holds, the set's value wins, even though the file's is newer.
    - A file that outlives its process, if WebKit's networking process itself ends without its last write (a crash of it, or power loss), is swept at the next start in the same way. A cookie the server deleted after the file was written is not in the set, so it comes back from such a file.
  - Quitting during a Keychain write that takes over 3 seconds loses the newest cookies; the next start then may need a sign-in.
  - The Keychain may ask the user to allow access when the app's signature changes, as with a local build. The view waits for that answer before it loads. Denied, the view starts without the saved cookies and goes through Microsoft's sign-in again, where the user may need to sign in. The item is left as it was until a later read succeeds, which then keeps the new session and drops the saved one (above).
- Signing in in the view differs from Safari or Chrome:
  - **Conditional access.** Policies that need a compliant or hybrid-joined device check it through the Microsoft Enterprise SSO plug-in or a Workplace Join certificate. The view presents no client certificate, so such a policy blocks the sign-in ("You can't get there from here").
  - **Enterprise SSO plug-in.** The plug-in answers sign-ins in apps that use Apple's networking only when the MDM profile lists the app in `AppAllowList` (or allows all apps). Otherwise the view gets no single sign-on, and the user types their password and MFA in the window.
  - **Passkeys and security keys.** WebAuthn in a `WKWebView` needs the browser entitlement or associated domains, which the app does not have. A sign-in that offers only a passkey or FIDO2 key fails. Authenticator push, codes and passwords work.
  - Safari extensions, such as password managers, do not run in the view. Password managers that fill through the system, such as 1Password's universal autofill, do.

  In each of these cases, the fix is to pick Chrome or a Firefox-based browser in Settings.
- Known limit: the window asks macOS to bring the app to the front (`NSApplication activate`), which macOS 14 and later may refuse, e.g. while the user types in another app. The window then opens behind that app. The splash and banner still show that a sign-in waits, and the banner's Sign in button brings the window forward.
- The translated subset is all the session calls today. A new CDP method in the session needs a translation in `crates/webkit/src/command.rs`, or it is refused on macOS.
- What happens when (window, park, waits, reloads) is a pure state machine (`crates/webkit/src/flow.rs`), as are the cookie vault and the page rules. Their unit tests run on every platform.
- The live test drives a real view against a local page: `cargo test -p webkit --test live -- --ignored`. It covers the wait for the first page, a hold asked for before the view runs, no tab on a sign-in page, a park, a burst of cookie renewals, the cookie file and the Keychain, the launch sweep (the set's value against an older one in the file), the store removal, and when WebKit writes its file: not while the store is open, but when the process ends, cleanly or killed. A second process restores the cookies from the Keychain alone. It uses a Keychain service of its own and deletes its items at the end. It needs macOS and a logged-in user session, so CI does not run it.
