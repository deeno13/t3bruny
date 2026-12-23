import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "./api/mock";
import { renderApp } from "./test/render";

const title = () => screen.getByRole("heading", { level: 1 }).textContent;
const names = (list: HTMLElement) =>
  within(list)
    .getAllByRole("button")
    .map((row) => row.querySelector(".name")?.textContent);
const DISCLAIMER = /Not affiliated with T3 Code, Bruny, Maideasy Sdn\. Bhd\., Boat, or t3boat/;

describe("fleet", () => {
  it("lists T3-Managed Machines above Plain VMs, each by name", async () => {
    await renderApp(
      createMockBridge({
        fleet: {
          machines: [
            mockMachine({ name: "worker-10" }),
            mockMachine({ name: "zesty-lynx", localPort: 42701 }),
            mockMachine({ name: "worker-2", powerState: "running" }),
            mockMachine({ name: "calm-otter", localPort: 42700 }),
          ],
          refreshedAt: "2026-12-23T08:00:00Z",
          error: null,
        },
      }),
    );
    const lists = await screen.findAllByRole("list");
    expect(lists.map((list) => list.getAttribute("aria-label"))).toEqual(["T3-Managed Machines", "Plain VMs"]);
    expect(lists.map(names)).toEqual([
      ["calm-otter", "zesty-lynx"],
      ["worker-2", "worker-10"],
    ]);
    expect(screen.getByRole("button", { name: /worker-2/ }).textContent).toContain("Running");
    expect(screen.getByText(DISCLAIMER)).toBeTruthy();
  });

  it("follows the backend and keeps the Machines when a refresh fails", async () => {
    const bridge = createMockBridge({ fleet: { machines: [], refreshedAt: null, error: null } });
    await renderApp(bridge);
    expect(await screen.findByText("Loading…")).toBeTruthy();

    const fleet = { machines: [mockMachine({ name: "calm-otter" })], refreshedAt: "2026-12-23T08:00:00Z" };
    act(() => bridge.send("fleet", { ...fleet, error: "could not reach Bruny" }));
    expect(screen.getByText("calm-otter")).toBeTruthy();
    expect(screen.getByRole("alert").textContent).toBe("could not reach Bruny");

    act(() => bridge.send("fleet", { ...fleet, machines: [], error: null }));
    expect(screen.getByText("No Machines yet")).toBeTruthy();
  });

  it("opens a Machine's details and leaves them when it is gone", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: /calm-otter/ }));
    expect(title()).toBe("calm-otter");
    expect(screen.getByText("127.0.0.1:42700")).toBeTruthy();

    act(() => bridge.send("fleet", { machines: [], refreshedAt: "2026-12-23T08:00:00Z", error: null }));
    expect(title()).toBe("Machines");
  });
});

describe("onboarding", () => {
  it("goes from a missing CLI to the fleet", async () => {
    const bridge = createMockBridge({ setup: { cliInstalled: false, auth: "missing", authSource: null } });
    const signIn = vi.spyOn(bridge, "signIn");
    await renderApp(bridge);
    expect(title()).toBe("Set up Bruny");
    expect(screen.getByText(DISCLAIMER)).toBeTruthy();
    const key = screen.getByLabelText<HTMLInputElement>("API key");
    expect(key.disabled).toBe(true);

    await userEvent.click(screen.getByRole("button", { name: "Install" }));
    expect(screen.queryByRole("button", { name: "Install" })).toBeNull();
    await userEvent.type(key, "abx_test");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(signIn).toHaveBeenCalledWith("abx_test");
    await waitFor(() => expect(title()).toBe("Machines"));
  });

  it("returns when Bruny rejects the key, and shows why signing in failed", async () => {
    const bridge = createMockBridge();
    bridge.signIn = () => Promise.reject("the key was not accepted");
    await renderApp(bridge);
    act(() => bridge.send("setup", { cliInstalled: true, auth: "rejected", authSource: "cliConfig" }));
    expect(screen.getByText("Bruny did not accept the saved API key.")).toBeTruthy();
    await userEvent.type(screen.getByLabelText("API key"), "abx_test");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect((await screen.findByRole("alert")).textContent).toBe("the key was not accepted");
  });

  it("does not offer a sign-in that BRUNY_API_KEY would override", async () => {
    await renderApp(createMockBridge({ setup: { cliInstalled: true, auth: "rejected", authSource: "environment" } }));
    expect(screen.getByText(/BRUNY_API_KEY/)).toBeTruthy();
    expect(screen.queryByLabelText("API key")).toBeNull();
  });
});

describe("settings", () => {
  it("saves launch at login, and shows why it could not", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    await userEvent.click(screen.getByRole("button", { name: "Settings" }));
    const launch = await screen.findByLabelText<HTMLInputElement>("Launch at login");
    await userEvent.click(launch);
    expect(launch.checked).toBe(true);
    expect(await bridge.get("settings")).toMatchObject({ launchAtLogin: true });

    bridge.updateSettings = () => Promise.reject("not allowed");
    await userEvent.click(launch);
    expect((await screen.findByRole("alert")).textContent).toBe("not allowed");
    expect(launch.checked).toBe(true);
  });
});

describe("keyboard navigation and titles", () => {
  it("updates document.title per view and returns to fleet on Escape when no dialog is open", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    await screen.findByRole("button", { name: /calm-otter/ });
    expect(document.title).toBe("Machines | t3bruny");

    await userEvent.click(screen.getByRole("button", { name: /calm-otter/ }));
    expect(document.title).toBe("calm-otter | t3bruny");

    // Pressing Escape while a confirmation dialog is open does not leave Details.
    await userEvent.click(screen.getByRole("button", { name: "Delete Machine…" }));
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByRole("button", { name: "Delete" }).className).toContain("danger");
    await userEvent.keyboard("{Escape}");
    expect(title()).toBe("calm-otter");

    // Closing the dialog and pressing Escape returns to the fleet.
    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await userEvent.keyboard("{Escape}");
    expect(title()).toBe("Machines");
    expect(document.title).toBe("Machines | t3bruny");

    await userEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(document.title).toBe("Settings | t3bruny");
    await userEvent.keyboard("{Escape}");
    expect(title()).toBe("Machines");
  });
});
