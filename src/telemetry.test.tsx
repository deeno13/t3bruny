import { act, fireEvent, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge } from "./api/mock";
import { BILLING_URL } from "./format";
import { renderApp } from "./test/render";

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

    await userEvent.click(await screen.findByRole("button", { name: /calm-otter/ }));
    expect(watch).toHaveBeenCalledWith("vm-calm-otter");
    expect(await screen.findByRole("img", { name: "CPU 15-minute utilization 45%" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "RAM 15-minute utilization 62%" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "Disk 15-minute utilization 31%" })).toBeTruthy();

    const feed = await screen.findByRole("list", { name: "Activity Feed" });
    expect(feed.textContent).toContain("vm.start.succeeded · calm-otter");

    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(watch).toHaveBeenCalledWith(null);
  });

  it("shows paused empty state gracefully when no metrics exist", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);

    await userEvent.click(await screen.findByRole("button", { name: /worker-02/ }));
    expect(await screen.findByText("Paused — no live metrics")).toBeTruthy();
    expect(await screen.findByText("No recent activity")).toBeTruthy();
  });

  it("updates sparklines reactively from telemetry topic", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);

    await userEvent.click(await screen.findByRole("button", { name: /calm-otter/ }));
    expect(await screen.findByText("Waiting for metrics…")).toBeTruthy();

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
    fireEvent.change(fxInput, { target: { value: "5" } });

    const rateInput = screen.getByLabelText<HTMLInputElement>("medium-8g hourly USD rate");
    fireEvent.change(rateInput, { target: { value: "0.08" } });

    const maxVmsInput = screen.getByLabelText<HTMLInputElement>("Max VMs");
    fireEvent.change(maxVmsInput, { target: { value: "5" } });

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
});
