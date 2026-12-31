import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, mockMachine } from "../../api/mock";
import type { Machine, Snapshot } from "../../types";
import panel from "./snapshots.panel";

const machine = (change: Partial<Machine> = {}) =>
  mockMachine({ id: "vm-1", name: "calm-otter", powerState: "running", localPort: null, ...change });

const snapshot = (change: Partial<Snapshot> = {}): Snapshot => ({
  id: "snap-1",
  name: "dev-golden",
  description: "",
  kind: "manual",
  status: "ready",
  region: "kul1",
  plan: "medium-8g",
  image: "debian-13-desktop",
  sourceVmId: "vm-1",
  sourceVmName: "calm-otter",
  instant: true,
  createdAt: "2026-12-23T08:00:00Z",
  readyAt: "2026-12-23T08:00:10Z",
  expiresAt: null,
  machines: 0,
  ...change,
});

function renderPanel(of = machine(), snapshots = [snapshot()]) {
  const bridge = createMockBridge();
  vi.spyOn(bridge, "listSnapshots").mockResolvedValue(snapshots);
  const Component = panel.Component;
  render(
    <BridgeProvider value={bridge}>
      <Component machine={of} />
    </BridgeProvider>,
  );
  return bridge;
}

const UNDO = "Bruny will automatically save a 7-day undo snapshot before rolling back.";
const NO_UNDO =
  "This Machine is Paused. Bruny does NOT create a 7-day undo snapshot for Paused Machines — restoring is irreversible.";

describe("snapshots panel", () => {
  it.each([
    ["running", UNDO, NO_UNDO],
    ["paused", NO_UNDO, UNDO],
  ] as const)("says whether a %s Machine can undo a restore, and restores only on confirm", async (powerState, said, unsaid) => {
    const bridge = renderPanel(machine({ powerState }));
    const restore = vi.spyOn(bridge, "restoreSnapshot");
    const open = await screen.findByRole("button", { name: "Restore dev-golden" });

    await userEvent.click(open);
    const dialog = screen.getByRole("dialog");
    expect(dialog.textContent).toContain(said);
    expect(dialog.textContent).not.toContain(unsaid);
    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(restore).not.toHaveBeenCalled();

    await userEvent.click(open);
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Restore" }));
    expect(restore).toHaveBeenCalledExactlyOnceWith("vm-1", "snap-1", true);
    expect(await screen.findByText("Restored to dev-golden")).toBeTruthy();
  });

  it("offers a restore only to a Snapshot's own Machine", async () => {
    renderPanel(machine(), [snapshot({ sourceVmId: "vm-2", sourceVmName: "worker-01" })]);
    expect(await screen.findByRole("button", { name: "Fork dev-golden" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Restore/ })).toBeNull();
  });

  it("creates a Snapshot and shows why it failed", async () => {
    const bridge = renderPanel();
    const create = vi.spyOn(bridge, "createSnapshot").mockRejectedValue("the account is out of credit");
    await userEvent.type(screen.getByLabelText("Snapshot name"), "before-upgrade");
    await userEvent.click(screen.getByRole("button", { name: "Create Snapshot" }));
    expect(create).toHaveBeenCalledWith("vm-1", "before-upgrade", null);
    expect((await screen.findByRole("alert")).textContent).toBe("the account is out of credit");
  });

  it("does not say there are no Snapshots when they could not be loaded", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "listSnapshots").mockRejectedValueOnce("Bruny could not be reached").mockResolvedValue([snapshot()]);
    const Component = panel.Component;
    render(
      <BridgeProvider value={bridge}>
        <Component machine={machine()} />
      </BridgeProvider>,
    );
    expect((await screen.findByRole("alert")).textContent).toBe("Bruny could not be reached");
    expect(screen.queryByText("No Snapshots")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("dev-golden")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("forks on Enter, but restores only by its button", async () => {
    const bridge = renderPanel();
    const fork = vi.spyOn(bridge, "forkFromMachine");
    await userEvent.click(screen.getByRole("button", { name: "Instant Fork…" }));
    await userEvent.type(within(screen.getByRole("dialog")).getByLabelText("Name"), "child{Enter}");
    expect(fork).toHaveBeenCalledExactlyOnceWith("vm-1", { newName: "child", count: 1, enableT3Code: false });

    await userEvent.click(await screen.findByRole("button", { name: "Restore dev-golden" }));
    expect(screen.getByRole("dialog").querySelector("form")).toBeNull();
  });

  it("cannot snapshot or fork a Paused Machine, but forks its Snapshots", async () => {
    const bridge = renderPanel(machine({ powerState: "paused" }));
    const fork = vi.spyOn(bridge, "forkFromSnapshot");
    await userEvent.click(await screen.findByRole("button", { name: "Fork dev-golden" }));
    for (const name of ["Create Snapshot", "Instant Fork…"]) {
      expect(screen.getByRole("button", { name, hidden: true }).hasAttribute("disabled")).toBe(true);
    }
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Fork" }));
    expect(fork).toHaveBeenCalledWith("snap-1", { newName: null, count: 1, enableT3Code: false });
  });

  it("forks only the whole number from 1 to 10 that was typed", async () => {
    const bridge = renderPanel();
    const fork = vi.spyOn(bridge, "forkFromMachine");
    await userEvent.click(screen.getByRole("button", { name: "Instant Fork…" }));
    const dialog = screen.getByRole("dialog");
    const count = within(dialog).getByLabelText("Machines");
    const confirm = within(dialog).getByRole("button", { name: "Fork" });

    for (const refused of ["", "0", "11", "2.5", "-1"]) {
      await userEvent.clear(count);
      if (refused) await userEvent.type(count, refused);
      expect(confirm.hasAttribute("disabled"), refused).toBe(true);
    }
    await userEvent.clear(count);
    await userEvent.type(count, "3");
    await userEvent.click(confirm);
    expect(fork).toHaveBeenCalledExactlyOnceWith("vm-1", { newName: null, count: 3, enableT3Code: false });
  });

  it("forks a T3-Managed Machine with T3 Code on unless turned off", async () => {
    const bridge = renderPanel(machine({ localPort: 42700 }));
    const fork = vi.spyOn(bridge, "forkFromMachine");
    await userEvent.click(screen.getByRole("button", { name: "Instant Fork…" }));
    const dialog = screen.getByRole("dialog");
    expect((within(dialog).getByLabelText("Enable T3 Code") as HTMLInputElement).checked).toBe(true);
    await userEvent.type(within(dialog).getByLabelText("Name"), "child");
    await userEvent.click(within(dialog).getByRole("button", { name: "Fork" }));
    expect(fork).toHaveBeenCalledWith("vm-1", { newName: "child", count: 1, enableT3Code: true });
    expect(await screen.findByText("Forked child")).toBeTruthy();
  });
});
