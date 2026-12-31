import { type FormEvent, useId, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { LocalProject, Machine } from "../../types";
import type { DetailsPanel } from "../slots";

function redactSecrets(text: string): string {
  return text
    .replace(/abx_[A-Za-z0-9_-]*/g, "abx_[redacted]")
    .replace(/(^|[^A-Za-z0-9_])_token=[^&#\s"')>\],;]*/g, "$1_token=[REDACTED]");
}

const counted = (count: number, noun: string) => `${count} ${count === 1 ? noun : `${noun}s`}`;

function AddProject({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [localPath, setLocalPath] = useState("");
  const [includeEnv, setIncludeEnv] = useState(false);
  const [preview, setPreview] = useState<LocalProject | null>(null);
  const [busy, setBusy] = useState<"inspect" | "add" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);

  const pathInputId = useId();
  const envCheckboxId = useId();

  if (machine.localPort === null) {
    return null;
  }

  const trimmedPath = localPath.trim();

  const handleInspect = async () => {
    if (!trimmedPath) return;
    setBusy("inspect");
    setError(null);
    setStatus(null);
    setPreview(null);
    try {
      const inspected = await bridge.inspectLocalProject(trimmedPath);
      setPreview(inspected);
    } catch (reason) {
      setError(redactSecrets(String(reason)));
    } finally {
      setBusy(null);
    }
  };

  const handleAdd = async (event: FormEvent) => {
    event.preventDefault();
    if (!trimmedPath) return;
    setBusy("add");
    setError(null);
    setStatus(null);
    try {
      const result = await bridge.addProject(machine.id, trimmedPath, includeEnv);
      const envSummary =
        result.envFilesWritten.length > 0
          ? ` Copied ${result.envFilesWritten.join(", ")}${
              result.envLinesScrubbed > 0 ? ` (${result.envLinesScrubbed} scrubbed)` : ""
            }.`
          : "";
      const failedSummary =
        result.failedEnvFiles.length > 0 ? ` Failed: ${result.failedEnvFiles.join("; ")}.` : "";
      const unpushed =
        result.unpushedCommits > 0
          ? ` Left out ${counted(result.unpushedCommits, "commit")} not pushed to origin.`
          : "";
      setStatus(`Added ${result.projectName} at ${result.cwd}.${unpushed}${envSummary}${failedSummary}`);
    } catch (reason) {
      setError(redactSecrets(String(reason)));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="panel projects-panel">
      <div className="panel-header">
        <h2>Add Project</h2>
      </div>
      <form className="sync-form" onSubmit={(e) => void handleAdd(e)} aria-busy={busy !== null}>
        <label htmlFor={pathInputId}>
          <span>Local Git repository</span>
          <input
            id={pathInputId}
            type="text"
            placeholder="/path/to/repo"
            value={localPath}
            disabled={busy !== null}
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            onChange={(e) => {
              setLocalPath(e.target.value);
              setPreview(null);
              setError(null);
              setStatus(null);
            }}
          />
        </label>

        <div className="projects-actions">
          <button type="button" disabled={busy !== null || !trimmedPath} onClick={() => void handleInspect()}>
            {busy === "inspect" ? "Inspecting…" : "Inspect"}
          </button>
          <button type="submit" className="primary" disabled={busy !== null || !trimmedPath}>
            {busy === "add" ? "Adding…" : "Add Project"}
          </button>
        </div>

        {preview && (
          <dl className="facts projects-preview">
            <dt>Remote</dt>
            <dd>{preview.remoteUrl}</dd>
            <dt>Branch</dt>
            <dd>
              {preview.branch}
              {preview.unpushedCommits > 0 && ` (${counted(preview.unpushedCommits, "commit")} not pushed)`}
            </dd>
            <dt>Destination</dt>
            <dd>{preview.destinationPath}</dd>
            {preview.envFiles.length > 0 && (
              <>
                <dt>.env files</dt>
                <dd>{preview.envFiles.join(", ")}</dd>
              </>
            )}
          </dl>
        )}

        <label className="projects-checkbox" htmlFor={envCheckboxId}>
          <input
            id={envCheckboxId}
            type="checkbox"
            checked={includeEnv}
            disabled={busy !== null}
            onChange={(e) => setIncludeEnv(e.target.checked)}
          />
          <span>Include .env files (BRUNY_API_KEY / abx_* scrubbed)</span>
        </label>
      </form>

      {error && <p role="alert">{error}</p>}
      {status && (
        <p className="sync-status" role="status">
          {status}
        </p>
      )}
    </div>
  );
}

const projects: DetailsPanel = { order: 20, Component: AddProject };

export default projects;
