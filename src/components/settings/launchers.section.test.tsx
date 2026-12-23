import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, DEFAULT_SETTINGS } from "../../api/mock";
import launchersSection from "./launchers.section";

function renderSection(bridge = createMockBridge()) {
  const Component = launchersSection.Component;
  return render(
    <BridgeProvider value={bridge}>
      <Component />
    </BridgeProvider>,
  );
}

describe("launchers settings section", () => {
  it("lists detected terminals, persists terminal preference, and toggles ssh-config consent", async () => {
    const bridge = createMockBridge({
      settings: {
        ...DEFAULT_SETTINGS,
        launchers: {
          preferredTerminal: "auto",
          sshConfigConsentGranted: false,
        },
      },
    });
    vi.spyOn(bridge, "detectLaunchers").mockResolvedValue({
      terminals: ["iTerm2", "terminalApp"],
      resolvedTerminal: "iTerm2",
      cursor: true,
      vscode: true,
    });
    const update = vi.spyOn(bridge, "updateSettings");

    renderSection(bridge);

    const select = await screen.findByRole<HTMLSelectElement>("combobox", { name: "Preferred terminal" });
    expect(select.value).toBe("auto");
    expect(await screen.findByRole("option", { name: "Auto (iTerm2)" })).toBeTruthy();
    expect(screen.getByRole("option", { name: "Ghostty (not found)" })).toBeTruthy();

    await userEvent.selectOptions(select, "terminalApp");
    expect(update).toHaveBeenLastCalledWith({
      ...DEFAULT_SETTINGS,
      launchers: { preferredTerminal: "terminalApp", sshConfigConsentGranted: false },
    });

    const toggle = screen.getByRole<HTMLInputElement>("switch", { name: /Allow .*ssh\/config.* updates/ });
    expect(toggle.checked).toBe(false);
    await userEvent.click(toggle);
    expect(update).toHaveBeenLastCalledWith({
      ...DEFAULT_SETTINGS,
      launchers: { preferredTerminal: "terminalApp", sshConfigConsentGranted: true },
    });

    // Resetting consent back to false
    await userEvent.click(toggle);
    expect(update).toHaveBeenLastCalledWith({
      ...DEFAULT_SETTINGS,
      launchers: { preferredTerminal: "terminalApp", sshConfigConsentGranted: false },
    });
  });
});
