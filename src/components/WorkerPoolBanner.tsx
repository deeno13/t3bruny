import { useCallback, useEffect, useState } from "react";
import { useBridge, useTopic } from "../api/bridge";
import type { PoolStatus } from "../types";
import { ConfirmDialog } from "./ConfirmDialog";

/**
 * The Worker Pool as it is now. Asked for when shown, when the popover regains focus and when
 * settings change, not polled: it may mean a trip to the lock host.
 */
export function usePoolStatus() {
  const bridge = useBridge();
  const pool = useTopic("settings")?.workerPool;
  const [status, setStatus] = useState<PoolStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const key = JSON.stringify(pool);

  const reload = useCallback(
    () =>
      bridge.poolStatus().then(
        (next) => {
          setStatus(next);
          setError(null);
        },
        (reason) => setError(String(reason)),
      ),
    [bridge],
  );
  useEffect(() => {
    if (!pool?.enabled) return setStatus(null);
    void reload();
    window.addEventListener("focus", reload);
    return () => window.removeEventListener("focus", reload);
  }, [reload, key]);

  return { status, error, reload };
}

export function LocalLocksOnly({ reason }: { reason: string | null }) {
  return (
    <p role="alert">
      Local locks only (lock host unreachable)
      {reason && `: ${reason}`}
    </p>
  );
}

export function WorkerPoolBanner() {
  const bridge = useBridge();
  const { status, reload } = usePoolStatus();
  const [askingFallback, setAskingFallback] = useState(false);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  if (!status?.enabled) return null;

  const burstFork = async (confirmed: boolean) => {
    setAskingFallback(false);
    setError(null);
    setDone(null);
    setBusy(true);
    try {
      const outcome = await bridge.poolBurstFork(null, confirmed);
      if (outcome.kind === "needsConfirmation") {
        setAskingFallback(true);
      } else if (outcome.kind === "acquired") {
        setDone(`Forked ${outcome.worker}`);
      } else if (outcome.kind === "leased") {
        setError(`Leased by ${outcome.host} (${outcome.label})`);
      }
    } catch (reason) {
      setError(String(reason));
    } finally {
      await reload();
      setBusy(false);
    }
  };

  return (
    <div className="pool-banner">
      {status.usingFallback && <LocalLocksOnly reason={status.fallbackReason} />}
      <div className="pool-banner-actions">
        <button
          type="button"
          disabled={busy}
          onClick={() => (status.usingFallback ? setAskingFallback(true) : void burstFork(false))}
        >
          Burst Fork
        </button>
      </div>
      {done && <p role="status">{done}</p>}
      {error && <p role="alert">{error}</p>}
      {askingFallback && (
        <ConfirmDialog
          title="Use local locks only?"
          confirm="Burst Fork"
          onConfirm={() => void burstFork(true)}
          onCancel={() => setAskingFallback(false)}
        >
          <p>The lock host is unreachable. Another computer may be using the VM slots.</p>
        </ConfirmDialog>
      )}
    </div>
  );
}
