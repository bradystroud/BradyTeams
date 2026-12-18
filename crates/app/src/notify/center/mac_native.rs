//! The macOS presenter (ADR 0044): with the notification style "macOS", message toasts go to
//! Notification Center instead of the app's own windows. Whether to notify is decided before, by
//! `rules::decide`, the same way for both styles. Where a notification goes and what a response
//! may do is `notify::native_gate`; this file does the macOS calls. Ring and meeting cards stay
//! in the app.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use gpui_kit::*;
use store::DraftRecord;
use store::account::Account;
use teams_core::Draft;

use super::{NotificationCenter, unread_conversation_ids};
use crate::app_state::AppState;
use crate::data::AvatarState;
use crate::i18n::tr;
use crate::notify::native::{
    NativeAccess, NativeCategory, NativeLabels, NativeNotification, NativeSession, NativeTarget,
    PICTURE_FOLDER, category_actions,
};
use crate::notify::native_gate::{
    Alert, NativeAct, NativeGate, NativeStatus, Pending, Route, native_act, read_since_arrival,
};
use crate::notify::platform::{
    MacAccess, MacAction, MacCategory, MacEvent, MacNotification, MacNotifications,
    remove_all_delivered,
};
use crate::notify::rules::shows_preview;
use crate::outgoing::Outgoing;
use crate::runtime;

const PICTURE_SIDE: u32 = 128;
/// Sender pictures come from other people: they are decoded off the UI thread, within these.
const PICTURE_MAX_SIDE: u32 = 4096;
const PICTURE_MAX_ALLOC: u64 = 64 * 1024 * 1024;
/// Where the engine keeps the signed-in user's tenant id (`crates/core/src/engine.rs`).
const META_TENANT_ID: &str = "me_tenant_id";
/// How often the main window is checked for coming to the front, to read the permission again.
const ACTIVATION_CHECK: Duration = Duration::from_secs(1);
const DRAFT_PREVIEW_CHARS: usize = 200;

pub(super) struct MacState {
    notifications: Option<MacNotifications>,
    gate: NativeGate,
    /// The signed-in session, kept once known, so a target and the check of its response agree.
    session: NativeSession,
    picture_folder: Option<PathBuf>,
    /// PNG bytes of each sender's picture, with a fingerprint of the picture they came from.
    pictures: HashMap<String, (u64, Vec<u8>)>,
    picture_count: u64,
    /// The last "Show message preview" seen: turning it off removes what is in Notification Center.
    preview_on: Option<bool>,
    window_active: bool,
    activation_checked: Option<Instant>,
}

impl MacState {
    pub(super) fn start(account: &Account) -> Self {
        let picture_folder = account
            .data_local_dir()
            .map(|folder| folder.join(PICTURE_FOLDER));
        if let Some(folder) = &picture_folder {
            // Pictures that Notification Center refused or never took.
            let _ = std::fs::remove_dir_all(folder);
        }
        let notifications = MacNotifications::start(&categories());
        MacState {
            gate: NativeGate::new(notifications.is_some()),
            notifications,
            session: NativeSession::default(),
            picture_folder,
            pictures: HashMap::new(),
            picture_count: 0,
            preview_on: None,
            window_active: false,
            activation_checked: None,
        }
    }
}

fn categories() -> Vec<MacCategory> {
    let labels = NativeLabels {
        reply: tr("notify.reply"),
        send: tr("common.send"),
        reply_placeholder: tr("notify.reply_placeholder"),
        mark_read: tr("notify.mark_read"),
    };
    NativeCategory::ALL
        .iter()
        .map(|category| MacCategory {
            identifier: category.identifier().to_owned(),
            actions: category_actions(*category, &labels)
                .into_iter()
                .map(|action| MacAction {
                    identifier: action.id.to_owned(),
                    title: action.title,
                    text_input: action.text_input,
                })
                .collect(),
        })
        .collect()
}

fn native_access(access: MacAccess) -> NativeAccess {
    match access {
        MacAccess::NotDetermined => NativeAccess::NotDetermined,
        MacAccess::Allowed => NativeAccess::Allowed,
        MacAccess::Denied => NativeAccess::Denied,
    }
}

fn mac_notification(
    native: NativeNotification,
    post: u64,
    attachment: Option<PathBuf>,
) -> MacNotification {
    MacNotification {
        category: native.category.identifier().to_owned(),
        target: native.target.encode(),
        session: native.target.session.removal_key().to_owned(),
        identifier: native.identifier,
        thread_id: native.thread_id,
        title: native.title,
        subtitle: native.subtitle,
        body: native.body,
        sound: native.sound,
        post,
        attachment,
    }
}

enum Picture {
    Ready(Vec<u8>),
    Convert {
        user_id: String,
        fingerprint: u64,
        bytes: Vec<u8>,
    },
}

impl NotificationCenter {
    pub fn native_status(&self) -> NativeStatus {
        self.mac.gate.status(self.settings.style)
    }

    /// The app's page in System Settings > Notifications.
    pub fn open_system_notification_settings(cx: &mut App) {
        let bundle = crate::notify::platform::bundle_identifier().unwrap_or_default();
        cx.open_url(&format!(
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={bundle}"
        ));
    }

    /// Reads the permission again: the user may have answered the prompt or changed System
    /// Settings. The answer arrives as an event.
    pub fn refresh_native_access(&self) {
        if let Some(notifications) = &self.mac.notifications {
            notifications.refresh_access();
        }
    }

    /// Whether a toast pushed now would go to Notification Center.
    pub(super) fn presents_natively(&self) -> bool {
        self.mac
            .gate
            .presents_natively(self.settings.style, Instant::now())
    }

    pub(super) fn relabel_native(&self) {
        if let Some(notifications) = &self.mac.notifications {
            notifications.set_categories(&categories());
        }
    }

    fn native_session(&mut self, cx: &App) -> NativeSession {
        if !self.mac.session.is_known() {
            let state = self.app.read(cx);
            self.mac.session = NativeSession {
                tenant_id: state
                    .store
                    .meta(META_TENANT_ID)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                user_id: state
                    .directory
                    .me
                    .as_ref()
                    .map(|me| me.user_id.clone())
                    .unwrap_or_default(),
            };
        }
        self.mac.session.clone()
    }

    /// Takes toast `id` out of the stack and shows it in Notification Center, when the style and
    /// the permission allow. `false` leaves it to the in-app windows, which play `alert`.
    pub(super) fn hand_to_native(&mut self, id: u64, alert: Alert, cx: &mut Context<Self>) -> bool {
        if self.mac.notifications.is_none() {
            return false;
        }
        if !self.presents_natively() {
            if self.mac.gate.wants_refresh(self.settings.style) {
                // Turned back on in System Settings: the next notification goes there again.
                self.refresh_native_access();
            }
            return false;
        }
        let Some(toast) = self.stack.remove(id) else {
            return false;
        };
        let serial = self.mac.gate.serial(Utc::now().timestamp_millis());
        let unread = unread_conversation_ids(&self.app.read(cx).sidebar)
            .contains(toast.conversation_id.as_str());
        let pending = Pending::new(toast, alert, Utc::now(), serial, unread);
        if self.native_session(cx).is_known() {
            self.dispatch(pending, cx);
        } else {
            // Its entry must name the session, or neither a reply nor a removal could match it.
            self.mac.gate.hold(pending, Instant::now());
        }
        true
    }

    fn dispatch(&mut self, pending: Pending, cx: &mut Context<Self>) {
        match self.mac.gate.route(self.settings.style, Instant::now()) {
            Route::Post => self.post_native(pending, cx),
            Route::Wait { ask } => {
                if ask && let Some(notifications) = &self.mac.notifications {
                    notifications.request_access();
                }
                self.mac.gate.wait(pending);
            }
            Route::InApp => self.show_in_app(vec![pending], cx),
        }
    }

    fn post_native(&mut self, pending: Pending, cx: &mut Context<Self>) {
        let picture = pending
            .toast
            .sender_id
            .as_deref()
            .and_then(|user_id| self.sender_picture(user_id, cx));
        let post = self.mac.gate.send(pending, Instant::now());
        match picture {
            None => self.deliver(post, None, cx),
            Some(Picture::Ready(png)) => {
                let file = self.picture_file(&png);
                self.deliver(post, file, cx);
            }
            Some(Picture::Convert {
                user_id,
                fingerprint,
                bytes,
            }) => {
                cx.spawn(async move |this, cx| {
                    let png = cx
                        .background_executor()
                        .spawn(async move { picture_png(&bytes) })
                        .await;
                    this.update(cx, |center, cx| {
                        if let Some(png) = &png {
                            center
                                .mac
                                .pictures
                                .insert(user_id, (fingerprint, png.clone()));
                        }
                        let file = png.and_then(|png| center.picture_file(&png));
                        center.deliver(post, file, cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// Hands post `post` to Notification Center. Its content is built now, with the preview
    /// setting and session of this moment: it may have waited for the prompt or its picture. A
    /// chat opened or read in the meantime gets no entry.
    fn deliver(&mut self, post: u64, attachment: Option<PathBuf>, cx: &mut Context<Self>) {
        let pending = self.mac.gate.in_flight(post).cloned();
        let Some(pending) = pending.filter(|pending| !self.opened_or_read(pending, cx)) else {
            self.mac.gate.delivered(post);
            if let Some(file) = attachment {
                let _ = std::fs::remove_file(file);
            }
            return;
        };
        let session = self.native_session(cx);
        let native = pending.notification(shows_preview(&self.settings), &session);
        if let Some(notifications) = &self.mac.notifications {
            notifications.post(mac_notification(native, post, attachment));
        }
    }

    fn sender_picture(&self, user_id: &str, cx: &App) -> Option<Picture> {
        let AvatarState::Ready(photo) = self.app.read(cx).directory.avatar(user_id)? else {
            return None;
        };
        let bytes = photo.source_bytes();
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let fingerprint = hasher.finish();
        Some(match self.mac.pictures.get(user_id) {
            Some((known, png)) if *known == fingerprint => Picture::Ready(png.clone()),
            _ => Picture::Convert {
                user_id: user_id.to_owned(),
                fingerprint,
                bytes: bytes.to_vec(),
            },
        })
    }

    /// A file of its own for one notification: Notification Center moves it into its store.
    fn picture_file(&mut self, png: &[u8]) -> Option<PathBuf> {
        let folder = self.mac.picture_folder.clone()?;
        self.mac.picture_count += 1;
        let path = folder.join(format!(
            "{}-{}.png",
            std::process::id(),
            self.mac.picture_count
        ));
        match write_private_file(&folder, &path, png) {
            Ok(()) => Some(path),
            Err(error) => {
                log::warn!("macOS notifications: picture not written: {error}");
                None
            }
        }
    }

    /// Takes the chats' entries out of Notification Center, this run's and earlier runs' of the
    /// same user, and drops their messages still waiting to be posted.
    pub(super) fn withdraw_native(&mut self, conversation_ids: Vec<String>, cx: &App) {
        for conversation_id in &conversation_ids {
            self.mac.gate.forget_conversation(conversation_id);
        }
        self.remove_threads(conversation_ids, cx);
    }

    /// Chats read since their notification, here or on another device.
    pub(super) fn withdraw_read_native(&mut self, still_unread: &HashSet<&str>, cx: &App) {
        self.mac.gate.observe_unread(still_unread);
        if !self.mac.gate.has_posted() {
            return;
        }
        let read = self.mac.gate.read_since(still_unread, Instant::now());
        self.remove_threads(read, cx);
    }

    fn remove_threads(&mut self, conversation_ids: Vec<String>, cx: &App) {
        if conversation_ids.is_empty() {
            return;
        }
        let session = self.native_session(cx);
        if !session.is_known() {
            return;
        }
        if let Some(notifications) = &self.mac.notifications {
            notifications.remove_threads(session.removal_key().to_owned(), conversation_ids);
        }
    }

    pub(super) fn poll_native(&mut self, cx: &mut Context<Self>) {
        if self.mac.notifications.is_none() {
            return;
        }
        self.watch_preview_setting();
        self.watch_activation(cx);
        if self.mac.gate.has_held() {
            let known = self.native_session(cx).is_known();
            let released = self.mac.gate.release(known, Instant::now());
            for pending in released.ready {
                self.dispatch(pending, cx);
            }
            if !released.in_app.is_empty() {
                log::info!("macOS notifications: signed-in user still unknown, in-app toasts");
                self.show_in_app(released.in_app, cx);
            }
        }
        let expired = self.mac.gate.expired(Instant::now());
        if !expired.is_empty() {
            log::info!(
                "macOS notifications: no answer to the permission prompt yet, in-app toasts"
            );
            self.show_in_app(expired, cx);
            cx.notify();
        }
        let events = self
            .mac
            .notifications
            .as_ref()
            .map(MacNotifications::poll)
            .unwrap_or_default();
        for event in events {
            match event {
                MacEvent::Access(access) => self.on_native_access(native_access(access), cx),
                MacEvent::Posted { post } => {
                    self.mac.gate.delivered(post);
                }
                MacEvent::Refused { post, not_allowed } => {
                    if let Some(pending) = self.mac.gate.refused(post, not_allowed) {
                        self.show_in_app(vec![pending], cx);
                    }
                    if not_allowed {
                        cx.notify();
                    }
                }
                MacEvent::Response {
                    action,
                    text,
                    thread_id,
                    target,
                } => self.on_native_response(&action, text.as_deref(), &target, &thread_id, cx),
            }
        }
    }

    fn on_native_response(
        &mut self,
        action: &str,
        text: Option<&str>,
        target: &str,
        thread_id: &str,
        cx: &mut Context<Self>,
    ) {
        let session = self.native_session(cx);
        match native_act(action, text, target, thread_id, &session) {
            NativeAct::Open(target) => self.open_native_target(target, cx),
            NativeAct::MarkRead(target) => {
                let source = self.native_target_state(&target, cx);
                self.mark_conversation_read(&target.conversation_id, &source, cx)
            }
            NativeAct::Reply(target, text) => self.reply_to_native_target(target, text, cx),
            NativeAct::Raise => {
                log::info!("macOS notifications: from another session, only raising the window");
                self.raise_main_window(cx);
            }
            NativeAct::Ignore => {
                log::info!("macOS notifications: response {action} not acted on");
            }
        }
    }

    /// Turning "Show message preview" off, here or on another device, also clears the texts
    /// already in Notification Center.
    fn watch_preview_setting(&mut self) {
        let on = shows_preview(&self.settings);
        if self.mac.preview_on == Some(true) && !on {
            remove_all_delivered("message preview turned off");
        }
        self.mac.preview_on = Some(on);
    }

    /// Coming back to the app is when a user has just changed System Settings.
    fn watch_activation(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self
            .mac
            .activation_checked
            .is_some_and(|checked| now.duration_since(checked) < ACTIVATION_CHECK)
        {
            return;
        }
        self.mac.activation_checked = Some(now);
        let active = self.main_window_active(cx);
        if active && !self.mac.window_active {
            self.refresh_native_access();
        }
        self.mac.window_active = active;
    }

    fn on_native_access(&mut self, access: NativeAccess, cx: &mut Context<Self>) {
        let style = self.settings.style;
        let before = self.mac.gate.status(style);
        let flush = self.mac.gate.answered(access, style, Instant::now());
        if before != self.mac.gate.status(style) {
            log::info!(
                "macOS notifications: permission {access:?}, {:?}",
                self.mac.gate.status(style)
            );
        }
        // `deliver` leaves out chats opened or read while the prompt was up.
        for pending in flush.post {
            self.post_native(pending, cx);
        }
        if !flush.in_app.is_empty() {
            self.show_in_app(flush.in_app, cx);
        }
        if before != self.mac.gate.status(style) {
            cx.notify();
        }
    }

    /// The fallback: the toasts join the in-app stack and play their sound once, as they would
    /// have on arrival. Chats opened or read since are left out.
    fn show_in_app(&mut self, pending: Vec<Pending>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let time = chrono::Local::now()
            .format(crate::format::clock_format())
            .to_string();
        let mut alert = Alert::Silent;
        for pending in pending {
            if self.opened_or_read(&pending, cx) {
                continue;
            }
            alert = alert.max(pending.alert);
            let id = self.stack.readmit(pending.toast, now);
            if let Some(model) = self.stack.get_mut(id) {
                model.time = time.clone();
            }
        }
        if !self.app.read(cx).mode.demo {
            match alert {
                Alert::Urgent => self.play_urgent_sound(cx),
                Alert::Sound => self.play_notification_sound(cx),
                Alert::Silent => {}
            }
        }
        self.sync_windows(cx);
    }

    /// Open in front now, or read here or on another device since the message arrived: chats
    /// and channels.
    fn opened_or_read(&mut self, pending: &Pending, cx: &mut Context<Self>) -> bool {
        let conversation_id = &pending.toast.conversation_id;
        if pending.toast.agent.is_some() || conversation_id.is_empty() {
            return false;
        }
        if self.environment(conversation_id, cx).chat_in_foreground {
            return true;
        }
        let sidebar = &self.app.read(cx).sidebar;
        let chat_read_at = sidebar
            .chats
            .iter()
            .find(|chat| chat.id == *conversation_id)
            .and_then(|chat| chat.last_read_at);
        read_since_arrival(pending, &unread_conversation_ids(sidebar), chat_read_at)
    }

    fn open_native_target(&mut self, target: NativeTarget, cx: &mut Context<Self>) {
        if let Some(proposal_id) = &target.proposal_id {
            crate::agent_api::mark_proposal_seen(proposal_id, cx);
        }
        if let Some(org) = target.org {
            self.raise_main_window(cx);
            self.app.update(cx, |state, cx| {
                state.switch_org(&org, Some(&target.conversation_id), cx)
            });
            return;
        }
        self.open_conversation(&target.conversation_id, target.message_id, cx);
    }

    /// The loaded org a native notification came from; the window's own state when it names
    /// no org or an org that is not loaded.
    fn native_target_state(&self, target: &NativeTarget, cx: &App) -> Entity<AppState> {
        target
            .org
            .as_ref()
            .and_then(|org| {
                self.sources.iter().find(|source| {
                    source
                        .state
                        .read(cx)
                        .orgs
                        .current()
                        .is_some_and(|current| current.id == org.id)
                })
            })
            .map_or_else(|| self.app.clone(), |source| source.state.clone())
    }

    fn reply_to_native_target(
        &mut self,
        target: NativeTarget,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        if mode.demo && target.org.is_none() {
            let conversation_id = target.conversation_id.clone();
            self.app.update(cx, |state: &mut AppState, cx| {
                state.demo_reply(&conversation_id, &text, cx)
            });
            let app = self.app.clone();
            self.mark_conversation_read(&conversation_id, &app, cx);
            return;
        }
        let Some(engine) = engine.filter(|_| !mode.read_only && target.org.is_none()) else {
            self.open_native_target(target, cx);
            return;
        };
        let (conversation_id, message_id) =
            (target.conversation_id.clone(), target.message_id.clone());
        let (is_channel, sent_text) = (target.is_channel, text.clone());
        let receiver = runtime::spawn(async move {
            if is_channel {
                engine
                    .reply_to(&conversation_id, &message_id, &sent_text)
                    .await
            } else {
                engine
                    .send_message(&conversation_id, &sent_text, None)
                    .await
            }
            .map(|_| ())
        });
        cx.spawn(async move |this, cx| {
            let sent = matches!(receiver.await, Ok(Ok(())));
            this.update(cx, |center, cx| {
                if sent {
                    let app = center.app.clone();
                    center.mark_conversation_read(&target.conversation_id, &app, cx);
                    return;
                }
                let kept = !target.is_channel
                    && center.keep_reply_as_draft(&target.conversation_id, &text, cx);
                log::warn!(
                    "macOS notifications: the reply was not sent, opening the chat (text kept as draft: {kept})"
                );
                center.open_native_target(target, cx);
            })
            .ok();
        })
        .detach();
    }

    /// A reply that could not be sent waits in the chat's composer. Not when the chat already
    /// has a draft, or is open: there the composer holds its own text and would overwrite it.
    fn keep_reply_as_draft(
        &mut self,
        conversation_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.app.read(cx);
        let open = state
            .selection
            .as_ref()
            .is_some_and(|selection| selection.conversation_id() == conversation_id);
        if open || !matches!(state.store.draft(conversation_id), Ok(None)) {
            return false;
        }
        let outgoing = Outgoing {
            draft: Draft::plain(text),
            subject: None,
            mentions: Vec::new(),
            reply: None,
            edit: None,
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
            banner: None,
        };
        let Some(stored) = crate::stored_outgoing::encode(&outgoing) else {
            return false;
        };
        let preview: String = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(DRAFT_PREVIEW_CHARS)
            .collect();
        let record = DraftRecord {
            conversation_id: conversation_id.to_owned(),
            payload: stored.payload,
            preview,
            images: stored.images,
            updated_at: Utc::now(),
        };
        if state.store.save_draft(&record).is_err() {
            return false;
        }
        self.app
            .update(cx, |state, cx| state.refresh_local_previews(cx));
        true
    }
}

/// Only the owner may read the folder and the file, and an existing file is never written
/// through: a link planted at the path fails instead.
fn write_private_file(folder: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

/// A square PNG of a sender's picture. Runs on a background thread: the image comes from
/// someone else, so its size and allocations are capped.
fn picture_png(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::imageops::FilterType;

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(PICTURE_MAX_SIDE);
    limits.max_image_height = Some(PICTURE_MAX_SIDE);
    limits.max_alloc = Some(PICTURE_MAX_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let picture =
        reader
            .decode()
            .ok()?
            .resize_to_fill(PICTURE_SIDE, PICTURE_SIDE, FilterType::Lanczos3);
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::{PICTURE_MAX_SIDE, mac_notification, picture_png, write_private_file};
    use crate::notify::native::{
        NativeCategory, NativeNotification, NativeSession, NativeTarget, OPEN_ACTION,
    };
    use crate::notify::native_gate::{NativeAct, native_act};
    use crate::notify::platform::MAC_OPEN_ACTION;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut source = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut source, image::ImageFormat::Png)
            .unwrap();
        source.into_inner()
    }

    #[test]
    fn a_sender_picture_becomes_a_square_png() {
        let picture = image::load_from_memory(&picture_png(&png(300, 200)).unwrap()).unwrap();
        assert_eq!((picture.width(), picture.height()), (128, 128));
        assert!(picture_png(b"not an image").is_none());
    }

    #[test]
    fn an_oversized_picture_is_not_decoded() {
        assert!(picture_png(&png(PICTURE_MAX_SIDE + 1, 1)).is_none());
    }

    #[test]
    fn a_picture_file_is_private_and_never_written_through() {
        let root =
            std::env::temp_dir().join(format!("rusty-teams-picture-test-{}", std::process::id()));
        let folder = root.join("pictures");
        let path = folder.join("one.png");
        write_private_file(&folder, &path, b"png").unwrap();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&path), 0o600);
        assert!(write_private_file(&folder, &path, b"other").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"png");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The platform layer reports a click as [`MAC_OPEN_ACTION`] (tested there against Apple's
    /// constant); here that id has to open the chat in the posting session.
    #[test]
    fn a_click_reported_by_macos_opens_the_chat() {
        assert_eq!(MAC_OPEN_ACTION, OPEN_ACTION);
        let session = NativeSession {
            tenant_id: "tenant-a".into(),
            user_id: "u-dana".into(),
        };
        let target = r#"{"conversation_id":"19:chat","message_id":"m1","session":{"tenant_id":"tenant-a","user_id":"u-dana"}}"#;
        let NativeAct::Open(open) = native_act(MAC_OPEN_ACTION, None, target, "19:chat", &session)
        else {
            panic!("a click opens the chat");
        };
        assert_eq!(
            (open.conversation_id.as_str(), open.message_id.as_str()),
            ("19:chat", "m1")
        );
    }

    /// What `remove_threads` compares: an entry posted before the tenant id was stored still
    /// matches the same user in a later run, and never another user.
    #[test]
    fn a_later_run_of_the_same_user_matches_the_entries_for_removal() {
        let posted_by = |tenant: &str, user: &str| {
            let mut target = NativeTarget::conversation("19:chat");
            target.session = NativeSession {
                tenant_id: tenant.into(),
                user_id: user.into(),
            };
            let native = NativeNotification {
                identifier: "19:chat|m1|1".into(),
                thread_id: "19:chat".into(),
                title: String::new(),
                subtitle: String::new(),
                body: String::new(),
                category: NativeCategory::Message,
                sound: false,
                sender_id: None,
                target,
            };
            mac_notification(native, 1, None).session
        };
        let earlier_run = posted_by("", "u-dana");
        let later_run = NativeSession {
            tenant_id: "tenant-a".into(),
            user_id: "u-dana".into(),
        };
        assert_eq!(earlier_run, later_run.removal_key());
        assert_ne!(posted_by("tenant-a", "u-priya"), later_run.removal_key());
    }
}
