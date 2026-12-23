import { useEffect, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import { formatShortTime } from "../../format";
import type { ActivityItem } from "../../types";
import type { DetailsPanel } from "../slots";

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
      <div className="panel-header">
        <h2>Activity</h2>
      </div>
      {!items || items.length === 0 ? (
        <p className="panel-empty">{items ? "No recent activity" : "Loading…"}</p>
      ) : (
        <ul className="activity-list" role="list" aria-label="Activity Feed">
          {items.map((item) => (
            <li key={item.id} className="activity-row">
              <span className="activity-summary">{item.summary}</span>
              <time className="activity-time" dateTime={item.createdAt}>
                {formatShortTime(item.createdAt)}
              </time>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

const activity: DetailsPanel = { order: 20, Component: Activity };

export default activity;
