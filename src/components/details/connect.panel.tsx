import { createContext, type ReactNode, useContext, useEffect, useState } from "react";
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

/** Asked for once, as the sign-ins, the row and its panel all show some of it. */
function useConnectState(machine: Machine) {
  const bridge = useBridge();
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

  const login = status?.login ?? null;
  const busy = pending || login !== null;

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

  const signIn = (provider: AgentProvider) => void run(() => bridge.startAgentSignIn(machine.id, provider));

  return { status, login, busy, error, toggle, openApprovalPage, cancel, signIn };
}

const ConnectContext = createContext<ReturnType<typeof useConnectState> | null>(null);

function ConnectProvider({ machine, children }: { machine: Machine; children: ReactNode }) {
  return <ConnectContext value={useConnectState(machine)}>{children}</ConnectContext>;
}

function useConnect() {
  const connect = useContext(ConnectContext);
  if (!connect) throw new Error("useConnect needs a ConnectProvider");
  return connect;
}

/** Sign-ins that wait for the user, and why T3 Connect does not work. */
function SignIns() {
  const { status, login, busy, error, openApprovalPage, cancel, signIn } = useConnect();
  const signInAgents = (status?.agents ?? []).filter((agent) => agent.needsSignIn);
  return (
    <>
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
              onClick={() => signIn(agent.provider)}
            >
              Sign in to {PROVIDER_LABEL[agent.provider]}
            </button>
          ))}
        </div>
      )}

      {error && <p role="alert">{error}</p>}
    </>
  );
}

function ConnectPanel() {
  const { status, busy, toggle } = useConnect();
  return (
    <div className="panel">
      <label className="setting-row">
        T3 Connect
        <input
          type="checkbox"
          role="switch"
          checked={status?.connectEnabled ?? false}
          disabled={!status || busy}
          onChange={(event) => toggle(event.target.checked)}
        />
      </label>
      <p className="connect-note">Scheduled automations run only while the Machine is running.</p>
    </div>
  );
}

const connectPanel: DetailsPanel = {
  order: 70,
  zone: "row",
  title: "T3 Connect",
  useRow: ({ localPort }) => {
    const { status } = useConnect();
    return { hidden: localPort === null, value: status ? (status.connectEnabled ? "On" : "Off") : undefined };
  },
  Component: ConnectPanel,
  Attention: SignIns,
  Provider: ConnectProvider,
};

export default connectPanel;
