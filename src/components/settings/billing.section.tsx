import { useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import { BILLING_URL } from "../../format";
import type { BillingSettings, Currency } from "../../types";
import type { SettingsSection } from "../slots";

const parseNum = (raw: string, fallback: number): number => {
  const n = Number(raw);
  return Number.isFinite(n) && n >= 0 ? n : fallback;
};

const parseIntCap = (raw: string, fallback: number): number => {
  const n = Math.floor(Number(raw));
  return Number.isFinite(n) && n >= 0 ? n : fallback;
};

function Billing() {
  const bridge = useBridge();
  const settings = useTopic("settings");
  const [error, setError] = useState<string | null>(null);
  if (!settings) return null;

  const { billing } = settings;
  const save = (patch: Partial<BillingSettings>) => {
    setError(null);
    bridge
      .updateSettings({ ...settings, billing: { ...billing, ...patch } })
      .catch((reason) => setError(String(reason)));
  };

  const plans = Object.keys(billing.hourlyRatesUsd).sort((a, b) => a.localeCompare(b));

  return (
    <div className="panel">
      <div className="panel-header">
        <h2>Spend &amp; Quota</h2>
        <button type="button" className="link" onClick={() => void bridge.openUrl(BILLING_URL)}>
          app.bruny.dev/billing
        </button>
      </div>

      <label className="setting-row">
        Currency
        <select
          aria-label="Currency"
          value={billing.currency}
          onChange={(event) => save({ currency: event.target.value as Currency })}
        >
          <option value="USD">USD</option>
          <option value="MYR">MYR</option>
        </select>
      </label>

      <label className="setting-row">
        USD → MYR
        <input
          type="number"
          step="0.01"
          min="0"
          aria-label="USD to MYR rate"
          value={billing.usdToMyr}
          onChange={(event) => save({ usdToMyr: parseNum(event.target.value, billing.usdToMyr) })}
        />
      </label>

      <div className="rates-group">
        {plans.map((plan) => (
          <label key={plan} className="setting-row">
            <span>{plan} (USD/hr)</span>
            <input
              type="number"
              step="0.001"
              min="0"
              aria-label={`${plan} hourly USD rate`}
              value={billing.hourlyRatesUsd[plan]}
              onChange={(event) =>
                save({
                  hourlyRatesUsd: {
                    ...billing.hourlyRatesUsd,
                    [plan]: parseNum(event.target.value, billing.hourlyRatesUsd[plan]),
                  },
                })
              }
            />
          </label>
        ))}
        <label className="setting-row">
          <span>Default (USD/hr)</span>
          <input
            type="number"
            step="0.001"
            min="0"
            aria-label="Default hourly USD rate"
            value={billing.fallbackHourlyRateUsd}
            onChange={(event) =>
              save({ fallbackHourlyRateUsd: parseNum(event.target.value, billing.fallbackHourlyRateUsd) })
            }
          />
        </label>
      </div>

      <label className="setting-row">
        Show Trial quota gauge
        <input
          type="checkbox"
          checked={billing.showQuotaGauge}
          onChange={(event) => save({ showQuotaGauge: event.target.checked })}
        />
      </label>

      <label className="setting-row">
        Max VMs
        <input
          type="number"
          step="1"
          min="0"
          aria-label="Max VMs"
          value={billing.maxVms}
          onChange={(event) => save({ maxVms: parseIntCap(event.target.value, billing.maxVms) })}
        />
      </label>

      <label className="setting-row">
        Max RAM (GB)
        <input
          type="number"
          step="1"
          min="0"
          aria-label="Max running RAM GB"
          value={billing.maxRunningRamGb}
          onChange={(event) => save({ maxRunningRamGb: parseIntCap(event.target.value, billing.maxRunningRamGb) })}
        />
      </label>

      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const billing: SettingsSection = { order: 10, Component: Billing };

export default billing;
