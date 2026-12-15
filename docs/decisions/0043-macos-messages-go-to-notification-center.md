---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0043: On macOS, message notifications go to Notification Center

## Context

On macOS every notification was an in-app toast window. Those windows do not show in Notification Center, ignore Focus, and are gone once they time out. Linux already posts message notifications to the desktop's notification service (ADR 0015, ADR 0026); the rules that decide whether to notify are shared.

Teams on the Mac has a setting "Notification style" with "Teams built-in" and "Mac". With "Mac", chat, channel and mention notifications follow the macOS settings, while "incoming calls, requests to join a meeting, and meeting start notifications are not dependent on the OS-level settings, including Focus and Do Not Disturb" ([Microsoft Support: Change your notifications style in Teams](https://support.microsoft.com/office/change-your-notifications-style-in-teams-0da93820-93d0-4da3-86b6-fc28d19908e3)). Microsoft staff confirmed that calls and meeting starts keep the Teams-style card ([Tech Community](https://techcommunity.microsoft.com/discussions/microsoftteams/macos-notifications---callmeeting-notifications-still-using-teams-style/3300519/replies/3328544)).

`UNUserNotificationCenter` only works in a process with a bundle identifier. `cargo run` starts a bare binary, and the framework aborts the process when it is used there.

## Decision

- A local setting, Settings > Notifications > Notification style: "macOS (Notification Center)" or "In-app". The default is Notification Center on macOS. Other systems keep their behaviour and do not show the row.
- `rules::decide` still decides whether to notify, the same for both styles. With Notification Center, the toast the stack built is taken out of the stack and posted instead (`crates/app/src/notify/center/mac_native.rs`). Title, subtitle, body and the preview setting are those of the Linux notification (`notify::native`, built on `desktop_payload`).
- Ring cards and meeting reminders stay in the app with either style, as in Teams. Accept and Decline stay on the ring card.
- Each message is its own notification, grouped by its chat (`threadIdentifier`). Reading the chat here, or on another device, removes that chat's notifications. Agent toasts and status changes have threads of their own.
- Actions: Reply (a text field) and Mark as read on chat and channel messages, Mark as read on agent toasts, none on messages from another org. A click opens the chat or the agent proposal. The target travels in `userInfo`, so a click still works after the app's own toast state is gone.
- Permission is asked the first time a notification would be shown, not at start. Until the prompt is answered those notifications wait; after 20 seconds without an answer they, and the next ones, show in the app. Denied in System Settings, or no bundle identifier: in-app toasts, and the settings row says why. A refused post shows as an in-app toast.
- Sound: a native notification carries the macOS default sound when the app would have played its own. The app then plays nothing itself, so Focus can silence it and nothing plays twice.
- The sender's picture is attached when it is already loaded, as a 128 px PNG in the temp folder.

## Consequences

- Focus and Do Not Disturb on the Mac now silence chat notifications, as in Teams with the Mac style. Teams presence "Do not disturb" still suppresses them first, as before.
- The Teams notification tone cannot be used for native notifications: macOS plays only `aiff`, `wav` or `caf` files from the bundle or `~/Library/Sounds`, and the tones are MP3 files downloaded at run time. The chosen tone still plays for in-app toasts.
- A notification for a time-sensitive message (urgent, priority contact) is not marked time-sensitive. That needs an entitlement that an ad-hoc signed build does not have.
- A click on a notification after the app quit starts the app but may not open the chat: macOS hands the click only to a delegate set before launch finishes, and the app sets its delegate when the notification center starts.
- The app has to run from the `.app` bundle (`scripts/build-macos.sh`) to use Notification Center. `cargo run` logs one line and uses in-app toasts.
