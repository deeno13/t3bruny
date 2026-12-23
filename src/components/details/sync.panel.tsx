import { useId, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine } from "../../types";
import type { DetailsPanel } from "../slots";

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

function FolderSync({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [mode, setMode] = useState<Mode>("push");
  const [pushLocal, setPushLocal] = useState("");
  const [pushRemote, setPushRemote] = useState("");
  const [extraExcludes, setExtraExcludes] = useState("");
  const [pullRemote, setPullRemote] = useState("");
  const [pullLocal, setPullLocal] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);

  const pushLocalId = useId();
  const pushRemoteId = useId();
  const excludesId = useId();
  const pullRemoteId = useId();
  const pullLocalId = useId();

  const switchMode = (next: Mode) => {
    setMode(next);
    setError(null);
    setStatus(null);
  };

  const handlePush = async (event: React.FormEvent) => {
    event.preventDefault();
    const local = pushLocal.trim();
    if (!local) return;
    setBusy(true);
    setError(null);
    setStatus(null);
    try {
      const remote = pushRemote.trim() || null;
      const result = await bridge.pushFolder(machine.id, local, remote, parseExcludes(extraExcludes));
      const files = `${result.fileCount} ${result.fileCount === 1 ? "file" : "files"}`;
      const detail = result.excludedCount > 0 ? ` (${result.excludedCount} excluded)` : "";
      setStatus(`Pushed ${files} to ${result.remotePath}${detail}.`);
    } catch (reason) {
      setError(redactSecrets(String(reason)));
    } finally {
      setBusy(false);
    }
  };

  const handlePull = async (event: React.FormEvent) => {
    event.preventDefault();
    const remote = pullRemote.trim();
    const local = pullLocal.trim();
    if (!remote || !local) return;
    setBusy(true);
    setError(null);
    setStatus(null);
    try {
      const result = await bridge.pullFolder(machine.id, remote, local);
      setStatus(`Pulled ${result.remotePath} to ${result.localPath}.`);
    } catch (reason) {
      setError(redactSecrets(String(reason)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="panel sync-panel">
      <div className="panel-header">
        <h2>Folder Sync</h2>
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
        <form className="sync-form" onSubmit={(e) => void handlePush(e)}>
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
        <form className="sync-form" onSubmit={(e) => void handlePull(e)}>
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
          <button
            type="submit"
            className="primary"
            disabled={busy || pullRemote.trim() === "" || pullLocal.trim() === ""}
          >
            {busy ? "Pulling…" : "Pull folder"}
          </button>
        </form>
      )}

      {error && <p role="alert">{error}</p>}
      {status && (
        <p className="sync-status" role="status">
          {status}
        </p>
      )}
    </div>
  );
}

const sync: DetailsPanel = { order: 25, Component: FolderSync };

export default sync;
