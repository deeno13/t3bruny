import { type FormEvent, useId, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { LocalProject, Machine } from "../../types";
import { jobRow, useJob } from "../jobs";
import { Problem } from "../Problem";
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
  const [inspecting, setInspecting] = useState(false);
  const [inspectError, setInspectError] = useState<string | null>(null);
  const adding = useJob(machine.id, "project");
  const busy = inspecting ? "inspect" : adding.running ? "add" : null;
  const error = inspectError ?? (adding.error && redactSecrets(adding.error));
  const status = adding.job?.state === "done" ? adding.job.result : null;

  const pathInputId = useId();
  const envCheckboxId = useId();

  if (machine.localPort === null) {
    return null;
  }

  const trimmedPath = localPath.trim();

  const clearError = () => {
    setInspectError(null);
    adding.clear();
  };

  const handleInspect = async () => {
    if (!trimmedPath) return;
    setInspecting(true);
    clearError();
    setPreview(null);
    try {
      const inspected = await bridge.inspectLocalProject(trimmedPath);
      setPreview(inspected);
    } catch (reason) {
      setInspectError(redactSecrets(String(reason)));
    } finally {
      setInspecting(false);
    }
  };

  const handleAdd = (event: FormEvent) => {
    event.preventDefault();
    if (!trimmedPath) return;
    setInspectError(null);
    adding.start("Adding…", async () => {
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
      return `Added ${result.projectName} at ${result.cwd}.${unpushed}${envSummary}${failedSummary}`;
    });
  };

  return (
    <div className="panel projects-panel">
      <form className="sync-form" onSubmit={handleAdd} aria-busy={busy !== null}>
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
              clearError();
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

      {error && <Problem onDismiss={clearError}>{error}</Problem>}
      {status && (
        <p className="sync-status" role="status">
          {status}
        </p>
      )}
    </div>
  );
}

const projects: DetailsPanel = {
  order: 100,
  zone: "row",
  title: "Add Project",
  useRow: (machine) => ({ hidden: machine.localPort === null, ...jobRow(useJob(machine.id, "project").job) }),
  Component: AddProject,
};

export default projects;
