import { useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import type { SettingsSection } from "../slots";

function General() {
  const bridge = useBridge();
  const settings = useTopic("settings");
  const [error, setError] = useState<string | null>(null);
  if (!settings) return null;
  return (
    <>
      <label className="setting">
        Launch at login
        <input
          type="checkbox"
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
    </>
  );
}

const general: SettingsSection = { order: 0, Component: General };

export default general;
