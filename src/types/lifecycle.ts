/** A machine left running because another host holds its Lease. */
export interface ForeignLease {
  vmId: string;
  vmName: string;
  host: string;
  label: string;
}

export type PauseOutcome = { kind: "paused"; vmName: string } | ({ kind: "skippedForeignLease" } & ForeignLease);

export interface PauseAllSummary {
  paused: string[];
  skippedForeign: ForeignLease[];
  failed: { vmName: string; error: string }[];
}
