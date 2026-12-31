import type { Machine } from "../types";
import { usePower } from "./machine-actions";

const LABELS = { running: "Running", paused: "Paused", waking: "Waking", pausing: "Pausing" };

/** `dotOnly` leaves the word to screen readers, where something else needs its room. */
export function PowerBadge({ machine, dotOnly = false }: { machine: Machine; dotOnly?: boolean }) {
  const { status } = machine;
  const doing = usePower(machine).doing;
  const powerState = doing ?? machine.powerState;
  const label = powerState === "other" ? status.charAt(0).toUpperCase() + status.slice(1) : LABELS[powerState];
  return (
    <span className={`power power-${powerState}`}>
      <span className={dotOnly ? "visually-hidden" : undefined}>{label}</span>
    </span>
  );
}
