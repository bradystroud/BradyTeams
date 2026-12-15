//! The macOS presenter (ADR 0043): with the notification style "macOS", message toasts go to
//! Notification Center instead of the app's own windows. Whether to notify is decided before,
//! by `rules::decide`, the same way for both styles. Ring and meeting cards stay in the app.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Utc;
use gpui_kit::*;

use super::{NotificationCenter, unread_conversation_ids};
use crate::app_state::AppState;
use crate::data::AvatarState;
use crate::i18n::tr;
use crate::notify::desktop_history::DesktopHistory;
use crate::notify::native::{
    NativeAccess, NativeCategory, NativeLabels, NativeNotification, NativeResponse, NativeTarget,
    Presenter, category_actions, native_notification, native_response, presenter,
};
use crate::notify::platform::{
    MacAccess, MacAction, MacCategory, MacEvent, MacNotification, MacNotifications,
};
use crate::notify::rules::{NotificationStyle, shows_preview};
use crate::notify::stack::ToastModel;
use crate::runtime;

const PICTURE_SIDE: u32 = 128;
const PICTURE_FOLDER: &str = "rusty-teams-notification-pictures";
/// How long the first notifications wait for an answer to the permission prompt. macOS keeps an
/// unanswered prompt in Notification Center; after this they, and the next ones, show in the app
/// until the user answers.
const PROMPT_WAIT: Duration = Duration::from_secs(20);

pub(super) struct MacState {
    notifications: Option<MacNotifications>,
    access: NativeAccess,
    asked: Option<Instant>,
    /// Shown once the permission prompt is answered: in Notification Center, or in the app.
    waiting: Vec<(ToastModel, NativeNotification)>,
    /// Posted, until Notification Center takes or refuses them. A refused one shows in the app.
    in_flight: HashMap<String, ToastModel>,
    /// Chats with notifications in Notification Center, to remove them once the chat is read.
    history: DesktopHistory,
    /// PNG bytes of each sender's picture, with a fingerprint of the picture they came from.
    pictures: HashMap<String, (u64, Vec<u8>)>,
    last_serial: i64,
}

impl MacState {
    pub(super) fn start() -> Self {
        let _ = std::fs::remove_dir_all(picture_folder());
        let notifications = MacNotifications::start(&categories());
        MacState {
            access: if notifications.is_some() {
                // Corrected by the settings read that `start` began; asking again is harmless.
                NativeAccess::NotDetermined
            } else {
                NativeAccess::Unavailable
            },
            notifications,
            asked: None,
            waiting: Vec::new(),
            in_flight: HashMap::new(),
            history: DesktopHistory::default(),
            pictures: HashMap::new(),
            last_serial: 0,
        }
    }

    /// An unanswered prompt counts as denied once [`PROMPT_WAIT`] is over.
    pub(super) fn access(&self) -> NativeAccess {
        match (self.access, self.asked) {
            (NativeAccess::NotDetermined, Some(asked)) if asked.elapsed() >= PROMPT_WAIT => {
                NativeAccess::Denied
            }
            (access, _) => access,
        }
    }

    fn serial(&mut self) -> i64 {
        self.last_serial = Utc::now().timestamp_millis().max(self.last_serial + 1);
        self.last_serial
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

fn picture_folder() -> PathBuf {
    std::env::temp_dir().join(PICTURE_FOLDER)
}

fn native_access(access: MacAccess) -> NativeAccess {
    match access {
        MacAccess::NotDetermined => NativeAccess::NotDetermined,
        MacAccess::Allowed => NativeAccess::Allowed,
        MacAccess::Denied => NativeAccess::Denied,
    }
}

impl NotificationCenter {
    pub fn native_access(&self) -> NativeAccess {
        self.mac.access()
    }

    /// The app's page in System Settings > Notifications.
    pub fn open_system_notification_settings(cx: &mut App) {
        let bundle = crate::notify::platform::bundle_identifier().unwrap_or_default();
        cx.open_url(&format!(
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={bundle}"
        ));
    }

    /// Whether a toast pushed now would go to Notification Center.
    pub(super) fn presents_natively(&self) -> bool {
        presenter(self.settings.style, self.mac.access()) == Presenter::Native
    }

    pub(super) fn relabel_native(&self) {
        if let Some(notifications) = &self.mac.notifications {
            notifications.set_categories(&categories());
        }
    }

    /// Takes toast `id` out of the stack and shows it in Notification Center, when the style and
    /// the permission allow. `false` leaves it to the in-app windows.
    pub(super) fn hand_to_native(&mut self, id: u64, sound: bool, cx: &mut Context<Self>) -> bool {
        let Some(notifications) = &self.mac.notifications else {
            return false;
        };
        let access = self.mac.access();
        if !self.presents_natively() {
            if self.settings.style == NotificationStyle::Native && access == NativeAccess::Denied {
                // Turned back on in System Settings: the next notification goes there again.
                notifications.refresh_access();
            }
            return false;
        }
        let Some(toast) = self.stack.remove(id) else {
            return false;
        };
        if access == NativeAccess::NotDetermined && self.mac.asked.is_none() {
            self.mac.asked = Some(Instant::now());
            notifications.request_access();
        }
        let serial = self.mac.serial();
        let native = native_notification(&toast, shows_preview(&self.settings), sound, serial);
        if access == NativeAccess::NotDetermined {
            self.mac.waiting.push((toast, native));
            return true;
        }
        self.post_native(toast, native, cx);
        true
    }

    fn post_native(
        &mut self,
        toast: ToastModel,
        native: NativeNotification,
        cx: &mut Context<Self>,
    ) {
        let attachment = native
            .sender_id
            .as_deref()
            .and_then(|user_id| self.native_picture(user_id, &native.identifier, cx));
        if native.thread_id == toast.conversation_id && !native.thread_id.is_empty() {
            let unread = unread_conversation_ids(&self.app.read(cx).sidebar)
                .contains(native.thread_id.as_str());
            self.mac.history.published(&native.thread_id, unread);
        }
        let Some(notifications) = &self.mac.notifications else {
            return;
        };
        notifications.post(MacNotification {
            identifier: native.identifier.clone(),
            thread_id: native.thread_id,
            title: native.title,
            subtitle: native.subtitle,
            body: native.body,
            category: native.category.identifier().to_owned(),
            sound: native.sound,
            target: native.target.encode(),
            attachment,
        });
        self.mac.in_flight.insert(native.identifier, toast);
    }

    /// A PNG of the sender's picture in a file of its own: Notification Center moves the file.
    fn native_picture(&mut self, user_id: &str, identifier: &str, cx: &App) -> Option<PathBuf> {
        let state = self.app.read(cx);
        let AvatarState::Ready(photo) = state.directory.avatar(user_id)? else {
            return None;
        };
        let bytes = photo.source_bytes();
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let fingerprint = hasher.finish();
        let png = match self.mac.pictures.get(user_id) {
            Some((known, png)) if *known == fingerprint => png.clone(),
            _ => {
                let png = picture_png(bytes)?;
                self.mac
                    .pictures
                    .insert(user_id.to_owned(), (fingerprint, png.clone()));
                png
            }
        };
        let folder = picture_folder();
        std::fs::create_dir_all(&folder).ok()?;
        let mut name = DefaultHasher::new();
        identifier.hash(&mut name);
        let path = folder.join(format!("{:016x}.png", name.finish()));
        std::fs::write(&path, png).ok()?;
        Some(path)
    }

    /// Removes the Notification Center entries of chats that were read.
    pub(super) fn withdraw_native(&mut self, conversation_ids: Vec<String>) {
        if let Some(notifications) = &self.mac.notifications {
            notifications.remove_threads(conversation_ids);
        }
    }

    /// Chats read since their notification, here or on another device.
    pub(super) fn withdraw_read_native(&mut self, still_unread: &HashSet<&str>) {
        if self.mac.history.is_empty() {
            return;
        }
        let read: Vec<String> = self
            .mac
            .history
            .read_since(still_unread, &HashSet::new())
            .into_iter()
            .filter_map(|key| key.strip_prefix("conversation:").map(str::to_owned))
            .collect();
        self.withdraw_native(read);
    }

    pub(super) fn poll_native(&mut self, cx: &mut Context<Self>) {
        let Some(notifications) = &self.mac.notifications else {
            return;
        };
        if !self.mac.waiting.is_empty() && self.mac.access() == NativeAccess::Denied {
            log::info!(
                "macOS notifications: no answer to the permission prompt yet, in-app toasts"
            );
            for (toast, _) in std::mem::take(&mut self.mac.waiting) {
                self.show_in_app(toast, cx);
            }
            return;
        }
        for event in notifications.poll() {
            match event {
                MacEvent::Access(access) => self.on_native_access(native_access(access), cx),
                MacEvent::Posted { identifier } => {
                    self.mac.in_flight.remove(&identifier);
                }
                MacEvent::Refused {
                    identifier,
                    not_allowed,
                } => {
                    if not_allowed {
                        self.mac.access = NativeAccess::Denied;
                        cx.notify();
                    }
                    if let Some(toast) = self.mac.in_flight.remove(&identifier) {
                        self.show_in_app(toast, cx);
                    }
                }
                MacEvent::Response {
                    action,
                    text,
                    thread_id,
                    target,
                } => {
                    let target = NativeTarget::decode(&target).unwrap_or(NativeTarget {
                        conversation_id: thread_id,
                        message_id: String::new(),
                        is_channel: false,
                        org: None,
                        proposal_id: None,
                    });
                    match native_response(&action, text.as_deref()) {
                        Some(NativeResponse::Open) => self.open_native_target(target, cx),
                        Some(NativeResponse::MarkRead) if !target.conversation_id.is_empty() => {
                            self.mark_conversation_read(&target.conversation_id, cx)
                        }
                        Some(NativeResponse::Reply(text)) => {
                            self.reply_to_native_target(target, text, cx)
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn on_native_access(&mut self, access: NativeAccess, cx: &mut Context<Self>) {
        if access == self.mac.access && self.mac.waiting.is_empty() {
            return;
        }
        self.mac.access = access;
        let waiting = std::mem::take(&mut self.mac.waiting);
        match access {
            NativeAccess::Allowed => {
                for (toast, native) in waiting {
                    // The chat was opened while the prompt was up.
                    if self
                        .environment(&toast.conversation_id, cx)
                        .chat_in_foreground
                    {
                        continue;
                    }
                    self.post_native(toast, native, cx);
                }
            }
            NativeAccess::NotDetermined => self.mac.waiting = waiting,
            NativeAccess::Denied | NativeAccess::Unavailable => {
                for (toast, _) in waiting {
                    self.show_in_app(toast, cx);
                }
            }
        }
        cx.notify();
    }

    fn show_in_app(&mut self, toast: ToastModel, cx: &mut Context<Self>) {
        let id = self.stack.readmit(toast, Instant::now());
        if let Some(model) = self.stack.get_mut(id) {
            model.time = chrono::Local::now()
                .format(crate::format::clock_format())
                .to_string();
        }
        self.sync_windows(cx);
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
            self.mark_conversation_read(&conversation_id, cx);
            return;
        }
        let Some(engine) = engine.filter(|_| !mode.read_only && target.org.is_none()) else {
            self.open_native_target(target, cx);
            return;
        };
        let (conversation_id, message_id) =
            (target.conversation_id.clone(), target.message_id.clone());
        let is_channel = target.is_channel;
        let receiver = runtime::spawn(async move {
            if is_channel {
                engine.reply_to(&conversation_id, &message_id, &text).await
            } else {
                engine.send_message(&conversation_id, &text, None).await
            }
            .map(|_| ())
        });
        cx.spawn(async move |this, cx| {
            let sent = matches!(receiver.await, Ok(Ok(())));
            this.update(cx, |center, cx| {
                if sent {
                    center.mark_conversation_read(&target.conversation_id, cx);
                } else {
                    log::warn!("macOS notifications: the reply was not sent, opening the chat");
                    center.open_native_target(target, cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

fn picture_png(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::imageops::FilterType;

    let picture = image::load_from_memory(bytes).ok()?.resize_to_fill(
        PICTURE_SIDE,
        PICTURE_SIDE,
        FilterType::Lanczos3,
    );
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

#[cfg(test)]
mod tests {
    use super::picture_png;

    #[test]
    fn a_click_on_the_notification_maps_to_open() {
        use crate::notify::native::{NativeResponse, OPEN_ACTION, native_response};
        use crate::notify::platform::MAC_OPEN_ACTION;

        assert_eq!(MAC_OPEN_ACTION, OPEN_ACTION);
        assert_eq!(
            native_response(MAC_OPEN_ACTION, None),
            Some(NativeResponse::Open)
        );
    }

    #[test]
    fn a_sender_picture_becomes_a_square_png() {
        let mut source = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(300, 200, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut source, image::ImageFormat::Png)
            .unwrap();
        let png = picture_png(source.get_ref()).unwrap();
        let picture = image::load_from_memory(&png).unwrap();
        assert_eq!((picture.width(), picture.height()), (128, 128));
        assert!(picture_png(b"not an image").is_none());
    }
}
