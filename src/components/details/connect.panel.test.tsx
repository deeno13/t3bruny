import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "../../api/mock";
import { openMachine, renderApp, toggleRow } from "../../test/render";
import type { ConnectStatus } from "../../types";

const managed = (machine: Partial<Parameters<typeof mockMachine>[0]> = {}) =>
  createMockBridge({
    fleet: {
      machines: [
        mockMachine({
          name: "calm-otter",
          powerState: "running",
          status: "running",
          localPort: 42700,
          paired: true,
          ...machine,
        }),
      ],
      refreshedAt: "2026-12-23T08:00:00Z",
      error: null,
    },
  });

const openDetails = async (bridge: ReturnType<typeof createMockBridge>) => {
  await renderApp(bridge);
  await openMachine("calm-otter");
};

describe("T3 Connect panel", () => {
  it("is hidden on Plain VMs", async () => {
    await openDetails(managed({ localPort: null, paired: false }));
    expect(screen.queryByText("T3 Connect")).toBeNull();
  });

  it("shows the scheduled-automation limitation note", async () => {
    await openDetails(managed());
    await toggleRow("T3 Connect");
    expect(screen.getByText("Scheduled automations run only while the Machine is running.")).toBeTruthy();
  });

  it("toggles T3 Connect on and off", async () => {
    const bridge = managed();
    const enable = vi.spyOn(bridge, "enableT3Connect");
    const disable = vi.spyOn(bridge, "disableT3Connect");
    await openDetails(bridge);

    await toggleRow("T3 Connect");
    const toggle = (await screen.findByRole("switch", { name: "T3 Connect" })) as HTMLInputElement;
    await waitFor(() => expect(toggle.disabled).toBe(false));
    expect(toggle.checked).toBe(false);

    await userEvent.click(toggle);
    expect(enable).toHaveBeenCalledWith("vm-calm-otter");
    await waitFor(() => expect(toggle.checked).toBe(true));

    await userEvent.click(toggle);
    expect(disable).toHaveBeenCalledWith("vm-calm-otter");
    await waitFor(() => expect(toggle.checked).toBe(false));
  });

  it("says why T3 Connect doesn't work, and can be turned off", async () => {
    const bridge = managed();
    const enabled = await bridge.enableT3Connect("vm-calm-otter");
    bridge.getConnectStatus = async () => ({ ...enabled, problem: "No tunnel left." });
    await openDetails(bridge);

    expect((await screen.findByRole("alert")).textContent).toBe("No tunnel left.");
    await toggleRow("T3 Connect");
    const toggle = screen.getByRole("switch", { name: "T3 Connect" }) as HTMLInputElement;
    expect(toggle.checked).toBe(true);
    await userEvent.click(toggle);
    await waitFor(() => expect(toggle.checked).toBe(false));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows pending approval URL and supports cancellation", async () => {
    const bridge = managed();
    const cancel = vi.spyOn(bridge, "cancelSignIn");
    const openPage = vi.spyOn(bridge, "openApprovalPage");
    let resolveEnable!: (value: ConnectStatus) => void;
    bridge.enableT3Connect = () =>
      new Promise<ConnectStatus>((resolve) => {
        resolveEnable = resolve;
      });
    bridge.cancelSignIn = async (vmId) => {
      await cancel(vmId);
      bridge.send("connect", {
        vmId,
        connectEnabled: false,
        problem: null,
        agents: [
          { provider: "claude", source: "dashboard", needsSignIn: false },
          { provider: "codex", source: "none", needsSignIn: true },
        ],
        login: null,
      });
    };

    await openDetails(bridge);
    await toggleRow("T3 Connect");
    const toggle = (await screen.findByRole("switch", { name: "T3 Connect" })) as HTMLInputElement;
    await waitFor(() => expect(toggle.disabled).toBe(false));
    await userEvent.click(toggle);

    bridge.send("connect", {
      vmId: "vm-calm-otter",
      connectEnabled: false,
      problem: null,
      agents: [
        { provider: "claude", source: "dashboard", needsSignIn: false },
        { provider: "codex", source: "none", needsSignIn: true },
      ],
      login: {
        kind: "t3Connect",
        step: "browser",
        approvalUrl: "https://accounts.t3.codes/device?user_code=ABCD",
      },
    });

    const openLink = await screen.findByRole("button", { name: "Open approval page" });
    await userEvent.click(openLink);
    expect(openPage).toHaveBeenCalledWith("vm-calm-otter");
    expect(screen.queryByRole("alert")).toBeNull();

    openPage.mockRejectedValueOnce("could not launch open");
    await userEvent.click(openLink);
    expect((await screen.findByRole("alert")).textContent).toBe("could not launch open");

    const cancelBtn = screen.getByRole("button", { name: "Cancel" });
    await userEvent.click(cancelBtn);
    expect(cancel).toHaveBeenCalledWith("vm-calm-otter");
    resolveEnable({
      vmId: "vm-calm-otter",
      connectEnabled: false,
      problem: null,
      agents: [],
      login: null,
    });
    await waitFor(() => expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull());
  });

  it("disables Cancel during the finishing step", async () => {
    const bridge = managed();
    bridge.getConnectStatus = async (vmId) => ({
      vmId,
      connectEnabled: false,
      problem: null,
      agents: [],
      login: { kind: "t3Connect", step: "finishing", approvalUrl: null },
    });
    await openDetails(bridge);
    const cancelBtn = (await screen.findByRole("button", { name: "Cancel" })) as HTMLButtonElement;
    expect(cancelBtn.disabled).toBe(true);
    expect(screen.getByText(/T3 Connect · Finishing…/)).toBeTruthy();
  });

  it("hides agent sign-in when a saved Bruny dashboard login is detected", async () => {
    const bridge = managed();
    const startSignIn = vi.spyOn(bridge, "startAgentSignIn");
    bridge.getConnectStatus = async (vmId) => ({
      vmId,
      connectEnabled: false,
      problem: null,
      agents: [
        { provider: "claude", source: "dashboard", needsSignIn: false },
        { provider: "codex", source: "none", needsSignIn: true },
      ],
      login: null,
    });
    await openDetails(bridge);

    expect(await screen.findByRole("button", { name: "Sign in to Codex" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Sign in to Claude" })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Sign in to Codex" }));
    expect(startSignIn).toHaveBeenCalledWith("vm-calm-otter", "codex");
  });

  it("shows errors for non-cancellation failures and suppresses cancellation alerts", async () => {
    const bridge = managed();
    bridge.enableT3Connect = () => Promise.reject("T3 Connect setup failed");
    await openDetails(bridge);
    await toggleRow("T3 Connect");
    const toggle = (await screen.findByRole("switch", { name: "T3 Connect" })) as HTMLInputElement;
    await waitFor(() => expect(toggle.disabled).toBe(false));
    await userEvent.click(toggle);
    expect((await screen.findByRole("alert")).textContent).toContain("T3 Connect setup failed");

    bridge.enableT3Connect = () => Promise.reject("the sign-in was cancelled");
    await userEvent.click(toggle);
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  });
});
