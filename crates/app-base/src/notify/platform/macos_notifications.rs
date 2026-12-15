//! macOS Notification Center through `UNUserNotificationCenter` (ADR 0044).
//!
//! Nothing here asks for permission on its own: the app calls [`MacNotifications::request_access`]
//! the first time a notification would be shown. Without an app bundle the framework raises
//! `NSInternalInconsistencyException` ("bundleProxyForCurrentProcess is nil") and aborts, so
//! [`MacNotifications::start`] gives up when the process has no bundle identifier.
//!
//! Completion handlers and delegate calls arrive on threads of the framework's choosing. They
//! queue [`MacEvent`]s, which the app takes with [`MacNotifications::poll`] on its own thread.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSArray, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSSet, NSString, NSURL,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNErrorCode, UNMutableNotificationContent,
    UNNotification, UNNotificationAction, UNNotificationActionOptions, UNNotificationAttachment,
    UNNotificationCategory, UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNNotificationSound, UNTextInputNotificationAction,
    UNTextInputNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

/// The action id reported for a click on the notification itself.
pub const MAC_OPEN_ACTION: &str = "default";
/// The `userInfo` key whose string value comes back with every response.
pub const MAC_TARGET_KEY: &str = "target";
/// The `userInfo` key naming the session that posted, so removing entries leaves another
/// account's.
pub const MAC_SESSION_KEY: &str = "session";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacAction {
    pub identifier: String,
    pub title: String,
    /// Button title and placeholder of a text field action.
    pub text_input: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacCategory {
    pub identifier: String,
    pub actions: Vec<MacAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacNotification {
    pub identifier: String,
    pub thread_id: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub category: String,
    /// The macOS notification sound. macOS leaves it out under Focus and when the user turned
    /// sounds off for the app.
    pub sound: bool,
    /// Sent back as the response's `target`.
    pub target: String,
    /// The posting session, matched by [`MacNotifications::remove_threads`].
    pub session: String,
    /// An image file shown beside the text. The notification center moves it into its own
    /// store, so every notification needs its own file.
    pub attachment: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacAccess {
    NotDetermined,
    Allowed,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacEvent {
    /// The permission, as read from the settings or answered in the prompt.
    Access(MacAccess),
    /// The notification center took the notification.
    Posted { identifier: String },
    /// The notification center refused it. `not_allowed`: notifications are off for the app.
    Refused {
        identifier: String,
        not_allowed: bool,
    },
    /// A click on a notification ([`MAC_OPEN_ACTION`]) or on one of its actions.
    Response {
        action: String,
        text: Option<String>,
        thread_id: String,
        target: String,
    },
}

type Events = Arc<Mutex<VecDeque<MacEvent>>>;

fn push(events: &Events, event: MacEvent) {
    if let Ok(mut queue) = events.lock() {
        queue.push_back(event);
    }
}

/// The bundle identifier of the running app, `None` for a bare binary (`cargo run`).
pub fn bundle_identifier() -> Option<String> {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|identifier| identifier.to_string())
}

pub struct MacNotifications {
    center: Retained<UNUserNotificationCenter>,
    /// The center holds its delegate weakly; this keeps responses coming for the app's lifetime.
    _delegate: Retained<NotificationDelegate>,
    events: Events,
}

impl MacNotifications {
    /// Becomes the notification center's delegate, registers `categories` and reads the
    /// permission. Shows no prompt. `None` without an app bundle.
    pub fn start(categories: &[MacCategory]) -> Option<Self> {
        let Some(bundle) = bundle_identifier() else {
            log::info!(
                "macOS notifications unavailable: not running from an app bundle, in-app toasts stay"
            );
            return None;
        };
        log::info!("macOS notifications: using Notification Center as {bundle}");
        let events: Events = Arc::default();
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate = NotificationDelegate::new(events.clone());
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let notifications = MacNotifications {
            center,
            _delegate: delegate,
            events,
        };
        notifications.set_categories(categories);
        notifications.refresh_access();
        Some(notifications)
    }

    /// Replaces every registered category, for example with labels in a new language.
    pub fn set_categories(&self, categories: &[MacCategory]) {
        let registered: Vec<Retained<UNNotificationCategory>> =
            categories.iter().map(category).collect();
        self.center
            .setNotificationCategories(&NSSet::from_retained_slice(&registered));
    }

    /// Reads the permission without asking; answers with [`MacEvent::Access`].
    pub fn refresh_access(&self) {
        let events = self.events.clone();
        let completion = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the framework passes a valid settings object for the call.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            push(&events, MacEvent::Access(access_of(status)));
        });
        self.center
            .getNotificationSettingsWithCompletionHandler(&completion);
    }

    /// Shows the permission prompt if the user was never asked; answers with
    /// [`MacEvent::Access`].
    pub fn request_access(&self) {
        log::info!("macOS notifications: asking for permission");
        let events = self.events.clone();
        let completion = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: when not null, `error` is a valid `NSError` for the call.
            if let Some(error) = unsafe { error.as_ref() } {
                log::warn!(
                    "macOS notifications: permission request failed: {}",
                    error.localizedDescription()
                );
            }
            let granted = granted.as_bool();
            log::info!(
                "macOS notifications: permission {}",
                if granted { "granted" } else { "denied" }
            );
            let access = if granted {
                MacAccess::Allowed
            } else {
                MacAccess::Denied
            };
            push(&events, MacEvent::Access(access));
        });
        self.center
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
    }

    /// Delivers right away; answers with [`MacEvent::Posted`] or [`MacEvent::Refused`].
    pub fn post(&self, notification: MacNotification) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&notification.title));
        content.setSubtitle(&NSString::from_str(&notification.subtitle));
        content.setBody(&NSString::from_str(&notification.body));
        content.setThreadIdentifier(&NSString::from_str(&notification.thread_id));
        content.setCategoryIdentifier(&NSString::from_str(&notification.category));
        if notification.sound {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let info = NSDictionary::<NSString, NSString>::from_slices(
            &[
                &*NSString::from_str(MAC_TARGET_KEY),
                &*NSString::from_str(MAC_SESSION_KEY),
            ],
            &[
                &*NSString::from_str(&notification.target),
                &*NSString::from_str(&notification.session),
            ],
        );
        // SAFETY: `userInfo` takes any property-list dictionary; this one maps strings to strings.
        unsafe { content.setUserInfo(&Retained::cast_unchecked::<NSDictionary>(info)) };
        let attached = notification
            .attachment
            .as_ref()
            .and_then(|path| attachment(path))
            .is_some_and(|attachment| {
                content.setAttachments(&NSArray::from_retained_slice(&[attachment]));
                true
            });
        log::info!(
            "macOS notifications: posting (category {}, sound {}, picture {attached})",
            notification.category,
            notification.sound,
        );
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&notification.identifier),
            &content,
            None,
        );
        let (events, identifier) = (self.events.clone(), notification.identifier);
        let completion = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: when not null, `error` is a valid `NSError` for the call.
            let event = match unsafe { error.as_ref() } {
                None => MacEvent::Posted {
                    identifier: identifier.clone(),
                },
                Some(error) => {
                    let not_allowed = error.code() == UNErrorCode::NotificationsNotAllowed.0;
                    log::warn!(
                        "macOS notifications: refused ({}): {}",
                        error.code(),
                        error.localizedDescription()
                    );
                    MacEvent::Refused {
                        identifier: identifier.clone(),
                        not_allowed,
                    }
                }
            };
            push(&events, event);
        });
        self.center
            .addNotificationRequest_withCompletionHandler(&request, Some(&completion));
    }

    /// Takes the delivered notifications of these threads that `session` posted out of
    /// Notification Center.
    pub fn remove_threads(&self, session: String, thread_ids: Vec<String>) {
        if thread_ids.is_empty() {
            return;
        }
        let center = self.center.clone();
        let completion = RcBlock::new(move |delivered: NonNull<NSArray<UNNotification>>| {
            // SAFETY: the framework passes a valid array for the call.
            let delivered = unsafe { delivered.as_ref() };
            let identifiers: Vec<Retained<NSString>> = delivered
                .iter()
                .filter(|notification| {
                    let thread = notification
                        .request()
                        .content()
                        .threadIdentifier()
                        .to_string();
                    thread_ids.contains(&thread)
                        && info_string(notification, MAC_SESSION_KEY) == session
                })
                .map(|notification| notification.request().identifier())
                .collect();
            if identifiers.is_empty() {
                return;
            }
            log::info!(
                "macOS notifications: removing {} of a read chat",
                identifiers.len()
            );
            center.removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(
                &identifiers,
            ));
        });
        self.center
            .getDeliveredNotificationsWithCompletionHandler(&completion);
    }

    pub fn poll(&self) -> Vec<MacEvent> {
        self.events
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default()
    }
}

/// Removes every notification the app has in Notification Center, of every account: for a
/// sign-out, an account or org switch, or message previews turned off. Does nothing outside an
/// app bundle, where the framework would abort the process.
pub fn remove_all_delivered(reason: &str) {
    if bundle_identifier().is_none() {
        return;
    }
    log::info!("macOS notifications: removing all delivered ({reason})");
    UNUserNotificationCenter::currentNotificationCenter().removeAllDeliveredNotifications();
}

/// The app's action id for the one macOS reports: a click on the notification itself becomes
/// [`MAC_OPEN_ACTION`].
fn action_of(identifier: &NSString) -> String {
    // SAFETY: a framework constant, valid for the process's lifetime.
    if identifier == unsafe { UNNotificationDefaultActionIdentifier } {
        MAC_OPEN_ACTION.to_owned()
    } else {
        identifier.to_string()
    }
}

fn access_of(status: UNAuthorizationStatus) -> MacAccess {
    if status == UNAuthorizationStatus::NotDetermined {
        MacAccess::NotDetermined
    } else if status == UNAuthorizationStatus::Denied {
        MacAccess::Denied
    } else {
        // Authorized, provisional and ephemeral all deliver.
        MacAccess::Allowed
    }
}

fn category(spec: &MacCategory) -> Retained<UNNotificationCategory> {
    let actions: Vec<Retained<UNNotificationAction>> = spec
        .actions
        .iter()
        .map(|action| {
            let (identifier, title) = (
                NSString::from_str(&action.identifier),
                NSString::from_str(&action.title),
            );
            // No `Foreground` option: replying and marking as read leave the app where it is.
            let options = UNNotificationActionOptions::empty();
            match &action.text_input {
                Some((button, placeholder)) => Retained::into_super(
                    UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
                        &identifier,
                        &title,
                        options,
                        &NSString::from_str(button),
                        &NSString::from_str(placeholder),
                    ),
                ),
                None => UNNotificationAction::actionWithIdentifier_title_options(
                    &identifier,
                    &title,
                    options,
                ),
            }
        })
        .collect();
    // With previews hidden in System Settings, the sender stays visible, like the app's own
    // "Show message preview" off.
    UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(&spec.identifier),
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        UNNotificationCategoryOptions::HiddenPreviewsShowTitle
            | UNNotificationCategoryOptions::HiddenPreviewsShowSubtitle,
    )
}

fn attachment(path: &std::path::Path) -> Option<Retained<UNNotificationAttachment>> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
    // SAFETY: no options dictionary is passed.
    match unsafe {
        UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
            &NSString::from_str("picture"),
            &url,
            None,
        )
    } {
        Ok(attachment) => Some(attachment),
        Err(error) => {
            log::warn!(
                "macOS notifications: picture not attached: {}",
                error.localizedDescription()
            );
            let _ = std::fs::remove_file(path);
            None
        }
    }
}

fn info_string(notification: &UNNotification, key: &str) -> String {
    let info = notification.request().content().userInfo();
    let key = NSString::from_str(key);
    let key: &AnyObject = &key;
    info.objectForKey(key)
        .and_then(|value| value.downcast::<NSString>().ok())
        .map(|value| value.to_string())
        .unwrap_or_default()
}

struct DelegateIvars {
    events: Events,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and the class does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RustyTeamsNotificationDelegate"]
    #[ivars = DelegateIvars]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let notification = response.notification();
            let action = action_of(&response.actionIdentifier());
            let text = response
                .downcast_ref::<UNTextInputNotificationResponse>()
                .map(|reply| reply.userText().to_string());
            log::info!("macOS notifications: response {action}");
            push(
                &self.ivars().events,
                MacEvent::Response {
                    action,
                    text,
                    thread_id: notification
                        .request()
                        .content()
                        .threadIdentifier()
                        .to_string(),
                    target: info_string(&notification, MAC_TARGET_KEY),
                },
            );
            completion_handler.call(());
        }

        // Without this macOS keeps banners away while the app is in front. The app already left
        // out the chat that is open and in front, as for its own toasts.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion_handler.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }
    }
);

impl NotificationDelegate {
    fn new(events: Events) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { events });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSString;
    use objc2_user_notifications::{
        UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier,
    };

    use super::{MAC_OPEN_ACTION, action_of};

    #[test]
    fn a_click_on_the_notification_reports_the_open_action() {
        // SAFETY: framework constants, valid for the process's lifetime.
        let (default, dismiss) = unsafe {
            (
                UNNotificationDefaultActionIdentifier,
                UNNotificationDismissActionIdentifier,
            )
        };
        assert_eq!(action_of(default), MAC_OPEN_ACTION);
        assert_ne!(action_of(dismiss), MAC_OPEN_ACTION);
        assert_eq!(
            action_of(&NSString::from_str("inline-reply")),
            "inline-reply"
        );
    }
}
