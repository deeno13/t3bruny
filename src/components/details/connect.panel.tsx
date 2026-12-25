import { useEffect, useId, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { AgentProvider, ConnectStatus, LoginKind, LoginStep, Machine } from "../../types";
import type { DetailsPanel } from "../slots";

const KIND_LABEL: Record<LoginKind, string> = {
  t3Connect: "T3 Connect",
  claude: "Claude",
  codex: "Codex",
};

const STEP_LABEL: Record<LoginStep, string> = {
  waking: "Waking…",
  starting: "Starting…",
  browser: "Waiting for approval…",
  finishing: "Finishing…",
};

const PROVIDER_LABEL: Record<AgentProvider, string> = {
  claude: "Claude",
  codex: "Codex",
};

function isCancelled(reason: unknown): boolean {
  return String(reason).toLowerCase().includes("cancelled");
}

function ConnectPanel({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const headingId = useId();
  const [status, setStatus] = useState<ConnectStatus | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (machine.localPort === null) return;
    let cancelled = false;
    const unsubscribe = bridge.subscribe("connect", (next) => {
      if (!cancelled && next && next.vmId === machine.id) {
        setStatus(next);
      }
    });
    bridge.getConnectStatus(machine.id).then(
      (loaded) => {
        if (!cancelled) setStatus(loaded);
      },
      (reason) => {
        if (!cancelled) setError(String(reason));
      },
    );
    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, [bridge, machine.id, machine.localPort, machine.powerState]);

  if (machine.localPort === null) return null;

  const login = status?.login ?? null;
  const busy = pending || login !== null;
  const signInAgents = (status?.agents ?? []).filter((agent) => agent.needsSignIn);

  const run = async (action: () => Promise<ConnectStatus>) => {
    setError(null);
    setPending(true);
    try {
      const next = await action();
      setStatus(next);
    } catch (reason) {
      if (!isCancelled(reason)) {
        setError(String(reason));
      }
    } finally {
      setPending(false);
    }
  };

  const toggle = (enabled: boolean) => {
    void run(() =>
      enabled ? bridge.enableT3Connect(machine.id) : bridge.disableT3Connect(machine.id),
    );
  };

  const openApprovalPage = () => {
    setError(null);
    void bridge.openApprovalPage(machine.id).catch((reason) => setError(String(reason)));
  };

  const cancel = () => {
    void bridge.cancelSignIn(machine.id).catch((reason) => setError(String(reason)));
  };

  return (
    <div className="panel connect-panel">
      <div className="panel-header">
        <h2 id={headingId}>T3 Connect</h2>
        <input
          type="checkbox"
          role="switch"
          aria-labelledby={headingId}
          checked={status?.connectEnabled ?? false}
          disabled={!status || busy}
          onChange={(event) => toggle(event.target.checked)}
        />
      </div>

      {status?.problem && !busy && <p role="alert">{status.problem}</p>}

      {login && (
        <div className="connect-login" role="status">
          <div className="connect-login-info">
            <span>
              {KIND_LABEL[login.kind]} · {STEP_LABEL[login.step]}
            </span>
            {login.approvalUrl && (
              <button
                type="button"
                className="link"
                onClick={openApprovalPage}
              >
                Open approval page
              </button>
            )}
          </div>
          <button
            type="button"
            disabled={login.step === "finishing"}
            onClick={cancel}
          >
            Cancel
          </button>
        </div>
      )}

      {signInAgents.length > 0 && (
        <div className="connect-agents">
          {signInAgents.map((agent) => (
            <button
              key={agent.provider}
              type="button"
              disabled={busy}
              onClick={() => void run(() => bridge.startAgentSignIn(machine.id, agent.provider))}
            >
              Sign in to {PROVIDER_LABEL[agent.provider]}
            </button>
          ))}
        </div>
      )}

      <p className="connect-note">
        Paused Machines do not auto-wake for scheduled automations in v1. Use T3 Connect or Stay
        Awake.
      </p>

      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const connectPanel: DetailsPanel = { order: 6, Component: ConnectPanel };

export default connectPanel;
