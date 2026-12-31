import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "../api/mock";
import { openMachine, renderApp, toggleRow } from "../test/render";
import type { Machine, Provisioning } from "../types";

const button = (name: string | RegExp) => screen.getByRole<HTMLButtonElement>("button", { name });
const field = (name: string) => screen.getByLabelText<HTMLSelectElement>(name);
const options = (name: string) => Array.from(field(name).options, (option) => option.textContent);

async function openDetails(machine: Partial<Machine>, provisioning?: Provisioning) {
  const bridge = createMockBridge({
    fleet: {
      machines: [mockMachine({ name: "calm-otter", ...machine })],
      refreshedAt: "2026-12-23T08:00:00Z",
      error: null,
    },
    ...(provisioning && { provisioning }),
  });
  await renderApp(bridge);
  await openMachine("calm-otter");
  return bridge;
}

describe("New Machine", () => {
  async function openForm() {
    const bridge = createMockBridge();
    const create = vi.spyOn(bridge, "createMachine");
    await renderApp(bridge);
    await userEvent.click(button("New Machine"));
    await screen.findByLabelText("Region");
    return { bridge, create };
  }

  it("offers what Bruny has and opens the Machine it makes", async () => {
    const { create } = await openForm();
    expect(options("Region")).toEqual(["Kuala Lumpur 1"]);
    expect(options("Size")).toEqual(["Small · 2 vCPU · 4 GB", "Medium · 4 vCPU · 8 GB"]);
    await userEvent.type(field("Name"), "swift-ibis");
    await userEvent.selectOptions(field("Size"), "medium-8g");
    await userEvent.selectOptions(field("Starter Package"), "Laravel");
    await userEvent.click(button("Create Machine"));
    expect(create).toHaveBeenCalledWith({
      name: "swift-ibis",
      region: "kul1",
      plan: "medium-8g",
      image: "debian-13-desktop",
      starter: "laravel",
      enableT3Code: true,
    });
    expect(await screen.findByRole("heading", { level: 1, name: "swift-ibis" })).toBeTruthy();
  });

  it("leaves the name, Starter Package and T3 Code to choice, and shows a refusal", async () => {
    const { create } = await openForm();
    create.mockRejectedValue("Your plan allows 3 machines.");
    await userEvent.click(screen.getByRole("switch", { name: "Enable T3 Code" }));
    await userEvent.click(button("Create Machine"));
    expect(create).toHaveBeenCalledWith(
      expect.objectContaining({ name: null, plan: "default-4g", starter: null, enableT3Code: false }),
    );
    expect((await screen.findByRole("alert")).textContent).toBe("Your plan allows 3 machines.");
    expect(button("Create Machine").disabled).toBe(false);
  });
});

describe("Enable T3 Code", () => {
  it("adopts a running Plain VM in one click", async () => {
    const bridge = await openDetails({ powerState: "running" });
    const wake = vi.spyOn(bridge, "wakeMachine");
    const enable = vi.spyOn(bridge, "enableT3Code");
    await userEvent.click(button("Enable T3 Code"));
    expect(enable).toHaveBeenCalledWith("vm-calm-otter", false);
    expect(wake).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "Enable T3 Code" })).toBeNull();
    await toggleRow("Machine");
    expect(screen.getByText("T3 server").nextSibling?.textContent).toBe("0.1.17");
  });

  it("says that it wakes a Paused one", async () => {
    const bridge = await openDetails({ powerState: "paused" });
    const wake = vi.spyOn(bridge, "wakeMachine");
    const enable = vi.spyOn(bridge, "enableT3Code");
    await userEvent.click(button("Wake and Enable T3 Code"));
    expect(wake).toHaveBeenCalledWith("vm-calm-otter");
    expect(enable).toHaveBeenCalledWith("vm-calm-otter", false);
  });

  it("lets go of why a Paused one could not be woken", async () => {
    const bridge = await openDetails({ powerState: "paused" });
    bridge.wakeMachine = () => Promise.reject("no capacity");
    await userEvent.click(button("Wake and Enable T3 Code"));
    expect((await screen.findByRole("alert")).textContent).toBe("no capacity");
    await userEvent.click(button("Dismiss"));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows why the wake failed over what stopped an earlier setup", async () => {
    const failed = { vmId: "vm-calm-otter", step: "installing", error: "no space left on device" } as const;
    const bridge = await openDetails({ powerState: "paused" }, { desktopVersion: "0.1.17", machines: [failed] });
    bridge.wakeMachine = () => Promise.reject("no capacity");
    await userEvent.click(button("Wake and Enable T3 Code"));
    expect((await screen.findByRole("alert")).textContent).toBe("no capacity");
    await userEvent.click(button("Dismiss"));
    expect(screen.getByRole("alert").textContent).toBe("no space left on device");
  });

  it("follows the setup and lets a failed one be tried again", async () => {
    const bridge = await openDetails({ powerState: "running" });
    const send = (error: string | null) =>
      act(() =>
        bridge.send("provisioning", {
          desktopVersion: "0.1.17",
          machines: [{ vmId: "vm-calm-otter", step: "installing", error }],
        }),
      );
    send(null);
    expect(screen.getByRole("status").textContent).toBe("Installing T3 Code…");
    expect(screen.queryByRole("button", { name: "Enable T3 Code" })).toBeNull();
    send("T3 Code could not be installed");
    expect(screen.getByRole("alert").textContent).toBe("T3 Code could not be installed");
    expect(button("Enable T3 Code").getAttribute("aria-disabled")).toBe("false");
  });

  it("switches the server's version only once confirmed", async () => {
    const versions = { powerState: "running", localPort: 42700, t3ServerVersion: "0.1.18" } as const;
    const bridge = await openDetails(versions, { desktopVersion: "0.1.17", machines: [] });
    const enable = vi.spyOn(bridge, "enableT3Code");
    await toggleRow("Machine");
    await userEvent.click(button("Match T3 Code Desktop…"));
    expect(enable).not.toHaveBeenCalled();
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Switch" }));
    expect(enable).toHaveBeenCalledWith("vm-calm-otter", true);
    expect(screen.queryByRole("button", { name: "Match T3 Code Desktop…" })).toBeNull();
  });
});
