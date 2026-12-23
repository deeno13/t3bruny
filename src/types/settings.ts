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

export interface Settings {
  launchAtLogin: boolean;
  billing: BillingSettings;
}
