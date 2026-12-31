import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "./api/mock";
import { findMachine, openMachine, renderApp, toggleRow } from "./test/render";
import type { PauseAllSummary, PullState, Snapshot } from "./types";

const title = () => screen.getByRole("heading", { level: 1 }).textContent;
const names = (list: HTMLElement) =>
  within(list)
    .getAllByRole("listitem")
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
    expect((await findMachine("worker-2")).textContent).toContain("Running");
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
    await openMachine("calm-otter");
    expect(title()).toBe("calm-otter");
    await toggleRow("Machine");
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
    await findMachine("calm-otter");
    expect(document.title).toBe("Machines | t3bruny");

    await openMachine("calm-otter");
    expect(document.title).toBe("calm-otter | t3bruny");

    // Pressing Escape while a confirmation dialog is open does not leave Details.
    await toggleRow("Machine");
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

/** An answer from the backend that comes when the test says so. */
function later<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return {
    promise,
    resolve: (value: T) => act(async () => resolve(value)),
    reject: (reason: unknown) => act(async () => reject(reason)),
  };
}
const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });
const alerts = () => screen.queryAllByRole("alert").map((alert) => alert.textContent);

describe("fleet row actions", () => {
  it("wakes, pauses and opens a Machine without leaving the fleet", async () => {
    const bridge = createMockBridge();
    const open = vi.spyOn(bridge, "openInT3Code");
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Open calm-otter in T3 Code" }));
    expect(open).toHaveBeenCalledWith("vm-calm-otter", null);
    await userEvent.click(button("Pause calm-otter"));
    await userEvent.click(button("Wake calm-otter"));
    expect(button("Pause calm-otter").getAttribute("aria-disabled")).toBe("false");
    expect(title()).toBe("Machines");
    expect(screen.queryByRole("button", { name: "Open worker-02 in T3 Code" })).toBeNull();
  });

  it("shows what is going on and why it failed", async () => {
    const bridge = createMockBridge();
    const waking = later<void>();
    const wake = vi.spyOn(bridge, "wakeMachine").mockReturnValue(waking.promise);
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Wake worker-02" }));
    expect(button("Wake worker-02").getAttribute("aria-disabled")).toBe("true");
    await userEvent.click(button("Wake worker-02"));
    expect(wake).toHaveBeenCalledTimes(1);
    expect((await findMachine("worker-02")).textContent).toContain("Waking");

    await waking.reject("no capacity");
    expect(alerts()).toEqual(["no capacity"]);
    expect(button("Wake worker-02").getAttribute("aria-disabled")).toBe("false");
    await userEvent.click(button("Dismiss"));
    expect(alerts()).toEqual([]);
  });

  it("asks before pausing a Machine leased by another host", async () => {
    const bridge = createMockBridge();
    const lease = { vmId: "vm-calm-otter", vmName: "calm-otter", host: "mac-mini", label: "ci" };
    const pause = vi.spyOn(bridge, "pauseMachine").mockResolvedValue({ kind: "skippedForeignLease", ...lease });
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Pause calm-otter" }));
    expect(screen.getByRole("dialog").textContent).toContain("leased by mac-mini (ci)");
    await userEvent.click(button("Cancel"));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(pause).toHaveBeenCalledExactlyOnceWith("vm-calm-otter", false);

    await userEvent.click(button("Pause calm-otter"));
    await userEvent.click(button("Pause anyway"));
    expect(pause).toHaveBeenLastCalledWith("vm-calm-otter", true);
  });

  it("tells of T3 Code being set up, and that it failed", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    const row = await findMachine("worker-02");
    const send = (error: string | null) =>
      act(() =>
        bridge.send("provisioning", {
          desktopVersion: null,
          machines: [{ vmId: "vm-worker-02", step: "installing", error }],
        }),
      );
    send(null);
    expect(row.textContent).toContain("Setting up T3 Code…");
    send("no space left on device");
    expect(row.textContent).toContain("T3 Code setup failed");
  });
});

describe("fleet without Machines", () => {
  it("tries again only when asked", async () => {
    const bridge = createMockBridge({ fleet: { machines: [], refreshedAt: null, error: "could not reach Bruny" } });
    const refreshing = later<void>();
    const refresh = vi.spyOn(bridge, "refreshFleet").mockReturnValue(refreshing.promise);
    await renderApp(bridge);
    const again = await screen.findByRole<HTMLButtonElement>("button", { name: "Try again" });
    expect(refresh).not.toHaveBeenCalled();
    await userEvent.click(again);
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(again.disabled).toBe(true);
    await refreshing.reject("could not reach Bruny");
    expect(again.disabled).toBe(false);
  });

  it("offers a new one, and the catalog again when it could not be loaded", async () => {
    const bridge = createMockBridge({ fleet: { machines: [], refreshedAt: "2026-12-23T08:00:00Z", error: null } });
    const catalog = await bridge.getCatalog();
    vi.spyOn(bridge, "getCatalog").mockRejectedValueOnce("offline").mockResolvedValue(catalog);
    await renderApp(bridge);
    const main = within(screen.getByRole("main"));
    await userEvent.click(await main.findByRole("button", { name: "New Machine" }));
    expect(alerts()).toEqual(["offline"]);
    await userEvent.click(button("Try again"));
    expect(await screen.findByLabelText("Region")).toBeTruthy();
    expect(alerts()).toEqual([]);
  });
});

describe("leaving a view while something runs", () => {
  async function createMachine() {
    const bridge = createMockBridge();
    const created = later<{ id: string; name: string }>();
    bridge.createMachine = () => created.promise;
    await renderApp(bridge);
    await userEvent.click(button("New Machine"));
    await userEvent.click(await screen.findByRole("button", { name: "Create Machine" }));
    await userEvent.click(button("Back"));
    return created;
  }

  it("says in the fleet that a Machine was not created", async () => {
    const created = await createMachine();
    await created.reject("Your plan allows 3 machines.");
    expect(alerts()).toEqual(["The Machine was not created: Your plan allows 3 machines."]);
    await userEvent.click(button("Dismiss"));
    expect(alerts()).toEqual([]);
  });

  it("stays where the user went once a Machine is created", async () => {
    const created = await createMachine();
    await userEvent.click(button("Settings"));
    await created.resolve({ id: "vm-calm-otter", name: "calm-otter" });
    expect(title()).toBe("Settings");
  });

  it("keeps what Pause All could not pause", async () => {
    const bridge = createMockBridge();
    const paused = later<PauseAllSummary>();
    bridge.pauseAll = () => paused.promise;
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Pause All" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Pause All" }));
    await openMachine("calm-otter");
    await userEvent.click(button("Back"));
    expect(button("Pausing…").getAttribute("aria-disabled")).toBe("true");
    await openMachine("calm-otter");
    await paused.resolve({ paused: [], skippedForeign: [], failed: [{ vmName: "calm-otter", error: "It is busy." }] });
    await userEvent.click(button("Back"));
    expect(alerts()).toEqual(["calm-otter: It is busy."]);
    await userEvent.click(button("Dismiss"));
    expect(alerts()).toEqual([]);
  });

  it("keeps why a Snapshot failed, and says so on the closed row and in the fleet", async () => {
    const bridge = createMockBridge();
    const snapshot = later<Snapshot>();
    bridge.createSnapshot = () => snapshot.promise;
    await renderApp(bridge);
    await openMachine("calm-otter");
    await toggleRow("Snapshots");
    await userEvent.click(button("Create Snapshot"));
    await toggleRow("Snapshots");
    await userEvent.click(button("Back"));
    await snapshot.reject("the account is out of credit");
    expect((await findMachine("calm-otter")).textContent).toContain("Action failed");

    await openMachine("calm-otter");
    expect(screen.getByText("Snapshots").parentElement?.textContent).toContain("Failed");
    await toggleRow("Snapshots");
    expect(alerts()).toEqual(["the account is out of credit"]);
    expect(button("Create Snapshot").disabled).toBe(false);
  });

  it.each(["Push", "Pull"])("forgets a failed %s once it is dismissed", async (mode) => {
    const bridge = createMockBridge();
    const error = "no such folder";
    bridge.pushFolder = () => Promise.reject(error);
    // The backend keeps a failed pull in its topic as well.
    bridge.pullFolder = async (vmId) => {
      bridge.send("pulls", { [vmId]: { kind: "failed", error } });
      throw error;
    };
    await renderApp(bridge);
    await openMachine("calm-otter");
    await toggleRow("Folder Sync");
    await userEvent.click(button(mode));
    await userEvent.type(screen.getByLabelText("Local folder"), "/Users/me/my-app");
    await userEvent.type(screen.getByLabelText("Remote path"), "work/my-app");
    await userEvent.click(button(`${mode} folder`));
    await userEvent.click(button("Back"));
    expect((await findMachine("calm-otter")).textContent).toContain("Action failed");

    await openMachine("calm-otter");
    const row = () => screen.getByText("Folder Sync").parentElement?.textContent;
    expect(row()).toContain("Failed");
    expect(alerts()).toEqual([error]);
    await userEvent.click(button("Dismiss"));
    expect(alerts()).toEqual([]);
    expect(row()).not.toContain("Failed");
    expect(button(mode).getAttribute("aria-pressed")).toBe("true");
    await userEvent.click(button("Back"));
    expect((await findMachine("calm-otter")).textContent).not.toContain("Action failed");
  });
});

describe("rows of Machine Details", () => {
  it("load when first opened, keep what was typed, and stay open for the next Machine", async () => {
    const bridge = createMockBridge();
    const list = vi.spyOn(bridge, "listSnapshots");
    const links = vi.spyOn(bridge, "listPortLinks");
    await renderApp(bridge);
    await openMachine("calm-otter");
    expect(list).not.toHaveBeenCalled();
    expect(links).not.toHaveBeenCalled();

    await toggleRow("Snapshots");
    expect(list).toHaveBeenCalledTimes(1);
    await userEvent.type(screen.getByLabelText("Snapshot name"), "before-upgrade");
    await toggleRow("Snapshots");
    await toggleRow("Snapshots");
    expect(screen.getByLabelText<HTMLInputElement>("Snapshot name").value).toBe("before-upgrade");
    expect(list).toHaveBeenCalledTimes(1);

    await userEvent.click(button("Back"));
    await openMachine("worker-02");
    expect(screen.getByText("Snapshots").closest("details")?.open).toBe(true);
    expect(screen.getByText("Port Links").closest("details")?.open).toBe(false);
  });

  it("ask before a pull replaces files although Folder Sync is closed", async () => {
    const pullId = "pull-1";
    const question: PullState = { kind: "needsConfirmation", pullId, replacedCount: 1, replaced: ["a.txt"] };
    await renderApp(createMockBridge({ pulls: { "vm-calm-otter": question } }));
    await openMachine("calm-otter");
    expect(screen.getByRole("dialog", { name: "Replace 1 local file?" }).closest("details")).toBeNull();
  });
});

describe("keyboard focus", () => {
  it("goes to the view that was opened, and back to what opened it", async () => {
    await renderApp(createMockBridge());
    const row = await findMachine("calm-otter");
    expect(document.activeElement).toBe(document.body);
    row.focus();
    await userEvent.keyboard("{Enter}");
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1, name: "calm-otter" }));
    await userEvent.keyboard("{Escape}");
    expect(document.activeElement).toBe(await findMachine("calm-otter"));

    await userEvent.click(button("Settings"));
    await userEvent.click(button("Back"));
    expect(document.activeElement).toBe(button("Settings"));
  });

  it("leaves a text field on the first Escape, saving it, and the view on the second", async () => {
    const bridge = createMockBridge();
    await renderApp(bridge);
    await userEvent.click(button("Settings"));
    await userEvent.type(await screen.findByLabelText("Max VMs"), "0{Escape}");
    expect(title()).toBe("Settings");
    expect((await bridge.get("settings")).billing.maxVms).toBe(30);
    await userEvent.keyboard("{Escape}");
    expect(title()).toBe("Machines");
  });

  it.each(["Open in T3 Code", "Terminal"])("stays on %s while it opens", async (name) => {
    const bridge = createMockBridge();
    const opening = later<void>();
    const open = vi.fn(() => opening.promise);
    bridge.openInT3Code = open;
    bridge.launchTerminal = open;
    await renderApp(bridge);
    await openMachine("calm-otter");
    button(name).focus();
    await userEvent.keyboard("{Enter}{Enter}");
    expect(open).toHaveBeenCalledTimes(1);
    expect(button(name).getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(button(name));
    await opening.resolve();
    expect(button(name).getAttribute("aria-disabled")).toBe("false");
  });

  it("stays on Pause All while it pauses", async () => {
    const bridge = createMockBridge();
    const pauseAll = vi.fn(() => later<PauseAllSummary>().promise);
    bridge.pauseAll = pauseAll;
    await renderApp(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Pause All" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Pause All" }));
    expect(document.activeElement).toBe(button("Pausing…"));
    await userEvent.keyboard("{Enter}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(pauseAll).toHaveBeenCalledTimes(1);
  });

  it("returns to the button that opened a dialog", async () => {
    await renderApp(createMockBridge());
    await userEvent.click(await screen.findByRole("button", { name: "Pause All" }));
    await userEvent.click(button("Cancel"));
    expect(document.activeElement).toBe(button("Pause All"));
  });
});
