import { useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { PlanTierOverride } from "../../types";
import type { SettingsSection } from "../slots";

function IdlePolicySettings() {
  const bridge = useBridge();
  const settings = useTopic("settings");
  const policy = useTopic("idlePolicy");
  const [error, setError] = useState<string | null>(null);
  if (!settings || !policy) return null;

  const unknown = policy.planOverride === "auto" && !policy.detectedPlan;
  const effective =
    policy.effectivePlan === "workAndCompany" ? "Work & Company" : unknown ? "Trial (fail-safe)" : "Trial";

  return (
    <div className="panel">
      <label className="setting-row">
        Plan tier
        <select
          aria-label="Plan tier"
          value={settings.planTier}
          onChange={(event) => {
            setError(null);
            bridge
              .updateSettings({ ...settings, planTier: event.target.value as PlanTierOverride })
              .catch((reason) => setError(String(reason)));
          }}
        >
          <option value="auto">Auto</option>
          <option value="trial">Trial</option>
          <option value="workAndCompany">Work &amp; Company</option>
        </select>
      </label>
      <div className="setting-row">
        Effective plan
        <output className="plan-badge">{effective}</output>
      </div>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const idlePolicy: SettingsSection = { order: 5, Component: IdlePolicySettings };

export default idlePolicy;
