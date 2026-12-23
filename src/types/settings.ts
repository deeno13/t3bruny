import type { PlanTierOverride } from "./idle-policy";
import type { PreferredTerminal } from "./launchers";

export type Currency = "USD" | "MYR";

export interface BillingSettings {
  hourlyRatesUsd: Record<string, number>;
  fallbackHourlyRateUsd: number;
  currency: Currency;
  usdToMyr: number;
  showQuotaGauge: boolean;
  maxVms: number;
  maxRunningRamGb: number;
}

export interface LauncherSettings {
  preferredTerminal: PreferredTerminal;
  sshConfigConsentGranted: boolean;
}

export interface WorkerPoolSettings {
  enabled: boolean;
  /** The SSH host that keeps the Leases; empty means this computer. */
  lockHost: string;
  workers: string[];
  goldenSnapshot: string;
  maxVms: number;
  leaseTtlSecs: number;
}

export interface Settings {
  launchAtLogin: boolean;
  billing: BillingSettings;
  launchers: LauncherSettings;
  planTier: PlanTierOverride;
  /** How long a running Machine is idle before an Idle Nudge. */
  idleNudgeMinutes: number;
  /** How long a T3-Managed Machine goes unused before its tunnel closes. */
  idleTeardownMinutes: number;
  mcpPort: number;
  workerPool: WorkerPoolSettings;
}
