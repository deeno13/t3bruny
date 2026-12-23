import { useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine } from "../../types";
import type { DetailsPanel } from "../slots";

function T3Access({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [busy, setBusy] = useState<"open" | "refresh" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { id, localPort, paired, cacheStale, latestThread } = machine;
  if (localPort === null) return null;

  const run = (what: "open" | "refresh", action: Promise<void>) => {
    setError(null);
    setBusy(what);
    action.catch((reason) => setError(String(reason))).finally(() => setBusy(null));
  };
  const open = (thread: string | null) => run("open", bridge.openInT3Code(id, thread));

  return (
    <div className="t3-access">
      {cacheStale && (
        <div>
          <span className="stale">Cached · may be stale</span>
          <button type="button" disabled={busy !== null} onClick={() => run("refresh", bridge.wakeAndRefresh(id))}>
            {busy === "refresh" ? "Refreshing…" : "Wake & Refresh"}
          </button>
        </div>
      )}
      <div className="actions">
        <button type="button" disabled={busy === "open"} onClick={() => open(null)}>
          {paired ? "Open in T3 Code" : "Pair with T3 Code"}
        </button>
        {paired && latestThread && (
          <button type="button" disabled={busy === "open"} onClick={() => open(latestThread)}>
            Open last thread in T3 Code
          </button>
        )}
      </div>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const t3Access: DetailsPanel = { order: 4, Component: T3Access };

export default t3Access;
