import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "../api/mock";
import { openMachine, renderApp, toggleRow } from "../test/render";

const lease = { vmId: "vm-worker-01", vmName: "worker-01", host: "mac-mini", label: "ci" };
const unchecked = { ...lease, host: null, label: "" };

const fleet = (...machines: ReturnType<typeof mockMachine>[]) => ({
  fleet: { machines, refreshedAt: "2026-12-23T08:00:00Z", error: null },
});
const button = (name: string | RegExp) => screen.getByRole<HTMLButtonElement>("button", { name });
const inDialog = (name: string) => within(screen.getByRole("dialog")).getByRole("button", { name });

async function openDetails(bridge: ReturnType<typeof createMockBridge>, name: string) {
  await renderApp(bridge);
  await openMachine(name);
}

describe("lifecycle panel", () => {
  it("wakes a Paused Machine and pauses it again", async () => {
    const bridge = createMockBridge(fleet(mockMachine({ name: "calm-otter" })));
    const wake = vi.spyOn(bridge, "wakeMachine");
    await openDetails(bridge, "calm-otter");
    await userEvent.click(button("Wake"));
    expect(wake).toHaveBeenCalledWith("vm-calm-otter");
    await userEvent.click(button("Pause"));
    expect(button("Wake")).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("asks before pausing a Machine leased by another host", async () => {
    const bridge = createMockBridge(fleet(mockMachine({ name: "worker-01", powerState: "running" })));
    const pause = vi.spyOn(bridge, "pauseMachine").mockResolvedValue({ kind: "skippedForeignLease", ...lease });
    await openDetails(bridge, "worker-01");
    await userEvent.click(button("Pause"));
    expect(screen.getByRole("dialog").textContent).toContain("leased by mac-mini (ci)");
    expect(pause).toHaveBeenLastCalledWith("vm-worker-01", false);
    await userEvent.click(inDialog("Pause anyway"));
    expect(pause).toHaveBeenLastCalledWith("vm-worker-01", true);
  });

  it("asks before pausing a Machine whose Lease could not be checked", async () => {
    const bridge = createMockBridge(fleet(mockMachine({ name: "worker-01", powerState: "running" })));
    const pause = vi.spyOn(bridge, "pauseMachine").mockResolvedValue({ kind: "skippedForeignLease", ...unchecked });
    await openDetails(bridge, "worker-01");
    await userEvent.click(button("Pause"));
    expect(screen.getByRole("dialog").textContent).toContain(
      "Its Lease could not be checked. Another computer may be using it.",
    );
    await userEvent.click(inDialog("Pause anyway"));
    expect(pause).toHaveBeenLastCalledWith("vm-worker-01", true);
  });

  it("locks in one click but confirms unlocking", async () => {
    const bridge = createMockBridge(fleet(mockMachine({ name: "calm-otter" })));
    const setLock = vi.spyOn(bridge, "setDeleteLock");
    await openDetails(bridge, "calm-otter");
    await toggleRow("Machine");
    const lock = screen.getByRole<HTMLInputElement>("switch", { name: "Delete Lock" });
    await userEvent.click(lock);
    expect(setLock).toHaveBeenLastCalledWith("vm-calm-otter", true, false);
    expect(lock.checked).toBe(true);
    expect(button("Delete Machine…").disabled).toBe(true);

    await userEvent.click(lock);
    await userEvent.click(inDialog("Cancel"));
    expect(setLock).toHaveBeenCalledTimes(1);
    expect(lock.checked).toBe(true);

    await userEvent.click(lock);
    await userEvent.click(inDialog("Unlock"));
    expect(setLock).toHaveBeenLastCalledWith("vm-calm-otter", false, true);
    expect(lock.checked).toBe(false);
  });

  it("deletes only once confirmed, then leaves for the fleet", async () => {
    const bridge = createMockBridge(fleet(mockMachine({ name: "calm-otter" })));
    const remove = vi.spyOn(bridge, "deleteMachine");
    await openDetails(bridge, "calm-otter");
    await toggleRow("Machine");
    await userEvent.click(button("Delete Machine…"));
    await userEvent.click(inDialog("Cancel"));
    expect(remove).not.toHaveBeenCalled();

    await userEvent.click(button("Delete Machine…"));
    await userEvent.click(inDialog("Delete"));
    expect(remove).toHaveBeenCalledWith("vm-calm-otter", true);
    await waitFor(() => expect(screen.getByText("No Machines yet")).toBeTruthy());
  });
});

describe("Pause All", () => {
  const machines = () =>
    fleet(
      mockMachine({ name: "calm-otter", powerState: "running" }),
      mockMachine({ name: "worker-01", powerState: "running" }),
    );

  it("confirms first and offers no override without foreign Leases", async () => {
    const bridge = createMockBridge(machines());
    const pauseAll = vi.spyOn(bridge, "pauseAll");
    await renderApp(bridge);
    await userEvent.click(button("Pause All"));
    expect(screen.queryByRole("checkbox")).toBeNull();
    await userEvent.click(inDialog("Cancel"));
    expect(pauseAll).not.toHaveBeenCalled();

    await userEvent.click(button("Pause All"));
    await userEvent.click(inDialog("Pause All"));
    expect(pauseAll).toHaveBeenCalledWith(false);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Pause All" })).toBeNull());
  });

  it("warns of foreign Leases and shows what was skipped or failed", async () => {
    const bridge = createMockBridge(machines());
    bridge.foreignLeases = async () => [lease];
    const pauseAll = vi.spyOn(bridge, "pauseAll").mockResolvedValue({
      paused: [],
      skippedForeign: [lease],
      failed: [{ vmName: "calm-otter", error: "It is busy." }],
    });
    await renderApp(bridge);
    await userEvent.click(button("Pause All"));
    const include = screen.getByLabelText<HTMLInputElement>("Include machines leased by other hosts");
    expect(include.checked).toBe(false);
    await userEvent.click(inDialog("Pause All"));
    expect(screen.getAllByRole("alert").map((alert) => alert.textContent)).toEqual([
      "Skipped: worker-01 is leased by mac-mini (ci)",
      "calm-otter: It is busy.",
    ]);

    await userEvent.click(button("Pause All"));
    await userEvent.click(screen.getByLabelText("Include machines leased by other hosts"));
    await userEvent.click(inDialog("Pause All"));
    expect(pauseAll).toHaveBeenLastCalledWith(true);
  });

  it("lists Machines whose Lease could not be checked and leaves them out unless included", async () => {
    const bridge = createMockBridge(machines());
    bridge.foreignLeases = async () => [unchecked];
    const pauseAll = vi
      .spyOn(bridge, "pauseAll")
      .mockResolvedValue({ paused: [], skippedForeign: [unchecked], failed: [] });
    await renderApp(bridge);
    await userEvent.click(button("Pause All"));
    expect(screen.getByRole("dialog").textContent).toContain("worker-01's Lease could not be checked");
    const include = screen.getByLabelText<HTMLInputElement>("Include machines that may be leased by other hosts");
    expect(include.checked).toBe(false);
    await userEvent.click(inDialog("Pause All"));
    expect(pauseAll).toHaveBeenLastCalledWith(false);
    expect(screen.getByRole("alert").textContent).toBe("Skipped: worker-01's Lease could not be checked");
  });
});

it("warns of a deletion Bruny has not carried out", async () => {
  await renderApp(createMockBridge({ fleet: { ...fleet().fleet, cleanupWarnings: ["calm-otter"] } }));
  expect(screen.getByRole("alert").textContent).toContain("calm-otter is still listed by Bruny 15 minutes");
});
