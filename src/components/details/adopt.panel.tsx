import { useBridge, useTopic } from "../../api/bridge";
import type { Machine, ProvisioningStep } from "../../types";
import { useJob } from "../jobs";
import { Problem } from "../Problem";
import type { DetailsPanel } from "../slots";

const STEPS: Record<ProvisioningStep, string> = {
  starting: "Waiting for the Machine to start…",
  connecting: "Connecting…",
  installing: "Installing T3 Code…",
  finishing: "Finishing T3 Code setup…",
};

/** Sets up T3 Code on a Machine, or changes the version of its server. */
export function useT3CodeSetup({ id, powerState }: Machine) {
  const bridge = useBridge();
  const provisioning = useTopic("provisioning");
  const { job, running, error, start, clear } = useJob<void>(id, "enable");
  const progress = provisioning?.machines.find((m) => m.vmId === id);
  return {
    desktopVersion: provisioning?.desktopVersion ?? null,
    step: progress && !progress.error ? STEPS[progress.step] : null,
    /** Kept by the backend until the next setup. */
    setupError: progress?.error ?? null,
    error,
    clear,
    running,
    doing: job?.state === "running" ? job.doing : null,
    enable: (switchVersion: boolean) =>
      start(powerState === "paused" ? "Waking…" : "Enabling…", async () => {
        if (powerState === "paused") await bridge.wakeMachine(id);
        await bridge.enableT3Code(id, switchVersion);
      }),
  };
}

function EnableT3Code({ machine }: { machine: Machine }) {
  const { step, running, doing, enable } = useT3CodeSetup(machine);
  const { powerState } = machine;
  if (machine.localPort !== null || step) return null;
  const busy = running || (powerState !== "running" && powerState !== "paused");
  return (
    <button type="button" className="primary" aria-disabled={busy} onClick={() => busy || enable(false)}>
      {doing ?? (powerState === "paused" ? "Wake and Enable T3 Code" : "Enable T3 Code")}
    </button>
  );
}

function SetupProgress({ machine }: { machine: Machine }) {
  const { step, setupError, error, clear } = useT3CodeSetup(machine);
  if (step) return <p role="status">{step}</p>;
  // The job fails with the setup's own error, or with a newer one, as when the Machine could not wake.
  if (error && error !== setupError) return <Problem onDismiss={clear}>{error}</Problem>;
  return setupError && <p role="alert">{setupError}</p>;
}

const adopt: DetailsPanel = { order: 10, zone: "actions", Component: EnableT3Code, Attention: SetupProgress };

export default adopt;
