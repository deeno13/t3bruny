import { useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine, UndeliveredMessage } from "../../types";
import type { DetailsPanel } from "../slots";

function T3Access({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [busy, setBusy] = useState<"open" | "refresh" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const { id, localPort, paired, cacheStale, latestThread, undelivered } = machine;
  if (localPort === null) return null;

  const run = (what: "open" | "refresh", action: Promise<void>) => {
    setError(null);
    setBusy(what);
    action.catch((reason) => setError(String(reason))).finally(() => setBusy(null));
  };
  const open = (thread: string | null) => run("open", bridge.openInT3Code(id, thread));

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
    <div className="t3-access">
      {undelivered.map((message) => (
        <div key={message.id} className="undelivered" role="group" aria-label="Message not delivered">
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
      {cacheStale && (
        <div>
          <span className="stale">{latestThread ? "Cached · may be stale" : "No chats cached yet"}</span>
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
