//! Active T3 Turns, read from the rows of T3's shell: an agent at work, or work it left running in
//! the background. A turn that only waits for a person to answer is not one. Adapted from t3boat's
//! watchdog (see NOTICE).

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const LIVE_STATUSES: [&str; 5] = ["queued", "preparing", "starting", "running", "waiting"];
/// Request kinds T3 settles itself: nobody is waited on.
const SELF_SETTLED: [&str; 2] = ["auth_refresh", "dynamic_tool_call"];
/// How long rows count without T3 answering, so a broken server cannot hold the tunnel open.
const TRUSTED_FOR: TimeDelta = TimeDelta::minutes(30);
/// What of a row says whether its agent works.
const KEPT: [&str; 9] = [
    "id",
    "status",
    "activeRunId",
    "activityRunStatus",
    "pendingRuntimeRequest",
    "pendingBackgroundTasks",
    "lineage",
    "delegatedFrom",
    "creationSource",
];

#[derive(Default)]
pub struct Turns {
    /// By thread id.
    rows: HashMap<String, Value>,
    /// Threads that work on beside a prompt a person has to answer.
    beside_prompt: HashSet<String>,
    /// When the whole shell was last read.
    seen_at: Option<DateTime<Utc>>,
}

impl Turns {
    /// Takes in the whole shell.
    pub fn read(&mut self, shell: &Value, now: DateTime<Utc>) {
        self.rows.clear();
        rows(shell).for_each(|row| self.keep(row));
        self.seen_at = Some(now);
    }

    /// Of the threads that wait on a person, those that work on meanwhile.
    pub fn set_beside_prompt(&mut self, threads: HashSet<String>) {
        self.beside_prompt = threads;
    }

    /// Takes in what a live `orchestration.subscribeShell` sends. Its snapshots are in the form its
    /// client asked for, maybe with rows left out, so only the changes count.
    pub fn observe(&mut self, items: &[Value]) {
        for item in items {
            match item["kind"].as_str().unwrap_or_default() {
                "thread.updated" => self.keep(&item["thread"]),
                "thread.patched" => {
                    let row = item["threadId"]
                        .as_str()
                        .and_then(|id| self.rows.get_mut(id));
                    if let (Some(row), Some(patch)) = (row, item["patch"].as_object()) {
                        for key in KEPT {
                            if let Some(value) = patch.get(key) {
                                row[key] = value.clone();
                            }
                        }
                    }
                }
                "thread.removed" => {
                    self.rows
                        .remove(item["threadId"].as_str().unwrap_or_default());
                }
                _ => {}
            }
        }
    }

    fn keep(&mut self, row: &Value) {
        if let Some(id) = row["id"].as_str() {
            let kept = KEPT.iter().map(|key| ((*key).to_owned(), row[key].clone()));
            self.rows
                .insert(id.to_owned(), Value::Object(kept.collect()));
        }
    }

    /// `None`: not known.
    pub fn active(&self, now: DateTime<Utc>) -> Option<bool> {
        self.seen_at.filter(|at| now - *at < TRUSTED_FOR)?;
        let here = here(self.rows.values());
        let active = |(id, row): (&String, &Value)| {
            has_background_work(row, &here)
                || is_running(row) && (!waits_on_person(row) || self.beside_prompt.contains(id))
        };
        Some(self.rows.iter().any(active))
    }
}

fn rows(shell: &Value) -> impl Iterator<Item = &Value> {
    shell["threads"].as_array().into_iter().flatten()
}

/// The threads that count by their own row. A provider's own background agent has a row without
/// runs, so it counts through its parent.
fn here<'a>(rows: impl Iterator<Item = &'a Value>) -> HashSet<&'a str> {
    rows.filter(|row| row["creationSource"] != "provider")
        .filter_map(|row| row["id"].as_str())
        .collect()
}

/// A pending request alone is no run: one left after a restart has none.
fn is_running(row: &Value) -> bool {
    let status = row["status"].as_str().unwrap_or_default();
    !row["activeRunId"].is_null()
        || !row["activityRunStatus"].is_null()
        || LIVE_STATUSES.contains(&status)
}

/// The run stopped at a prompt only a person answers: an approval, or a question it cannot go on
/// past.
fn waits_on_person(row: &Value) -> bool {
    let request = &row["pendingRuntimeRequest"];
    let kind = request["kind"].as_str().unwrap_or_default();
    if request.is_null()
        || request["blocking"] == false
        || SELF_SETTLED.contains(&kind)
        // A secret or a link card. The shell cannot tell them apart, and an agent that showed a
        // link works on.
        || request["userOnly"] == true
    {
        return false;
    }
    // A delegated child's question goes to the agent that delegated it.
    let delegated =
        row["lineage"]["relationshipToParent"] == "subagent" || !row["delegatedFrom"].is_null();
    !(delegated && kind == "user_input")
}

fn has_background_work(row: &Value, here: &HashSet<&str>) -> bool {
    let tasks = row["pendingBackgroundTasks"].as_array();
    tasks.into_iter().flatten().any(|task| {
        // T3 lists a watched pull request too; unless awaited, a person moves it next.
        let id = task["taskId"].as_str().unwrap_or_default();
        let watch = id.starts_with("pull-request-watch:") && task["awaited"] != true;
        is_own_work(task, here) && !watch && task["needsUserAction"] != true
    })
}

fn is_own_work(task: &Value, here: &HashSet<&str>) -> bool {
    let child = task["childThreadId"].as_str().unwrap_or_default();
    !((task["kind"] == "subagent" || task["type"] == "subagent") && here.contains(child))
}

/// The threads whose run waits on a person, for `works_beside_prompt` to look into.
pub fn waiting(shell: &Value) -> Vec<&Value> {
    let waits = |row: &&Value| is_running(row) && waits_on_person(row);
    rows(shell).filter(waits).collect()
}

/// Whether the waiting thread `row` works on beside its prompt. T3 lists no background work in the
/// shell while a run is active, so this reads the thread's own `projection`: a command, a tool or
/// a subagent still running that is not the one held up by the prompt, or a task its provider
/// still lists.
pub fn works_beside_prompt(shell: &Value, row: &Value, projection: &Value) -> bool {
    let here = here(rows(shell));
    let list = |name: &str| projection[name].as_array().into_iter().flatten();
    let by_id = |name: &str, id: &Value| list(name).find(|record| record["id"] == *id);
    let gates: Vec<(&Value, &Value)> = list("runtimeRequests")
        .filter(|request| {
            let kind = request["kind"].as_str().unwrap_or_default();
            request["status"] == "pending" && !SELF_SETTLED.contains(&kind)
        })
        .filter_map(|request| Some((request, by_id("nodes", &request["nodeId"])?)))
        .collect();
    let holds_up = |item: &Value| {
        gates.iter().any(|(request, node)| {
            let native = &request["nativeRequestRef"]["nativeId"];
            !node["parentNodeId"].is_null() && node["parentNodeId"] == item["nodeId"]
                || !native.is_null()
                    && request["providerTurnId"] == item["providerTurnId"]
                    && *native == item["nativeItemRef"]["nativeId"]
        })
    };
    let item_works = |item: &Value| {
        let kind = item["type"].as_str().unwrap_or_default();
        let status = item["status"].as_str().unwrap_or_default();
        let run = by_id("runs", &item["runId"]);
        matches!(kind, "command_execution" | "dynamic_tool" | "subagent")
            && matches!(status, "pending" | "running" | "waiting")
            && run.is_none_or(|run| run["status"] != "rolled_back")
            // It never ends.
            && item["input"]["persistent"] != true
            && is_own_work(item, &here)
            && (kind == "subagent" || !holds_up(item))
    };
    let tasks = list("providerThreads")
        .filter_map(|thread| thread["pendingBackgroundTasks"].as_array())
        .flatten();
    // A prompt from another run than the active one stops nothing.
    let prompt = &row["pendingRuntimeRequest"]["id"];
    let elsewhere = gates.iter().any(|(request, node)| {
        request["id"] == *prompt
            && !row["activeRunId"].is_null()
            && node["runId"] != row["activeRunId"]
    });
    elsewhere
        || list("turnItems").any(item_works)
        || tasks.into_iter().any(|task| is_own_work(task, &here))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn active(thread: Value) -> bool {
        let mut turns = Turns::default();
        let shell = json!({"threads": [thread]});
        turns.read(&shell, DateTime::UNIX_EPOCH);
        turns.active(DateTime::UNIX_EPOCH).unwrap()
    }

    #[test]
    fn a_turn_counts_unless_it_waits_on_a_person() {
        let running = |request: Value| {
            json!({
                "id": "t", "status": "running", "activeRunId": "r",
                "pendingRuntimeRequest": request,
            })
        };
        assert!(!active(
            json!({"id": "t", "status": "idle", "activeRunId": null})
        ));
        assert!(active(running(Value::Null)));
        let mut turns = Turns::default();
        let shell = json!({"threads": [running(json!({"id": "q", "kind": "command"}))]});
        turns.set_beside_prompt(["t".to_owned()].into());
        turns.read(&shell, DateTime::UNIX_EPOCH);
        assert_eq!(
            turns.active(DateTime::UNIX_EPOCH),
            Some(true),
            "it works on"
        );
        assert!(!active(running(json!({"id": "q", "kind": "command"}))));
        assert!(!active(running(json!({"id": "q", "kind": "user_input"}))));
        for works_on in [
            json!({"kind": "user_input", "blocking": false}),
            json!({"kind": "auth_refresh"}),
            json!({"kind": "user_input", "userOnly": true}),
        ] {
            assert!(active(running(works_on.clone())), "{works_on}");
        }
        let mut child = running(json!({"kind": "user_input"}));
        child["lineage"] = json!({"relationshipToParent": "subagent"});
        assert!(active(child), "its parent answers");
    }

    #[test]
    fn background_work_counts_without_a_run() {
        let with =
            |task: Value| json!({"id": "t", "status": "idle", "pendingBackgroundTasks": [task]});
        assert!(active(with(json!({"taskId": "b", "kind": "command"}))));
        assert!(!active(with(
            json!({"taskId": "pull-request-watch:1", "kind": "monitor"})
        )));
        assert!(!active(with(
            json!({"taskId": "b", "kind": "command", "needsUserAction": true})
        )));
        assert!(active(with(
            json!({"taskId": "s", "kind": "subagent", "childThreadId": "x"})
        )));
        let own_row = json!({"taskId": "s", "kind": "subagent", "childThreadId": "t"});
        assert!(!active(with(own_row)), "that thread counts by its own row");
    }

    #[test]
    fn changes_on_the_live_stream_count_at_once_and_old_rows_expire() {
        let mut turns = Turns::default();
        let now = DateTime::UNIX_EPOCH;
        assert_eq!(turns.active(now), None);
        turns.read(&json!({"threads": [{"id": "t", "status": "idle"}]}), now);
        turns.observe(&[json!({
            "kind": "thread.patched", "threadId": "t", "patch": {"status": "running", "title": "x"},
        })]);
        assert_eq!(turns.active(now), Some(true));
        assert_eq!(turns.active(now + TRUSTED_FOR), None);
        turns
            .observe(&[json!({"kind": "thread.updated", "thread": {"id": "t", "status": "idle"}})]);
        assert_eq!(turns.active(now), Some(false));
    }

    #[test]
    fn only_work_the_prompt_does_not_hold_up_goes_on_beside_it() {
        let row = json!({"id": "t", "activeRunId": "r", "pendingRuntimeRequest": {"id": "q"}});
        let shell = json!({"threads": [row]});
        let works = |items: Value, tasks: Value, gate_run: &str| {
            let projection = json!({
                "runs": [{"id": "r", "status": "running"}, {"id": "old", "status": "rolled_back"}],
                "nodes": [{"id": "gate", "parentNodeId": "tool", "runId": gate_run}],
                "runtimeRequests": [{
                    "id": "q", "nodeId": "gate", "kind": "command", "status": "pending",
                    "providerTurnId": "p", "nativeRequestRef": {"nativeId": "n"},
                }],
                "providerThreads": [{"pendingBackgroundTasks": tasks}],
                "turnItems": items,
            });
            works_beside_prompt(&shell, &row, &projection)
        };
        let command = |node: &str, status: &str, run: &str| json!([{"type": "command_execution", "status": status, "nodeId": node, "runId": run}]);
        assert!(!works(json!([]), json!([]), "r"));
        assert!(
            !works(command("tool", "running", "r"), json!([]), "r"),
            "held up"
        );
        assert!(!works(command("other", "completed", "r"), json!([]), "r"));
        assert!(!works(command("other", "running", "old"), json!([]), "r"));
        assert!(works(command("other", "running", "r"), json!([]), "r"));
        assert!(works(
            json!([]),
            json!([{"taskId": "b", "kind": "command"}]),
            "r"
        ));
        assert!(works(json!([]), json!([]), "another run"));
    }
}
