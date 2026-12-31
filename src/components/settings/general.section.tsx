import { useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { SettingsSection } from "../slots";

function General() {
  const bridge = useBridge();
  const settings = useTopic("settings");
  const [error, setError] = useState<string | null>(null);
  if (!settings) return null;
  return (
    <div className="panel">
      <h2>General</h2>
      <label className="setting-row">
        Launch at login
        <input
          type="checkbox"
          role="switch"
          checked={settings.launchAtLogin}
          onChange={(event) => {
            setError(null);
            bridge
              .updateSettings({ ...settings, launchAtLogin: event.target.checked })
              .catch((reason) => setError(String(reason)));
          }}
        />
      </label>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const general: SettingsSection = { order: 0, Component: General };

export default general;
