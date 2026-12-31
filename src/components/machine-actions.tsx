import { useBridge } from "../api/bridge";
import type { Machine, PauseOutcome } from "../types";
import { ConfirmDialog } from "./ConfirmDialog";
import { useJob } from "./jobs";
import { Problem } from "./Problem";

/** Waking and pausing one Machine, the same from its row in the fleet and from its details. */
export function usePower({ id, powerState }: Machine) {
  const bridge = useBridge();
  const { job, running, error, start, clear } = useJob<PauseOutcome | null>(id, "power");
  return {
    running,
    error,
    clear,
    /** What was asked for, until Bruny says so itself. */
    doing: job?.state === "running" && powerState !== "other" ? (job.doing as "waking" | "pausing") : null,
    /** Set when another computer may be using the Machine, so pausing it needs a second yes. */
    lease: job?.state === "done" && job.result?.kind === "skippedForeignLease" ? job.result : null,
    wake: () => start("waking", () => bridge.wakeMachine(id).then(() => null)),
    pause: (includeForeignLeased: boolean) => start("pausing", () => bridge.pauseMachine(id, includeForeignLeased)),
  };
}

/** Wake or Pause, with a word or, in the fleet, as an icon. */
export function PowerButton({ machine, icon = false }: { machine: Machine; icon?: boolean }) {
  const { running, lease, wake, pause, clear } = usePower(machine);
  const { name, powerState } = machine;
  if (powerState === "other") return null;
  const paused = powerState === "paused";
  const verb = paused ? "Wake" : "Pause";
  const busy = running || powerState === "pausing";
  return (
    <>
      <button
        type="button"
        className={icon ? "icon-button" : undefined}
        aria-label={icon ? `${verb} ${name}` : undefined}
        title={icon ? verb : undefined}
        // Not `disabled`, which would lose the focus to the top of the page.
        aria-disabled={busy}
        onClick={() => busy || (paused ? wake() : pause(false))}
      >
        {icon ? (
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d={paused ? "M5.5 3.5v9l7-4.5z" : "M5.5 3.5v9M10.5 3.5v9"} />
          </svg>
        ) : (
          verb
        )}
      </button>
      {lease && (
        <ConfirmDialog title={`Pause ${name}?`} confirm="Pause anyway" onConfirm={() => pause(true)} onCancel={clear}>
          <p>
            {lease.host === null
              ? "Its Lease could not be checked. Another computer may be using it."
              : `It is leased by ${lease.host} (${lease.label}).`}
          </p>
        </ConfirmDialog>
      )}
    </>
  );
}

export function PowerProblem({ machine }: { machine: Machine }) {
  const { error, clear } = usePower(machine);
  return error && <Problem onDismiss={clear}>{error}</Problem>;
}

/** Opening one Machine in T3 Code, which pairs it first if it has to. */
export function useOpenInT3Code({ id }: Machine) {
  const bridge = useBridge();
  const { running, error, start, clear } = useJob<void>(id, "open");
  return { running, error, clear, open: (thread: string | null) => start("Opening…", () => bridge.openInT3Code(id, thread)) };
}

export function OpenProblem({ machine }: { machine: Machine }) {
  const { error, clear } = useOpenInT3Code(machine);
  return error && <Problem onDismiss={clear}>{error}</Problem>;
}
