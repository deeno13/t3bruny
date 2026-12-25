//! What each T3 RPC is to the proxy: a person at work, a read whose answer can be recorded, or
//! something T3 Code sends on its own. Adapted from t3boat (see NOTICE).
//!
//! A person's request reaches the machine, waking a Paused one. So does a read that a person waits
//! for when no recording answers it (`needs_machine`). Everything else is answered as recorded or
//! waits for the machine, and a call that is in none of these lists soon fails (`may_wait`). What
//! T3 Code sends on its own in a person's shape wakes no Paused machine (`is_unasked`).

use serde_json::Value;

/// Answered locally while asleep: fire-and-forget signals whose result is void. Waking for them
/// would keep the machine up just because the app is open.
const VOID_SIGNALS: &[&str] = &["pullRequests.invalidate", "vcs.refreshBranch"];

/// `*.report*` calls (`server.reportClientActivity`, `preview.reportProfiles`, ...) are the app
/// describing itself, never a request for work.
pub fn is_void_signal(tag: &str) -> bool {
    VOID_SIGNALS.contains(&tag) || tag.contains(".report")
}

/// Live tails that carry nothing while asleep: held open, silent. `subscribePreviewEvents` is
/// a feed of tab events with no snapshot: replayed, it would reopen some tabs of an earlier
/// session. `provider.install.subscribe` is a background probe: no install runs on a sleeping
/// machine.
pub const SILENT_STREAMS: &[&str] = &[
    "orchestration.subscribePromptSuggestion",
    "provider.install.subscribe",
    "subscribePreviewEvents",
];

/// Calls T3 Code makes on its own. While asleep they get their last answer from any epoch, or
/// fail: they must never wake the machine. `assets.createUrl` is the URL of an image a chat
/// shows: failing it frees T3 Code's few slots for the images that are stored.
const BACKGROUND_PROBES: &[&str] = &[
    "server.refreshProviders",
    "server.discoverSourceControl",
    "server.searchAcpRegistry",
    "agentSessions.scan",
    "vcs.refreshStatus",
    "assets.createUrl",
    // The icons of the files a chat names: a new set of paths with every chat.
    "filesystem.getMetadata",
    // `t3.json`, read as a chat opens and before the first message of a new one is sent, which
    // waits for the answer.
    "projects.readFile",
];

/// A background probe in the shape T3 Code sends on its own; in any other a person asked.
/// `server.searchAcpRegistry` lists the registry with an empty `query` and searches it with a
/// typed one. `server.refreshProviders` reloads the secrets only for the Refresh button of
/// the provider settings. `projects.readFile` reads any other file for a person who opened it.
pub fn is_background_probe(tag: &str, payload: &Value) -> bool {
    BACKGROUND_PROBES.contains(&tag)
        && match tag {
            "server.searchAcpRegistry" => payload["query"] == "",
            "server.refreshProviders" => payload["reloadSecrets"] != true,
            "projects.readFile" => payload["relativePath"] == "t3.json",
            _ => true,
        }
}

/// Thread UI writes that may wait for the next wake; the server dedupes them by `commandId`.
pub const DEFERRABLE_COMMANDS: &[&str] = &["thread.visit", "thread.mark-unread"];

/// A message sent to a sleeping machine: accepted at once, then delivered as the wake it starts
/// completes. A wake outlasts T3 Code's 15 s slow-request warning; the message shows as sent
/// meanwhile.
pub const WAKING_COMMANDS: &[&str] = &["message.dispatch"];

/// Whether the queued command is worth waking the machine for.
pub fn wakes_when_queued(command: &Value) -> bool {
    let kind = command["type"].as_str().unwrap_or_default();
    WAKING_COMMANDS.contains(&kind)
}

/// A command that is accepted while the machine cannot be reached, and delivered once it is.
pub fn is_queued_command(tag: &str, payload: &Value) -> bool {
    let kind = payload["type"].as_str().unwrap_or_default();
    tag == "orchestration.dispatchCommand"
        && (WAKING_COMMANDS.contains(&kind) || DEFERRABLE_COMMANDS.contains(&kind))
}

/// Whether the request shows someone at work on the machine, which keeps its tunnel open. T3 Code
/// marks chats as seen by itself.
pub fn keeps_tunnel_open(tag: &str, payload: &Value) -> bool {
    is_user_action(tag, payload) && (!is_queued_command(tag, payload) || wakes_when_queued(payload))
}

/// Whether a request no recording answers is worth reaching the machine for: a person asked, or
/// waits for the answer.
pub fn needs_machine(tag: &str, payload: &Value) -> bool {
    is_user_action(tag, payload)
        || matches!(
            tag,
            "orchestration.subscribeThread" | "orchestration.subscribeCommandOutput"
        )
        || AWAITED.contains(&tag)
        || recorded_unary(tag, payload) && !is_side_info(tag, payload)
}

/// Reads that follow what a person typed or clicked: a search, a pull request to start from, the
/// choices of a menu. Their answers are not recorded.
const AWAITED: &[&str] = &[
    "projects.searchEntries",
    "projects.searchContents",
    "git.resolvePullRequest",
    "orchestration.searchThreads",
    "orchestration.searchThread",
    "orchestration.searchThreadStream",
    "pullRequests.threadComments",
    "pullRequests.diffFileContents",
    "pullRequests.reviewerCandidates",
    "pullRequests.labelCandidates",
    "issues.comments",
    "issues.templates",
    "issues.candidates",
    "threadHandoff.options",
];

/// What T3 Code sends on its own in the very shape a person's request has. While the machine runs
/// it is treated as a person's; a Paused one is not woken for it: answered as last seen, or as
/// `session` says. A terminal whose drawer was left open is attached to and resized as its chat
/// opens; the config is asked for again after the connection went quiet, the machine's load every
/// 15 s; the device panel opens again with its chat, and a card in it asks where it can move to.
/// The sidebar shows the state of each issue that a chat in it is linked to.
/// The family of a chat is read as it opens and before it is deleted, and without `compactShell`
/// before one that someone settled.
pub fn is_unasked(tag: &str, payload: &Value) -> bool {
    match tag {
        "terminal.attach"
        | "terminal.resize"
        | "server.getConfig"
        | "server.getHostResources"
        | "issues.detail"
        | "threadHandoff.options" => true,
        "device.list" => !is_device_list_action(tag, payload),
        "orchestration.getThreadFamily" => payload["compactShell"] == true,
        _ => false,
    }
}

/// Whether a `terminal.write` only tells the program in it that its window gained or lost the
/// focus, which nobody typed.
pub fn is_focus_report(payload: &Value) -> bool {
    matches!(payload["data"].as_str(), Some("\x1b[I" | "\x1b[O"))
}

/// What a panel or page left open shows when it opens again. A Paused machine's is served as last
/// seen, and with nothing recorded wakes it: a person may wait for it.
pub fn fills_a_panel(tag: &str) -> bool {
    matches!(
        tag,
        "orchestration.getTurnItem"
            | "orchestration.getTurnDiff"
            | "orchestration.getFullThreadDiff"
            | "projects.listEntries"
            | "review.getDiffPreview"
            | "pullRequests.list"
            | "pullRequests.listStats"
            | "issues.list"
            | "server.getUsageSummary"
    )
}

/// Whether a request that no recording answers may wait for as long as the machine sleeps: a
/// stream, side information, and what reaches for the machine. T3 Code would wait without end for
/// anything else.
pub fn may_wait(tag: &str, payload: &Value) -> bool {
    is_subscription(tag) || is_side_info(tag, payload) || needs_machine(tag, payload)
}

pub enum Recording {
    /// Snapshot first, then deltas: replay every item in order.
    All,
    /// Every item is the full state: keep only the latest.
    Latest,
    /// `subscribeServerConfig`: a snapshot, then events that each replace one part of it.
    Config,
    /// Only the frame that ends it: a finished command's whole output. T3 Code closes the
    /// stream itself on that frame, so its replay needs no end of its own.
    Final,
}

/// Snapshot-first subscriptions whose recorded items replay to a fresh subscriber. Orchestration
/// shell and thread streams are not here: they carry cursors and are answered from the capture
/// and the thread store. A command's output is asked for by the person who expands its row:
/// held silent the row would load forever, so it replays once seen finished and wakes before.
pub fn recorded_stream(tag: &str) -> Option<Recording> {
    Some(match tag {
        "subscribeServerConfig" => Recording::Config,
        "subscribeServerLifecycle"
        | "subscribeAuthAccess"
        | "subscribeResourceTelemetry"
        | "subscribeTerminalMetadata"
        | "subscribeVcsStatus"
        | "subscribeVcsBranch"
        | "pullRequests.subscribeRefreshes"
        | "pullRequests.subscribeLinkedThreadRefreshes" => Recording::All,
        "scheduledTasks.subscribe"
        | "subscribeProjectClones"
        | "subscribeDeviceState"
        | "subscribeDiscoveredLocalServers" => Recording::Latest,
        "orchestration.subscribeCommandOutput" => Recording::Final,
        _ => return None,
    })
}

/// Streams every connect opens. Replayed even without a capture: connecting must never wake.
pub fn is_connection_stream(tag: &str) -> bool {
    matches!(
        tag,
        "subscribeServerConfig"
            | "subscribeServerLifecycle"
            | "subscribeAuthAccess"
            | "subscribeProjectClones"
            | "subscribeDeviceState"
    )
}

/// `device.list` that retries a device host, checks the versions of its tooling or updates it: an
/// action, not a read.
fn is_device_list_action(tag: &str, payload: &Value) -> bool {
    let asked = ["retryHostId", "inspectOnly", "updateTool"];
    tag == "device.list" && asked.iter().any(|key| !payload[key].is_null())
}

/// Unary reads whose last answer stays true while nothing changes on the machine, and the
/// background probes.
pub fn recorded_unary(tag: &str, payload: &Value) -> bool {
    !is_device_list_action(tag, payload)
        && (BACKGROUND_PROBES.contains(&tag)
            || matches!(
                tag,
                "server.getConfig"
                    | "server.getHostResources"
                    | "server.getUsageSummary"
                    | "server.listAcpRegistryProviders"
                    | "peerLinks.list"
                    | "cloud.getRelayClientStatus"
                    | "orchestration.getTurnDiff"
                    | "orchestration.getFullThreadDiff"
                    | "orchestration.getArchivedShellSnapshot"
                    | "orchestration.getThreadFamily"
                    | "orchestration.getThreadTitles"
                    | "orchestration.getThreadLinkMetadata"
                    | "orchestration.getWorktreeThreadIds"
                    | "orchestration.getOlderSettledThreads"
                    | "orchestration.getTurnItem"
                    | "mcpApps.toolInfo"
                    | "mcpApps.readResource"
                    | "projects.listEntries"
                    | "projects.readFile"
                    | "filesystem.browse"
                    | "review.getBranchCommits"
                    | "review.getDiffPreview"
                    | "review.getDiffFileContents"
                    | "vcs.listRefs"
                    | "pullRequests.list"
                    | "pullRequests.listStats"
                    | "pullRequests.summary"
                    | "pullRequests.detail"
                    | "pullRequests.checks"
                    | "pullRequests.routing"
                    | "issues.list"
                    | "issues.detail"
                    | "sourceControl.lookupRepository"
                    | "device.list"
            ))
}

/// What T3 Code asks for on its own as it starts and as a chat opens, only to show it around
/// the chat: git status, branch, terminals, servers, the pull request's badge and checks,
/// linked chats, the count of older chats, the branch list, the changed-files count. Served as
/// last seen, and never worth a wake: with nothing recorded the request waits, which is only
/// right because nothing a person does waits for it in turn.
///
/// Worktree setup and a chat's preview tabs wait too but are never recorded: a setup replayed
/// as still running would hold Send, and a list replayed as empty would close the tabs.
const SIDE_INFO: &[&str] = &[
    "subscribeVcsStatus",
    "subscribeVcsBranch",
    "subscribeWorktreeSetup",
    "subscribeTerminalMetadata",
    "subscribeDiscoveredLocalServers",
    "preview.list",
    "pullRequests.subscribeRefreshes",
    "pullRequests.summary",
    "pullRequests.checks",
    "orchestration.getThreadLinkMetadata",
];

/// Side information, or a call in the one shape T3 Code sends on its own: in any other a
/// person asked for it. `orchestration.getOlderSettledThreads` counts with `limit: 0` and
/// lists the chats under "Show more" otherwise. `vcs.listRefs` with a `query` is a search
/// (bar the `limit: 10` lookup of the chat's own branch; `limit: 1` confirms that a worktree
/// has a branch checked out before T3 Code reuses it), with a `cursor` a further page.
/// `review.getDiffPreview` with `metadataOnly` is the branch's changed-files count; otherwise
/// the files of a commit or of the working tree someone picked, or the diff someone reads.
pub fn is_side_info(tag: &str, payload: &Value) -> bool {
    SIDE_INFO.contains(&tag)
        || match tag {
            "orchestration.getOlderSettledThreads" => payload["limit"] == 0,
            "vcs.listRefs" => {
                payload["cursor"].is_null()
                    && (payload["query"].is_null() || payload["limit"] == 10)
            }
            "review.getDiffPreview" => {
                payload["metadataOnly"] == true && payload["sourceKind"] == "branch-range"
            }
            _ => false,
        }
}

/// Served as last seen, whatever the epoch: side information, and what T3 Code sends on its
/// own in the very shape a person also waits for: the linked machines (Send), a pull request
/// (a quick merge, the checks popover), the title of the chat that delegated this one, the
/// archived chats (their settings page), the chats under "Show more", the files of a commit
/// or of the working tree, an MCP app's tool definition and resources (a tool call, a click
/// in the app, an approved download). With nothing recorded those wake the machine: left
/// waiting, the person would wait too.
pub fn serves_last_seen(tag: &str, payload: &Value) -> bool {
    is_side_info(tag, payload)
        || matches!(
            tag,
            "peerLinks.list"
                | "orchestration.getThreadTitles"
                | "orchestration.getArchivedShellSnapshot"
                | "orchestration.getOlderSettledThreads"
                | "pullRequests.detail"
                | "mcpApps.toolInfo"
                | "mcpApps.readResource"
        )
        || tag == "review.getDiffPreview" && payload["metadataOnly"] == true
}

/// Reads that T3 Code writes back or acts on: files, automations and branches. Answered from
/// recordings that are behind, it would undo what was done since. Not `t3.json`: T3 Code saves a
/// file only over the contents it was shown. The automations wait without waking the machine, as
/// a chat that one of them wrote in asks for them too.
pub fn informs_edits(tag: &str, payload: &Value) -> bool {
    matches!(
        tag,
        "projects.readFile" | "scheduledTasks.subscribe" | "vcs.listRefs"
    ) && !is_background_probe(tag, payload)
}

/// Requests from a person at the keyboard: they keep the machine awake. An allow-list, so
/// whatever the app sends on its own never does.
pub fn is_user_action(tag: &str, payload: &Value) -> bool {
    const PREFIXES: &[&str] = &[
        "terminal.",
        "provider.",
        "scheduledTasks.",
        "projectClone.",
        "worktreeSetup.",
        "preview.",
        "device.",
    ];
    const ACTIONS: &[&str] = &[
        "orchestration.dispatchCommand",
        "orchestration.launchThread",
        "orchestration.stopWorkflow",
        "orchestration.forceStopThread",
        "projects.writeFile",
        "projects.mutate",
        "projects.ensureScratch",
        "projects.createNew",
        "projects.createFromThread",
        "threads.moveWorkspace",
        "threadHandoff.start",
        "threadHandoff.cancel",
        "threadHandoff.adopt",
        "workflows.answer",
        "workflows.resume",
        "workflows.cancel",
        "workflows.saveDefinition",
        "workflows.deleteDefinition",
        "workspace.addTaskFolderRepository",
        "workspace.approveLayoutCommands",
        "issues.create",
        "issues.comment",
        "issues.update",
        "issues.setState",
        "issues.react",
        "issueTrackers.connect",
        "issueTrackers.bindProject",
        "agentSessions.import",
        "homeWidgets.applyEdits",
        "homeWidgets.delete",
        "mcpApps.callTool",
        "shell.openInEditor",
        "assets.persistChatAttachments",
        "attachments.createUploadUrl",
        "attachments.delete",
        "vcs.pull",
        "vcs.createWorktree",
        "vcs.removeWorktree",
        "vcs.createRef",
        "vcs.switchRef",
        "vcs.init",
        "git.runStackedAction",
        "git.preparePullRequestThread",
        "sourceControl.cloneRepository",
        "sourceControl.publishRepository",
        "sourceControl.signInStart",
        "sourceControl.signInWait",
        "sourceControl.signInCancel",
        "sourceControl.star",
        "server.updateSettings",
        "server.updateProvider",
        "server.upsertKeybinding",
        "server.removeKeybinding",
        "server.runStorageCleanup",
        "server.reclaimDatabaseSpace",
        "server.updateServer",
        "server.updateServerWithProgress",
        "server.signalProcess",
        "server.setAcpRegistryProvider",
        "server.disableAcpRegistryProvider",
        "server.logoutAcpRegistry",
        "server.importAcpRegistrySession",
        "server.deleteAcpRegistrySession",
        "server.prepareAcpRegistryAgent",
        "server.uninstallAcpRegistryManagedBinary",
        "server.acceptAcpRegistryUrlAuth",
        "peerLinks.link",
        "peerLinks.unlink",
        "peerLinks.answerRequest",
        "peerLinks.pairLink",
        "peerLinks.pairClient",
        "guestShare.create",
        "cloud.installRelayClient",
        "secrets.answerRequest",
        "secrets.storePasted",
        "agentFeedback.answerRequest",
        "mcpGateway.signIn.start",
        "mcpGateway.signIn.complete",
        "mcpGateway.signOut",
    ];
    let passive = matches!(
        tag,
        "terminal.observe" | "provider.install.subscribe" | "device.detail"
    ) || tag.starts_with("scheduledTasks.subscribe")
        || is_void_signal(tag)
        || tag.contains(".list")
        || tag.contains(".get");
    // T3 Code also brings all machines to one tier by itself.
    let sets_tier = tag == "server.setTelemetryTier" && payload["source"] != "fleet_sync";
    is_device_list_action(tag, payload)
        || sets_tier
        || !passive
            && (ACTIONS.contains(&tag)
                || PREFIXES.iter().any(|p| tag.starts_with(p))
                || is_pull_request_write(tag))
}

fn is_pull_request_write(tag: &str) -> bool {
    matches!(
        tag.strip_prefix("pullRequests."),
        Some(
            "setFilesViewed"
                | "runAction"
                | "update"
                | "comment"
                | "updateComment"
                | "submitReview"
                | "replyToThread"
                | "setThreadResolution"
                | "setReaction"
                | "requestReviewers"
                | "setLabels"
                | "generateReviewGuide"
        )
    )
}

/// Streams that never end on their own.
pub fn is_subscription(tag: &str) -> bool {
    tag.starts_with("subscribe")
        || tag.contains(".subscribe")
        || matches!(
            tag,
            "terminal.observe" | "terminal.attach" | "workflows.counts"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Side information in the one shape T3 Code sends on its own.
    const SHAPED: [(&str, &str); 3] = [
        ("vcs.listRefs", r#"{"cwd":"/w","limit":100}"#),
        (
            "review.getDiffPreview",
            r#"{"cwd":"/w","metadataOnly":true,"sourceKind":"branch-range"}"#,
        ),
        (
            "orchestration.getOlderSettledThreads",
            r#"{"before":{"settledAt":"t"},"limit":0}"#,
        ),
    ];
    const NEVER_RECORDED: [&str; 2] = ["subscribeWorktreeSetup", "preview.list"];

    #[test]
    fn side_info_is_what_a_chat_shows_not_what_a_person_asks_for() {
        for (tag, payload) in SHAPED {
            assert!(
                is_side_info(tag, &serde_json::from_str(payload).unwrap()),
                "{tag}"
            );
        }
        // The lookup of a chat's own branch.
        assert!(is_side_info(
            "vcs.listRefs",
            &json!({"cwd": "/w", "query": "main", "limit": 10})
        ));
        // A search, a further page, the worktree check before a branch switch: true now or not at all.
        for asked in [
            json!({"cwd": "/w", "query": "ma", "limit": 100}),
            json!({"cwd": "/w", "cursor": 100, "limit": 100}),
            json!({"cwd": "/w", "query": "main", "refKind": "local", "limit": 1}),
        ] {
            assert!(!serves_last_seen("vcs.listRefs", &asked), "{asked}");
        }
        assert!(!serves_last_seen(
            "review.getDiffPreview",
            &json!({"cwd": "/w", "file": "a.rs"})
        ));
        assert!(!is_side_info(
            "projects.readFile",
            &json!({"cwd": "/w", "limit": 10})
        ));
        assert!(!is_side_info(
            "pullRequests.runAction",
            &json!({"number": 1})
        ));
    }

    #[test]
    fn marking_a_chat_as_seen_waits_and_keeps_nothing_open() {
        let dispatch = "orchestration.dispatchCommand";
        for (kind, queued, used) in [
            ("message.dispatch", true, true),
            ("thread.visit", true, false),
            ("thread.archive", false, true),
        ] {
            let command = json!({"type": kind});
            assert_eq!(is_queued_command(dispatch, &command), queued, "{kind}");
            assert_eq!(keeps_tunnel_open(dispatch, &command), used, "{kind}");
        }
        assert!(!keeps_tunnel_open(
            "server.reportClientActivity",
            &json!({})
        ));
        assert!(!needs_machine("orchestration.subscribeShell", &json!({})));
        assert!(needs_machine("orchestration.subscribeThread", &json!({})));
    }

    #[test]
    fn side_info_is_recorded_unless_a_stale_answer_would_break() {
        for tag in SIDE_INFO {
            let recorded = recorded_stream(tag).is_some() || recorded_unary(tag, &json!({}));
            assert_eq!(recorded, !NEVER_RECORDED.contains(tag), "{tag}");
            assert!(!is_user_action(tag, &json!({})), "{tag}");
        }
        for (tag, payload) in SHAPED {
            let payload = serde_json::from_str(payload).unwrap();
            assert!(
                recorded_unary(tag, &payload) && !is_user_action(tag, &payload),
                "{tag}"
            );
        }
        for tag in SILENT_STREAMS {
            assert!(recorded_stream(tag).is_none(), "{tag}");
        }
    }

    #[test]
    fn what_a_person_also_asks_for_wakes_when_unrecorded() {
        let awaited = [
            ("peerLinks.list", json!({})),
            ("orchestration.getThreadTitles", json!({})),
            ("orchestration.getArchivedShellSnapshot", json!({})),
            (
                "orchestration.getOlderSettledThreads",
                json!({"before": {"settledAt": "t"}, "limit": 25}),
            ),
            // A chat's pull request row and the read before a quick merge; the checks popover.
            (
                "pullRequests.detail",
                json!({"number": 1, "allowStale": false}),
            ),
            ("pullRequests.detail", json!({"number": 1})),
            (
                "review.getDiffPreview",
                json!({"cwd": "/w", "metadataOnly": true, "commitSha": "c"}),
            ),
            (
                "review.getDiffPreview",
                json!({"cwd": "/w", "metadataOnly": true, "sourceKind": "working-tree"}),
            ),
            (
                "mcpApps.toolInfo",
                json!({"threadId": "t", "itemId": "i", "name": "n"}),
            ),
            (
                "mcpApps.readResource",
                json!({"threadId": "t", "itemId": "i", "uri": "u"}),
            ),
        ];
        for (tag, payload) in awaited {
            let served = !is_side_info(tag, &payload)
                && serves_last_seen(tag, &payload)
                && recorded_unary(tag, &payload);
            assert!(served, "{tag} {payload}");
        }
        // The automations: replayed, or left waiting.
        assert!(!needs_machine("scheduledTasks.subscribe", &json!({})));
        assert!(recorded_stream("scheduledTasks.subscribe").is_some());
        // Starting a thread from a pull request is asked for, never sent on its own.
        assert!(!BACKGROUND_PROBES.contains(&"git.resolvePullRequest"));
        assert!(!recorded_unary("git.resolvePullRequest", &json!({})));
        // A command's output is read by expanding its row.
        let output = "orchestration.subscribeCommandOutput";
        assert!(matches!(recorded_stream(output), Some(Recording::Final)));
        assert!(!is_side_info(
            output,
            &json!({"threadId": "t", "itemId": "i"})
        ));
    }

    #[test]
    fn a_probe_in_a_shape_a_person_sends_wakes_when_unrecorded() {
        let search = "server.searchAcpRegistry";
        let refresh = "server.refreshProviders";
        let read = "projects.readFile";
        for (tag, payload) in [
            (search, json!({"query": "", "limit": 512})),
            (refresh, json!({})),
            (refresh, json!({"modelCatalogOnly": true})),
            (refresh, json!({"refreshModels": true})),
            (read, json!({"cwd": "/w", "relativePath": "t3.json"})),
        ] {
            assert!(is_background_probe(tag, &payload), "{tag} {payload}");
        }
        // A typed search, the Refresh button of the provider settings and a file someone opened:
        // true now, else a wake.
        for (tag, payload) in [
            (search, json!({"query": "cla"})),
            (
                refresh,
                json!({"refreshModels": true, "reloadSecrets": true}),
            ),
            (read, json!({"cwd": "/w", "relativePath": "a/t3.json"})),
        ] {
            let asked = !is_background_probe(tag, &payload)
                && recorded_unary(tag, &payload)
                && !serves_last_seen(tag, &payload);
            assert!(asked, "{tag} {payload}");
        }
        // "List sessions", "Refresh" and "Load more", and the update track's release: only ever
        // clicked, and an old answer would not do.
        for tag in ["server.listAcpRegistrySessions", "server.getNpmRelease"] {
            assert!(
                !is_background_probe(tag, &json!({})) && !recorded_unary(tag, &json!({})),
                "{tag}"
            );
        }
    }

    #[test]
    fn github_sign_in_and_star_are_a_person_and_a_repository_lookup_is_not() {
        for tag in [
            "sourceControl.signInStart",
            "sourceControl.signInWait",
            "sourceControl.signInCancel",
            "sourceControl.star",
        ] {
            assert!(is_user_action(tag, &json!({})), "{tag}");
        }
        assert!(!is_user_action(
            "sourceControl.lookupRepository",
            &json!({})
        ));
    }

    #[test]
    fn settings_and_link_clicks_are_a_person_and_client_upkeep_is_not() {
        for tag in [
            "server.upsertKeybinding",
            "server.removeKeybinding",
            "server.runStorageCleanup",
            "server.reclaimDatabaseSpace",
            "server.updateServer",
            "server.updateServerWithProgress",
            "server.signalProcess",
            "server.setAcpRegistryProvider",
            "server.disableAcpRegistryProvider",
            "server.logoutAcpRegistry",
            "server.importAcpRegistrySession",
            "server.deleteAcpRegistrySession",
            "server.prepareAcpRegistryAgent",
            "server.uninstallAcpRegistryManagedBinary",
            "server.acceptAcpRegistryUrlAuth",
            "peerLinks.link",
            "peerLinks.unlink",
            "peerLinks.answerRequest",
            "guestShare.create",
            "cloud.installRelayClient",
        ] {
            assert!(is_user_action(tag, &json!({})), "{tag}");
        }
        for tag in [
            "server.refreshUsageRates",
            "server.retryResourceTelemetry",
            "server.prepareTriage",
            "server.commitDesktopUpdate",
            "server.checkSecretSource",
            "server.checkOtlpEndpoint",
            "server.searchAcpRegistry",
        ] {
            assert!(!is_user_action(tag, &json!({})), "{tag}");
        }
    }

    #[test]
    fn image_urls_are_recorded_and_never_wake() {
        assert!(BACKGROUND_PROBES.contains(&"assets.createUrl"));
        assert!(recorded_unary("assets.createUrl", &json!({})));
        assert!(!is_user_action("assets.createUrl", &json!({})));
    }

    #[test]
    fn preview_and_device_actions_are_a_person_and_their_reads_are_not() {
        for tag in [
            "preview.open",
            "preview.resize",
            "preview.close",
            "preview.stopLocalServer",
            "device.open",
            "device.action",
        ] {
            assert!(is_user_action(tag, &json!({})), "{tag}");
        }
        for tag in [
            "preview.list",
            "preview.reportProfiles",
            "preview.reportStatus",
            "device.list",
            "device.detail",
        ] {
            assert!(!is_user_action(tag, &json!({})), "{tag}");
        }
        assert!(recorded_unary("device.list", &json!({})));
        // A retry of a device host, a look at its tools or their update: done now, never replayed.
        for payload in [
            json!({"retryHostId": "h"}),
            json!({"inspectOnly": true}),
            json!({"updateTool": "xcode"}),
        ] {
            assert!(
                is_user_action("device.list", &payload) && !recorded_unary("device.list", &payload),
                "{payload}"
            );
        }
    }
}
