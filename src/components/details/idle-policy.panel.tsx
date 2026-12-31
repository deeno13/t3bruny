import { useEffect, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import { formatShortTime } from "../../format";
import type { Machine } from "../../types";
import type { DetailsPanel, RowState } from "../slots";

const IDLE_CHOICES = [10, 15, 30, 60];
const DURATIONS = [
  { minutes: 30, label: "30m" },
  { minutes: 60, label: "1h" },
  { minutes: 120, label: "2h" },
];

const idleLabel = (minutes: number) => (minutes === 0 ? "Never" : `${minutes}m`);

/** `1:59:59`, or `29:59` under an hour. */
function countdown(seconds: number): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  return `${hours ? `${hours}:${pad(minutes)}` : minutes}:${pad(seconds % 60)}`;
}

/** The time now, renewed each second while `ticking`. */
function useNow(ticking: boolean): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!ticking) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [ticking]);
  return now;
}

function IdlePolicyPanel({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const policy = useTopic("idlePolicy");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const stayAwake = policy?.stayAwake[machine.id];
  const now = useNow(stayAwake !== undefined);
  if (!policy) return null;

  const run = async (action: () => Promise<void>) => {
    setError(null);
    setBusy(true);
    try {
      await action();
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy(false);
    }
  };

  const left = stayAwake ? Math.ceil((Date.parse(stayAwake.until) - now) / 1000) : 0;
  const override = stayAwake?.mode.kind === "workOverride" ? stayAwake.mode : null;
  // A Work override stays until the machine's earlier value is back on it.
  const active = left > 0 || override !== null;
  const idle = override ? override.previousIdlePauseMinutes : (policy.idlePauseMinutes[machine.id] ?? null);
  const choices = idle && !IDLE_CHOICES.includes(idle) ? [...IDLE_CHOICES, idle].sort((a, b) => a - b) : IDLE_CHOICES;

  return (
    <div className="panel">
      {policy.effectivePlan === "workAndCompany" && (
        <label className="setting-row">
          Native Idle Pause
          <select
            aria-label="Native Idle Pause"
            value={idle === null ? "default" : String(idle)}
            disabled={busy || override !== null}
            onChange={(event) => {
              const { value } = event.target;
              void run(() => bridge.setNativeIdlePause(machine.id, value === "default" ? null : Number(value)));
            }}
          >
            <option value="default">Account default</option>
            {[...choices, 0].map((minutes) => (
              <option key={minutes} value={minutes}>
                {idleLabel(minutes)}
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="setting-row">
        Stay Awake
        {active ? (
          <span className="stay-awake">
            <span role="timer">{left > 0 ? countdown(left) : "Restoring…"}</span>
            <button type="button" disabled={busy} onClick={() => void run(() => bridge.cancelStayAwake(machine.id))}>
              Cancel
            </button>
          </span>
        ) : (
          <span className="stay-awake">
            {DURATIONS.map(({ minutes, label }) => (
              <button
                key={minutes}
                type="button"
                disabled={busy}
                onClick={() => void run(() => bridge.startStayAwake(machine.id, minutes))}
              >
                {label}
              </button>
            ))}
          </span>
        )}
      </div>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

/** What happens to the Machine when it is left alone. */
function useIdleRow({ id }: Machine): RowState {
  const policy = useTopic("idlePolicy");
  const settings = useTopic("settings");
  const until = policy?.stayAwake[id]?.until;
  if (until) return { value: `Awake until ${formatShortTime(until)}` };
  if (policy?.effectivePlan !== "workAndCompany") {
    return settings ? { value: `Nudge after ${settings.idleNudgeMinutes}m` } : {};
  }
  const minutes = policy.idlePauseMinutes[id] ?? null;
  if (minutes === null) return { value: "Account default" };
  return { value: minutes === 0 ? "Never pauses" : `Pause after ${minutes}m` };
}

const idlePolicy: DetailsPanel = {
  order: 60,
  zone: "row",
  title: "Idle",
  useRow: useIdleRow,
  Component: IdlePolicyPanel,
};

export default idlePolicy;
