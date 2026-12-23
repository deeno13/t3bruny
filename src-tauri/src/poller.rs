//! Polite polling: one interval while the popover is open, a slower one while it is hidden.

use crate::clock::SharedClock;
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug)]
pub struct Cadence {
    pub open: Duration,
    pub hidden: Duration,
}

/// Calls `poll` at once and then at `cadence`, until `open`'s sender is gone. Opening the popover
/// polls at once only when the last poll is older than the open interval. `poll` answers how long
/// the server asked to be left alone, if it did.
pub async fn run<F, Fut>(
    clock: SharedClock,
    cadence: Cadence,
    mut open: watch::Receiver<bool>,
    mut poll: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<Duration>>,
{
    loop {
        let pause = poll().await.unwrap_or_default();
        let polled = clock.now();
        loop {
            let interval = if *open.borrow_and_update() {
                cadence.open
            } else {
                cadence.hidden
            };
            let since = (clock.now() - polled).to_std().unwrap_or_default();
            let Some(left) = interval
                .max(pause)
                .checked_sub(since)
                .filter(|d| !d.is_zero())
            else {
                break;
            };
            tokio::select! {
                () = clock.sleep(left) => {}
                changed = open.changed() => if changed.is_err() { return },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use chrono::DateTime;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const CADENCE: Cadence = Cadence {
        open: Duration::from_secs(30),
        hidden: Duration::from_secs(60),
    };

    struct Polling {
        clock: Arc<FakeClock>,
        open: watch::Sender<bool>,
        polls: Arc<AtomicUsize>,
    }

    impl Polling {
        fn start(open: bool, pause: Option<Duration>) -> Self {
            let clock = FakeClock::new(DateTime::UNIX_EPOCH);
            let open = watch::Sender::new(open);
            let polls = Arc::new(AtomicUsize::new(0));
            let count = polls.clone();
            tokio::spawn(run(clock.clone(), CADENCE, open.subscribe(), move || {
                count.fetch_add(1, Ordering::SeqCst);
                std::future::ready(pause)
            }));
            Self { clock, open, polls }
        }

        /// Polls so far, once the loop has nothing left to do at this time.
        async fn count(&self) -> usize {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            self.polls.load(Ordering::SeqCst)
        }

        async fn after(&self, secs: u64) -> usize {
            self.count().await;
            self.clock.advance(Duration::from_secs(secs));
            self.count().await
        }
    }

    #[tokio::test]
    async fn polls_every_30s_open_and_60s_hidden() {
        let open = Polling::start(true, None);
        assert_eq!(open.count().await, 1);
        assert_eq!(open.after(29).await, 1);
        assert_eq!(open.after(1).await, 2);

        let hidden = Polling::start(false, None);
        assert_eq!(hidden.after(59).await, 1);
        assert_eq!(hidden.after(1).await, 2);
    }

    #[tokio::test]
    async fn opening_polls_at_once_only_when_stale() {
        let polling = Polling::start(false, None);
        polling.after(10).await;
        for open in [true, false, true, false, true] {
            polling.open.send_replace(open);
            assert_eq!(polling.count().await, 1, "reopening must not poll again");
        }
        polling.open.send_replace(false);
        polling.after(30).await;
        polling.open.send_replace(true);
        assert_eq!(polling.count().await, 2);
    }

    #[tokio::test]
    async fn waits_as_long_as_the_server_asks() {
        let polling = Polling::start(true, Some(Duration::from_secs(90)));
        assert_eq!(polling.after(89).await, 1);
        assert_eq!(polling.after(1).await, 2);
    }
}
