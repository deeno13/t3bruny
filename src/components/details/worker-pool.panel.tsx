import { useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine, PoolOutcome } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import type { DetailsPanel } from "../slots";
import { LocalLocksOnly, usePoolStatus } from "../WorkerPoolBanner";

type Action = "acquire" | "release";
type Asking =
  | { about: "fallback"; action: Action; force: boolean }
  | { about: "foreign"; host: string; label: string; confirmed: boolean }
  | { about: "unlock" };

function remaining(secs: number) {
  const minutes = Math.floor(secs / 60);
  if (minutes >= 60) return `${Math.floor(minutes / 60)}h ${minutes % 60}m left`;
  return minutes > 0 ? `${minutes}m left` : `${secs}s left`;
}

function WorkerPool({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const { status, error: statusError, reload } = usePoolStatus();
  const [asking, setAsking] = useState<Asking | null>(null);
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const worker = status?.workers.find((w) => w.name === machine.name);
  if (statusError) return <p role="alert">{statusError}</p>;
  if (!status?.enabled || !worker) return null;
  const { name, lease } = worker;

  const run = async (action: Action | "unlock", force = false, confirmed = false) => {
    setAsking(null);
    setError(null);
    setBusy(true);
    try {
      const outcome: PoolOutcome =
        action === "unlock"
          ? await bridge.poolForceUnlock(name, true)
          : action === "acquire"
            ? await bridge.poolAcquire(name, label.trim() || null, confirmed)
            : await bridge.poolRelease(name, force, confirmed);
      if (outcome.kind === "needsConfirmation" && action !== "unlock") {
        setAsking({ about: "fallback", action, force });
      } else if (outcome.kind === "leased") {
        if (action === "release") setAsking({ about: "foreign", ...outcome, confirmed });
        else setError(`Leased by ${outcome.host} (${outcome.label})`);
      }
    } catch (reason) {
      setError(String(reason));
    } finally {
      await reload();
      setBusy(false);
    }
  };
  const start = (action: Action) =>
    status.usingFallback ? setAsking({ about: "fallback", action, force: false }) : void run(action);
  const cancel = () => setAsking(null);

  return (
    <div className="panel">
      <div className="panel-header">
        <h2>Worker Pool</h2>
        <span className="panel-meta">
          {!lease ? "Free" : lease.stale ? "Expired" : remaining(lease.remainingSecs)}
        </span>
      </div>
      {status.usingFallback && <LocalLocksOnly />}
      {lease && (
        <dl className="pool-lease">
          <dt>Host</dt>
          <dd>{lease.host}</dd>
          <dt>Label</dt>
          <dd>{lease.label}</dd>
        </dl>
      )}
      <div className="pool-actions">
        {(!lease || lease.stale) && (
          <>
            <input aria-label="Lease label" placeholder="Label" value={label} onChange={(e) => setLabel(e.target.value)} />
            <button type="button" disabled={busy} onClick={() => start("acquire")}>
              Acquire
            </button>
          </>
        )}
        {lease && (
          <>
            <button type="button" disabled={busy} onClick={() => start("release")}>
              Pause &amp; Release
            </button>
            <button type="button" className="destructive" disabled={busy} onClick={() => setAsking({ about: "unlock" })}>
              Force Unlock…
            </button>
          </>
        )}
      </div>
      {error && <p role="alert">{error}</p>}

      {asking?.about === "fallback" && (
        <ConfirmDialog
          title="Use local locks only?"
          confirm={asking.action === "acquire" ? "Acquire" : "Pause & Release"}
          onConfirm={() => void run(asking.action, asking.force, true)}
          onCancel={cancel}
        >
          <p>The lock host is unreachable. Another computer may be using {name}.</p>
        </ConfirmDialog>
      )}
      {asking?.about === "foreign" && (
        <ConfirmDialog
          title={`Release ${name}?`}
          confirm="Release anyway"
          onConfirm={() => void run("release", true, asking.confirmed)}
          onCancel={cancel}
        >
          <p>
            It is leased by {asking.host} ({asking.label}).
          </p>
        </ConfirmDialog>
      )}
      {asking?.about === "unlock" && (
        <ConfirmDialog title={`Force Unlock ${name}?`} confirm="Force Unlock" onConfirm={() => void run("unlock")} onCancel={cancel}>
          <p>
            The Lease is removed and the Machine is left as it is.
            {status.usingFallback && " Only the lock on this computer is removed."}
          </p>
        </ConfirmDialog>
      )}
    </div>
  );
}

const workerPool: DetailsPanel = { order: 15, Component: WorkerPool };

export default workerPool;
