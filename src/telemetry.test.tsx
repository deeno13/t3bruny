import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge } from "./api/mock";
import { BILLING_URL, formatShortTime } from "./format";
import { openMachine, renderApp, toggleRow } from "./test/render";

describe("summary strip", () => {
  it("shows Est. spend, billing link, and Trial quota gauge", async () => {
    const bridge = createMockBridge();
    const openUrl = vi.spyOn(bridge, "openUrl");
    await renderApp(bridge);

    const strip = await screen.findByLabelText("Usage and estimated spend");
    expect(strip.textContent).toContain("Est. $0.14 today · $1.26 mo");
    expect(strip.textContent).toContain("2/3 VMs");
    expect(strip.textContent).toContain("8/16 GB RAM");

    await userEvent.click(within(strip).getByRole("button", { name: "Billing" }));
    expect(openUrl).toHaveBeenCalledWith(BILLING_URL);
  });

  it("says from when the month is counted if not all of it is loaded", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    const strip = await screen.findByLabelText("Usage and estimated spend");
    const billing = await bridge.get("billing");
    // Noon, so that the date is the same in any timezone near enough.
    const since = "2026-12-24T12:00:00Z";

    act(() => bridge.send("billing", { ...billing, estimate: { ...billing.estimate, since } }));

    const date = new Date(since).toLocaleDateString(undefined, { month: "short", day: "numeric" });
    expect(strip.textContent).toContain(`$1.26 since ${date}`);
    expect(strip.textContent).not.toContain("$1.26 mo");
  });
});

describe("machine telemetry & activity panels", () => {
  it("renders CPU, RAM, and Disk sparklines and cleans up watch on back", async () => {
    const bridge = createMockBridge({
      telemetry: {
        vmId: "vm-calm-otter",
        metrics: {
          cpu: [
            { timestamp: "2026-12-23T07:50:00Z", value: 12 },
            { timestamp: "2026-12-23T08:00:00Z", value: 45 },
          ],
          ram: [{ timestamp: "2026-12-23T08:00:00Z", value: 62 }],
          disk: [{ timestamp: "2026-12-23T08:00:00Z", value: 31 }],
        },
        fetchedAt: "2026-12-23T08:00:00Z",
        error: null,
      },
    });
    const watch = vi.spyOn(bridge, "watchVmMetrics");
    await renderApp(bridge);

    await openMachine("calm-otter");
    expect(watch).toHaveBeenCalledWith("vm-calm-otter");
    expect(await screen.findByRole("img", { name: "CPU 15-minute utilization 45%" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "RAM 15-minute utilization 62%" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "Disk 15-minute utilization 31%" })).toBeTruthy();

    await toggleRow("Activity");
    const feed = await screen.findByRole("list", { name: "Activity Feed" });
    expect(feed.textContent).toContain("Woke");

    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(watch).toHaveBeenCalledWith(null);
  });

  it("asks for no metrics while the Machine is Paused", async () => {
    const bridge = createMockBridge();
    const watch = vi.spyOn(bridge, "watchVmMetrics");
    await renderApp(bridge);

    await openMachine("worker-02");
    expect(screen.queryByText("CPU")).toBeNull();
    expect(watch).not.toHaveBeenCalled();
    await toggleRow("Activity");
    expect(await screen.findByText("No recent activity")).toBeTruthy();
  });

  it("updates sparklines reactively from telemetry topic", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);

    await openMachine("calm-otter");
    expect(screen.getByRole("img", { name: "CPU 15-minute utilization" })).toBeTruthy();

    act(() =>
      bridge.send("telemetry", {
        vmId: "vm-calm-otter",
        metrics: {
          cpu: [{ timestamp: "2026-12-23T08:01:00Z", value: 73 }],
          ram: [],
          disk: [],
        },
        fetchedAt: "2026-12-23T08:01:00Z",
        error: null,
      }),
    );
    expect(await screen.findByRole("img", { name: "CPU 15-minute utilization 73%" })).toBeTruthy();
  });
});

describe("billing settings", () => {
  it("switches currency to MYR, edits rates and quota caps, and opens billing link", async () => {
    const bridge = createMockBridge();
    const openUrl = vi.spyOn(bridge, "openUrl");
    await renderApp(bridge);

    await userEvent.click(screen.getByRole("button", { name: "Settings" }));
    const currency = await screen.findByLabelText<HTMLSelectElement>("Currency");
    await userEvent.selectOptions(currency, "MYR");

    const fxInput = screen.getByLabelText<HTMLInputElement>("USD to MYR rate");
    await userEvent.clear(fxInput);
    await userEvent.type(fxInput, "5{Enter}");

    await toggleRow("Hourly rates (USD)");
    const rateInput = screen.getByLabelText<HTMLInputElement>("medium-8g hourly USD rate");
    await userEvent.clear(rateInput);
    await userEvent.type(rateInput, "0.08");
    await userEvent.tab();

    const maxVmsInput = screen.getByLabelText<HTMLInputElement>("Max VMs");
    await userEvent.clear(maxVmsInput);
    await userEvent.type(maxVmsInput, "5");

    const showQuota = screen.getByLabelText<HTMLInputElement>("Show Trial quota gauge");
    await userEvent.click(showQuota);

    await userEvent.click(screen.getByRole("button", { name: "app.bruny.dev/billing" }));
    expect(openUrl).toHaveBeenCalledWith(BILLING_URL);

    const saved = await bridge.get("settings");
    expect(saved.billing.currency).toBe("MYR");
    expect(saved.billing.usdToMyr).toBe(5);
    expect(saved.billing.hourlyRatesUsd["medium-8g"]).toBe(0.08);
    expect(saved.billing.maxVms).toBe(5);
    expect(saved.billing.showQuotaGauge).toBe(false);

    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    const strip = await screen.findByLabelText("Usage and estimated spend");
    expect(strip.textContent).toContain("Est. RM 0.70 today · RM 6.30 mo");
    expect(within(strip).queryByLabelText("Trial quota")).toBeNull();
  });

  it("stays in a field saved with Enter", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    await userEvent.click(screen.getByRole("button", { name: "Settings" }));
    const maxVms = await screen.findByLabelText<HTMLInputElement>("Max VMs");
    await userEvent.type(maxVms, "0{Enter}");
    expect((await bridge.get("settings")).billing.maxVms).toBe(30);
    expect(document.activeElement).toBe(screen.getByLabelText("Max VMs"));
  });

  it("goes back to the saved amount when a field is left empty, but takes a typed 0", async () => {
    const bridge = createMockBridge();
    const update = vi.spyOn(bridge, "updateSettings");
    await renderApp(bridge);
    await userEvent.click(screen.getByRole("button", { name: "Settings" }));
    const maxVms = await screen.findByLabelText<HTMLInputElement>("Max VMs");

    await userEvent.clear(maxVms);
    await userEvent.tab();
    expect(maxVms.value).toBe("3");
    expect(update).not.toHaveBeenCalled();

    await userEvent.clear(maxVms);
    await userEvent.type(maxVms, "0");
    await userEvent.tab();
    expect((await bridge.get("settings")).billing.maxVms).toBe(0);
  });
});

describe("formatShortTime", () => {
  it("names the day unless it is today", () => {
    const now = new Date();
    const today = formatShortTime(now.toISOString());
    const earlier = formatShortTime(new Date(now.getTime() - 3 * 24 * 60 * 60_000).toISOString());
    expect(today).toBe(now.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" }));
    expect(earlier).not.toBe(today);
    expect(earlier).toContain(today);
  });
});
