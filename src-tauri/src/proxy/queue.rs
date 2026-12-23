//! Chat messages accepted while the machine could not take them, in order, until it has. Kept
//! apart from the recordings, which are dropped when T3 Code's server is replaced.

use super::phase::PhaseGate;
use crate::store::write_private;
use anyhow::Result;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;

pub(super) struct Queue {
    path: PathBuf,
    commands: Mutex<Vec<Value>>,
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
        next.push(command.clone());
        write_private(&self.path, &serde_json::to_vec(&next)?)?;
        *commands = next;
        Ok(true)
    }

    pub fn first(&self) -> Option<Value> {
        self.commands.lock().unwrap().first().cloned()
    }

    /// The machine has the first one.
    pub fn delivered(&self) -> Result<()> {
        let mut commands = self.commands.lock().unwrap();
        commands.remove(0);
        write_private(&self.path, &serde_json::to_vec(&*commands)?)
    }

    /// Goes live if nothing is left to deliver, with no command accepted in between: nothing sent
    /// to the live machine may overtake one.
    pub fn go_live_if_empty(&self, go_live: impl FnOnce()) -> bool {
        let commands = self.commands.lock().unwrap();
        if commands.is_empty() {
            go_live();
        }
        commands.is_empty()
    }

    /// Whether a chat message waits, not just what may wait for the next wake.
    pub fn has_message(&self) -> bool {
        let commands = self.commands.lock().unwrap();
        commands.iter().any(super::classify::wakes_when_queued)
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
            queue.delivered().unwrap();
        }
        assert!(queue.go_live_if_empty(|| gate.go_live(None)));
        assert!(!queue.push(&command("message.dispatch"), &gate).unwrap());
    }
}
