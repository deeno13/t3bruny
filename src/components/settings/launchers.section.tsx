import { useEffect, useState } from "react";
import { useBridge, useTopic } from "../../api/bridge";
import {
  type DetectedLaunchers,
  type LauncherSettings,
  type PreferredTerminal,
  terminalLabel,
} from "../../types";
import type { SettingsSection } from "../slots";

const TERMINALS: PreferredTerminal[] = ["auto", "ghostty", "iTerm2", "terminalApp"];

function LaunchersSection() {
  const bridge = useBridge();
  const settings = useTopic("settings");
  const [detected, setDetected] = useState<DetectedLaunchers | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    bridge.detectLaunchers().then(
      (result) => {
        if (active) setDetected(result);
      },
      (reason) => {
        if (active) setError(String(reason));
      },
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  if (!settings) return null;

  const { launchers } = settings;
  const save = (patch: Partial<LauncherSettings>) => {
    setError(null);
    bridge
      .updateSettings({ ...settings, launchers: { ...launchers, ...patch } })
      .catch((reason) => setError(String(reason)));
  };

  const optionLabel = (option: PreferredTerminal): string => {
    if (option === "auto") {
      const first = detected?.terminals[0];
      return first ? `Auto (${terminalLabel(first)})` : "Auto";
    }
    const label = terminalLabel(option);
    if (detected && !detected.terminals.includes(option)) {
      return `${label} (not found)`;
    }
    return label;
  };

  return (
    <div className="panel">
      <h2>Launchers</h2>
      <label className="setting-row">
        Terminal
        <select
          aria-label="Preferred terminal"
          value={launchers.preferredTerminal}
          onChange={(event) => save({ preferredTerminal: event.target.value as PreferredTerminal })}
        >
          {TERMINALS.map((option) => (
            <option key={option} value={option}>
              {optionLabel(option)}
            </option>
          ))}
        </select>
      </label>
      <label className="setting-row">
        <span>
          Allow <code>~/.ssh/config</code> updates
        </span>
        <input
          type="checkbox"
          role="switch"
          checked={launchers.sshConfigConsentGranted}
          onChange={(event) => save({ sshConfigConsentGranted: event.target.checked })}
        />
      </label>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const launchers: SettingsSection = { order: 10, Component: LaunchersSection };

export default launchers;
