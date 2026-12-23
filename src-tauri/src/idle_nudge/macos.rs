//! Idle Nudges through `UNUserNotificationCenter`, as verified in
//! `docs/spikes/macos-idle-nudge-notifications.md`.

use super::{
    IdleNudge, IdleNudgeAction, IdleNudgeEvent, IdleNudgeNotifier, MainThread, NotificationBackend,
};
use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSSet,
    NSString,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::cell::RefCell;
use std::sync::Arc;
use tokio::sync::mpsc;

const CATEGORY_IDLE_NUDGE: &str = "T3BRUNY_IDLE_NUDGE";
const ACTION_PAUSE_NOW: &str = "PAUSE_NOW";
const ACTION_SNOOZE_30M: &str = "SNOOZE_30M";
const USER_INFO_VM_ID: &str = "vm_id";

type PreviousDelegate = Retained<ProtocolObject<dyn UNUserNotificationCenterDelegate>>;

thread_local! {
    /// The center holds its delegate weakly, and the delegate stays on the main thread.
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
}

struct DelegateIvars {
    events: mpsc::UnboundedSender<IdleNudgeEvent>,
    previous: Option<PreviousDelegate>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "T3BrunyNotificationDelegate"]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            center: &UNUserNotificationCenter,
            notification: &UNNotification,
            completion_handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let category = notification.request().content().categoryIdentifier();
            let banner =
                UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List;
            if category.to_string() == CATEGORY_IDLE_NUDGE {
                completion_handler.call((banner | UNNotificationPresentationOptions::Sound,));
                return;
            }
            if let Some(previous) = self.ivars().previous.as_ref() {
                let responds: bool = unsafe {
                    msg_send![
                        &**previous,
                        respondsToSelector: objc2::sel!(
                            userNotificationCenter:willPresentNotification:withCompletionHandler:
                        )
                    ]
                };
                if responds {
                    previous.userNotificationCenter_willPresentNotification_withCompletionHandler(
                        center,
                        notification,
                        completion_handler,
                    );
                    return;
                }
            }
            completion_handler.call((banner,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &DynBlock<dyn Fn()>,
        ) {
            let content = response.notification().request().content();
            if content.categoryIdentifier().to_string() == CATEGORY_IDLE_NUDGE {
                let action = classify_action(&response.actionIdentifier());
                if let (Some(action), Some(vm_id)) = (action, extract_vm_id(&content.userInfo())) {
                    let _ = self.ivars().events.send(IdleNudgeEvent { vm_id, action });
                }
                completion_handler.call(());
                return;
            }
            if let Some(previous) = self.ivars().previous.as_ref() {
                let responds: bool = unsafe {
                    msg_send![
                        &**previous,
                        respondsToSelector: objc2::sel!(
                            userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:
                        )
                    ]
                };
                if responds {
                    previous.userNotificationCenter_didReceiveNotificationResponse_withCompletionHandler(
                        center,
                        response,
                        completion_handler,
                    );
                    return;
                }
            }
            completion_handler.call(());
        }
    }
);

/// `None` unbundled, as in `tauri dev`: asking for the notification center there aborts the
/// process.
pub(super) fn bundle_identifier() -> Option<String> {
    let id = NSBundle::mainBundle().bundleIdentifier()?.to_string();
    (!id.is_empty()).then_some(id)
}

pub(super) fn install(
    main_thread: MainThread,
    events: mpsc::UnboundedSender<IdleNudgeEvent>,
) -> Option<Arc<dyn IdleNudgeNotifier>> {
    if bundle_identifier().is_none() {
        tracing::info!("unbundled: Idle Nudges have no native actions");
        return None;
    }
    let mtm = MainThreadMarker::new()?;
    DELEGATE.with_borrow_mut(|installed| {
        // Once only, so that it never chains to itself.
        if installed.is_some() {
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate = Delegate::alloc(mtm).set_ivars(DelegateIvars {
            events,
            previous: center.delegate(),
        });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        register_category(&center);
        *installed = Some(delegate);
    });
    Some(Arc::new(MacNotifier { main_thread }))
}

fn register_category(center: &UNUserNotificationCenter) {
    let action = |id: &str, title: &str| {
        // No options, so that a click steals no focus.
        UNNotificationAction::actionWithIdentifier_title_options(
            &NSString::from_str(id),
            &NSString::from_str(title),
            UNNotificationActionOptions::empty(),
        )
    };
    let actions = NSArray::from_retained_slice(&[
        action(ACTION_PAUSE_NOW, "Pause"),
        action(ACTION_SNOOZE_30M, "Snooze 30m"),
    ]);
    let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(CATEGORY_IDLE_NUDGE),
        &actions,
        &NSArray::<NSString>::new(),
        UNNotificationCategoryOptions::CustomDismissAction,
    );
    center.setNotificationCategories(&NSSet::from_retained_slice(&[category]));
}

fn request_id(vm_id: &str) -> String {
    format!("idle-nudge-{vm_id}")
}

fn classify_action(identifier: &NSString) -> Option<IdleNudgeAction> {
    let identifier = identifier.to_string();
    let system = |id: &NSString| id.to_string() == identifier;
    match identifier.as_str() {
        ACTION_PAUSE_NOW => Some(IdleNudgeAction::PauseNow),
        ACTION_SNOOZE_30M => Some(IdleNudgeAction::Snooze30m),
        _ if system(unsafe { UNNotificationDefaultActionIdentifier }) => {
            Some(IdleNudgeAction::OpenApp)
        }
        _ if system(unsafe { UNNotificationDismissActionIdentifier }) => {
            Some(IdleNudgeAction::Dismissed)
        }
        _ => None,
    }
}

fn extract_vm_id(user_info: &NSDictionary) -> Option<String> {
    let key = NSString::from_str(USER_INFO_VM_ID);
    let key: &AnyObject = &key;
    let value = user_info.objectForKey(key)?;
    Some(value.downcast::<NSString>().ok()?.to_string())
}

fn content(nudge: &IdleNudge) -> Retained<UNMutableNotificationContent> {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&nudge.title()));
    content.setCategoryIdentifier(&NSString::from_str(CATEGORY_IDLE_NUDGE));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    let key = NSString::from_str(USER_INFO_VM_ID);
    let value = NSString::from_str(&nudge.vm_id);
    let user_info: Retained<NSDictionary<NSString, NSString>> =
        NSDictionary::from_slices(&[&*key], &[&*value]);
    // SAFETY: a dictionary of strings is a dictionary of objects.
    let user_info: Retained<NSDictionary> = unsafe { Retained::cast_unchecked(user_info) };
    unsafe { content.setUserInfo(&user_info) };
    content
}

struct MacNotifier {
    main_thread: MainThread,
}

impl IdleNudgeNotifier for MacNotifier {
    fn backend(&self) -> NotificationBackend {
        NotificationBackend::NativeMacOS
    }

    fn deliver(&self, nudge: &IdleNudge) {
        let nudge = nudge.clone();
        (self.main_thread)(Box::new(move || {
            // Asks the user the first time only, so not before there is something to say.
            let authorized = RcBlock::new(move |granted: Bool, _: *mut NSError| {
                if !granted.as_bool() {
                    tracing::warn!("notifications are not allowed; see the popover");
                    return;
                }
                let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
                    &NSString::from_str(&request_id(&nudge.vm_id)),
                    &content(&nudge),
                    None,
                );
                let added = RcBlock::new(|error: *mut NSError| {
                    // SAFETY: null or a valid error for the length of the call.
                    if let Some(error) = unsafe { error.as_ref() } {
                        tracing::warn!("could not deliver an Idle Nudge: {error}");
                    }
                });
                UNUserNotificationCenter::currentNotificationCenter()
                    .addNotificationRequest_withCompletionHandler(&request, Some(&added));
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .requestAuthorizationWithOptions_completionHandler(
                    UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                    &authorized,
                );
        }));
    }

    fn clear(&self, vm_id: &str) {
        let id = request_id(vm_id);
        (self.main_thread)(Box::new(move || {
            let ids = NSArray::from_retained_slice(&[NSString::from_str(&id)]);
            UNUserNotificationCenter::currentNotificationCenter()
                .removeDeliveredNotificationsWithIdentifiers(&ids);
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unbundled_run_falls_back_without_aborting() {
        let (events, _received) = mpsc::unbounded_channel();
        assert_eq!(bundle_identifier(), None);
        assert!(install(Box::new(|_| unreachable!()), events).is_none());
    }

    #[test]
    fn a_nudge_carries_its_machine_and_actions_are_told_apart() {
        let nudge = IdleNudge {
            vm_id: "vm-1".into(),
            vm_name: "calm-otter".into(),
            idle_minutes: 15,
        };
        assert_eq!(
            extract_vm_id(&content(&nudge).userInfo()).as_deref(),
            Some("vm-1")
        );
        let action = |id: &str| classify_action(&NSString::from_str(id));
        assert_eq!(action("PAUSE_NOW"), Some(IdleNudgeAction::PauseNow));
        assert_eq!(action("SNOOZE_30M"), Some(IdleNudgeAction::Snooze30m));
        assert_eq!(action("something else"), None);
    }
}
