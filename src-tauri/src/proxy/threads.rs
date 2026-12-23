//! Chats kept on this computer, so they open without the machine. Each is the bounded snapshot
//! T3's server sends when a chat opens, in the encoding T3 Code asks for: one file per chat, named
//! by thread id, thread sequence and encoding. One stays good for as long as the chat does not
//! change, so a Capture only fetches the chats that did. The files are all there is: no index.
//! Adapted from t3boat (see NOTICE).

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Settled chats, and recordings nobody asked for, leave the cache after this long.
pub const STALE_AFTER: TimeDelta = TimeDelta::days(3);

/// What a client can take in a bounded snapshot, by its flag on `orchestration.subscribeThread`
/// and in the query of the HTTP route.
const ENCODINGS: [(&str, &str); 8] = [
    ("acceptDeferredWork", "deferWork"),
    ("acceptCompactTurnItems", "compactTurnItems"),
    ("acceptDedupedBodies", "dedupeBodies"),
    ("acceptCompactIds", "compactIds"),
    ("acceptDeferredTurns", "deferTurns"),
    ("acceptCompactItemBodies", "compactItemBodies"),
    ("acceptPrunedOffWindowMessages", "pruneOffWindowMessages"),
    ("acceptHistoryGap", "historyGap"),
];

/// How a bounded snapshot is encoded: a bit for each of `ENCODINGS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadFlags(u8);

impl ThreadFlags {
    fn of(on: impl Fn(&(&str, &str)) -> bool) -> Self {
        let bits = ENCODINGS.iter().enumerate();
        Self(bits.fold(0, |flags, (i, names)| flags | u8::from(on(names)) << i))
    }

    /// `None`: the client did not ask for a bounded snapshot; only the machine makes the other.
    pub fn from_payload(payload: &Value) -> Option<Self> {
        (payload["acceptBoundedSnapshot"] == true)
            .then(|| Self::of(|(flag, _)| payload[*flag] == true))
    }

    pub fn from_query(query: &HashMap<String, String>) -> Self {
        Self::of(|(_, name)| query.get(*name).is_some_and(|value| value == "1"))
    }

    pub fn query(self) -> String {
        let names = ENCODINGS.iter().enumerate();
        let on = names.filter(|(i, _)| self.0 >> i & 1 == 1);
        let pairs: Vec<_> = on.map(|(_, (_, name))| format!("{name}=1")).collect();
        pairs.join("&")
    }

    /// Whether a client that takes `accepted` can read this encoding: every flag is an option.
    fn is_read_by(self, accepted: Self) -> bool {
        self.0 & !accepted.0 == 0
    }
}

fn dir(recordings: &Path) -> PathBuf {
    recordings.join("threads")
}

/// The id goes in as hex, so none can name a path outside the store.
fn prefix(thread: &str, sequence: u64) -> String {
    let id: String = thread.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{id}.{sequence}.")
}

pub fn path(recordings: &Path, thread: &str, sequence: u64, flags: ThreadFlags) -> PathBuf {
    let prefix = prefix(thread, sequence);
    dir(recordings).join(format!("{prefix}{:08b}.json", flags.0))
}

/// The chat as of `sequence`, in an encoding a client that takes `accepted` can read.
pub fn read(
    recordings: &Path,
    thread: &str,
    sequence: u64,
    accepted: ThreadFlags,
) -> Option<Vec<u8>> {
    if let Ok(stored) = std::fs::read(path(recordings, thread, sequence, accepted)) {
        return Some(stored);
    }
    let prefix = prefix(thread, sequence);
    let readable = |file: &PathBuf| {
        let name = file.file_name().and_then(|name| name.to_str());
        name.and_then(|name| name.strip_prefix(&prefix)?.strip_suffix(".json"))
            .and_then(|flags| u8::from_str_radix(flags, 2).ok())
            .is_some_and(|flags| ThreadFlags(flags).is_read_by(accepted))
    };
    let files = std::fs::read_dir(dir(recordings)).ok()?.flatten();
    let file = files.map(|entry| entry.path()).find(readable)?;
    std::fs::read(file).ok()
}

/// The chats of `shell` worth keeping, most recently used first: those `opened` through the proxy,
/// and all that are not long settled.
pub fn wanted(
    shell: &Value,
    now: DateTime<Utc>,
    opened: impl Fn(&str) -> bool,
) -> Vec<(&str, &Value)> {
    let rows = shell["threads"].as_array().into_iter().flatten();
    let rows = rows.filter_map(|row| Some((row["id"].as_str()?, row)));
    let mut rows: Vec<_> = rows
        .filter(|(id, row)| opened(id) || !expired(row, now))
        .collect();
    rows.sort_by(|(_, a), (_, b)| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
    rows
}

/// A shell row of a chat settled longer ago than `STALE_AFTER`. Subagents settle with their
/// parent, so they leave with it.
fn expired(row: &Value, now: DateTime<Utc>) -> bool {
    row["settledOverride"] == "settled"
        && row["settledAt"]
            .as_str()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| now.signed_duration_since(at) > STALE_AFTER)
}

/// Removes everything but the chats as of `sequences`: chats that are gone or expired, earlier
/// states of the kept ones, and whatever an interrupted write left behind.
pub fn sweep(recordings: &Path, sequences: &BTreeMap<String, u64>) {
    let kept: Vec<_> = sequences.iter().map(|(id, seq)| prefix(id, *seq)).collect();
    super::cache::sweep(&dir(recordings), |file| {
        let name = file.file_name().and_then(|name| name.to_str());
        name.is_some_and(|name| {
            name.ends_with(".json") && kept.iter().any(|prefix| name.starts_with(prefix))
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flags_agree_between_socket_and_http() {
        let payload = json!({
            "acceptBoundedSnapshot": true, "acceptDeferredWork": true, "acceptHistoryGap": true,
        });
        let flags = ThreadFlags::from_payload(&payload).unwrap();
        assert_eq!(flags.query(), "deferWork=1&historyGap=1");
        let query = flags.query();
        let query = url::form_urlencoded::parse(query.as_bytes());
        assert_eq!(
            ThreadFlags::from_query(&query.into_owned().collect()),
            flags
        );
        assert!(ThreadFlags::from_payload(&json!({"acceptDeferredWork": true})).is_none());
    }

    #[test]
    fn a_chat_is_read_in_an_encoding_the_client_takes() {
        let root = tempfile::tempdir().unwrap();
        let (plain, compact) = (ThreadFlags(0), ThreadFlags(0b10));
        for (thread, flags) in [("..", plain), ("b", compact)] {
            let file = path(root.path(), thread, 7, flags);
            assert_eq!(file.parent(), Some(dir(root.path()).as_path()));
            crate::store::write_private(&file, thread.as_bytes()).unwrap();
        }
        let read = |thread, sequence, flags| read(root.path(), thread, sequence, flags);
        assert_eq!(read("..", 7, compact).unwrap(), b"..");
        assert_eq!(read("b", 7, ThreadFlags(0b11)).unwrap(), b"b");
        assert!(read("b", 7, plain).is_none(), "it cannot read that");
        assert!(read("b", 8, compact).is_none(), "it changed since");

        sweep(root.path(), &BTreeMap::from([("b".to_owned(), 7)]));
        assert!(read("..", 7, plain).is_none());
        assert!(read("b", 7, compact).is_some());
    }

    #[test]
    fn long_settled_chats_are_left_out_and_the_newest_come_first() {
        let now = "2026-11-16T12:00:00Z".parse().unwrap();
        let row = |id: &str, updated: &str, settled: Option<&str>| {
            json!({
                "id": id, "updatedAt": updated, "settledAt": settled,
                "settledOverride": settled.map(|_| "settled"),
            })
        };
        let shell = json!({"threads": [
            row("old", "2026-11-10T00:00:00.000Z", None),
            row("new", "2026-11-16T00:00:00.000Z", None),
            row("expired", "2026-11-16T01:00:00.000Z", Some("2026-11-13T11:59:00.000Z")),
            row("settled", "2026-11-15T12:00:00.000Z", Some("2026-11-13T12:00:00.000Z")),
        ]});
        let ids = |opened: &str| -> Vec<_> {
            let wanted = wanted(&shell, now, |id| id == opened);
            wanted.into_iter().map(|(id, _)| id.to_owned()).collect()
        };
        assert_eq!(ids(""), ["new", "settled", "old"]);
        assert_eq!(ids("expired"), ["expired", "new", "settled", "old"]);
    }
}
