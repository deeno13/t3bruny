import { useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { PlanTierOverride, Settings } from "../../types";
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

  const save = (change: Partial<Settings>) => {
    setError(null);
    bridge.updateSettings({ ...settings, ...change }).catch((reason) => setError(String(reason)));
  };

  return (
    <div className="panel">
      <label className="setting-row">
        Plan tier
        <select
          aria-label="Plan tier"
          value={settings.planTier}
          onChange={(event) => save({ planTier: event.target.value as PlanTierOverride })}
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
      {policy.effectivePlan === "trial" && (
        <label className="setting-row">
          Idle Nudge after
          <select
            aria-label="Idle Nudge after"
            value={settings.idleNudgeMinutes}
            onChange={(event) => save({ idleNudgeMinutes: Number(event.target.value) })}
          >
            {[5, 10, 15, 30, 60].map((minutes) => (
              <option key={minutes} value={minutes}>
                {minutes} min
              </option>
            ))}
          </select>
        </label>
      )}
      {policy.effectivePlan === "trial" && policy.notificationsRefused && (
        <p className="panel-meta">Notifications are off for t3bruny. Idle Nudges appear only in the Machines list.</p>
      )}
      <label className="setting-row">
        Idle Tunnel Teardown after
        <select
          aria-label="Idle Tunnel Teardown after"
          value={settings.idleTeardownMinutes}
          onChange={(event) => save({ idleTeardownMinutes: Number(event.target.value) })}
        >
          {[1, 3, 5, 10, 15, 30].map((minutes) => (
            <option key={minutes} value={minutes}>
              {minutes} min
            </option>
          ))}
        </select>
      </label>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const idlePolicy: SettingsSection = { order: 5, Component: IdlePolicySettings };

export default idlePolicy;
