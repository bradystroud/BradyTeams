---
status: superseded
date: 2026-12-15
superseded-by: 0045
---

# ADR 0041: On macOS a Chromium sign-in browser is driven over a pipe, not a port

## Context

The app drives its sign-in browser through the DevTools protocol. Chromium offered it on `--remote-debugging-port`, a TCP port on 127.0.0.1 without authentication: any program on the machine, also one of another local user, could attach and read or drive the signed-in Teams page (security audit of December 2026, finding F2). The app also joined a browser it found on that port after a restart, so it had to work out whose browser that was (ADR 0030).

Options were: keep the port and accept the risk, keep the port and filter by the owner of each connection (Chromium has no such switch), or `--remote-debugging-pipe`, where Chromium reads commands on file descriptor 3 and writes answers on 4 and opens no socket.

## Decision

- On macOS a Chromium browser is started with `--remote-debugging-pipe`. The app holds the only two pipe ends. `Config::debug_pipe` says which browsers this applies to.
- One connection serves the whole app. A tab channel of the session layer is a flat session (`Target.attachToTarget` with `flatten`) instead of a socket of its own; `Target.getTargets`, `Target.createTarget` and `Target.closeTarget` replace the `/json` HTTP endpoints.
- The app never joins a running browser. Before a start it stops every Chromium whose command line names the account's profile (SIGTERM, then SIGKILL): a browser left there would take over the new start through Chromium's profile lock and answer on no pipe of ours. That also ends a browser an older version left running with an open port.
- Only a process that is a Chromium and still names the profile is signalled; this is asked again right before each signal.
- An app process locks `<profile>.claim` before it stops or starts a browser on the profile and keeps the lock until it exits. A second app process on the same profile (`--database` skips the single-instance check) gets an error instead of ending the first one's browser. The empty file stays after a sign-out.
- The browser quits when the pipe closes, so it does not outlive the app.
- Firefox-based browsers keep `--remote-debugging-port`: WebDriver BiDi has no pipe transport. Linux, Windows and WSL keep the port as well: the Linux identity broker (ADR 0028) and parking (ADR 0022) read it, a Flatpak browser is started through `flatpak-spawn`, and under WSL the browser is a Windows process.
- With no sign-in browser installed the app reports that. It no longer connects to whatever listens on port 9222. `--endpoint` still attaches to a browser the user started with a debugging port.

## Consequences

- On macOS with a Chromium browser no local program can attach to the signed-in page through DevTools, and the ports of ADR 0030 are unused there. Accounts still run side by side: each has its own profile and its own pipe.
- A second app process on the same profile no longer shares the first one's browser: it cannot sign in while the first runs.
- An app that crashed or was killed takes its browser with it. The next start launches a fresh one, which costs a page load. The sign-in survives: the MSAL key cookie gets its expiry while the page is signed in (`crates/session/src/msal_key.rs`).
- `teams-probe` and the scripts under `scripts/` cannot attach to the app's own browser on macOS. They need a browser started by hand with a debugging port, as `--endpoint` does.
- Whoever picks a Firefox-based sign-in browser on macOS, and every Linux user, still has the open port of finding F2.
- A pipe on Linux needs the broker and parking moved to the shared connection and the two descriptors passed through `flatpak-spawn --forward-fd`. Not done here.
