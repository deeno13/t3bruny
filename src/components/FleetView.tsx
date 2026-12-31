import { useState } from "react";
import type { Fleet, Machine } from "../types";
import { BillingSummaryStrip } from "./BillingSummaryStrip";
import { CleanupWarnings } from "./CleanupWarnings";
import { Disclaimer } from "./Disclaimer";
import { Header } from "./Header";
import { IdleNudgeBanner } from "./IdleNudgeBanner";
import { PauseAll } from "./PauseAll";
import { PowerBadge } from "./PowerBadge";
import { T3Removals } from "./T3Removals";
import { WorkerPoolBanner } from "./WorkerPoolBanner";

const byName = (a: Machine, b: Machine) => a.name.localeCompare(b.name, undefined, { numeric: true });

interface Props {
  fleet: Fleet | null;
  onOpen: (machine: Machine) => void;
  onNew: () => void;
  onSettings: () => void;
}

export function FleetView({ fleet, onOpen, onNew, onSettings }: Props) {
  const [problems, setProblems] = useState<string[]>([]);
  const machines = fleet?.machines.toSorted(byName) ?? [];
  const groups = [
    { label: "T3-Managed Machines", machines: machines.filter((m) => m.localPort !== null) },
    { label: "Plain VMs", machines: machines.filter((m) => m.localPort === null) },
  ].filter((group) => group.machines.length > 0);

  return (
    <>
      <Header title="Machines">
        <PauseAll machines={machines} onProblems={setProblems} />
        <button type="button" className="icon-button" aria-label="New Machine" onClick={onNew}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M8 3v10M3 8h10" />
          </svg>
        </button>
        <button type="button" className="icon-button" aria-label="Settings" onClick={onSettings}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M2 5h6m4 0h2M2 11h2m4 0h6" />
            <circle cx="10" cy="5" r="1.75" />
            <circle cx="6" cy="11" r="1.75" />
          </svg>
        </button>
      </Header>
      <BillingSummaryStrip />
      <main>
        {fleet?.error && <p role="alert">{fleet.error}</p>}
        <CleanupWarnings names={fleet?.cleanupWarnings ?? []} />
        <T3Removals names={fleet?.t3Removals ?? []} />
        <WorkerPoolBanner />
        <IdleNudgeBanner />
        {problems.map((problem) => (
          <p key={problem} role="alert">
            {problem}
          </p>
        ))}
        {groups.map((group) => (
          <ul key={group.label} className="machines" role="list" aria-label={group.label}>
            {group.machines.map((machine) => (
              <li key={machine.id}>
                <button type="button" className="machine" onClick={() => onOpen(machine)}>
                  <span className="name">{machine.name}</span>
                  {machine.undelivered.length > 0 ? (
                    <span className="stale destructive">Message not delivered</span>
                  ) : (
                    machine.cacheStale && (
                      <span className="stale">{machine.latestThread ? "May be stale" : "No chats cached"}</span>
                    )
                  )}
                  <PowerBadge machine={machine} />
                </button>
              </li>
            ))}
          </ul>
        ))}
        {fleet?.refreshedAt && machines.length === 0 && <p className="empty">No Machines yet</p>}
        {!fleet?.refreshedAt && !fleet?.error && <p className="empty">Loading…</p>}
      </main>
      <Disclaimer />
    </>
  );
}
