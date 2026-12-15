# Security audit, December 2026

Audit of this fork at commit `364df900` (version 0.9.0), done on macOS on 2026-12-15, before the owner signs in with a company Microsoft 365 account. Fixes are on the branch `security-audit`.

Threat model: anything that could leak or misuse tokens, messages, files, calls or identity; anything that lets remote content (a message, a file, a link, an invite, a web page) run code or take actions; anything that sends data to a party other than Microsoft.

## Verdict

**Usable with a company account on a single-user Mac, with the caveats below.** No telemetry, analytics, crash upload or remote configuration was found. Microsoft tokens are only sent to an allowlist of Microsoft hosts and are not written to disk by the app. Updates are signature-checked, and a locally built macOS app never downloads or replaces itself. Message HTML is never run in a web view.

The audit found no critical or high issue. The table below has 22 rows of medium or lower severity: 16 are fixed on this branch, 1 is reduced but not closed (F1), 5 are left open with a reason (F2, F6, F8, F18, F22).

Caveats that decide whether "usable" holds for you:

1. **It is an unofficial client.** It signs in through a hidden Chrome page on `teams.cloud.microsoft` and borrows that page's tokens. Your company's policy or conditional access may not allow this. That is a question for your IT, not something code can settle.
2. **The sign-in browser has an open debug port on loopback** (finding F2, not fixed). Any program running on your Mac, under any local account, can attach to it and act as you in Teams. On a Mac that only you use and that runs software you trust, this adds little to what such a program could already do. On a shared machine, do not use the app.
3. **Keep the MCP server and agents off unless you need them.** They are off by default. Once on, an AI agent reads the chats you allow, and text in those chats can steer it. The review step before sending is the control; do not turn review off or grant "free writing" in a chat that has external people in it.
4. **Messages are cached on disk in plain SQLite**, protected only by file permissions and FileVault.
5. **Nothing was run against a real account.** Every finding and every "no issue" statement comes from reading the source and from unit tests. See "What was not checked".

## How the audit was done

- The `security-audit` skill's full workflow was followed with these deviations: reconnaissance was done by one agent instead of four; six hunters covered auth and storage, MCP and agents, web view and browser, rendering and files, calling, and update and supply chain; there were no coverage-critic rounds and no formal coverage ledger; findings were fixed in the target because that was asked for; `cargo check` and `cargo test` ran outside a sandbox after every `build.rs` had been read.
- Nothing was exploited. In the skill's terms all 22 records are "needs validation": established from source, not demonstrated. The severities below are estimates.
- The fixes were reviewed by a separate agent that did not write them. Its findings led to four follow-up commits; what it found and was not fixed is written into the table as limits.
- `cargo audit` ran against `Cargo.lock`. `cargo deny` did not run.
- Each `vendor/` fork except `deep_filter` was compared with its crates.io release.

## Findings

Locations are at the audited commit. Status: **fixed** (commit named), **open** (reason given).

| ID | Severity | Location | What was wrong | Status |
|---|---|---|---|---|
| F1 | Medium | `crates/app-state/src/call/remote_command.rs:150`, `crates/app-base/src/single_instance.rs` | The single-instance socket ran every forwarded call command for any process of the user: join a meeting link without the pre-join screen, unmute, camera on, share the first screen, admit the lobby, write a stats file to a chosen path. A program without microphone, camera or screen permission could use the app's. | **Reduced**, `038dd851`. A running app now only accepts: open the pre-join screen, mute, camera off, stop sharing, hang up. The rest needs `--call-automation` at start. Socket is owner-only, messages are capped. Limit: a program of yours can still start the app itself with that flag when the app is not running. Closing that needs a setting in the UI instead of a flag. |
| F2 | Medium | `crates/browser/src/launch.rs:124` | macOS and Linux: Chrome is started with `--remote-debugging-port` (9222, then lower ports). The port has no authentication. Any local process, also of another local account, can attach and read or drive the signed-in Teams page. Web pages cannot: Chrome refuses them. | **Open.** The fix is `--remote-debugging-pipe`, which replaces the transport of the whole `browser` crate and cannot be tested without a sign-in. |
| F3 | Medium | `crates/mcp/src/policy.rs:79`, `crates/mcp/src/hub.rs:224` | MCP `wait_for_event` showed events when either the chat scope or the channel scope allowed the id, and "all" allows every id. With "all channels, no chats" a client still got the sender and 200 characters of every new chat message. | Fixed, `b70101cb`. |
| F4 | Medium | `crates/app/src/views/meeting_proposal_card.rs:32` | The card for approving an agent's meeting showed three lines of a description of up to 20,000 characters and sent all of it to up to 50 addresses. A steered agent could hide other chats' content below the fold. Needs "organize meetings" on (off by default). | Fixed, `0bc57597`. The card shows the whole description in a scrolling box. The box has no scrollbar or "more below" hint. |
| F5 | Medium | `vendor/gpui-pre/src/elements/img.rs:681` | Animated GIF and WebP from a sender's URL were decoded with no limit on canvas or frame count. A small file could expand to gigabytes each time the chat is shown, and the chat reopens at start. | Fixed, `26825b49` and `65ab3726`. Decoded total capped at 256 MiB and 2000 frames; a frame larger than the budget is refused. A large animation is cut short. |
| F6 | Medium (build) | `vendor/webrtc-sys/build.rs:114` | A cargo build downloads a prebuilt libwebrtc zip from the `livekit/rust-sdks` GitHub releases and links it, with no checksum. The Nix flake pins the hash; cargo builds do not. | **Open.** Needs a pinned hash per platform. |
| F7 | Low | `crates/session/src/native.rs:52`, `vendor/gpui-pre/src/elements/img.rs:640`, `crates/core/src/card_inputs.rs:508`, `crates/core/src/bot_partners.rs:177` | Card pictures must be public HTTPS, but only the first URL was checked. The sender's host could redirect the request to `http://127.0.0.1` or a LAN address. Inline action icons and bot icons skipped the check. Downloads were read in full before the size limit applied. | Fixed, `26825b49`, for work and school accounts. Limits: the host check is by name, so a public name that resolves to a private address still gets a connection attempt (TLS then fails). Personal accounts, and runs with `TEAMS_PAGE_FETCH` set, fetch through the browser page (`crates/session/assets/fetch.js:209`), which still follows redirects and has no streaming cap. |
| F8 | Low | `crates/core/src/adaptive_card.rs:1326` | Card pictures load without a click from any https host the sender names. The sender learns your IP address and when you saw the message. No token or cookie is sent. | **Open.** Needs a product decision: click-to-load, only for installed apps, or through the Teams image proxy. |
| F9 | Low | `crates/app/src/views/conversation/proposal.rs:86` | Send on an agent's message card sent whichever proposal was pending at the click. An agent could replace the text just before you click. | Fixed, `0bc57597`. Buttons act only on the proposal their card showed, and Send needs the proposal to be one second old. Limit: the second counts from when the agent made the proposal, not from when the card was drawn, so a stalled UI shortens it. A click in that second is dropped without feedback. |
| F10 | Low | `crates/core/src/announcement.rs:63` | A received channel announcement could name a local file as its banner. The app read the whole file when the post was drawn: `/dev/zero` fills memory; on Windows a UNC path leaks the NTLM hash. Whether the service passes the field through was not checked. | Fixed, `d973f03a`. |
| F11 | Low | `crates/app/src/mermaid.rs:337` | The Markdown preview rasterized mermaid SVG with a resolver that reads any path an `<image href>` names. A shared file could inject one through the mermaid renderer. Not reproduced. | Fixed, `ade18328`. |
| F12 | Low | `crates/core/src/spans.rs:605` | `font-size` from message HTML was used up to 65535 px as a glyph scale; one character could need gigabytes. Whether the service keeps such a value was not checked. | Fixed, `f88267d9`. Capped at 96 px. |
| F13 | Low | `crates/core/src/links.rs:236` | A link preview card could say `microsoft.com` while the click opened another host (backslash before `@`). | Fixed, `546a3fa2`. An international domain name is now shown in its `xn--` form. |
| F14 | Low | `crates/app-base/src/downloads.rs:392` | Files downloaded from a chat had no macOS quarantine attribute, so Gatekeeper did not check them on first open. | Fixed for macOS file downloads, `e835535f`. Not marked: Windows downloads (no Zone.Identifier), "Save image as", and saved recordings and transcripts. |
| F15 | Low | `crates/calling/src/whiteboard.rs` | A call's Whiteboard button could open a URL chosen by the presenter if it contained the board host as text. | Fixed, `fc0fd5b6` and `a207ecb7`. Only `whiteboard.microsoft.com` counts; if Teams shares boards from another Microsoft host, the button asks the meeting for its board instead. Not checked against a real share. |
| F16 | Low | `crates/calling/src/segmentation/runtime.rs:38` | macOS loaded `libonnxruntime.so` by bare name when background blur started. `dlopen` then also searches the working directory and `~/lib`. | Fixed, `a09fc4d4`. |
| F17 | Low | `crates/app-base/src/release_signature.rs:17` | A Windows or Linux build made with a malformed release key fell back to an all-zero Ed25519 key, for which signatures can be forged. | Fixed, `e4a75977`. |
| F18 | Low | `crates/app-base/src/release_signature.rs:76`, `crates/app/src/views/shell.rs:673` | Windows and Linux: a build without a release key installs whatever is staged in the `update` folder beside the executable. | **Open**, by design: whoever can write that folder can replace the executable. Not reachable on macOS. |
| F19 | Low | `crates/chatsvc/src/caldav/discovery.rs:79` | CalDAV (opt-in): a server answer could move the account password from https to plain http. | Fixed, `d5322d80` and `fc7b277e`. |
| F20 | Low | `crates/mcp/src/auth.rs:50`, `crates/mcp/src/install/file.rs:58` | If the MCP token could not be loaded, the server compared against an empty token. A client config that was world-readable stayed so after the token was written into it. | Fixed, `e8569f0e`. |
| F21 | Info | `.github/workflows/nightly.yml` | The nightly workflow would tag and publish pre-releases from a fork on a timer. Workflows are not active on this fork today. | Fixed, `565caf19`. |
| F22 | Unknown | `crates/agents/src/invocation.rs:219`, `crates/app-base/src/notify/platform/linux_notifications.rs:553` | Windows/WSL: message text is one `wsl.exe` argument for agent profiles that use `{prompt}`; whether `wsl.exe` keeps it as one argument was not established. Linux: notification bodies are not markup-escaped. | **Open.** Neither platform could be tested here; neither applies to macOS. |

### Dependencies

`cargo audit` reported 19 advisories at the audited commit. Commit `4def30ce` updates rustls-webpki, webpki-roots, serde_json, url, tokio, rustix, heapless, rmcp and rusqlite (bundled SQLite). 8 remain:

- `quick-xml` 0.37.5, two denial-of-service advisories (RUSTSEC-2026-0194, -0195). Used only to read answers of a CalDAV server you configure. The fixed version changes the API the CalDAV parser uses; the update was tried and reverted.
- `zip` 0.6.6, six advisories. A build-time dependency of the libwebrtc download (F6) only; not in the app.

21 further warnings are for unmaintained or yanked crates (chrono, zvariant, glib 0.18, serde 1.0.229 and others), none with a known exploit path here.

No git dependencies and no registry other than crates.io. The `vendor/` forks differ from their crates.io releases in UI, text layout, capture and encoder code, a Linux `gsettings` read, and hardening (image size cap, no SVG parsing of remote images). No added network, process or file access was found. `vendor/deep_filter` could not be compared: its release is not on crates.io.

### Hardening notes, not changed

- `crates/chatsvc/src/cards.rs:329`: a bot's task dialog may open any https URL when the app lists no valid domains. Deliberate and tested upstream; fail-closed would match Teams.
- `crates/app-base/src/diagnostics.rs:86`: `diagnostics.log` is always written and holds full request URLs, including pre-authenticated upload URLs. It sits in the app's private folder.
- `crates/app-state/src/call/launcher.rs:413`: call dumps with an unscrubbed timeline are written for every call, in the same folder. Never uploaded.
- `crates/agents/src/context.rs:73`: "send to a session" inserts sender and chat title into the prompt without the untrusted-content wrapper the other prompts use.
- `crates/mcp/src/tools.rs:961`: `schedule_wakeup` has no limit on prompt size or on how often an agent re-arms itself.
- `crates/mcp/src/hub.rs:395`: a free-writing grant is tied to the agent's self-declared name; all MCP clients share one token.
- `crates/agents/src/chat.rs:259`: a chat backend URL may be plain http to any host; the API key would travel in clear text.
- `crates/app-state/src/agents/store.rs:18`, `crates/mcp/src/settings.rs:37`: LLM API keys and the MCP token are plain text in SQLite, not in the keychain.
- `crates/store/src/image_files.rs:143`: image cache files are named by a non-cryptographic hash.
- `scripts/build-macos.sh:146`: a local macOS build is ad-hoc signed without the hardened runtime, with `disable-library-validation`, and loads Homebrew's `libmpv` to play video clips.
- `.github/workflows/`: no action is pinned to a commit SHA.

## Hosts the app contacts

From reading the source. "Automatic" means without a click.

**Microsoft (carry your tokens)**: `teams.cloud.microsoft`, `teams.microsoft.com` and its regional service hosts (chat service, trouter, presence, `asyncgw` for images and files), `graph.microsoft.com`, `login.microsoftonline.com`, `*.asm.skype.com`, `*.sharepoint.com`, `statics.teams.cdn.office.net`, call relays (`*.relay.teams.cloud.microsoft`, `worldaz.tr.teams.microsoft.com`), `whiteboard.microsoft.com`, `teams.live.com` (personal accounts only). Credentialed requests pass one check, `session::trusted_url::may_carry_credentials`: HTTPS, no port, no user info, host on or under `microsoft.com`, `cloud.microsoft`, `microsoft365.com`, `microsoftonline.com`, `office.com`, `office.net`, `office365.com`, `skype.com`, `sharepoint.com`, `onedrive.com`, `live.com`, `mcas.ms`.

**Not Microsoft, automatic**

| Host | Why | What it learns |
|---|---|---|
| `*.giphy.com` | GIFs in messages | IP address, which GIF |
| Any https host named in an adaptive card (pictures, icons, video poster) or as a bot icon | Card content (F8) | IP address, time of display |
| ICE peers and relays in a call | Media | IP address, as in any Teams call |
| Whatever the sign-in Chrome contacts by itself | Chrome's own background traffic (Google update and safe-browsing services) | Depends on Chrome |

**Not Microsoft, only after you act or opt in**

| Host | When |
|---|---|
| `api.github.com/repos/danieldaeschle/rusty-teams/releases` | Update check. Only in a build made by GitHub Actions for a `v*` tag; then on by default every 6 hours, off with Settings or `RUSTY_TEAMS_DISABLE_UPDATES`. **A local build never makes this request.** Windows and Linux then download the signed release from `github.com`; macOS only opens the release page. |
| `github.com/danieldaeschle/rusty-teams` | Help menu, release page, and the "report a bug" button, which opens a pre-filled issue in your browser. |
| `accounts.google.com`, `oauth2.googleapis.com`, `www.googleapis.com` | Google Calendar, if you connect it. |
| Your CalDAV or ICS server | If you add one. |
| `api.anthropic.com`, `api.openai.com`, `openrouter.ai`, or a URL you type; `127.0.0.1:11434` (Ollama) | Agent chat backends, only for a profile you create. They receive the message, up to 20 earlier messages, and what the agent reads through MCP. |
| Any URL you click, a bot's task dialog URL | Opened in your browser or a web view. Schemes are limited to http(s), mailto, tel, sip, callto, msteams and Office schemes. |
| `github.com/livekit/rust-sdks` releases | At build time (F6). |

Nothing was removed from this list by the audit: no host was found that the app contacts for telemetry or for a purpose of its own.

## What is stored on disk

macOS paths; `<data>` is `~/Library/Application Support/RustyTeams` (with an account suffix for a second account). The folder is `0700`.

| What | Where | Protection |
|---|---|---|
| Microsoft access tokens | Memory only | Not written by the app |
| Microsoft sign-in state (cookies, MSAL cache) | The Chrome profile inside `<data>` | Chrome's own; folder `0700` |
| Chats, messages, people, calendar cache, drafts | `<data>/cache.sqlite3` | Plain SQLite, `0600` |
| Images | Image cache folder in `<data>` | Plain files |
| MCP bearer token, agent settings with LLM API keys | `cache.sqlite3`, keys `agents.token`, `agents.settings` | Plain text |
| MCP token for other tools | `~/.claude.json`, `~/.codex/config.toml`, `~/.copilot/mcp-config.json`, `~/.cursor/mcp.json`, only if you click Install | Owner-only after F20 |
| Google refresh token, Google client secret, CalDAV password | macOS keychain | Keychain |
| `diagnostics.log`, crash log, call dumps, call reports | `<data>` | Plain files, never uploaded |
| Downloads | `~/Downloads` | Quarantined after F14 |

## Open risks and decisions for the owner

1. **F2, debug port.** Accept it on a single-user Mac, or ask upstream for `--remote-debugging-pipe`. Do not run the app on a shared machine.
2. **F8, card pictures from any host.** Accept (the official client is assumed to do the same; not verified), or ask for click-to-load.
3. **F6, libwebrtc download.** Accept, or pin a hash. You can also build through the Nix flake, which pins it.
4. **Update channel.** A tagged CI build of this fork would look for updates in the upstream repository. Decide before publishing releases from the fork: point `RELEASES_URL` (`crates/app-base/src/release_feed.rs:21`), the release page, `HELP_URL` and the issue URL at the fork, or keep following upstream. Local builds are not affected.
5. **MCP and agents.** Leave them off, or use them with review on and narrow scopes. "Allow and start" in the agent dialog turns the server and writing on for all clients, not only for that chat.
6. **Company policy.** Confirm that an unofficial client is allowed.
7. **F1, call automation.** The `--call-automation` flag keeps the end-to-end scripts working but can be passed by any program that starts the app. Decide whether to keep it, tie it to debug builds, or make it a setting.
8. **Behaviour changes to know about.** `scripts/call-e2e.mjs` and `call-echo-e2e.mjs` now start the app with `--call-automation`; an app started without it ignores their commands. Send on an agent's card does nothing in the first second after the card appears.

## Tests

Tested: 0.9.0 on macOS. `cargo check --workspace --all-targets` passes. The test suites of the touched crates (`mcp`, `session`, `teams-core`, `app-base`, `chatsvc`, `app-state`, `calling`, `app`) pass except nine tests that also fail on the audited commit on this Mac: two `layout_guard` text viewer tests in `app` (they press Ctrl-A and Ctrl-C), six `re_offer_tests` in `calling`, and `calling`'s `video_loopback`. The tests of `vendor/gpui-pre` do not build in this tree. Windows-only and Linux-only code was not built.

## What was not checked

- No run against a real account, no network capture, no dynamic testing. The app was not started.
- Windows-only code (WebView2, named pipe, toast notifications, WSL agent paths) was read in part and not built. Linux tray and Flatpak code likewise.
- Whether the Teams service passes through the sender-controlled fields behind F10 and F12.
- `vendor/deep_filter` against upstream; third-party crates beyond `cargo audit` (including `rmcp` internals and the Chromium the app drives).
- GitHub repository settings other than "Actions enabled, no workflow active".
- Text renderer and syntax highlighting internals for crashes on hostile input; card widgets beyond images and actions; clipboard write sites; drag and drop.
- The fix in `vendor/gpui-pre/src/elements/img.rs` has no test.
