import { useEffect, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { WorkerPoolSettings } from "../../types";
import type { SettingsSection } from "../slots";

function WorkerPool() {
  const bridge = useBridge();
  const settings = useTopic("settings");
  const [detected, setDetected] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    bridge.poolStatus().then(
      (status) => setDetected(status.brunyPoolDetected),
      (reason) => console.error("could not look for bruny-pool", reason),
    );
  }, [bridge]);
  if (!settings) return null;

  const pool = settings.workerPool;
  const save = (patch: Partial<WorkerPoolSettings>) => {
    setError(null);
    bridge
      .updateSettings({ ...settings, workerPool: { ...pool, ...patch } })
      .catch((reason) => setError(String(reason)));
  };
  /** Saved on leaving the field, so half-typed values never reach the lock host. */
  const field = (label: string, value: string, commit: (raw: string) => void, placeholder?: string) => (
    <label className="setting-row">
      {label}
      <input
        key={value}
        type="text"
        aria-label={`Worker Pool ${label}`}
        defaultValue={value}
        placeholder={placeholder}
        spellCheck={false}
        autoCapitalize="off"
        onBlur={(event) => event.target.value !== value && commit(event.target.value)}
      />
    </label>
  );
  const whole = (raw: string, fallback: number) => {
    const n = Math.floor(Number(raw));
    return Number.isFinite(n) && n > 0 ? n : fallback;
  };

  return (
    <div className="panel">
      <label className="setting-row">
        <h2>Worker Pool</h2>
        <input
          type="checkbox"
          role="switch"
          aria-label="Worker Pool"
          checked={pool.enabled}
          onChange={(event) => save({ enabled: event.target.checked })}
        />
      </label>
      {!pool.enabled && detected && <p className="panel-meta">bruny-pool found on PATH. Turn on to share its Leases.</p>}
      {pool.enabled && (
        <>
          {field("Lock host", pool.lockHost, (raw) => save({ lockHost: raw.trim() }), "This computer")}
          {field("Workers", pool.workers.join(", "), (raw) =>
            save({ workers: raw.split(",").map((w) => w.trim()).filter(Boolean) }),
          )}
          {field("Golden snapshot", pool.goldenSnapshot, (raw) => save({ goldenSnapshot: raw.trim() }))}
          {field("Max VMs", String(pool.maxVms), (raw) => save({ maxVms: whole(raw, pool.maxVms) }))}
          {field("Lease TTL (seconds)", String(pool.leaseTtlSecs), (raw) =>
            save({ leaseTtlSecs: whole(raw, pool.leaseTtlSecs) }),
          )}
        </>
      )}
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const workerPool: SettingsSection = { order: 30, Component: WorkerPool };

export default workerPool;
