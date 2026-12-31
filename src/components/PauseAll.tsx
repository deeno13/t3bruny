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
  pausing: boolean;
  onPausing: (pausing: boolean) => void;
  /** Told what was skipped or failed, and cleared when asking again. */
  onProblems: (problems: string[]) => void;
}

/** The header's Pause All, shown while there is anything to pause. The app holds how it goes, as the fleet may be left. */
export function PauseAll({ machines, pausing, onPausing, onProblems }: Props) {
  const bridge = useBridge();
  /** The Leases to warn of; set while the dialog is open. */
  const [asking, setAsking] = useState<ForeignLease[] | null>(null);
  const [include, setInclude] = useState(false);
  const [checking, setChecking] = useState(false);
  const busy = pausing || checking;
  const awake = machines.some((m) => m.powerState === "running" || m.powerState === "waking");

  const ask = async () => {
    setInclude(false);
    onProblems([]);
    setChecking(true);
    setAsking(await bridge.foreignLeases().catch(() => []));
    setChecking(false);
  };
  const pause = async () => {
    setAsking(null);
    onPausing(true);
    try {
      const summary: PauseAllSummary = await bridge.pauseAll(include);
      onProblems([
        ...summary.skippedForeign.map((lease) => `Skipped: ${leasedBy(lease)}`),
        ...summary.failed.map((failure) => `${failure.vmName}: ${failure.error}`),
      ]);
    } catch (error) {
      onProblems([String(error)]);
    } finally {
      onPausing(false);
    }
  };

  return (
    <>
      {(awake || pausing) && (
        <button type="button" aria-disabled={busy} onClick={() => busy || void ask()}>
          {pausing ? "Pausing…" : "Pause All"}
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
