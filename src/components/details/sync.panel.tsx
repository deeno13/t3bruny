import { useId, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { Machine, PullResult } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import { jobRow, useJob } from "../jobs";
import { Problem } from "../Problem";
import type { DetailsPanel, RowState } from "../slots";

const DEFAULT_EXCLUDES = [
  ".git",
  "node_modules",
  ".env",
  ".env.*",
  ".envrc",
  "*.key",
  "*.pem",
  "credentials.yml.enc",
  "**/bruny/config.json",
  ".DS_Store",
];

function redactSecrets(text: string): string {
  return text
    .replace(/abx_[A-Za-z0-9_-]*/g, "abx_[redacted]")
    .replace(/(^|[^A-Za-z0-9_])_token=[^&#\s"')>\],;]*/g, "$1_token=[REDACTED]");
}

function parseExcludes(raw: string): string[] {
  return raw
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
}

type Mode = "push" | "pull";

const counted = (count: number, noun: string) => `${count} ${count === 1 ? noun : `${noun}s`}`;

function pulledStatus({ fileCount, localPath, excludedCount, skippedSymlinks }: PullResult): string {
  const left = [
    excludedCount > 0 && `${excludedCount} excluded`,
    skippedSymlinks > 0 && `${counted(skippedSymlinks, "symlink")} skipped`,
  ].filter(Boolean);
  const detail = left.length > 0 ? ` (${left.join(", ")})` : "";
  return fileCount === 0
    ? `Nothing to pull to ${localPath}: every file is excluded or already the same${detail}.`
    : `Pulled ${counted(fileCount, "file")} to ${localPath}${detail}.`;
}

/** The page may have been closed since a push or pull started, so what it came to is not kept here. */
function useSync({ id }: Machine) {
  return {
    pull: useTopic("pulls")?.[id],
    /** Asking for the pull, or for its files to be replaced. It fails when the pull does. */
    asked: useJob<void>(id, "pull"),
    push: useJob(id, "push"),
  };
}

function FolderSync({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const { pull, asked, push } = useSync(machine);
  const [chosen, setMode] = useState<Mode | null>(null);
  const mode = chosen ?? (push.running || push.error || !(pull || asked.job) ? "push" : "pull");
  const [pushLocal, setPushLocal] = useState("");
  const [pushRemote, setPushRemote] = useState("");
  const [extraExcludes, setExtraExcludes] = useState("");
  const [pullRemote, setPullRemote] = useState("");
  const [pullLocal, setPullLocal] = useState("");
  const busy = push.running || asked.running || pull?.kind === "running" || pull?.kind === "writing";
  const shown = mode === "pull" && !busy ? pull : undefined;
  const failure = mode === "pull" ? asked.error : push.error;
  const error = failure && redactSecrets(failure);
  const pushed = mode === "push" && push.job?.state === "done" ? push.job.result : null;
  const status = shown?.kind === "pulled" ? pulledStatus(shown) : pushed;

  const pushLocalId = useId();
  const pushRemoteId = useId();
  const excludesId = useId();
  const pullRemoteId = useId();
  const pullLocalId = useId();

  const switchMode = (next: Mode) => {
    setMode(next);
    push.clear();
    asked.clear();
  };

  const handlePush = (event: React.FormEvent) => {
    event.preventDefault();
    const local = pushLocal.trim();
    if (!local) return;
    push.start("Pushing…", async () => {
      const remote = pushRemote.trim() || null;
      const result = await bridge.pushFolder(machine.id, local, remote, parseExcludes(extraExcludes));
      const files = counted(result.fileCount, "file");
      const detail = result.excludedCount > 0 ? ` (${result.excludedCount} excluded)` : "";
      return `Pushed ${files} to ${result.remotePath}${detail}.`;
    });
  };

  const handlePull = (event: React.FormEvent) => {
    event.preventDefault();
    const remote = pullRemote.trim();
    const local = pullLocal.trim();
    if (!remote || !local) return;
    asked.start("Pulling…", () => bridge.pullFolder(machine.id, remote, local));
  };

  return (
    <div className="panel sync-panel">
      <div className="panel-header">
        <div className="sync-mode" role="group" aria-label="Sync direction">
          <button
            type="button"
            className={mode === "push" ? "is-active" : undefined}
            aria-pressed={mode === "push"}
            disabled={busy}
            onClick={() => switchMode("push")}
          >
            Push
          </button>
          <button
            type="button"
            className={mode === "pull" ? "is-active" : undefined}
            aria-pressed={mode === "pull"}
            disabled={busy}
            onClick={() => switchMode("pull")}
          >
            Pull
          </button>
        </div>
      </div>

      {mode === "push" ? (
        <form className="sync-form" onSubmit={handlePush}>
          <label htmlFor={pushLocalId}>
            <span>Local folder</span>
            <input
              id={pushLocalId}
              type="text"
              placeholder="/path/to/folder"
              value={pushLocal}
              disabled={busy}
              onChange={(e) => setPushLocal(e.target.value)}
            />
          </label>
          <label htmlFor={pushRemoteId}>
            <span>Remote path</span>
            <input
              id={pushRemoteId}
              type="text"
              placeholder="work/my-app"
              value={pushRemote}
              disabled={busy}
              onChange={(e) => setPushRemote(e.target.value)}
            />
          </label>
          <label htmlFor={excludesId}>
            <span>Extra excludes</span>
            <input
              id={excludesId}
              type="text"
              placeholder="*.log, dist"
              value={extraExcludes}
              disabled={busy}
              onChange={(e) => setExtraExcludes(e.target.value)}
            />
          </label>
          <details className="sync-excludes">
            <summary>Default excludes</summary>
            <code>{DEFAULT_EXCLUDES.join(", ")}</code>
          </details>
          <button type="submit" className="primary" disabled={busy || pushLocal.trim() === ""}>
            {busy ? "Pushing…" : "Push folder"}
          </button>
        </form>
      ) : (
        <form className="sync-form" onSubmit={handlePull}>
          <label htmlFor={pullRemoteId}>
            <span>Remote path</span>
            <input
              id={pullRemoteId}
              type="text"
              placeholder="work/my-app/dist"
              value={pullRemote}
              disabled={busy}
              onChange={(e) => setPullRemote(e.target.value)}
            />
          </label>
          <label htmlFor={pullLocalId}>
            <span>Local folder</span>
            <input
              id={pullLocalId}
              type="text"
              placeholder="/path/to/destination"
              value={pullLocal}
              disabled={busy}
              onChange={(e) => setPullLocal(e.target.value)}
            />
          </label>
          <details className="sync-excludes">
            <summary>Default excludes</summary>
            <code>{DEFAULT_EXCLUDES.join(", ")}</code>
          </details>
          <div className="sync-actions">
            <button
              type="submit"
              className="primary"
              disabled={busy || pullRemote.trim() === "" || pullLocal.trim() === ""}
            >
              {busy ? "Pulling…" : "Pull folder"}
            </button>
            {pull?.kind === "running" && (
              <button type="button" onClick={() => void bridge.cancelPull(machine.id)}>
                Cancel
              </button>
            )}
          </div>
        </form>
      )}

      {error && <Problem onDismiss={() => switchMode(mode)}>{error}</Problem>}
      {status && (
        <p className="sync-status" role="status">
          {status}
        </p>
      )}
    </div>
  );
}

/** Asked wherever the row is, as the pull waits for the answer. */
function ReplaceFiles({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const { pull, asked } = useSync(machine);
  if (pull?.kind !== "needsConfirmation") return null;
  return (
    <ConfirmDialog
      key={pull.pullId}
      title={`Replace ${counted(pull.replacedCount, "local file")}?`}
      confirm="Replace"
      destructive
      onConfirm={() => asked.start("Pulling…", () => bridge.confirmPull(machine.id, pull.pullId))}
      onCancel={() => void bridge.cancelPull(machine.id)}
    >
      <ul>
        {pull.replaced.map((file) => (
          <li key={file}>{file}</li>
        ))}
        {pull.replacedCount > pull.replaced.length && <li>and {pull.replacedCount - pull.replaced.length} more</li>}
      </ul>
    </ConfirmDialog>
  );
}

function useSyncRow(machine: Machine): RowState {
  const { pull, asked, push } = useSync(machine);
  if (push.running || push.error) return jobRow(push.job);
  if (pull?.kind === "running" || pull?.kind === "writing") return { value: "Pulling…" };
  return jobRow(asked.job);
}

const sync: DetailsPanel = {
  order: 95,
  zone: "row",
  title: "Folder Sync",
  useRow: useSyncRow,
  Component: FolderSync,
  Attention: ReplaceFiles,
};

export default sync;
