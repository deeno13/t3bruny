import { useEffect, useRef, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import { BILLING_URL } from "../../format";
import type { BillingSettings, Currency } from "../../types";
import type { SettingsSection } from "../slots";

interface AmountProps {
  label: string;
  name: string;
  value: number;
  step: string;
  onSave: (value: number) => void;
}

/** Saved on Enter or on leaving the field. One left empty or not valid goes back to what is saved. */
function Amount({ label, name, value, step, onSave }: AmountProps) {
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (input.current) input.current.value = String(value);
  }, [value]);
  const save = (field: HTMLInputElement) => {
    const typed = field.value.trim() === "" ? Number.NaN : Number(field.value);
    const next = step === "1" ? Math.floor(typed) : typed;
    if (Number.isFinite(next) && next >= 0 && next !== value) onSave(next);
    else field.value = String(value);
  };
  return (
    <label className="setting-row">
      {label}
      <input
        ref={input}
        type="number"
        step={step}
        min="0"
        aria-label={name}
        defaultValue={value}
        onBlur={(event) => save(event.currentTarget)}
        onKeyDown={(event) => event.key === "Enter" && save(event.currentTarget)}
      />
    </label>
  );
}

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
      <Amount
        label="USD → MYR"
        name="USD to MYR rate"
        value={billing.usdToMyr}
        step="0.01"
        onSave={(usdToMyr) => save({ usdToMyr })}
      />
      <label className="setting-row">
        Show Trial quota gauge
        <input
          type="checkbox"
          role="switch"
          checked={billing.showQuotaGauge}
          onChange={(event) => save({ showQuotaGauge: event.target.checked })}
        />
      </label>
      <Amount
        label="Max VMs"
        name="Max VMs"
        value={billing.maxVms}
        step="1"
        onSave={(maxVms) => save({ maxVms })}
      />
      <Amount
        label="Max RAM (GB)"
        name="Max running RAM GB"
        value={billing.maxRunningRamGb}
        step="1"
        onSave={(maxRunningRamGb) => save({ maxRunningRamGb })}
      />

      <details className="rates">
        <summary>Hourly rates (USD)</summary>
        {plans.map((plan) => (
          <Amount
            key={plan}
            label={plan}
            name={`${plan} hourly USD rate`}
            value={billing.hourlyRatesUsd[plan]}
            step="0.001"
            onSave={(rate) => save({ hourlyRatesUsd: { ...billing.hourlyRatesUsd, [plan]: rate } })}
          />
        ))}
        <Amount
          label="Default"
          name="Default hourly USD rate"
          value={billing.fallbackHourlyRateUsd}
          step="0.001"
          onSave={(fallbackHourlyRateUsd) => save({ fallbackHourlyRateUsd })}
        />
      </details>

      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const billing: SettingsSection = { order: 40, Component: Billing };

export default billing;
