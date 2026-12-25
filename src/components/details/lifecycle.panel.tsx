import { useState } from "react";
import { useBridge } from "../../api/bridge";
import type { ForeignLease, Machine } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import type { DetailsPanel } from "../slots";

type Asking = { about: "unlock" } | { about: "delete" } | { about: "leased"; lease: ForeignLease };

function Lifecycle({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [asking, setAsking] = useState<Asking | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { id, name, powerState, locked } = machine;

  const run = async (action: () => Promise<void>) => {
    setAsking(null);
    setError(null);
    setBusy(true);
    try {
      await action();
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy(false);
    }
  };
  const pause = (includeForeignLeased: boolean) =>
    run(async () => {
      const outcome = await bridge.pauseMachine(id, includeForeignLeased);
      if (outcome.kind === "skippedForeignLease") setAsking({ about: "leased", lease: outcome });
    });
  const cancel = () => setAsking(null);

  return (
    <div className="lifecycle">
      <div className="actions">
        {powerState === "paused" && (
          <button type="button" className="primary" disabled={busy} onClick={() => void run(() => bridge.wakeMachine(id))}>
            Wake
          </button>
        )}
        {(powerState === "running" || powerState === "waking" || powerState === "pausing") && (
          <button type="button" disabled={busy || powerState === "pausing"} onClick={() => void pause(false)}>
            Pause
          </button>
        )}
      </div>
      <label className="setting">
        Delete Lock
        <input
          type="checkbox"
          role="switch"
          checked={locked}
          disabled={busy}
          onChange={() =>
            locked ? setAsking({ about: "unlock" }) : void run(() => bridge.setDeleteLock(id, true, false))
          }
        />
      </label>
      <div className="actions">
        <button type="button" className="destructive" disabled={busy || locked} onClick={() => setAsking({ about: "delete" })}>
          Delete Machine…
        </button>
      </div>
      {error && <p role="alert">{error}</p>}
      {asking?.about === "unlock" && (
        <ConfirmDialog
          title={`Unlock ${name}?`}
          confirm="Unlock"
          destructive
          onConfirm={() => void run(() => bridge.setDeleteLock(id, false, true))}
          onCancel={cancel}
        >
          <p>It can then be deleted.</p>
        </ConfirmDialog>
      )}
      {asking?.about === "delete" && (
        <ConfirmDialog
          title={`Delete ${name}?`}
          confirm="Delete"
          destructive
          onConfirm={() => void run(() => bridge.deleteMachine(id, true))}
          onCancel={cancel}
        >
          <p>The Machine and its disk are deleted. This cannot be undone.</p>
        </ConfirmDialog>
      )}
      {asking?.about === "leased" && (
        <ConfirmDialog title={`Pause ${name}?`} confirm="Pause anyway" onConfirm={() => void pause(true)} onCancel={cancel}>
          <p>
            {asking.lease.host === null
              ? "Its Lease could not be checked. Another computer may be using it."
              : `It is leased by ${asking.lease.host} (${asking.lease.label}).`}
          </p>
        </ConfirmDialog>
      )}
    </div>
  );
}

const lifecycle: DetailsPanel = { order: 10, Component: Lifecycle };

export default lifecycle;
