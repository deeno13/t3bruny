import { useState } from "react";
import { useBridge } from "../../api/bridge";
import {
  type Ide,
  ideLabel,
  isSshConfigConsentRequired,
  launcherErrorMessage,
  type Machine,
} from "../../types";
import { ConfirmDialog } from "../ConfirmDialog";
import type { DetailsPanel } from "../slots";

function Launchers({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [consentIde, setConsentIde] = useState<Ide | null>(null);

  const run = async (key: string, action: () => Promise<void>) => {
    if (busy) return;
    setError(null);
    setBusy(key);
    try {
      await action();
    } catch (reason) {
      if (isSshConfigConsentRequired(reason)) {
        setConsentIde(reason.ide);
      } else {
        setError(launcherErrorMessage(reason));
      }
    } finally {
      setBusy(null);
    }
  };

  const openIde = (ide: Ide, grantConsent: boolean) => {
    setConsentIde(null);
    return run(ide, () => bridge.launchIde(machine.id, ide, grantConsent));
  };

  const disabled = busy !== null;

  return (
    <div className="launchers">
      <div className="actions">
        <button
          type="button"
          aria-disabled={disabled}
          onClick={() => void run("terminal", () => bridge.launchTerminal(machine.id))}
        >
          Terminal
        </button>
        <button type="button" aria-disabled={disabled} onClick={() => void openIde("vscode", false)}>
          VS Code
        </button>
        <button type="button" aria-disabled={disabled} onClick={() => void openIde("cursor", false)}>
          Cursor
        </button>
        <button
          type="button"
          aria-disabled={disabled}
          onClick={() => void run("desktop", async () => void (await bridge.launchBrunyDesktop(machine.id)))}
        >
          Bruny Desktop
        </button>
      </div>
      {error && <p role="alert">{error}</p>}
      {consentIde && (
        <ConfirmDialog
          title={`Allow ssh-config for ${ideLabel(consentIde)}?`}
          confirm="Allow & Open"
          onConfirm={() => void openIde(consentIde, true)}
          onCancel={() => setConsentIde(null)}
        >
          <p>
            <code>bruny ssh-config</code> will add <code>Include ~/.bruny/ssh_config</code> to{" "}
            <code>~/.ssh/config</code> (saving a backup) so {ideLabel(consentIde)} Remote-SSH can
            connect to {machine.name}.
          </p>
        </ConfirmDialog>
      )}
    </div>
  );
}

const launchers: DetailsPanel = { order: 40, zone: "actions", Component: Launchers };

export default launchers;
