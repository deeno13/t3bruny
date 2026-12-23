import type { Machine } from "../types";

const LABELS = { running: "Running", paused: "Paused", waking: "Waking", pausing: "Pausing" };

export function PowerBadge({ machine }: { machine: Machine }) {
  const label = machine.powerState === "other" ? machine.status : LABELS[machine.powerState];
  return <span className={`power power-${machine.powerState}`}>{label}</span>;
}
