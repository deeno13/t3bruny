import { useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine, UndeliveredMessage } from "../../types";
import { useJob } from "../jobs";
import { OpenProblem, useOpenInT3Code } from "../machine-actions";
import { Problem } from "../Problem";
import type { DetailsPanel } from "../slots";

function OpenInT3Code({ machine }: { machine: Machine }) {
  const { running, open } = useOpenInT3Code(machine);
  if (machine.localPort === null) return null;
  return (
    <button type="button" className="primary" aria-disabled={running} onClick={() => open(null)}>
      {machine.paired ? "Open in T3 Code" : "Pair with T3 Code"}
    </button>
  );
}

/** What T3 Code shows that the Machine does not have, or the other way round. */
function OutOfStep({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const { id, localPort, cacheStale, latestThread, undelivered } = machine;
  const refresh = useJob<void>(id, "refresh");
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  if (localPort === null) return null;

  const fail = (reason: unknown) => setError(String(reason));
  const copy = async (message: UndeliveredMessage) => {
    setError(null);
    await navigator.clipboard.writeText(message.text);
    setCopied(message.id);
    window.setTimeout(() => setCopied((current) => (current === message.id ? null : current)), 1500);
  };
  const dismiss = (message: UndeliveredMessage) => {
    setError(null);
    bridge.dismissMessage(id, message.id).catch(fail);
  };

  return (
    <>
      <OpenProblem machine={machine} />
      {undelivered.map((message) => (
        <div key={message.id} className="notice undelivered" role="group" aria-label="Message not delivered">
          <p>{message.text}</p>
          <span className={message.reason === null ? "stale" : "destructive"}>
            {message.reason ?? "Waiting for the Machine"}
          </span>
          <button type="button" onClick={() => void copy(message).catch(fail)}>
            {copied === message.id ? "Copied" : "Copy"}
          </button>
          {message.reason !== null && (
            <button type="button" onClick={() => dismiss(message)}>
              Dismiss
            </button>
          )}
        </div>
      ))}
      {error && <p role="alert">{error}</p>}
      {cacheStale && (
        <div className="notice">
          <span className="stale">{latestThread ? "Cached · may be stale" : "No chats cached yet"}</span>
          <button
            type="button"
            aria-disabled={refresh.running}
            onClick={() => refresh.start("Refreshing…", () => bridge.wakeAndRefresh(id))}
          >
            {refresh.running ? "Refreshing…" : "Wake & Refresh"}
          </button>
        </div>
      )}
      {refresh.error && <Problem onDismiss={refresh.clear}>{refresh.error}</Problem>}
    </>
  );
}

const t3Access: DetailsPanel = { order: 0, zone: "actions", Component: OpenInT3Code, Attention: OutOfStep };

export default t3Access;
