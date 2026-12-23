import type { Currency } from "./types";

export const BILLING_URL = "https://app.bruny.dev/billing";

export function formatMoney(amount: number, currency: Currency): string {
  const safe = Number.isFinite(amount) ? Math.max(0, amount) : 0;
  const fixed = safe.toFixed(2);
  return currency === "MYR" ? `RM ${fixed}` : `$${fixed}`;
}

export function formatPercent(value: number): string {
  const safe = Number.isFinite(value) ? Math.min(100, Math.max(0, value)) : 0;
  return `${Math.round(safe)}%`;
}

export function formatShortTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
}
