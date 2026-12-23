import { useCallback, useEffect, useState } from "react";
import { useBridge, useTopic } from "../api/bridge";
import type { PoolStatus } from "../types";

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

export function LocalLocksOnly() {
  return <p role="alert">Local locks only (lock host unreachable)</p>;
}

export function WorkerPoolBanner() {
  const { status } = usePoolStatus();
  return status?.usingFallback ? <LocalLocksOnly /> : null;
}
