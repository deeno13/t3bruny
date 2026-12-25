/** A machine left running because another host holds its Lease, or may. */
export interface ForeignLease {
  vmId: string;
  vmName: string;
  /** `null`, with an empty `label`, when the Lease could not be checked. */
  host: string | null;
  label: string;
}

export type PauseOutcome = { kind: "paused"; vmName: string } | ({ kind: "skippedForeignLease" } & ForeignLease);

export interface PauseAllSummary {
  paused: string[];
  skippedForeign: ForeignLease[];
  failed: { vmName: string; error: string }[];
}
