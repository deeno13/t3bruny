//! Tells when macOS is about to sleep, shut down or log out.

use block2::RcBlock;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceWillPowerOffNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::NSNotification;
use std::ptr::NonNull;

/// Runs `action` each time, for as long as the app runs. macOS waits for it to return, before
/// sleep for at most 30 seconds.
pub(crate) fn before_sleep_or_power_off(action: impl Fn() + 'static) {
    let action = RcBlock::new(move |_: NonNull<NSNotification>| action());
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: AppKit's own constants.
    let names = unsafe {
        [
            NSWorkspaceWillSleepNotification,
            NSWorkspaceWillPowerOffNotification,
        ]
    };
    for name in names {
        // SAFETY: without a queue the block runs where the notification is posted, for these the
        // main thread. The center keeps the observer.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &action)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn sleep_and_power_off_wait_for_the_action() {
        let runs = Rc::new(Cell::new(0));
        before_sleep_or_power_off({
            let runs = runs.clone();
            move || runs.set(runs.get() + 1)
        });
        // Posted inside this process only: the Mac does not sleep.
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        unsafe { center.postNotificationName_object(NSWorkspaceWillSleepNotification, None) };
        assert_eq!(runs.get(), 1);
        unsafe { center.postNotificationName_object(NSWorkspaceWillPowerOffNotification, None) };
        assert_eq!(runs.get(), 2);
    }
}
