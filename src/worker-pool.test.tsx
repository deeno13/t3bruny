import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, DEFAULT_SETTINGS, mockMachine } from "./api/mock";
import { renderApp } from "./test/render";
import type { PoolStatus } from "./types";

const button = (name: string | RegExp) => screen.getByRole<HTMLButtonElement>("button", { name });
const inDialog = (name: string) => within(screen.getByRole("dialog")).getByRole("button", { name });
const BANNER = "Local locks only (lock host unreachable)";
const LEASE = { host: "laptop", label: "ci", remainingSecs: 5400, stale: false };

function pool(status: Partial<PoolStatus> = {}, lease: typeof LEASE | null = null) {
  const bridge = createMockBridge({
    settings: { ...DEFAULT_SETTINGS, workerPool: { ...DEFAULT_SETTINGS.workerPool, enabled: true } },
    fleet: { machines: [mockMachine({ name: "worker-01" })], refreshedAt: "2026-12-23T08:00:00Z", error: null },
  });
  bridge.poolStatus = async () => ({
    enabled: true,
    brunyPoolDetected: false,
    source: "local",
    usingFallback: false,
    workers: [{ name: "worker-01", lease }],
    ...status,
  });
  return bridge;
}

async function openWorker(bridge: ReturnType<typeof createMockBridge>) {
  await renderApp(bridge);
  await userEvent.click(await screen.findByRole("button", { name: /worker-01/ }));
  await screen.findByRole("heading", { name: "Worker Pool" });
}

describe("Worker Pool panel", () => {
  it("acquires a free Worker under a label without asking", async () => {
    const bridge = pool();
    const acquire = vi.spyOn(bridge, "poolAcquire");
    await openWorker(bridge);
    expect(screen.queryByText(BANNER)).toBeNull();
    await userEvent.type(screen.getByLabelText("Lease label"), "tests");
    await userEvent.click(button("Acquire"));
    expect(acquire).toHaveBeenCalledWith("worker-01", "tests", false);
  });

  it("warns and asks before acquiring on local locks only", async () => {
    const bridge = pool({ usingFallback: true });
    const acquire = vi.spyOn(bridge, "poolAcquire");
    await renderApp(bridge);
    expect(await screen.findByText(BANNER)).toBeTruthy();
    await userEvent.click(button(/worker-01/));
    await screen.findByRole("heading", { name: "Worker Pool" });
    await userEvent.click(button("Acquire"));
    await userEvent.click(inDialog("Cancel"));
    expect(acquire).not.toHaveBeenCalled();
    await userEvent.click(button("Acquire"));
    await userEvent.click(inDialog("Acquire"));
    expect(acquire).toHaveBeenCalledWith("worker-01", null, true);
  });

  it("shows the Lease and confirms releasing a foreign one", async () => {
    const bridge = pool({}, LEASE);
    const release = vi.spyOn(bridge, "poolRelease").mockResolvedValueOnce({ kind: "leased", worker: "worker-01", ...LEASE });
    await openWorker(bridge);
    expect(screen.getByText("laptop")).toBeTruthy();
    expect(screen.getByText("1h 30m left")).toBeTruthy();
    await userEvent.click(button("Pause & Release"));
    expect(release).toHaveBeenLastCalledWith("worker-01", false, false);
    await userEvent.click(inDialog("Release anyway"));
    expect(release).toHaveBeenLastCalledWith("worker-01", true, false);
  });

  it("force unlocks only once confirmed", async () => {
    const bridge = pool({}, LEASE);
    const unlock = vi.spyOn(bridge, "poolForceUnlock");
    await openWorker(bridge);
    await userEvent.click(button("Force Unlock…"));
    await userEvent.click(inDialog("Cancel"));
    expect(unlock).not.toHaveBeenCalled();
    await userEvent.click(button("Force Unlock…"));
    await userEvent.click(inDialog("Force Unlock"));
    expect(unlock).toHaveBeenCalledWith("worker-01", true);
  });
});

it("opts in from Settings, suggesting it where bruny-pool is installed", async () => {
  const bridge = createMockBridge();
  const off = await bridge.poolStatus();
  bridge.poolStatus = async () => ({ ...off, brunyPoolDetected: true });
  const save = vi.spyOn(bridge, "updateSettings");
  await renderApp(bridge);
  await userEvent.click(button("Settings"));
  await waitFor(() => expect(screen.getByText(/bruny-pool found on PATH/)).toBeTruthy());
  await userEvent.click(screen.getByRole("checkbox", { name: "Worker Pool" }));
  expect(screen.getByLabelText<HTMLInputElement>("Worker Pool Lock host").value).toBe("");

  await userEvent.type(screen.getByLabelText("Worker Pool Lock host"), "hub");
  await userEvent.tab();
  expect(save.mock.lastCall?.[0].workerPool.lockHost).toBe("hub");
});
