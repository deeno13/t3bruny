import { useState } from "react";
import { useBridge } from "../api/bridge";
import type { ForeignLease, Machine, PauseAllSummary } from "../types";
import { ConfirmDialog } from "./ConfirmDialog";

const leasedBy = (lease: ForeignLease) =>
  lease.host === null
    ? `${lease.vmName}'s Lease could not be checked`
    : `${lease.vmName} is leased by ${lease.host} (${lease.label})`;

interface Props {
  machines: Machine[];
  /** Told what was skipped or failed, and cleared when asking again. */
  onProblems: (problems: string[]) => void;
}

/** The header's Pause All, shown while there is anything to pause. */
export function PauseAll({ machines, onProblems }: Props) {
  const bridge = useBridge();
  /** The Leases to warn of; set while the dialog is open. */
  const [asking, setAsking] = useState<ForeignLease[] | null>(null);
  const [include, setInclude] = useState(false);
  const [busy, setBusy] = useState(false);
  const awake = machines.some((m) => m.powerState === "running" || m.powerState === "waking");

  const ask = async () => {
    setInclude(false);
    onProblems([]);
    setAsking(await bridge.foreignLeases().catch(() => []));
  };
  const pause = async () => {
    setAsking(null);
    setBusy(true);
    try {
      const summary: PauseAllSummary = await bridge.pauseAll(include);
      onProblems([
        ...summary.skippedForeign.map((lease) => `Skipped: ${leasedBy(lease)}`),
        ...summary.failed.map((failure) => `${failure.vmName}: ${failure.error}`),
      ]);
    } catch (error) {
      onProblems([String(error)]);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      {(awake || busy) && (
        <button type="button" disabled={busy} onClick={() => void ask()}>
          {busy ? "Pausing…" : "Pause All"}
        </button>
      )}
      {asking && (
        <ConfirmDialog
          title="Pause all Machines?"
          confirm="Pause All"
          destructive
          onConfirm={() => void pause()}
          onCancel={() => setAsking(null)}
        >
          {asking.length > 0 && (
            <>
              <ul>
                {asking.map((lease) => (
                  <li key={lease.vmId}>{leasedBy(lease)}</li>
                ))}
              </ul>
              <label>
                <input type="checkbox" checked={include} onChange={(e) => setInclude(e.target.checked)} />
                {asking.some((lease) => lease.host === null)
                  ? "Include machines that may be leased by other hosts"
                  : "Include machines leased by other hosts"}
              </label>
            </>
          )}
        </ConfirmDialog>
      )}
    </>
  );
}
