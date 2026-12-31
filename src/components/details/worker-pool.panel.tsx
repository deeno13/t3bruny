import { createContext, type ReactNode, useContext, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { Machine, PoolOutcome } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import type { DetailsPanel } from "../slots";
import { LocalLocksOnly, usePoolStatus } from "../WorkerPoolBanner";

type Action = "acquire" | "release";
type Asking =
  | { about: "fallback"; action: Action; force: boolean; confirmBurstDelete: boolean }
  | { about: "foreign"; host: string; label: string; confirmed: boolean }
  | { about: "burstDelete"; reason: string; force: boolean; confirmed: boolean }
  | { about: "unlock" };

function remaining(secs: number) {
  const minutes = Math.floor(secs / 60);
  if (minutes >= 60) return `${Math.floor(minutes / 60)}h ${minutes % 60}m left`;
  return minutes > 0 ? `${minutes}m left` : `${secs}s left`;
}

/** Asked for once, as the row and its panel both need it. */
const PoolContext = createContext<ReturnType<typeof usePoolStatus> | null>(null);

function PoolProvider({ children }: { children: ReactNode }) {
  return <PoolContext value={usePoolStatus()}>{children}</PoolContext>;
}

function usePool() {
  const pool = useContext(PoolContext);
  if (!pool) throw new Error("usePool needs a PoolProvider");
  return pool;
}

function WorkerPool({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const { status, error: statusError, reload } = usePool();
  const [asking, setAsking] = useState<Asking | null>(null);
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const isBurst = machine.name.startsWith("burst-");
  const known = status?.workers.find((w) => w.name === machine.name);
  if (statusError) {
    return (
      <div className="panel">
        <p role="alert">{statusError}</p>
      </div>
    );
  }
  if (!status?.enabled || (!known && !isBurst)) return null;
  const name = machine.name;
  const lease = known?.lease ?? null;

  const run = async (action: Action | "unlock", force = false, confirmed = false, confirmBurstDelete = false) => {
    setAsking(null);
    setError(null);
    setBusy(true);
    try {
      const outcome: PoolOutcome =
        action === "unlock"
          ? await bridge.poolForceUnlock(name, true)
          : action === "acquire"
            ? await bridge.poolAcquire(name, label.trim() || null, confirmed)
            : await bridge.poolRelease(name, force, confirmed, confirmBurstDelete);
      if (outcome.kind === "needsConfirmation" && action !== "unlock") {
        setAsking({ about: "fallback", action, force, confirmBurstDelete });
      } else if (outcome.kind === "confirmBurstDelete") {
        setAsking({ about: "burstDelete", reason: outcome.reason, force, confirmed });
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
    status.usingFallback
      ? setAsking({ about: "fallback", action, force: false, confirmBurstDelete: false })
      : void run(action);
  const cancel = () => setAsking(null);

  return (
    <div className="panel">
      <div className="panel-header">
        <h2>Lease</h2>
        <span className="panel-meta">
          {!lease ? "Free" : lease.stale ? "Expired" : remaining(lease.remainingSecs)}
        </span>
      </div>
      {status.usingFallback && <LocalLocksOnly reason={status.fallbackReason} />}
      {lease && (
        <dl className="pool-lease">
          <dt>Host</dt>
          <dd>{lease.host}</dd>
          <dt>Label</dt>
          <dd>{lease.label}</dd>
        </dl>
      )}
      <div className="pool-actions">
        {known?.configured && !isBurst && (!lease || lease.stale) && (
          <>
            <input aria-label="Lease label" placeholder="Label" value={label} onChange={(e) => setLabel(e.target.value)} />
            <button type="button" disabled={busy} onClick={() => start("acquire")}>
              Acquire
            </button>
          </>
        )}
        {(lease || isBurst) && (
          <button type="button" disabled={busy} onClick={() => start("release")}>
            {isBurst ? "Release & Delete" : "Pause & Release"}
          </button>
        )}
        {lease && (
          <button type="button" className="destructive" disabled={busy} onClick={() => setAsking({ about: "unlock" })}>
            Force Unlock…
          </button>
        )}
      </div>
      {error && <p role="alert">{error}</p>}

      {asking?.about === "fallback" && (
        <ConfirmDialog
          title="Use local locks only?"
          confirm={asking.action === "acquire" ? "Acquire" : isBurst ? "Release & Delete" : "Pause & Release"}
          onConfirm={() => void run(asking.action, asking.force, true, asking.confirmBurstDelete)}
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
      {asking?.about === "burstDelete" && (
        <ConfirmDialog
          title={`Delete ${name}?`}
          confirm="Delete & Release"
          destructive
          onConfirm={() => void run("release", asking.force, asking.confirmed, true)}
          onCancel={cancel}
        >
          <p>{asking.reason}</p>
          <p>The Machine and its disk will be deleted. This cannot be undone.</p>
        </ConfirmDialog>
      )}
      {asking?.about === "unlock" && (
        <ConfirmDialog
          title={`Force Unlock ${name}?`}
          confirm="Force Unlock"
          destructive
          onConfirm={() => void run("unlock")}
          onCancel={cancel}
        >
          <p>
            The Lease is removed and the Machine is left as it is.
            {status.usingFallback && " Only the lock on this computer is removed."}
          </p>
        </ConfirmDialog>
      )}
    </div>
  );
}

const workerPool: DetailsPanel = {
  order: 110,
  zone: "row",
  title: "Worker Pool",
  useRow: ({ name }) => {
    const pool = useTopic("settings")?.workerPool;
    // Another computer's Workers are only known from its Leases.
    const leased = usePool().status?.workers.some((worker) => worker.name === name);
    const known = pool?.workers.includes(name) || name.startsWith("burst-") || leased;
    return { hidden: !pool?.enabled || !known };
  },
  Component: WorkerPool,
  Provider: PoolProvider,
};

export default workerPool;
