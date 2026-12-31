import { useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import { jobRow, useJob } from "../jobs";
import { Problem } from "../Problem";
import type { DetailsPanel } from "../slots";
import { useT3CodeSetup } from "./adopt.panel";

const useLifecycle = ({ id }: Machine) => useJob<void>(id, "lifecycle");

function Overview({ machine }: { machine: Machine }) {
  const { plan, region, image, localPort, t3ServerVersion } = machine;
  return (
    <div className="panel">
      <dl className="facts">
        <dt>Size</dt>
        <dd>{plan}</dd>
        <dt>Region</dt>
        <dd>{region}</dd>
        <dt>Image</dt>
        <dd>{image}</dd>
        {localPort !== null && (
          <>
            <dt>T3 Code</dt>
            <dd>127.0.0.1:{localPort}</dd>
            {t3ServerVersion && (
              <>
                <dt>T3 server</dt>
                <dd>{t3ServerVersion}</dd>
              </>
            )}
          </>
        )}
      </dl>
      <MatchDesktop machine={machine} />
      <Delete machine={machine} />
    </div>
  );
}

function MatchDesktop({ machine }: { machine: Machine }) {
  const { desktopVersion, step, running, enable } = useT3CodeSetup(machine);
  const [asking, setAsking] = useState(false);
  const { name, powerState, localPort, t3ServerVersion } = machine;
  if (localPort === null || powerState !== "running" || step) return null;
  if (!desktopVersion || desktopVersion === t3ServerVersion) return null;
  return (
    <div className="machine-buttons">
      <button type="button" disabled={running} onClick={() => setAsking(true)}>
        Match T3 Code Desktop…
      </button>
      {asking && (
        <ConfirmDialog
          title={`Switch the T3 server on ${name}?`}
          confirm="Switch"
          onConfirm={() => {
            setAsking(false);
            enable(true);
          }}
          onCancel={() => setAsking(false)}
        >
          <p>It restarts with {desktopVersion}, the version of T3 Code Desktop on this computer.</p>
        </ConfirmDialog>
      )}
    </div>
  );
}

function Delete({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [asking, setAsking] = useState<"unlock" | "delete" | null>(null);
  const { running, error, start, clear } = useLifecycle(machine);
  const { id, name, locked } = machine;

  const run = (doing: string, action: () => Promise<void>) => {
    setAsking(null);
    start(doing, action);
  };
  const cancel = () => setAsking(null);

  return (
    <>
      <label className="setting-row">
        Delete Lock
        <input
          type="checkbox"
          role="switch"
          checked={locked}
          disabled={running}
          onChange={() =>
            locked ? setAsking("unlock") : run("Locking…", () => bridge.setDeleteLock(id, true, false))
          }
        />
      </label>
      <div className="machine-buttons">
        <button
          type="button"
          className="destructive"
          disabled={running || locked}
          onClick={() => setAsking("delete")}
        >
          Delete Machine…
        </button>
      </div>
      {error && <Problem onDismiss={clear}>{error}</Problem>}
      {asking === "unlock" && (
        <ConfirmDialog
          title={`Unlock ${name}?`}
          confirm="Unlock"
          destructive
          onConfirm={() => run("Unlocking…", () => bridge.setDeleteLock(id, false, true))}
          onCancel={cancel}
        >
          <p>It can then be deleted.</p>
        </ConfirmDialog>
      )}
      {asking === "delete" && (
        <ConfirmDialog
          title={`Delete ${name}?`}
          confirm="Delete"
          destructive
          onConfirm={() => run("Deleting…", () => bridge.deleteMachine(id, true))}
          onCancel={cancel}
        >
          <p>The Machine and its disk are deleted. This cannot be undone.</p>
        </ConfirmDialog>
      )}
    </>
  );
}

const overview: DetailsPanel = {
  order: 130,
  zone: "row",
  title: "Machine",
  useRow: (machine) => ({ value: machine.plan, ...jobRow(useLifecycle(machine).job) }),
  Component: Overview,
};

export default overview;
