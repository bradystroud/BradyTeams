---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0044: On macOS, message notifications go to Notification Center

## Context

On macOS every notification was an in-app toast window. Those windows do not show in Notification Center, ignore Focus, and are gone once they time out. Linux already posts message notifications to the desktop's notification service (ADR 0015, ADR 0026); the rules that decide whether to notify are shared.

Teams on the Mac has a setting "Notification style" with "Teams built-in" and "Mac". With "Mac", chat, channel and mention notifications follow the macOS settings, while "incoming calls, requests to join a meeting, and meeting start notifications are not dependent on the OS-level settings, including Focus and Do Not Disturb" ([Microsoft Support: Change your notifications style in Teams](https://support.microsoft.com/office/change-your-notifications-style-in-teams-0da93820-93d0-4da3-86b6-fc28d19908e3)). Microsoft staff confirmed that calls and meeting starts keep the Teams-style card ([Tech Community](https://techcommunity.microsoft.com/discussions/microsoftteams/macos-notifications---callmeeting-notifications-still-using-teams-style/3300519/replies/3328544)).

`UNUserNotificationCenter` only works in a process with a bundle identifier. `cargo run` starts a bare binary, and the framework aborts the process when it is used there.

A delivered notification outlives the process that posted it: it survives a sign-out, an account or org switch (each restarts the app), and a second account's process can run beside the first under the same bundle identifier.

## Decision

- A local setting, Settings > Notifications > Notification style: "macOS (Notification Center)" or "In-app". The default is Notification Center on macOS. Other systems keep their behaviour and do not show the row.
- `rules::decide` still decides whether to notify, the same for both styles. With Notification Center, the toast the stack built is taken out of the stack and posted instead. Title, subtitle, body and the preview setting are those of the Linux notification (`notify::native`, built on `desktop_payload`). Where a notification goes, and what a response may do, is a pure type with the clock passed in (`notify::native_gate`); the macOS calls are in `crates/app/src/notify/center/mac_native.rs`.
- Ring cards and meeting reminders stay in the app with either style, as in Teams. Accept and Decline stay on the ring card.
- Each message is its own notification, grouped by its chat (`threadIdentifier`). An urgent message keeps one identifier, so its reminders every two minutes replace its entry and alert again. Reading the chat here, or on another device, removes that chat's notifications; a chat posted before the sidebar marked it unread gets a grace period of one toast duration. Agent toasts and status changes have threads of their own.
- Actions: Reply (a text field) and Mark as read on chat and channel messages, Mark as read on agent toasts, none on messages from another org. A click opens the chat or the agent proposal. The target travels in `userInfo`, so a click still works after the app's own toast state is gone.
- Responses act only in the session that posted them: the target carries the tenant id and the user id. Another session's click only brings the app forward, and its Reply and Mark as read are ignored. A target that does not decode allows a click into its thread and nothing else. A notification is posted only once the signed-in user is known; until then it waits, and after 20 seconds it shows in the app. Removing a read chat's entries matches the user id alone, so the same user's entries from an earlier run go too: the engine stores the tenant id only once a feature needs it, so a later run can know a tenant id that an earlier one did not. Sign-out (and the next start's sign-out cleanup), an account switch, an org switch and turning "Show message preview" off remove every delivered notification of the app.
- Permission is asked the first time a notification would be shown, not at start. Until the prompt is answered those notifications wait; after 20 seconds without an answer they, and the next ones, show in the app. Denied in System Settings, or no bundle identifier: in-app toasts, and the settings row says why. A refused post shows as an in-app toast. The permission is read again when the app comes to the front and when the notifications settings open.
- A notification's text is built when it is posted, not when its message arrived, so one that waited for the prompt, the user or its sender's picture follows the preview setting of that moment. It is left out when its chat or channel was opened or read in the meantime: a chat read at or after the message's arrival, or a chat or channel that showed as unread since and no longer does. A refused post or a waiting one that falls back to the app is checked the same way. An urgent message's reminders share one identifier, so a post is tracked by its own number until Notification Center takes or refuses it.
- Sound: a native notification carries the macOS default sound when the app would have played its own; a mention plays even inside the sound throttle, since an entry is never joined. The app then plays nothing itself, so Focus can silence it and nothing plays twice. A notification that falls back to the app plays the app's tone then.
- The sender's picture is attached when it is already loaded: decoded off the UI thread within size limits, written as a 128 px PNG into the account's data folder (`notification-pictures`, owner-only), one new file per notification. A sign-out removes the folder with the account.
- A Reply that cannot be sent opens the chat and keeps the text as the chat's draft, unless the chat already has one or is open.

## Consequences

- Focus and Do Not Disturb on the Mac now silence chat notifications, as in Teams with the Mac style. Teams presence "Do not disturb" still suppresses them first, as before.
- The Teams notification tone cannot be used for native notifications: macOS plays only `aiff`, `wav` or `caf` files from the bundle or `~/Library/Sounds`, and the tones are MP3 files downloaded at run time. The chosen tone still plays for in-app toasts.
- A notification for a time-sensitive message (urgent, priority contact) is not marked time-sensitive. That needs an entitlement that an ad-hoc signed build does not have.
- A click on a notification after the app quit starts the app but may not open the chat: macOS hands the click only to a delegate set before launch finishes, and the app sets its delegate when the notification center starts.
- With two accounts running, macOS gives a response to one of the two processes, and which one is not documented. When it is the wrong one, the click only raises that window and an action does nothing.
- Removing all delivered notifications at a sign-out or switch also removes the other running account's.
- A Reply that cannot be sent keeps its text only for a chat that is not open and has no draft. The text of a failed channel reply, or of a reply to a chat that is open or already has a draft, is lost; the app opens the conversation and logs that the reply was not sent.
- A channel reply that the sidebar never marks unread is not known to be read, so its entry stays until the user clears it.
- The app has to run from the `.app` bundle (`scripts/build-macos.sh`) to use Notification Center. `cargo run` logs one line and uses in-app toasts.
