import { useState } from "react";
import { useBridge, useTopic } from "../api/bridge";

/** Idle Nudges not yet answered, for where the notification has no buttons or was missed. */
export function IdleNudgeBanner() {
  const bridge = useBridge();
  const nudges = useTopic("idleNudge");
  const [busy, setBusy] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);

  const answer = (vmId: string, action: (vmId: string) => Promise<void>) => {
    setError(null);
    setBusy((ids) => [...ids, vmId]);
    action(vmId)
      .catch((reason) => setError(String(reason)))
      .finally(() => setBusy((ids) => ids.filter((id) => id !== vmId)));
  };

  return (
    <>
      {nudges?.map(({ vmId, vmName, idleMinutes }) => (
        <div key={vmId} className="idle-nudge" role="group" aria-label={`Idle Nudge for ${vmName}`}>
          <span>
            {vmName} idle for {idleMinutes}m
          </span>
          <button type="button" disabled={busy.includes(vmId)} onClick={() => answer(vmId, bridge.nudgePauseMachine)}>
            Pause
          </button>
          <button type="button" disabled={busy.includes(vmId)} onClick={() => answer(vmId, bridge.nudgeSnoozeMachine)}>
            Snooze 30m
          </button>
        </div>
      ))}
      {error && <p role="alert">{error}</p>}
    </>
  );
}
