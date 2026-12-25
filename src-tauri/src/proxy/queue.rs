//! Chat messages accepted while the machine could not take them, in order, until it has. Kept
//! apart from the recordings, which are dropped when T3 Code's server is replaced. A message the
//! machine refused stays until the user has seen to it.

use super::phase::PhaseGate;
use crate::store::write_private;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;

/// A chat message the machine does not have, though T3 Code shows it as sent.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndeliveredMessage {
    /// Its `commandId`.
    pub id: String,
    pub text: String,
    /// Why T3's server refused it; `None` while it waits for the machine.
    pub reason: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Queued {
    /// Why T3's server refused it; it is not sent again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refusal: Option<String>,
    #[serde(flatten)]
    command: Value,
}

impl Queued {
    fn waits(&self) -> bool {
        self.refusal.is_none()
    }
}

pub(super) struct Queue {
    path: PathBuf,
    commands: Mutex<Vec<Queued>>,
}

impl Queue {
    pub fn load(path: PathBuf) -> Self {
        let commands = match std::fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|e| {
                tracing::error!("{} is damaged: {e}", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Self {
            path,
            commands: Mutex::new(commands),
        }
    }

    /// Accepts a command for later, saved before it is. False: the machine is live and takes it
    /// itself.
    pub fn push(&self, command: &Value, gate: &PhaseGate) -> Result<bool> {
        let mut commands = self.commands.lock().unwrap();
        if gate.is_live() {
            return Ok(false);
        }
        let mut next = commands.clone();
        next.push(Queued {
            refusal: None,
            command: command.clone(),
        });
        write_private(&self.path, &serde_json::to_vec(&next)?)?;
        *commands = next;
        Ok(true)
    }

    /// The first one that waits.
    pub fn first(&self) -> Option<Value> {
        let commands = self.commands.lock().unwrap();
        let first = commands.iter().find(|queued| queued.waits());
        first.map(|queued| queued.command.clone())
    }

    /// The machine answered the first one that waits. A message it refused is kept.
    pub fn answered(&self, refusal: Option<String>) -> Result<()> {
        let mut commands = self.commands.lock().unwrap();
        if let Some(first) = commands.iter().position(Queued::waits) {
            if refusal.is_some() && super::classify::wakes_when_queued(&commands[first].command) {
                commands[first].refusal = refusal;
            } else {
                commands.remove(first);
            }
        }
        write_private(&self.path, &serde_json::to_vec(&*commands)?)
    }

    /// Drops the refused message with this `commandId`.
    pub fn dismiss(&self, id: &str) -> Result<()> {
        let mut commands = self.commands.lock().unwrap();
        commands.retain(|queued| queued.waits() || queued.command["commandId"] != id);
        write_private(&self.path, &serde_json::to_vec(&*commands)?)
    }

    /// The messages that were refused and, if `waiting`, those that wait.
    pub fn undelivered(&self, waiting: bool) -> Vec<UndeliveredMessage> {
        let commands = self.commands.lock().unwrap();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        commands
            .iter()
            .filter(|queued| !queued.waits() || waiting)
            .filter(|queued| super::classify::wakes_when_queued(&queued.command))
            .map(|queued| UndeliveredMessage {
                id: text(&queued.command["commandId"]),
                text: text(&queued.command["text"]),
                reason: queued.refusal.clone(),
            })
            .collect()
    }

    /// Goes live if nothing is left to deliver, with no command accepted in between: nothing sent
    /// to the live machine may overtake one.
    pub fn go_live_if_empty(&self, go_live: impl FnOnce()) -> bool {
        let commands = self.commands.lock().unwrap();
        let is_empty = !commands.iter().any(Queued::waits);
        if is_empty {
            go_live();
        }
        is_empty
    }

    /// Whether a chat message waits, not just what may wait for the next wake.
    pub fn has_message(&self) -> bool {
        let commands = self.commands.lock().unwrap();
        let mut waiting = commands.iter().filter(|queued| queued.waits());
        waiting.any(|queued| super::classify::wakes_when_queued(&queued.command))
    }

    pub fn delete(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bruny::PowerState;
    use crate::clock::FakeClock;
    use serde_json::json;

    #[test]
    fn accepted_commands_survive_a_restart_in_order() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("vm-1.json");
        let clock = FakeClock::new(chrono::DateTime::UNIX_EPOCH);
        let gate = PhaseGate::new(clock, Some(PowerState::Paused));
        let queue = Queue::load(file.clone());
        let command = |kind: &str| json!({"type": kind});
        assert!(queue.push(&command("thread.visit"), &gate).unwrap());
        assert!(!queue.has_message(), "that one waits for a wake");
        assert!(queue.push(&command("message.dispatch"), &gate).unwrap());

        let queue = Queue::load(file);
        assert!(queue.has_message());
        for kind in ["thread.visit", "message.dispatch"] {
            assert!(!queue.go_live_if_empty(|| panic!("not yet")));
            assert_eq!(queue.first(), Some(command(kind)));
            queue.answered(None).unwrap();
        }
        assert!(queue.go_live_if_empty(|| gate.go_live(None)));
        assert!(!queue.push(&command("message.dispatch"), &gate).unwrap());
    }
}
