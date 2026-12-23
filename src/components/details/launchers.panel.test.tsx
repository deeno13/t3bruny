import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, mockMachine } from "../../api/mock";
import launchersPanel from "./launchers.panel";

function renderPanel(bridge = createMockBridge(), machine = mockMachine({ name: "calm-otter" })) {
  const Component = launchersPanel.Component;
  return render(
    <BridgeProvider value={bridge}>
      <Component machine={machine} />
    </BridgeProvider>,
  );
}

describe("launchers panel", () => {
  it("renders all four launchers for Plain and T3-Managed Machines", async () => {
    const bridge = createMockBridge();
    const terminal = vi.spyOn(bridge, "launchTerminal");
    const desktop = vi.spyOn(bridge, "launchBrunyDesktop");

    const { unmount } = renderPanel(bridge, mockMachine({ name: "plain-vm", localPort: null }));
    for (const label of ["Terminal", "Bruny Desktop", "Cursor", "VS Code"]) {
      expect(screen.getByRole("button", { name: label })).toBeTruthy();
    }
    await userEvent.click(screen.getByRole("button", { name: "Terminal" }));
    expect(terminal).toHaveBeenCalledWith("vm-plain-vm");
    await userEvent.click(screen.getByRole("button", { name: "Bruny Desktop" }));
    expect(desktop).toHaveBeenCalledWith("vm-plain-vm");
    unmount();

    renderPanel(bridge, mockMachine({ name: "t3-vm", localPort: 42700 }));
    expect(screen.getByRole("button", { name: "Terminal" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cursor" })).toBeTruthy();
  });

  it("shows one-time ssh-config consent dialog and respects Cancel vs Allow & Open", async () => {
    const bridge = createMockBridge();
    const launchIde = vi.spyOn(bridge, "launchIde");
    renderPanel(bridge, mockMachine({ name: "calm-otter" }));

    // Decline consent -> never retries with grantSshConfigConsent: true
    await userEvent.click(screen.getByRole("button", { name: "Cursor" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("bruny ssh-config");
    expect(dialog.textContent).toContain("Include ~/.bruny/ssh_config");
    expect(dialog.textContent).toContain("~/.ssh/config");
    expect(launchIde).toHaveBeenLastCalledWith("vm-calm-otter", "cursor", false);

    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(launchIde).toHaveBeenCalledTimes(1);
    expect((await bridge.get("settings")).launchers.sshConfigConsentGranted).toBe(false);

    // Confirm consent -> retries with true and persists consent
    await userEvent.click(screen.getByRole("button", { name: "VS Code" }));
    const confirmDialog = await screen.findByRole("dialog");
    await userEvent.click(within(confirmDialog).getByRole("button", { name: "Allow & Open" }));
    expect(launchIde).toHaveBeenLastCalledWith("vm-calm-otter", "vscode", true);
    expect((await bridge.get("settings")).launchers.sshConfigConsentGranted).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("displays non-consent launch errors as an alert", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "launchTerminal").mockRejectedValue(new Error("Terminal not found"));
    renderPanel(bridge);

    await userEvent.click(screen.getByRole("button", { name: "Terminal" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Terminal not found");
  });
});
