# Spike: Native macOS `UNUserNotificationCenter` Actionable Notifications

- **Issue:** #5 (unblocks #16)
- **ADR:** [ADR-0002](../adr/0002-bruny-tos-guardrails-and-idle-policy.md) (Trial Idle Nudge: **Pause** and **Snooze 30m** actions)
- **Date:** 2026-12-23
- **Environment verified:** macOS 27.2.1 (`26B131`, arm64), `rustc 1.98.1`, `cargo 1.98.1`
- **Status:** Verified via standalone Rust probe (compiled and executed unbundled, unsigned `.app`, and ad-hoc-signed `.app`; throwaway probe removed after verification)

## Decision

Use Apple's `UNUserNotificationCenter` directly from Rust via `objc2-user-notifications` (`0.3.2`), `objc2-foundation` (`0.3.2`), `objc2` (`0.6.5`), and `block2` (`0.6.2`) — **not** `tauri-plugin-notification` — on macOS for ADR-0002's Trial Idle Nudge.

Guard every call to `UNUserNotificationCenter::currentNotificationCenter()` behind an `NSBundle::mainBundle().bundleIdentifier()` check so unbundled dev runs (`cargo run` / `tauri dev`) never abort with `NSInternalInconsistencyException`, and fall back cleanly to an in-app/popover nudge flow.

## Why Not `tauri-plugin-notification` on macOS

ADR-0002 notes that `tauri-plugin-notification`'s Actions API is mobile-only. Inspecting `tauri-plugin-notification 2.8.1` (`src/desktop.rs`) confirmed concrete macOS blockers even though desktop `register_action_types` / `on_action` now exist on top of `notify-rust 4.18`:

| Area | `tauri-plugin-notification 2.8.1` (`notify-rust 4.18`) | Direct `UNUserNotificationCenter` |
|---|---|---|
| Underlying API | Legacy `NSUserNotificationCenter` (`mac-notification-sys`, deprecated) | Modern `UserNotifications.framework` |
| Multi-action UX & identity | Two or more actions appear in an **Options** menu; clicking the Options button itself reports the *first action* (unsafe when **Pause** is first); actions matched by display title | Stable `actionIdentifier` (`PAUSE_NOW`, `SNOOZE_30M`) passed to delegate callback |
| Removing stale nudges | `remove_active` / `remove_all_active` are **no-ops** on macOS | `removeDeliveredNotificationsWithIdentifiers` clears stale nudges on wake/manual pause/Stay Awake |
| Threading model | Spawns a blocking thread per notification calling `wait_for_response` | Non-blocking `UNUserNotificationCenterDelegate` callback forwarding to a Tokio channel |
| Dev identity | Calls `notify_rust::set_application("com.apple.Terminal")` under `tauri::is_dev()` | Explicit bundle-ID guard with honest unbundled fallback |

## Verified Crate Versions & Cargo Features

These exact versions compiled cleanly with zero warnings on `rustc 1.98.1` / macOS 27.2.1 (8 crates total in the standalone spike lockfile, avoiding `objc2-core-location`, `objc2-app-kit`, and `objc2/catch-all`):

```toml
[target.'cfg(target_os = "macos")'.dependencies]
block2 = "0.6.2"
objc2 = "0.6.5"
objc2-foundation = { version = "0.3.2", default-features = false, features = [
    "std",
    "NSArray",
    "NSBundle",
    "NSDictionary",
    "NSError",
    "NSObject",
    "NSSet",
    "NSString",
] }
objc2-user-notifications = { version = "0.3.2", default-features = false, features = [
    "std",
    "bitflags",
    "block2",
    "UNNotification",
    "UNNotificationAction",
    "UNNotificationCategory",
    "UNNotificationContent",
    "UNNotificationRequest",
    "UNNotificationResponse",
    "UNNotificationSettings",
    "UNNotificationSound",
    "UNNotificationTrigger",
    "UNUserNotificationCenter",
] }
```

Notes:
- `UNNotificationTrigger` is required because `UNNotificationRequest::requestWithIdentifier_content_trigger` is feature-gated on it (passing `None` delivers immediately).
- Disabling default features on `objc2-user-notifications` omits `objc2-core-location` and unused extension bindings.
- The standalone CLI spike additionally enabled `NSDate`, `NSEnumerator`, `NSRunLoop`, and `NSThread` only to pump the run loop and inspect `NSSet` in-process; the Tauri v2 host already runs `NSApplication`'s main run loop.
- `tauri` `2.13.1` and `tauri-plugin-notification` `2.8.1` were current on crates.io during verification.

## Empirical Runtime Findings

| Mode | `bundleIdentifier()` | `currentNotificationCenter()` | Result |
|---|---|---|---|
| Bare unbundled binary, **unguarded** (`cargo run` / `tauri dev`) | `None` | Throws Objective-C exception | **Fatal abort (`SIGABRT`, exit `134`)** — `NSInternalInconsistencyException`: `'bundleProxyForCurrentProcess is nil: mainBundle.bundleURL file:///private/tmp/un-nudge-spike/target/debug/'` (not catchable by Rust `catch_unwind`) |
| Bare unbundled binary, **guarded** | `None` | Skipped | Fallback activated cleanly; request builder and `userInfo` round-trip (`vm_id`) still succeeded |
| Unsigned `.app` bundle (`Info.plist` with `CFBundleIdentifier` + `LSUIElement = true`) | `Some("dev.t3bruny.un-nudge-spike")` | Succeeds | Delegate installed, `authorizationStatus = Some(0)` (`NotDetermined`), `addNotificationRequest` returned `UNErrorDomain code=1` (`Notifications are not allowed for this application`) |
| Ad-hoc-signed `.app` bundle (`codesign --force --sign -`) | `Some("dev.t3bruny.un-nudge-spike")` | Succeeds | Same as above; clean exit `0` |

Additional findings:
1. **`setNotificationCategories` before authorization:** Both before and after `lsregister -f`, querying `getNotificationCategoriesWithCompletionHandler` while `authorizationStatus == NotDetermined (0)` returned `[]`. Call `setNotificationCategories` on every launch (before sending notifications) and request authorization before calling `addNotificationRequest`; verify category appearance interactively in a granted `.app` build (see Manual Verification Checklist below).
2. **`UNErrorDomain code=1` (`NotificationsNotAllowed`):** Expected until `requestAuthorizationWithOptions_completionHandler` is granted by the user. In production, surface a gentle prompt/status in Settings if authorization is `Denied` (`1`) rather than spamming failed requests.
3. **Zero entitlements for local/ad-hoc `.app`:** `codesign -dv --entitlements -` on the ad-hoc-signed bundle reported:
   - `Signature=adhoc`
   - `TeamIdentifier=not set`
   - `Format=app bundle with Mach-O thin (arm64)`
   - Zero entitlements embedded (no `com.apple.developer.aps-environment`, no paid Apple Developer account required for local notifications or ad-hoc builds).

## Signing, Entitlements & Release Notarization Notes

- **Local/dev `.app` builds:** Ad-hoc signing (`codesign --force --sign -`) with a valid `Info.plist` (`CFBundleIdentifier`, `CFBundleExecutable`, `CFBundleName`, `CFBundlePackageType = APPL`, `LSUIElement = true`) requires **zero** special entitlements and **zero** paid Apple Developer membership.
- **Public release distribution:**
  - Ad-hoc-signed apps cannot be notarized by Apple.
  - Release builds distributed outside local dev require a paid **Developer ID Application** certificate, Hardened Runtime (`--options runtime`), secure timestamp (`--timestamp`), and `xcrun notarytool` + `xcrun stapler staple`.
  - Standard local `UNUserNotificationCenter` notifications still require **no** `aps-environment` push entitlement under Hardened Runtime.
  - Note: unsigned or ad-hoc-re-signed apps change their code-signing identity across rebuilds, which can cause macOS Notification Center settings to lose or re-prompt permissions for dev builds.

## Tauri v2 Main Thread & Delegate Coexistence

1. **Weak delegate retention (`!Send` trap):** `UNUserNotificationCenter::setDelegate` stores a **weak** reference. Meanwhile, `define_class!` with `#[thread_kind = MainThreadOnly]` produces a `!Send + !Sync` `Retained<T3BrunyNotificationDelegate>`, so it **cannot** be stored in `app.manage(...)`. Store `InstalledNotifier` in a `thread_local!` `RefCell<Option<InstalledNotifier>>` initialized on the **main thread** inside Tauri's `.setup(...)` hook after obtaining `MainThreadMarker::new()`.
2. **Delegate timing:** Assign the delegate during `.setup(...)` (before `applicationDidFinishLaunching` finishes) so notification responses launched at startup are not dropped.
3. **Chaining existing delegates:** Read `center.delegate()` before calling `center.setDelegate(Some(proto))`. For any notification whose `categoryIdentifier != "T3BRUNY_IDLE_NUDGE"`, forward both `willPresentNotification` and `didReceiveNotificationResponse` to the previous delegate only if `respondsToSelector:` returns `true` (both methods are `@optional`). Guard `install()` so it runs at most once per process and never chains to itself.
4. **Non-blocking event dispatch:** Store a `tokio::sync::mpsc::UnboundedSender<IdleNudgeEvent>` inside delegate ivars. Inside `didReceiveNotificationResponse`, extract `(vm_id, action)`, call `tx.send(...)` (lock-free, non-blocking), and **always** call `completion_handler.call(())`. Handle Pause / Snooze 30m asynchronously in a Tokio task holding the `UnboundedReceiver<IdleNudgeEvent>`.
5. **Foreground banner presentation:** In `willPresentNotification`, return `UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List | UNNotificationPresentationOptions::Sound` for `T3BRUNY_IDLE_NUDGE` so nudges appear even while the menu-bar popover is focused.
6. **Do not use `UNNotificationActionOptions::Foreground`:** Leave options empty (`UNNotificationActionOptions::empty()`) on both **Pause** and **Snooze 30m** so clicking either action executes silently without stealing focus or opening the popover.
7. **Deterministic request IDs:** Use `idle-nudge-{vm_id}` so newer nudges coalesce instead of stacking, and call `removeDeliveredNotificationsWithIdentifiers` whenever a machine wakes, is manually paused, or enters Stay Awake.
8. **Avoid `NSRunLoop` pumping in Tauri:** Only call `UNUserNotificationCenter` APIs from Tauri's existing main thread/event loop; completion blocks fire automatically via `libdispatch` / the app run loop.

## Module Contract for Issue #16

Place macOS implementation under `#[cfg(target_os = "macos")]` (with a cross-platform `IdleNudgeNotifier` trait/enum so Linux/Windows keep compiling per AGENTS.md invariant #9).

### Constants

```rust
pub const CATEGORY_IDLE_NUDGE: &str = "T3BRUNY_IDLE_NUDGE";
pub const ACTION_PAUSE_NOW: &str = "PAUSE_NOW";       // Title: "Pause"
pub const ACTION_SNOOZE_30M: &str = "SNOOZE_30M";     // Title: "Snooze 30m"
pub const USER_INFO_VM_ID: &str = "vm_id";
```

### Event & Availability Types

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleNudgeAction {
    PauseNow,   // Route to shared pause_machine pipeline
    Snooze30m,  // Suppress Idle Nudges for this vm_id for 30m
    OpenApp,    // UNNotificationDefaultActionIdentifier -> open popover
    Dismissed,  // UNNotificationDismissActionIdentifier -> log/ignore
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleNudgeEvent {
    pub vm_id: String,
    pub action: IdleNudgeAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationBackend {
    NativeMacOS,
    UnbundledFallback,
}
```

### Verified Delegate & Installation Pattern

```rust
use std::cell::RefCell;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSDictionary, NSError, NSObject,
    NSObjectProtocol, NSSet, NSString,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier,
    UNNotificationDismissActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSettings,
    UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use tokio::sync::mpsc;

pub struct DelegateIvars {
    tx: mpsc::UnboundedSender<IdleNudgeEvent>,
    previous_delegate:
        RefCell<Option<Retained<ProtocolObject<dyn UNUserNotificationCenterDelegate>>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "T3BrunyNotificationDelegate"]
    #[ivars = DelegateIvars]
    pub struct T3BrunyNotificationDelegate;

    unsafe impl NSObjectProtocol for T3BrunyNotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for T3BrunyNotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present_notification(
            &self,
            center: &UNUserNotificationCenter,
            notification: &UNNotification,
            completion_handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let category = notification
                .request()
                .content()
                .categoryIdentifier()
                .to_string();
            if category == CATEGORY_IDLE_NUDGE {
                completion_handler.call((
                    UNNotificationPresentationOptions::Banner
                        | UNNotificationPresentationOptions::List
                        | UNNotificationPresentationOptions::Sound,
                ));
                return;
            }
            if let Some(prev) = self.ivars().previous_delegate.borrow().as_ref() {
                let responds: bool = unsafe {
                    msg_send![
                        &**prev,
                        respondsToSelector: objc2::sel!(
                            userNotificationCenter:willPresentNotification:withCompletionHandler:
                        )
                    ]
                };
                if responds {
                    prev.userNotificationCenter_willPresentNotification_withCompletionHandler(
                        center,
                        notification,
                        completion_handler,
                    );
                    return;
                }
            }
            completion_handler.call((
                UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,
            ));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_notification_response(
            &self,
            center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &DynBlock<dyn Fn()>,
        ) {
            let content = response.notification().request().content();
            if content.categoryIdentifier().to_string() == CATEGORY_IDLE_NUDGE {
                let action = classify_action(&response.actionIdentifier());
                if let (Some(action), Some(vm_id)) =
                    (action, extract_vm_id(&content.userInfo()))
                {
                    let _ = self.ivars().tx.send(IdleNudgeEvent { vm_id, action });
                }
                completion_handler.call(());
                return;
            }
            if let Some(prev) = self.ivars().previous_delegate.borrow().as_ref() {
                let responds: bool = unsafe {
                    msg_send![
                        &**prev,
                        respondsToSelector: objc2::sel!(
                            userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:
                        )
                    ]
                };
                if responds {
                    prev.userNotificationCenter_didReceiveNotificationResponse_withCompletionHandler(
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
```

### Key Helper Details Verified in Spike

- **Bundle guard (call before `currentNotificationCenter()`):**
  ```rust
  pub fn bundle_identifier() -> Option<String> {
      let id = NSBundle::mainBundle().bundleIdentifier()?.to_string();
      (!id.is_empty()).then_some(id)
  }
  ```
- **Category registration:**
  ```rust
  let pause_action = UNNotificationAction::actionWithIdentifier_title_options(
      &NSString::from_str(ACTION_PAUSE_NOW),
      &NSString::from_str("Pause"),
      UNNotificationActionOptions::empty(),
  );
  let snooze_action = UNNotificationAction::actionWithIdentifier_title_options(
      &NSString::from_str(ACTION_SNOOZE_30M),
      &NSString::from_str("Snooze 30m"),
      UNNotificationActionOptions::empty(),
  );
  let actions = NSArray::from_retained_slice(&[pause_action, snooze_action]);
  let intents = NSArray::<NSString>::new();
  let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
      &NSString::from_str(CATEGORY_IDLE_NUDGE),
      &actions,
      &intents,
      UNNotificationCategoryOptions::CustomDismissAction,
  );
  let categories = NSSet::from_retained_slice(&[category]);
  center.setNotificationCategories(&categories);
  ```
- **Setting `userInfo` (`objc2-foundation 0.3.2` typing quirk):** `NSDictionary<NSString, NSString>` does not implement `AsRef<NSDictionary>` (the untyped `NSDictionary<AnyObject, AnyObject>` expected by `setUserInfo:`). Cast via `Retained::cast_unchecked::<NSDictionary>(user_info)`:
  ```rust
  let user_info: Retained<NSDictionary<NSString, NSString>> =
      NSDictionary::from_slices(&[&*key], &[&*val]);
  let user_info_untyped: Retained<NSDictionary> =
      unsafe { Retained::cast_unchecked(user_info) };
  unsafe { content.setUserInfo(&user_info_untyped) };
  ```
- **Reading `userInfo`:** `user_info.objectForKey(&key)` is safe in `objc2-foundation 0.3.2` and returns `Option<Retained<AnyObject>>`; downcast with `.downcast::<NSString>()`.

## Graceful Unbundled Fallback (`cargo run` / `tauri dev`)

When `bundle_identifier()` returns `None`:
1. Log once (`NotificationBackend::UnbundledFallback`) and **never** call `UNUserNotificationCenter::currentNotificationCenter()`.
2. Emit an in-app Tauri event (e.g., `idle-nudge:triggered` with `{ vm_id, vm_name, idle_minutes }`) that badges the menu-bar icon and surfaces an inline banner inside the popover with **Pause** and **Snooze 30m** buttons routing through the exact same Rust handlers.
3. Optionally show a basic click-to-open-popover notification (do **not** attach multi-action buttons via `notify-rust`, because clicking its Options button triggers the first action).
4. Developers verifying native macOS action banners locally should run `tauri build --bundles app` (produces an ad-hoc-signed `.app` bundle) and launch it via `open`.

## Manual Verification Checklist for Issue #16 / #25

To be verified interactively once the Tauri `.app` bundle exists (not run headlessly during this spike to avoid triggering interactive OS permission prompts):

1. Build and launch the ad-hoc-signed `.app` via `open`, grant notification permission when prompted.
2. Confirm `getNotificationCategoriesWithCompletionHandler` now returns `T3BRUNY_IDLE_NUDGE` with `PAUSE_NOW` ("Pause") and `SNOOZE_30M` ("Snooze 30m").
3. Trigger a test Idle Nudge while the popover is both closed and open (verify `willPresentNotification` displays banner + sound in foreground).
4. Click **Pause** on the notification banner: confirm `IdleNudgeAction::PauseNow` fires without stealing focus and routes through the shared `pause_machine` pipeline.
5. Click **Snooze 30m**: confirm `IdleNudgeAction::Snooze30m` suppresses nudges for that `vm_id` for 30 minutes.
6. Click the notification body: confirm `IdleNudgeAction::OpenApp` opens the popover.
7. Wake or manually pause the machine while a nudge is delivered: confirm `removeDeliveredNotificationsWithIdentifiers(["idle-nudge-{vm_id}"])` clears it from Notification Center.
8. Run `tauri dev` (unbundled): confirm zero abort/`NSInternalInconsistencyException` and confirm the popover inline fallback displays **Pause** and **Snooze 30m**.
9. Confirm the **Pause** action is never triggered automatically without a user click (ADR-0002).
