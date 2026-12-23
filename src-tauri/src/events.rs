//! The one poller of `/v1/events`. The Activity Feed, the cost estimate and cache staleness all
//! read from here, so Bruny is asked once.

use crate::bruny::{BrunyApiError, BrunyEvent, BrunyRestClient};
use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// Events kept for `recent`, and the most a poll catches up on.
const KEEP: usize = 500;

pub struct EventsHub {
    recent: Mutex<VecDeque<Arc<BrunyEvent>>>,
    new: broadcast::Sender<Arc<BrunyEvent>>,
}

impl Default for EventsHub {
    fn default() -> Self {
        Self {
            recent: Mutex::default(),
            new: broadcast::Sender::new(KEEP),
        }
    }
}

impl EventsHub {
    /// The latest events, newest first, without creating a broadcast receiver.
    pub fn recent(&self) -> Vec<Arc<BrunyEvent>> {
        self.recent.lock().unwrap().iter().cloned().collect()
    }

    /// The latest events, newest first, and every one that comes after them, oldest first.
    pub fn subscribe(&self) -> (Vec<Arc<BrunyEvent>>, broadcast::Receiver<Arc<BrunyEvent>>) {
        let recent = self.recent.lock().unwrap();
        (recent.iter().cloned().collect(), self.new.subscribe())
    }

    /// Fetches what happened since the last poll. The first one goes back to `since`, or takes just
    /// the latest page.
    pub async fn poll(
        &self,
        client: &BrunyRestClient,
        since: Option<DateTime<Utc>>,
    ) -> Result<(), BrunyApiError> {
        let known =
            |event: &BrunyEvent| self.recent.lock().unwrap().iter().any(|e| e.id == event.id);
        let first = self.recent.lock().unwrap().is_empty();
        let mut found = Vec::new();
        let mut cursor = None;
        loop {
            let page = client.events(cursor.as_deref()).await?;
            let total = page.items.len();
            let oldest = page.items.last().map(|event| event.created_at);
            let far_enough = first && since.is_none_or(|since| oldest.is_none_or(|at| at < since));
            let unseen = page.items.into_iter().filter(|e| !known(e)).map(Arc::new);
            let before = found.len();
            found.extend(unseen);
            let caught_up = found.len() - before < total;
            cursor = page.next_cursor;
            if far_enough || caught_up || cursor.is_none() || found.len() >= KEEP {
                break;
            }
        }
        let mut recent = self.recent.lock().unwrap();
        for event in found.into_iter().rev() {
            recent.push_front(event.clone());
            // Fails only when nobody listens.
            let _ = self.new.send(event);
        }
        recent.truncate(KEEP);
        Ok(())
    }

    /// Forgets the events of the account signed in to before.
    pub fn clear(&self) {
        self.recent.lock().unwrap().clear();
    }
}
