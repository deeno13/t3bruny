import type { Fleet, Machine } from "../types";
import { Disclaimer } from "./Disclaimer";
import { Header } from "./Header";
import { PowerBadge } from "./PowerBadge";

const byName = (a: Machine, b: Machine) => a.name.localeCompare(b.name, undefined, { numeric: true });

interface Props {
  fleet: Fleet | null;
  onOpen: (machine: Machine) => void;
  onSettings: () => void;
}

export function FleetView({ fleet, onOpen, onSettings }: Props) {
  const machines = fleet?.machines.toSorted(byName) ?? [];
  const groups = [
    { label: "T3-Managed Machines", machines: machines.filter((m) => m.localPort !== null) },
    { label: "Plain VMs", machines: machines.filter((m) => m.localPort === null) },
  ].filter((group) => group.machines.length > 0);

  return (
    <>
      <Header title="Machines">
        <button type="button" className="icon-button" aria-label="Settings" onClick={onSettings}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M2 5h6m4 0h2M2 11h2m4 0h6" />
            <circle cx="10" cy="5" r="1.75" />
            <circle cx="6" cy="11" r="1.75" />
          </svg>
        </button>
      </Header>
      <main>
        {fleet?.error && <p role="alert">{fleet.error}</p>}
        {groups.map((group) => (
          <ul key={group.label} className="machines" aria-label={group.label}>
            {group.machines.map((machine) => (
              <li key={machine.id}>
                <button type="button" className="machine" onClick={() => onOpen(machine)}>
                  <span className="name">{machine.name}</span>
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
