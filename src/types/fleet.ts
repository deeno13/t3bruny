export type PowerState = "running" | "paused" | "waking" | "pausing" | "other";

/** A chat message T3 Code shows as sent that the Machine does not have. */
export interface UndeliveredMessage {
  id: string;
  text: string;
  /** Why T3 Code's server refused it; null while it waits for the Machine. */
  reason: string | null;
}

export interface Machine {
  id: string;
  name: string;
  region: string;
  plan: string;
  image: string;
  powerState: PowerState;
  /** Bruny's own word for its state, for a `powerState` of "other". */
  status: string;
  locked: boolean;
  createdAt: string;
  /** T3-Managed Machines only: the port their proxy is served on. */
  localPort: number | null;
  t3ServerVersion: string | null;
  /** Whether T3 Code was paired with it. */
  paired: boolean;
  /** What T3 Code shows of it is recorded, and may be behind. */
  cacheStale: boolean;
  /** Its most recent chat, as recorded. */
  latestThread: string | null;
  undelivered: UndeliveredMessage[];
}

export interface Fleet {
  machines: Machine[];
  /** When Bruny last answered; null before the first answer. */
  refreshedAt: string | null;
  /** Why the latest refresh failed; `machines` are then those of the one before. */
  error: string | null;
  /** Names of deleted machines Bruny still lists after 15 minutes. */
  cleanupWarnings?: string[];
  /** Names of deleted machines that T3 Code still lists. */
  t3Removals?: string[];
}
