import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "../../api/mock";
import { renderApp } from "../../test/render";
import type { IdlePolicy } from "../../types";

const machine = mockMachine({ name: "calm-otter", powerState: "running" });

const policy = (change: Partial<IdlePolicy> = {}): IdlePolicy => ({
  planOverride: "auto",
  detectedPlan: null,
  effectivePlan: "trial",
  idlePauseMinutes: {},
  stayAwake: {},
  notificationsRefused: false,
  ...change,
});
const work = (idle: number | null) =>
  policy({ detectedPlan: "workAndCompany", effectivePlan: "workAndCompany", idlePauseMinutes: { [machine.id]: idle } });
const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });
const select = (name: string) => screen.getByRole<HTMLSelectElement>("combobox", { name });

async function openDetails(idlePolicy: IdlePolicy) {
  const bridge = createMockBridge({
    fleet: { machines: [machine], refreshedAt: "2026-12-23T08:00:00Z", error: null },
    idlePolicy,
  });
  await renderApp(bridge);
  await userEvent.click(await screen.findByRole("button", { name: /calm-otter/ }));
  await screen.findByText("Stay Awake");
  return bridge;
}

describe("idle policy panel", () => {
  it("offers only Stay Awake on Trial, with a countdown and Cancel", async () => {
    const bridge = await openDetails(policy());
    const start = vi.spyOn(bridge, "startStayAwake");
    const cancel = vi.spyOn(bridge, "cancelStayAwake");
    expect(screen.queryByRole("combobox", { name: "Native Idle Pause" })).toBeNull();

    await userEvent.click(button("1h"));
    expect(start).toHaveBeenCalledWith(machine.id, 60);
    expect(screen.getByRole("timer").textContent).toMatch(/^(1:00:00|59:5\d)$/);

    await userEvent.click(button("Cancel"));
    expect(cancel).toHaveBeenCalledWith(machine.id);
    expect(button("30m")).toBeTruthy();
    expect(button("2h")).toBeTruthy();
  });

  it("sets Native Idle Pause on Work, keeping the account default apart from never", async () => {
    const bridge = await openDetails(work(null));
    const set = vi.spyOn(bridge, "setNativeIdlePause");
    const idle = select("Native Idle Pause");
    expect(idle.value).toBe("default");
    expect([...idle.options].map((o) => o.textContent)).toEqual([
      "Account default",
      "10m",
      "15m",
      "30m",
      "60m",
      "Never",
    ]);
    for (const [value, sent] of [
      ["0", 0],
      ["15", 15],
      ["default", null],
    ] as const) {
      await userEvent.selectOptions(idle, value);
      expect(set).toHaveBeenLastCalledWith(machine.id, sent);
    }
  });

  it("shows a value set elsewhere, and the earlier one while a Work Stay Awake runs", async () => {
    const bridge = await openDetails(work(20));
    expect(select("Native Idle Pause").value).toBe("20");
    await userEvent.click(button("30m"));
    expect(select("Native Idle Pause").value).toBe("20");
    expect(select("Native Idle Pause").disabled).toBe(true);

    // Over, but the earlier value is not yet back.
    act(() =>
      bridge.send("idlePolicy", {
        ...work(0),
        stayAwake: {
          [machine.id]: {
            vmId: machine.id,
            until: new Date(Date.now() - 1000).toISOString(),
            mode: { kind: "workOverride", previousIdlePauseMinutes: 20 },
          },
        },
      }),
    );
    expect(screen.getByRole("timer").textContent).toBe("Restoring…");
    expect(button("Cancel")).toBeTruthy();
  });

  it("shows why Bruny refused", async () => {
    const bridge = await openDetails(work(30));
    bridge.startStayAwake = async () => {
      throw new Error("Not on your plan.");
    };
    await userEvent.click(button("30m"));
    expect(screen.getByRole("alert").textContent).toContain("Not on your plan.");
  });
});

describe("plan tier setting", () => {
  it("shows the fail-safe while unknown and follows the override", async () => {
    const bridge = createMockBridge({ idlePolicy: policy() });
    const update = vi.spyOn(bridge, "updateSettings");
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Settings" }));
    const tier = await screen.findByRole<HTMLSelectElement>("combobox", { name: "Plan tier" });
    expect(tier.value).toBe("auto");
    expect(screen.getByText("Trial (fail-safe)")).toBeTruthy();

    await userEvent.selectOptions(tier, "workAndCompany");
    expect(update).toHaveBeenLastCalledWith(expect.objectContaining({ planTier: "workAndCompany" }));
    expect(screen.getByRole("status").textContent).toBe("Work & Company");

    await userEvent.selectOptions(tier, "trial");
    expect(screen.getByRole("status").textContent).toBe("Trial");
  });
});
