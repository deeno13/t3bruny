import { useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { Machine, ProvisioningStep } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import type { DetailsPanel } from "../slots";

const STEPS: Record<ProvisioningStep, string> = {
  starting: "Waiting for the Machine to start…",
  connecting: "Connecting…",
  installing: "Installing T3 Code…",
  finishing: "Finishing T3 Code setup…",
};

function Adopt({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const provisioning = useTopic("provisioning");
  const [waking, setWaking] = useState(false);
  const [asking, setAsking] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const { id, name, powerState, t3ServerVersion } = machine;
  const managed = machine.localPort !== null;
  const progress = provisioning?.machines.find((m) => m.vmId === id);
  const running = progress && !progress.error;
  const error = progress?.error ?? failure;
  const desktop = provisioning?.desktopVersion;

  const enable = async (switchVersion: boolean) => {
    setAsking(false);
    setFailure(null);
    try {
      if (powerState === "paused") {
        setWaking(true);
        await bridge.wakeMachine(id);
      }
      await bridge.enableT3Code(id, switchVersion);
    } catch (reason) {
      setFailure(String(reason));
    } finally {
      setWaking(false);
    }
  };

  return (
    <div className="adopt">
      {managed && t3ServerVersion && (
        <dl className="facts">
          <dt>T3 server</dt>
          <dd>{t3ServerVersion}</dd>
        </dl>
      )}
      {running ? (
        <p role="status">{STEPS[progress.step]}</p>
      ) : (
        <>
          {!managed && (
            <button
              type="button"
              className={powerState === "paused" ? undefined : "primary"}
              disabled={waking || (powerState !== "running" && powerState !== "paused")}
              onClick={() => void enable(false)}
            >
              {waking ? "Waking…" : powerState === "paused" ? "Wake and Enable T3 Code" : "Enable T3 Code"}
            </button>
          )}
          {managed && powerState === "running" && desktop && desktop !== t3ServerVersion && (
            <button type="button" onClick={() => setAsking(true)}>
              Match T3 Code Desktop…
            </button>
          )}
          {error && <p role="alert">{error}</p>}
        </>
      )}
      {asking && (
        <ConfirmDialog
          title={`Switch the T3 server on ${name}?`}
          confirm="Switch"
          onConfirm={() => void enable(true)}
          onCancel={() => setAsking(false)}
        >
          <p>
            It restarts with {desktop}, the version of T3 Code Desktop on this computer.
          </p>
        </ConfirmDialog>
      )}
    </div>
  );
}

const adopt: DetailsPanel = { order: 5, Component: Adopt };

export default adopt;
