import { useCallback, useEffect, useRef, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { ForkOptions, Machine, Snapshot } from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import { jobRow, useJob } from "../jobs";
import { Problem } from "../Problem";
import type { DetailsPanel } from "../slots";

/** What is forked: this Machine, or one of the Snapshots. */
type Asking = { about: "fork"; snapshot: Snapshot | null } | { about: "restore"; snapshot: Snapshot };

const title = (snapshot: Snapshot) => snapshot.name || snapshot.id;

function taken(snapshot: Snapshot): string {
  const date = new Date(snapshot.createdAt);
  return Number.isNaN(date.getTime())
    ? ""
    : date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

function Snapshots({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const { id, powerState } = machine;
  const managed = machine.localPort !== null;
  const running = powerState === "running";
  const restorable = running || powerState === "paused";

  const [snapshots, setSnapshots] = useState<Snapshot[] | null>(null);
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [asking, setAsking] = useState<Asking | null>(null);
  const [fork, setFork] = useState<Omit<ForkOptions, "count">>({ newName: null, enableT3Code: managed });
  /** As typed, so it can be empty or out of range while it is edited. */
  const [forkCount, setForkCount] = useState("1");
  const count = Number(forkCount);
  const [loadError, setLoadError] = useState<string | null>(null);
  const { job, running: busy, error, start, clear } = useJob(id, "snapshots");

  const load = useCallback(async () => {
    setLoadError(null);
    try {
      setSnapshots(await bridge.listSnapshots());
    } catch (reason) {
      setLoadError(String(reason));
    }
  }, [bridge]);

  // Once when first shown, then after each job, also one that began before this was shown.
  const loaded = useRef(false);
  useEffect(() => {
    if (busy && loaded.current) return;
    loaded.current = true;
    void load();
  }, [load, busy]);

  /** `work` answers what to say once it is done. */
  const run = (doing: string, work: () => Promise<string>) => {
    setAsking(null);
    start(doing, work);
  };

  const create = (event: React.FormEvent) => {
    event.preventDefault();
    run("Creating Snapshot…", async () => {
      const created = await bridge.createSnapshot(id, name.trim() || null, description.trim() || null);
      setName("");
      setDescription("");
      return `Created ${title(created)}`;
    });
  };

  const forkFrom = (snapshot: Snapshot | null) =>
    run("Forking…", async () => {
      const options = { ...fork, newName: fork.newName?.trim() || null, count };
      const made = snapshot
        ? await bridge.forkFromSnapshot(snapshot.id, options)
        : await bridge.forkFromMachine(id, options);
      return `Forked ${made.map((m) => m.name).join(", ")}`;
    });

  const restore = (snapshot: Snapshot) =>
    run("Restoring…", async () => {
      await bridge.restoreSnapshot(id, snapshot.id, true);
      return `Restored to ${title(snapshot)}`;
    });

  const askToFork = (snapshot: Snapshot | null) => {
    setFork({ newName: null, enableT3Code: managed });
    setForkCount("1");
    setAsking({ about: "fork", snapshot });
  };

  return (
    <div className="panel snapshots">
      <div className="panel-header">
        <button type="button" disabled={busy || !running} onClick={() => askToFork(null)}>
          Instant Fork…
        </button>
      </div>

      <form className="sync-form" onSubmit={create}>
        <input
          aria-label="Snapshot name"
          placeholder="Name (optional)"
          maxLength={80}
          value={name}
          disabled={busy}
          onChange={(e) => setName(e.target.value)}
        />
        <input
          aria-label="Snapshot description"
          placeholder="Description (optional)"
          maxLength={500}
          value={description}
          disabled={busy}
          onChange={(e) => setDescription(e.target.value)}
        />
        <button type="submit" disabled={busy || !running}>
          Create Snapshot
        </button>
      </form>

      {job?.state === "running" && <p role="status">{job.doing}</p>}
      {job?.state === "done" && <p role="status">{job.result}</p>}
      {error && <Problem onDismiss={clear}>{error}</Problem>}

      {loadError && (
        <div className="notice">
          <p role="alert">{loadError}</p>
          <button type="button" onClick={() => void load()}>
            Try again
          </button>
        </div>
      )}
      {snapshots === null ? (
        !loadError && <p className="panel-empty">Loading…</p>
      ) : snapshots.length === 0 ? (
        <p className="panel-empty">No Snapshots</p>
      ) : (
        <ul className="activity-list" role="list" aria-label="Snapshots">
          {snapshots.map((snapshot) => (
            <li key={snapshot.id} className="snapshot">
              <div className="activity-row">
                <span className="activity-summary">{title(snapshot)}</span>
                <span className="activity-time">{taken(snapshot)}</span>
              </div>
              <div className="activity-row">
                <span className="panel-meta">
                  {snapshot.sourceVmName}
                  {snapshot.status && snapshot.status !== "ready" && ` · ${snapshot.status}`}
                </span>
                <span className="snapshot-actions">
                  <button
                    type="button"
                    aria-label={`Fork ${title(snapshot)}`}
                    disabled={busy}
                    onClick={() => askToFork(snapshot)}
                  >
                    Fork…
                  </button>
                  {snapshot.sourceVmId === id && (
                    <button
                      type="button"
                      aria-label={`Restore ${title(snapshot)}`}
                      disabled={busy || !restorable}
                      onClick={() => setAsking({ about: "restore", snapshot })}
                    >
                      Restore…
                    </button>
                  )}
                </span>
              </div>
            </li>
          ))}
        </ul>
      )}

      {asking?.about === "fork" && (
        <ConfirmDialog
          title={`Fork ${asking.snapshot ? title(asking.snapshot) : machine.name}?`}
          confirm="Fork"
          disabled={!Number.isInteger(count) || count < 1 || count > 10}
          onConfirm={() => forkFrom(asking.snapshot)}
          onCancel={() => setAsking(null)}
        >
          <label>
            Name
            <input
              placeholder="Optional"
              maxLength={80}
              value={fork.newName ?? ""}
              onChange={(e) => setFork({ ...fork, newName: e.target.value })}
            />
          </label>
          <label>
            Machines
            <input
              type="number"
              min={1}
              max={10}
              value={forkCount}
              onChange={(e) => setForkCount(e.target.value)}
            />
          </label>
          <label>
            <input
              type="checkbox"
              checked={fork.enableT3Code}
              onChange={(e) => setFork({ ...fork, enableT3Code: e.target.checked })}
            />
            Enable T3 Code
          </label>
        </ConfirmDialog>
      )}
      {asking?.about === "restore" && restorable && (
        <ConfirmDialog
          title={`Restore ${machine.name} to ${title(asking.snapshot)}?`}
          confirm="Restore"
          destructive
          onConfirm={() => restore(asking.snapshot)}
          onCancel={() => setAsking(null)}
        >
          <p>Files and running programs since the Snapshot are lost.</p>
          {running ? (
            <p>Bruny will automatically save a 7-day undo snapshot before rolling back.</p>
          ) : (
            <p className="warning">
              <strong>
                This Machine is Paused. Bruny does NOT create a 7-day undo snapshot for Paused Machines — restoring is
                irreversible.
              </strong>
            </p>
          )}
        </ConfirmDialog>
      )}
    </div>
  );
}

const snapshots: DetailsPanel = {
  order: 90,
  zone: "row",
  title: "Snapshots",
  useRow: ({ id }) => jobRow(useJob(id, "snapshots").job),
  Component: ({ machine }) => <Snapshots key={machine.id} machine={machine} />,
};

export default snapshots;
