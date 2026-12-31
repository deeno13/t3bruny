export interface PoolStatus {
  enabled: boolean;
  brunyPoolDetected: boolean;
  /** The lock host, or "local"; null while the pool is off. */
  source: string | null;
  usingFallback: boolean;
  /** Why the lock host could not be reached. */
  fallbackReason: string | null;
  workers: { name: string; configured: boolean; lease: LeaseView | null }[];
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
  /** Untracked or foreign `burst-*` Machine: ask before deleting. */
  | { kind: "confirmBurstDelete"; worker: string; reason: string }
  | { kind: "leased"; worker: string; host: string; label: string };
