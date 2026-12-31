import { useSyncExternalStore } from "react";
import { type Bridge, useBridge } from "../api/bridge";
import type { RowState } from "./slots";

/** Something the user started for a Machine. `doing` is shown while it runs. */
export type Job<T> =
  | { state: "running"; doing: string }
  | { state: "done"; result: T }
  | { state: "failed"; error: string };

function createJobs() {
  const jobs = new Map<string, Job<unknown>>();
  const listeners = new Set<() => void>();
  return {
    jobs,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    set(key: string, job: Job<unknown> | null) {
      if (job) jobs.set(key, job);
      else jobs.delete(key);
      for (const listener of listeners) listener();
    },
  };
}

/** Kept outside the views, because a view may be left before its job ends. One set per backend. */
const stores = new WeakMap<Bridge, ReturnType<typeof createJobs>>();

function useJobs() {
  const bridge = useBridge();
  const known = stores.get(bridge);
  if (known) return known;
  const jobs = createJobs();
  stores.set(bridge, jobs);
  return jobs;
}

/** The latest job of one kind for one Machine. How it ended stays until the next one, or `clear`. */
export function useJob<T = string>(vmId: string, action: string) {
  const store = useJobs();
  const key = `${vmId} ${action}`;
  const get = () => store.jobs.get(key) as Job<T> | undefined;
  const job = useSyncExternalStore(store.subscribe, get);
  return {
    job,
    running: job?.state === "running",
    error: job?.state === "failed" ? job.error : null,
    start(doing: string, work: () => Promise<T>) {
      if (get()?.state === "running") return;
      store.set(key, { state: "running", doing });
      work().then(
        (result) => store.set(key, { state: "done", result }),
        (reason) => store.set(key, { state: "failed", error: String(reason) }),
      );
    },
    clear() {
      if (get()?.state !== "running") store.set(key, null);
    },
  };
}

/** Whether any job of this Machine failed and has not been dismissed or tried again. */
export function useJobFailed(vmId: string): boolean {
  const store = useJobs();
  return useSyncExternalStore(store.subscribe, () =>
    [...store.jobs].some(([key, job]) => key.startsWith(`${vmId} `) && job.state === "failed"),
  );
}

/** What a closed row says of its job. */
export function jobRow(job: Job<unknown> | undefined): RowState {
  if (job?.state === "running") return { value: job.doing };
  return job?.state === "failed" ? { value: "Failed", failed: true } : {};
}
