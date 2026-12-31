import { useEffect, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import { formatFullTime, formatShortTime } from "../../format";
import type { ActivityItem } from "../../types";
import type { DetailsPanel } from "../slots";

/** Bruny's names for what happens to a Machine: asked for, then done. */
const LABELS: Record<string, string> = {
  "vm.create": "Creating",
  "vm.create.succeeded": "Created",
  "vm.fork": "Forking",
  "vm.fork.succeeded": "Forked",
  "vm.start": "Waking",
  "vm.start.succeeded": "Woke",
  "vm.resume": "Waking",
  "vm.resume.succeeded": "Woke",
  "vm.wake": "Waking",
  "vm.wake.succeeded": "Woke",
  "vm.stop": "Pausing",
  "vm.stop.succeeded": "Paused",
  "vm.pause": "Pausing",
  "vm.pause.succeeded": "Paused",
  "vm.delete": "Deleting",
  "vm.delete.succeeded": "Deleted",
  "vm.destroy": "Deleting",
  "vm.destroy.succeeded": "Deleted",
};

function Activity({ machine }: { machine: { id: string } }) {
  const bridge = useBridge();
  // Re-fetch when the shared events poller refreshes billing/events.
  const billing = useTopic("billing");
  const [items, setItems] = useState<ActivityItem[] | null>(null);

  useEffect(() => {
    let active = true;
    bridge.getActivity(machine.id, 20).then(
      (rows) => active && setItems(rows),
      () => active && setItems([]),
    );
    return () => {
      active = false;
    };
  }, [bridge, machine.id, billing]);

  return (
    <div className="panel">
      {!items || items.length === 0 ? (
        <p className="panel-empty">{items ? "No recent activity" : "Loading…"}</p>
      ) : (
        <ul className="activity-list" role="list" aria-label="Activity Feed">
          {items.map((item) => (
            <li key={item.id} className="activity-row">
              <span className="activity-summary">{LABELS[item.action] ?? item.action}</span>
              <time className="activity-time" dateTime={item.createdAt} title={formatFullTime(item.createdAt)}>
                {formatShortTime(item.createdAt)}
              </time>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

const activity: DetailsPanel = { order: 120, zone: "row", title: "Activity", Component: Activity };

export default activity;
