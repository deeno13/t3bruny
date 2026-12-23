//! What the proxy recorded of a machine's T3 server, so it can answer without the machine: the
//! last Capture, and the answers T3 Code got since. Saved per machine, so a restart of the app
//! forgets nothing. Adapted from t3boat (see NOTICE).

use super::classify::{Recording, is_connection_stream, recorded_stream};
use super::threads::{STALE_AFTER, ThreadFlags};
use super::{assets, iso, threads};
use crate::store::write_private;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_STREAM_ITEMS: usize = 500;
const MAX_UNARY: usize = 300;

/// What a Capture holds, as this computer computed it (ADR-0006).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureManifest {
    pub captured_at: DateTime<Utc>,
    pub server_version: Option<String>,
    /// The sequence each stored chat is at.
    pub per_thread_sequences: BTreeMap<String, u64>,
    /// The pause this app asked for right after the Capture, if any.
    pub pause_op_id: Option<String>,
}

/// The machine's state as last captured. One file, so that manifest and shell never differ.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Capture {
    pub manifest: CaptureManifest,
    /// The HTTP shell snapshot, unfiltered, so it serves every client whatever it asked to leave
    /// out.
    pub shell: Value,
}

impl Capture {
    pub fn sequence(&self) -> u64 {
        self.shell["snapshotSequence"].as_u64().unwrap_or_default()
    }

    /// Whether a client at `cursor` in `event_log` has all there is.
    pub fn is_caught_up(&self, cursor: Option<u64>, event_log: Option<&str>) -> bool {
        self.is_same_log(event_log) && cursor.is_some_and(|cursor| cursor >= self.sequence())
    }

    /// Whether a client at `cursor` in `event_log` has all of the chat there is.
    pub fn has_thread(&self, thread: &str, cursor: Option<u64>, event_log: Option<&str>) -> bool {
        let stored = self.manifest.per_thread_sequences.get(thread);
        self.is_same_log(event_log)
            && matches!((cursor, stored), (Some(cursor), Some(stored)) if cursor >= *stored)
    }

    /// Sequences of another log say nothing about this one's.
    fn is_same_log(&self, event_log: Option<&str>) -> bool {
        match (event_log, self.shell["eventLogId"].as_str()) {
            (Some(theirs), Some(ours)) => theirs == ours,
            _ => true,
        }
    }
}

/// A recorded stream's items, and when a client last asked for it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Replay {
    value: Vec<Value>,
    asked: DateTime<Utc>,
}

/// A recorded answer: the epoch it describes, and when a client last asked for it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Answer {
    epoch: u64,
    value: Value,
    asked: DateTime<Utc>,
}

/// The answers T3 Code got from the machine.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Cache {
    /// Moves on whenever the machine's state may have changed. Answers of an earlier epoch may no
    /// longer describe the machine.
    pub epoch: u64,
    /// Streams by `request_key`.
    streams: HashMap<String, Replay>,
    /// Unary success values by `request_key`.
    unary: HashMap<String, Answer>,
    /// The encoding T3 Code last asked a chat in: the one a Capture stores chats in.
    pub thread_encoding: ThreadFlags,
    /// The latest sequence seen of each chat, on the live streams.
    #[serde(skip)]
    pub seen_sequences: HashMap<String, u64>,
}

pub fn request_key(tag: &str, payload: &Value) -> String {
    format!("{tag} {payload}")
}

fn key_tag(key: &str) -> &str {
    key.split(' ').next().unwrap_or_default()
}

impl Cache {
    /// `first`: the stream's first chunk, which starts a new recording.
    pub fn record_stream(&mut self, key: &str, values: &[Value], first: bool, now: DateTime<Utc>) {
        let Some(mode) = recorded_stream(key_tag(key)) else {
            return;
        };
        if first {
            let value = Vec::new();
            self.streams
                .insert(key.to_owned(), Replay { value, asked: now });
        }
        // Dropped as too long: no snapshot to add changes to.
        let Some(replay) = self.streams.get_mut(key) else {
            return;
        };
        // A stream that still delivers is one a client asks for.
        replay.asked = now;
        let items = &mut replay.value;
        match mode {
            Recording::Latest => {
                if let Some(last) = values.last() {
                    *items = vec![last.clone()];
                }
            }
            // Part of an output must not replay as all of it.
            Recording::Final => {
                if let Some(last) = values.last().filter(|v| v["running"] == false) {
                    *items = vec![last.clone()];
                }
            }
            Recording::Config => values.iter().for_each(|v| record_config_event(items, v)),
            Recording::All => {
                items.extend(values.iter().cloned());
                if items.len() > MAX_STREAM_ITEMS {
                    self.streams.remove(key);
                }
            }
        }
    }

    /// An answer to a `recorded_unary` call. `epoch`: the one it was asked in; a change since then
    /// may have made it stale.
    pub fn record_unary(&mut self, key: &str, epoch: u64, value: &Value, now: DateTime<Utc>) {
        if self.unary.len() >= MAX_UNARY && !self.unary.contains_key(key) {
            let oldest = self.unary.iter().min_by_key(|(_, answer)| answer.asked);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                self.unary.remove(&oldest);
            }
        }
        let answer = Answer {
            epoch,
            value: value.clone(),
            asked: now,
        };
        self.unary.insert(key.to_owned(), answer);
    }

    /// A recorded stream, for a client asking for it again. A config carries the current time: T3
    /// Code sets its clock by it.
    pub fn stream(&mut self, key: &str, now: DateTime<Utc>) -> Option<Vec<Value>> {
        let replay = self.streams.get_mut(key).filter(|r| !r.value.is_empty())?;
        replay.asked = now;
        let mut items = replay.value.clone();
        let configs = items.iter_mut().filter_map(|item| item.get_mut("config"));
        configs.for_each(|config| refresh_server_time(config, now));
        Some(items)
    }

    pub fn has_stream(&self, key: &str) -> bool {
        self.streams.contains_key(key)
    }

    /// Replaces the stream's one item, or forgets the stream.
    pub fn refresh_stream(&mut self, key: &str, item: Option<Value>) {
        match (self.streams.get_mut(key), item) {
            (Some(replay), Some(item)) => replay.value = vec![item],
            _ => {
                self.streams.remove(key);
            }
        }
    }

    /// A recorded answer that still describes the machine; `any_epoch` where one that may not is
    /// better than none.
    pub fn unary(&mut self, key: &str, any_epoch: bool, now: DateTime<Utc>) -> Option<Value> {
        let epoch = self.epoch;
        let answer = self.unary.get_mut(key);
        let answer = answer.filter(|answer| any_epoch || answer.epoch == epoch)?;
        answer.asked = now;
        let mut value = answer.value.clone();
        if key_tag(key) == "server.getConfig" {
            refresh_server_time(&mut value, now);
        }
        Some(value)
    }

    /// The recorded answer to exactly this request.
    pub fn answer(&self, key: &str) -> Option<&Value> {
        self.unary.get(key).map(|answer| &answer.value)
    }

    /// Every recorded answer to `tag`, whatever its payload.
    pub fn answers<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Value> {
        let of_tag = self
            .unary
            .iter()
            .filter(move |(key, _)| key_tag(key) == tag);
        of_tag.map(|(_, answer)| &answer.value)
    }

    /// The recorded reads of a project's `t3.json`: key and payload.
    pub fn project_config_reads(&self) -> Vec<(String, Value)> {
        let read = |key: &String| {
            let payload = key.strip_prefix("projects.readFile ")?;
            let payload: Value = serde_json::from_str(payload).ok()?;
            (payload["relativePath"] == "t3.json").then(|| (key.clone(), payload))
        };
        self.unary.keys().filter_map(read).collect()
    }

    /// A recorded answer read from the machine again. When a client last asked for it stays, so
    /// one no client asks for still expires.
    pub fn refresh_unary(&mut self, key: &str, epoch: u64, value: Value) {
        if let Some(answer) = self.unary.get_mut(key) {
            (answer.epoch, answer.value) = (epoch, value);
        }
    }

    /// Drops what no client asked for in `STALE_AFTER`, but not what every client opens.
    pub fn prune(&mut self, now: DateTime<Utc>) {
        let kept = |asked: DateTime<Utc>| now - asked <= STALE_AFTER;
        self.streams
            .retain(|key, replay| kept(replay.asked) || is_connection_stream(key_tag(key)));
        self.unary.retain(|_, answer| kept(answer.asked));
    }

    /// Folds a `server.refreshProviders` result into the recorded configs, as a live
    /// `providerStatuses` event would.
    pub fn fold_providers(&mut self, providers: &Value) {
        if !providers.is_array() {
            return;
        }
        let event = json!({"type": "providerStatuses", "payload": {"providers": providers}});
        for (key, replay) in &mut self.streams {
            if key_tag(key) == "subscribeServerConfig" {
                record_config_event(&mut replay.value, &event);
            }
        }
    }

    /// Notes the sequences a live `orchestration.subscribeThread` sends.
    pub fn see_thread(&mut self, thread: &str, items: &[Value]) {
        let sequence = |item: &Value| match item["kind"].as_str()? {
            "event" => item["sequence"].as_u64(),
            "snapshot" => item["snapshotSequence"].as_u64(),
            _ => None,
        };
        if let Some(latest) = items.iter().filter_map(sequence).max() {
            let seen = self.seen_sequences.entry(thread.to_owned()).or_default();
            *seen = latest.max(*seen);
        }
    }
}

fn refresh_server_time(config: &mut Value, now: DateTime<Utc>) {
    if let Some(time) = config.get_mut("serverTime") {
        *time = Value::String(iso(now));
    }
}

/// Folds a config event into the recording: provider statuses into the snapshot, while every other
/// event replaces the previous one of its type, as each replaces one part of the config.
fn record_config_event(items: &mut Vec<Value>, event: &Value) {
    let snapshot = items.iter_mut().find(|item| item["type"] == "snapshot");
    let providers = snapshot.and_then(|s| s.get_mut("config")?.get_mut("providers"));
    match (event["type"].as_str(), providers) {
        (Some("snapshot"), _) => *items = vec![event.clone()],
        (Some("providerStatuses"), Some(providers)) => {
            *providers = event["payload"]["providers"].clone();
        }
        (Some("providerStatusDeltas"), Some(providers)) => {
            let changed = apply_provider_deltas(providers, &event["payload"]["providers"]);
            *providers = Value::Array(changed);
        }
        // Without a snapshot to fold into, a provider event has nothing to say.
        (Some("providerStatuses" | "providerStatusDeltas"), None) => {}
        _ => match items.iter_mut().find(|i| i["type"] == event["type"]) {
            Some(previous) => *previous = event.clone(),
            None => items.push(event.clone()),
        },
    }
}

/// T3's `applyServerProviderDeltas`: each delta is a whole provider, minus the lists equal to the
/// held provider's.
fn apply_provider_deltas(held: &Value, deltas: &Value) -> Vec<Value> {
    let held = held.as_array().map(Vec::as_slice).unwrap_or_default();
    let deltas = deltas.as_array().into_iter().flatten();
    let apply = |delta: &Value| {
        let same = held.iter().find(|p| p["instanceId"] == delta["instanceId"]);
        let mut provider = same.cloned().unwrap_or_else(|| json!({}));
        if let (Some(provider), Some(delta)) = (provider.as_object_mut(), delta.as_object()) {
            provider.extend(delta.clone());
        }
        provider
    };
    deltas.map(apply).collect()
}

/// Removes every file in `dir` that is not to be kept.
pub(super) fn sweep(dir: &Path, keep: impl Fn(&Path) -> bool) {
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = file.path();
        if !keep(&file)
            && let Err(e) = std::fs::remove_file(&file)
        {
            tracing::warn!("could not remove {}: {e}", file.display());
        }
    }
}

#[derive(Default)]
pub struct Recorded {
    pub cache: Cache,
    pub capture: Option<Capture>,
}

/// A machine's recordings directory. Deleting it, as is done when the T3 server on the machine is
/// replaced, drops them from memory too.
pub(super) struct Recordings {
    dir: PathBuf,
    recorded: Mutex<Recorded>,
}

impl Recordings {
    pub fn open(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let recorded = Recorded {
            cache: read_json(&dir.join("cache.json")).unwrap_or_default(),
            capture: read_json(&dir.join("capture.json")),
        };
        Self {
            dir,
            recorded: Mutex::new(recorded),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Files in the directory are written in here too, so that none outlives what it belongs to.
    pub fn with<T>(&self, use_it: impl FnOnce(&mut Recorded) -> T) -> T {
        let mut recorded = self.recorded.lock().unwrap();
        if !self.dir.exists() {
            // An epoch never comes back, or answers asked before would pass for current ones.
            let epoch = recorded.cache.epoch + 1;
            *recorded = Recorded::default();
            recorded.cache.epoch = epoch;
            let _ = std::fs::create_dir_all(&self.dir);
        }
        use_it(&mut recorded)
    }

    pub fn capture(&self) -> Option<Capture> {
        self.with(|recorded| recorded.capture.clone())
    }

    pub fn save(&self) -> Result<()> {
        self.with(|recorded| self.write("cache.json", &recorded.cache))
    }

    /// Replaces the Capture in one step, then drops what only the one before needed.
    pub fn save_capture(&self, capture: Capture) -> Result<()> {
        self.with(|recorded| {
            self.write("capture.json", &capture)?;
            threads::sweep(&self.dir, &capture.manifest.per_thread_sequences);
            recorded.cache.prune(capture.manifest.captured_at);
            recorded.capture = Some(capture);
            assets::sweep(&self.dir, &recorded.cache);
            self.write("cache.json", &recorded.cache)
        })
    }

    /// Notes the pause that followed the Capture.
    pub fn note_pause(&self, op_id: &str, paused_at: DateTime<Utc>) -> Result<()> {
        self.with(|recorded| match recorded.capture.as_mut() {
            Some(capture)
                if paused_at >= capture.manifest.captured_at
                    && capture.manifest.pause_op_id.as_deref() != Some(op_id) =>
            {
                capture.manifest.pause_op_id = Some(op_id.to_owned());
                self.write("capture.json", capture)
            }
            _ => Ok(()),
        })
    }

    pub fn delete(&self) {
        let _recorded = self.recorded.lock().unwrap();
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn write(&self, name: &str, value: &impl Serialize) -> Result<()> {
        write_private(&self.dir.join(name), &serde_json::to_vec(value)?)
    }
}

/// `None` if it is missing or damaged: a recording can be made again.
fn read_json<T: DeserializeOwned>(file: &Path) -> Option<T> {
    let json = std::fs::read(file).ok()?;
    let read = serde_json::from_slice(&json);
    read.inspect_err(|e| tracing::warn!("{} is damaged: {e}", file.display()))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "subscribeServerConfig {}";
    const VCS: &str = "subscribeVcsStatus {}";
    const NOW: DateTime<Utc> = DateTime::UNIX_EPOCH;

    fn capture(sequence: u64) -> Capture {
        Capture {
            manifest: CaptureManifest {
                captured_at: NOW,
                server_version: Some("1".into()),
                per_thread_sequences: BTreeMap::from([("t".into(), 5)]),
                pause_op_id: None,
            },
            shell: json!({"snapshotSequence": sequence, "eventLogId": "log"}),
        }
    }

    #[test]
    fn an_overlong_stream_is_not_replayed_in_part() {
        let mut cache = Cache::default();
        cache.record_stream(VCS, &vec![json!(0); MAX_STREAM_ITEMS + 1], true, NOW);
        cache.record_stream(VCS, &[json!(1)], false, NOW);
        assert_eq!(cache.stream(VCS, NOW), None);
        cache.record_stream(VCS, &[json!(2)], true, NOW);
        assert_eq!(cache.stream(VCS, NOW), Some(vec![json!(2)]));
    }

    #[test]
    fn a_command_output_is_recorded_once_it_is_finished() {
        let mut cache = Cache::default();
        let key = "orchestration.subscribeCommandOutput {}";
        let frame = |running: bool| json!({"kind": "replace", "running": running});
        cache.record_stream(key, &[frame(true)], true, NOW);
        assert_eq!(cache.stream(key, NOW), None);
        cache.record_stream(key, &[frame(true), frame(false)], false, NOW);
        assert_eq!(cache.stream(key, NOW), Some(vec![frame(false)]));
    }

    #[test]
    fn answers_go_stale_with_the_epoch_they_were_asked_in() {
        let mut cache = Cache::default();
        let asked = cache.epoch;
        cache.epoch += 1;
        cache.record_unary("vcs.listRefs {}", asked, &json!(1), NOW);
        assert_eq!(cache.unary("vcs.listRefs {}", false, NOW), None);
        assert_eq!(cache.unary("vcs.listRefs {}", true, NOW), Some(json!(1)));
        cache.refresh_unary("vcs.listRefs {}", cache.epoch, json!(2));
        assert_eq!(cache.unary("vcs.listRefs {}", false, NOW), Some(json!(2)));
    }

    #[test]
    fn what_no_client_asks_for_is_pruned_but_connecting_stays_possible() {
        let mut cache = Cache::default();
        cache.record_stream(VCS, &[json!(1)], true, NOW);
        cache.record_stream(CONFIG, &[json!({"type": "snapshot"})], true, NOW);
        cache.record_unary("a", 0, &json!(1), NOW);
        let later = NOW + STALE_AFTER + chrono::TimeDelta::seconds(1);
        cache.record_unary("b", 0, &json!(2), later);
        cache.prune(later);
        assert!(!cache.has_stream(VCS) && cache.has_stream(CONFIG));
        assert!(cache.answer("a").is_none() && cache.answer("b").is_some());
    }

    #[test]
    fn config_events_fold_into_the_snapshot_and_it_replays_at_the_current_time() {
        let mut cache = Cache::default();
        let provider = |id: &str, status: &str| json!({"instanceId": id, "status": status});
        let snapshot = json!({"type": "snapshot", "config": {
            "serverTime": "then", "providers": [provider("a", "ok"), provider("b", "ok")],
        }});
        cache.record_stream(CONFIG, &[snapshot], true, NOW);
        let settings = |n: u8| json!({"type": "settingsUpdated", "payload": n});
        let deltas = json!([{"instanceId": "a"}, provider("b", "off")]);
        let deltas = json!({"type": "providerStatusDeltas", "payload": {"providers": deltas}});
        cache.record_stream(CONFIG, &[settings(1), settings(2), deltas], false, NOW);
        let replayed = cache.stream(CONFIG, NOW).unwrap();
        let config = json!({
            "serverTime": "1970-01-01T00:00:00.000Z",
            "providers": [provider("a", "ok"), provider("b", "off")],
        });
        assert_eq!(replayed.len(), 2);
        assert_eq!(replayed[0]["config"], config);
        assert_eq!(replayed[1], settings(2));
    }

    #[test]
    fn a_cursor_counts_only_in_its_own_event_log() {
        let capture = capture(7);
        assert!(capture.is_caught_up(Some(7), Some("log")));
        assert!(!capture.is_caught_up(Some(7), Some("another")));
        assert!(!capture.is_caught_up(Some(6), None) && !capture.is_caught_up(None, None));
        assert!(capture.has_thread("t", Some(5), None));
        assert!(!capture.has_thread("t", Some(4), None));
        assert!(!capture.has_thread("unknown", Some(5), None));
    }

    #[test]
    fn a_capture_survives_a_restart_and_a_dropped_directory_drops_all() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("vm-1");
        let recordings = Recordings::open(dir.clone());
        recordings.save_capture(capture(7)).unwrap();
        let before = NOW - chrono::TimeDelta::seconds(1);
        recordings.note_pause("op-0", before).unwrap();
        assert_eq!(recordings.capture().unwrap().manifest.pause_op_id, None);
        recordings.note_pause("op-1", NOW).unwrap();
        let again = Recordings::open(dir.clone());
        let manifest = again.capture().unwrap().manifest;
        assert_eq!(manifest.pause_op_id.as_deref(), Some("op-1"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(again.capture().is_none());
        again.save_capture(capture(8)).unwrap();
        assert_eq!(again.capture().unwrap().sequence(), 8);
    }
}
