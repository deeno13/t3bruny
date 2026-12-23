import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, test, vi } from "vitest";
import { createMockBridge } from "./api/mock";
import { renderApp } from "./test/render";

const nudge = { vmId: "vm-calm-otter", vmName: "calm-otter", idleMinutes: 15 };

describe("Idle Nudge", () => {
  test("pauses or snoozes from the popover banner", async () => {
    const bridge = createMockBridge({ idleNudge: [nudge] });
    const pause = vi.spyOn(bridge, "nudgePauseMachine");
    const snooze = vi.spyOn(bridge, "nudgeSnoozeMachine");
    await renderApp(bridge);

    expect(await screen.findByText("calm-otter idle for 15m")).toBeTruthy();
    expect(pause).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Snooze 30m" }));
    expect(snooze).toHaveBeenCalledExactlyOnceWith(nudge.vmId);
    expect(screen.queryByRole("group", { name: "Idle Nudge for calm-otter" })).toBeNull();

    act(() => bridge.send("idleNudge", [nudge]));
    await userEvent.click(screen.getByRole("button", { name: "Pause" }));
    expect(pause).toHaveBeenCalledExactlyOnceWith(nudge.vmId);
    expect(screen.queryByRole("group", { name: "Idle Nudge for calm-otter" })).toBeNull();
  });

  test("shows why a Pause failed", async () => {
    const bridge = createMockBridge({ idleNudge: [nudge] });
    bridge.nudgePauseMachine = async () => {
      throw new Error("Bruny could not pause the Machine");
    };
    await renderApp(bridge);

    await userEvent.click(await screen.findByRole("button", { name: "Pause" }));
    expect((await screen.findByRole("alert")).textContent).toContain("could not pause");
  });

  test("lets the threshold be set on Trial only", async () => {
    const bridge = createMockBridge();
    const update = vi.spyOn(bridge, "updateSettings");
    await renderApp(bridge);
    await userEvent.click(screen.getByRole("button", { name: "Settings" }));

    const threshold = await screen.findByRole("combobox", { name: "Idle Nudge after" });
    expect((threshold as HTMLSelectElement).value).toBe("15");
    await userEvent.selectOptions(threshold, "30");
    expect(update).toHaveBeenLastCalledWith(expect.objectContaining({ idleNudgeMinutes: 30 }));

    await userEvent.selectOptions(screen.getByRole("combobox", { name: "Plan tier" }), "workAndCompany");
    expect(screen.queryByRole("combobox", { name: "Idle Nudge after" })).toBeNull();
  });
});
