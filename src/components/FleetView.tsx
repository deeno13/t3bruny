import { type Ref, useEffect, useRef, useState } from "react";
import { useBridge, useTopic } from "../api/bridge";
import type { Fleet, Machine } from "../types";
import { BillingSummaryStrip } from "./BillingSummaryStrip";
import { CleanupWarnings } from "./CleanupWarnings";
import { Disclaimer } from "./Disclaimer";
import { Header } from "./Header";
import { IdleNudgeBanner } from "./IdleNudgeBanner";
import { useJobFailed } from "./jobs";
import { OpenProblem, PowerButton, PowerProblem, useOpenInT3Code, usePower } from "./machine-actions";
import { PauseAll } from "./PauseAll";
import { PowerBadge } from "./PowerBadge";
import { Problem } from "./Problem";
import { T3Removals } from "./T3Removals";
import { WorkerPoolBanner } from "./WorkerPoolBanner";

const byName = (a: Machine, b: Machine) => a.name.localeCompare(b.name, undefined, { numeric: true });

interface Props {
  fleet: Fleet | null;
  /** What was just returned from: a Machine's id, `new` or `settings`. */
  left: string | null;
  createError: string | null;
  onDismissCreateError: () => void;
  pausingAll: boolean;
  onPausingAll: (pausing: boolean) => void;
  /** What Pause All skipped, or could not pause. */
  pauseProblems: string[];
  onPauseProblems: (problems: string[]) => void;
  onOpen: (machine: Machine) => void;
  onNew: () => void;
  onSettings: () => void;
}

export function FleetView(props: Props) {
  const { fleet, left, createError, pauseProblems, onOpen, onNew, onSettings } = props;
  const opener = useRef<HTMLButtonElement>(null);
  useEffect(() => opener.current?.focus(), []);
  const openerRef = (id: string) => (id === left ? opener : undefined);

  const machines = fleet?.machines.toSorted(byName) ?? [];
  const groups = [
    { label: "T3-Managed Machines", machines: machines.filter((m) => m.localPort !== null) },
    { label: "Plain VMs", machines: machines.filter((m) => m.localPort === null) },
  ].filter((group) => group.machines.length > 0);

  return (
    <>
      <Header title="Machines">
        <PauseAll
          machines={machines}
          pausing={props.pausingAll}
          onPausing={props.onPausingAll}
          onProblems={props.onPauseProblems}
        />
        <button type="button" ref={openerRef("new")} className="icon-button" aria-label="New Machine" onClick={onNew}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M8 3v10M3 8h10" />
          </svg>
        </button>
        <button
          type="button"
          ref={openerRef("settings")}
          className="icon-button"
          aria-label="Settings"
          onClick={onSettings}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M2 5h6m4 0h2M2 11h2m4 0h6" />
            <circle cx="10" cy="5" r="1.75" />
            <circle cx="6" cy="11" r="1.75" />
          </svg>
        </button>
      </Header>
      <BillingSummaryStrip />
      <main>
        {fleet?.error && <RefreshProblem error={fleet.error} />}
        {createError && (
          <Problem onDismiss={props.onDismissCreateError}>The Machine was not created: {createError}</Problem>
        )}
        <CleanupWarnings names={fleet?.cleanupWarnings ?? []} />
        <T3Removals names={fleet?.t3Removals ?? []} />
        <WorkerPoolBanner />
        <IdleNudgeBanner />
        {pauseProblems.map((problem) => (
          <Problem
            key={problem}
            onDismiss={() => props.onPauseProblems(pauseProblems.filter((other) => other !== problem))}
          >
            {problem}
          </Problem>
        ))}
        {groups.map((group) => (
          <ul key={group.label} className="machines" role="list" aria-label={group.label}>
            {group.machines.map((machine) => (
              <MachineRow
                key={machine.id}
                machine={machine}
                nameRef={openerRef(machine.id)}
                onOpen={() => onOpen(machine)}
              />
            ))}
          </ul>
        ))}
        {fleet?.refreshedAt && machines.length === 0 && (
          <div className="empty">
            <p>No Machines yet</p>
            <button type="button" className="primary" onClick={onNew}>
              New Machine
            </button>
          </div>
        )}
        {!fleet?.refreshedAt && !fleet?.error && <p className="empty">Loading…</p>}
      </main>
      <Disclaimer />
    </>
  );
}

/** Asks again only when told to: the fleet is refreshed on its own as well. */
function RefreshProblem({ error }: { error: string }) {
  const bridge = useBridge();
  const [busy, setBusy] = useState(false);
  const refresh = () => {
    setBusy(true);
    bridge
      .refreshFleet()
      // Why it failed again is then in the fleet.
      .catch(() => {})
      .finally(() => setBusy(false));
  };
  return (
    <div className="notice">
      <p role="alert">{error}</p>
      <button type="button" disabled={busy} onClick={refresh}>
        Try again
      </button>
    </div>
  );
}

interface RowProps {
  machine: Machine;
  nameRef: Ref<HTMLButtonElement> | undefined;
  onOpen: () => void;
}

function MachineRow({ machine, nameRef, onOpen }: RowProps) {
  const note = useNote(machine);
  return (
    <li>
      <div className="machine-row">
        <button type="button" ref={nameRef} className="machine" onClick={onOpen}>
          <span className="name" title={machine.name}>
            {machine.name}
          </span>
          {note && <span className={note.failed ? "stale destructive" : "stale"}>{note.text}</span>}
          <PowerBadge machine={machine} dotOnly={note !== null} />
        </button>
        {machine.paired && <OpenButton machine={machine} />}
        <PowerButton machine={machine} icon />
      </div>
      <OpenProblem machine={machine} />
      <PowerProblem machine={machine} />
    </li>
  );
}

/** The one thing worth knowing before opening the Machine, the most pressing first. */
function useNote(machine: Machine): { text: string; failed?: boolean } | null {
  const setup = useTopic("provisioning")?.machines.find((m) => m.vmId === machine.id);
  const failed = useJobFailed(machine.id);
  // Those two are told in full under the row.
  const told = [usePower(machine).error, useOpenInT3Code(machine).error].some((error) => error !== null);
  if (machine.undelivered.length > 0) return { text: "Message not delivered", failed: true };
  if (setup) return setup.error ? { text: "T3 Code setup failed", failed: true } : { text: "Setting up T3 Code…" };
  if (failed && !told) return { text: "Action failed", failed: true };
  return machine.cacheStale ? { text: machine.latestThread ? "May be stale" : "No chats cached" } : null;
}

function OpenButton({ machine }: { machine: Machine }) {
  const { running, open } = useOpenInT3Code(machine);
  return (
    <button
      type="button"
      className="icon-button"
      aria-label={`Open ${machine.name} in T3 Code`}
      title="Open in T3 Code"
      aria-disabled={running}
      onClick={() => open(null)}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path d="M9 3h4v4M13 3 7.5 8.5M7 4H4.5A1.5 1.5 0 0 0 3 5.5v6A1.5 1.5 0 0 0 4.5 13h6a1.5 1.5 0 0 0 1.5-1.5V9" />
      </svg>
    </button>
  );
}
