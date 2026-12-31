import type { Currency } from "./settings";

export interface MetricPoint {
  timestamp: string | null;
  value: number;
}

export interface VmMetrics {
  cpu: MetricPoint[];
  ram: MetricPoint[];
  disk: MetricPoint[];
}

export interface MetricsSnapshot {
  vmId: string;
  metrics: VmMetrics;
  fetchedAt: string;
  error: string | null;
}

export interface ActivityItem {
  id: string;
  action: string;
  summary: string;
  actorType: string;
  targetType: string;
  targetId: string | null;
  createdAt: string;
}

export interface CostEstimate {
  todayUsd: number;
  monthUsd: number;
  today: number;
  month: number;
  currency: Currency;
  usdToMyr: number;
  runningHoursToday: number;
  runningHoursMonth: number;
  /** Set when `month` covers only from here, not from the 1st. */
  since: string | null;
  billingUrl: string;
}

export interface QuotaUsage {
  activeVms: number;
  maxVms: number;
  runningRamGb: number;
  maxRunningRamGb: number;
  show: boolean;
}

export interface BillingSummary {
  estimate: CostEstimate;
  quota: QuotaUsage;
}
