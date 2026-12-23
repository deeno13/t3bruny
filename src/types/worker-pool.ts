export interface PoolStatus {
  enabled: boolean;
  brunyPoolDetected: boolean;
  /** The lock host, or "local"; null while the pool is off. */
  source: string | null;
  usingFallback: boolean;
  workers: { name: string; lease: LeaseView | null }[];
}

export interface LeaseView {
  host: string;
  label: string;
  /** By the lock host's clock. */
  remainingSecs: number;
  stale: boolean;
}

export type PoolOutcome =
  | { kind: "acquired"; worker: string }
  | { kind: "released"; worker: string }
  /** The lock host is unreachable: ask before trusting local locks. */
  | { kind: "needsConfirmation" }
  | { kind: "leased"; worker: string; host: string; label: string };
