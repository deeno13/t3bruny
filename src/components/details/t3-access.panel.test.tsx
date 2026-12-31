import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockBridge, mockMachine } from "../../api/mock";
import { renderApp } from "../../test/render";

const managed = (machine: Partial<Parameters<typeof mockMachine>[0]> = {}) =>
  createMockBridge({
    fleet: {
      machines: [mockMachine({ name: "calm-otter", localPort: 42700, paired: true, ...machine })],
      refreshedAt: "2026-12-23T08:00:00Z",
      error: null,
    },
  });
const button = (name: string) => screen.getByRole("button", { name });
const openDetails = async (bridge: ReturnType<typeof createMockBridge>) => {
  await renderApp(bridge);
  await userEvent.click(await screen.findByRole("button", { name: /calm-otter/ }));
};

describe("T3 access panel", () => {
  it("says that the cache may be stale until it is refreshed", async () => {
    const bridge = managed({ cacheStale: true, latestThread: "t1" });
    const refresh = vi.spyOn(bridge, "wakeAndRefresh");
    await renderApp(bridge);
    const row = await screen.findByRole("button", { name: /calm-otter/ });
    expect(row.textContent).toContain("May be stale");
    await userEvent.click(row);
    expect(screen.getByText("Cached · may be stale")).toBeTruthy();

    await userEvent.click(button("Wake & Refresh"));
    expect(refresh).toHaveBeenCalledWith("vm-calm-otter");
    await waitFor(() => expect(screen.queryByText("Cached · may be stale")).toBeNull());
    expect(screen.queryByRole("button", { name: "Wake & Refresh" })).toBeNull();
  });

  it("says that no chat is cached", async () => {
    await renderApp(managed({ cacheStale: true, latestThread: null }));
    const row = await screen.findByRole("button", { name: /calm-otter/ });
    expect(row.textContent).toContain("No chats cached");
    await userEvent.click(row);
    expect(screen.getByText("No chats cached yet")).toBeTruthy();
    expect(button("Wake & Refresh")).toBeTruthy();
  });

  it("shows why a refresh failed and keeps the badge", async () => {
    const bridge = managed({ cacheStale: true, latestThread: "t1" });
    bridge.wakeAndRefresh = () => Promise.reject("The machine could not wake: no capacity");
    await openDetails(bridge);
    await userEvent.click(button("Wake & Refresh"));
    expect((await screen.findByRole("alert")).textContent).toContain("no capacity");
    expect(screen.getByText("Cached · may be stale")).toBeTruthy();
  });

  it("opens T3 Code, or the last thread in it", async () => {
    const bridge = managed({ latestThread: "t1" });
    const open = vi.spyOn(bridge, "openInT3Code");
    await openDetails(bridge);
    expect(screen.queryByText("Cached · may be stale")).toBeNull();
    await userEvent.click(button("Open in T3 Code"));
    expect(open).toHaveBeenLastCalledWith("vm-calm-otter", null);
    await userEvent.click(button("Open last thread in T3 Code"));
    expect(open).toHaveBeenLastCalledWith("vm-calm-otter", "t1");
  });

  it("offers to pair first", async () => {
    const bridge = managed({ paired: false, latestThread: "t1" });
    await openDetails(bridge);
    expect(screen.queryByRole("button", { name: "Open last thread in T3 Code" })).toBeNull();
    await userEvent.click(button("Pair with T3 Code"));
    await waitFor(() => expect(button("Open in T3 Code")).toBeTruthy());
  });

  it("keeps a refused message until it is dismissed", async () => {
    const user = userEvent.setup();
    const bridge = managed({
      undelivered: [
        { id: "m1", text: "Fix the login", reason: "Thread t1 is archived." },
        { id: "m2", text: "Bump Node", reason: null },
      ],
    });
    await renderApp(bridge);
    const row = await screen.findByRole("button", { name: /calm-otter/ });
    expect(row.textContent).toContain("Message not delivered");
    await user.click(row);
    const [refused, waiting] = screen.getAllByRole("group", { name: "Message not delivered" });
    expect(refused.textContent).toContain("Fix the login");
    expect(refused.textContent).toContain("Thread t1 is archived.");
    expect(waiting.textContent).toContain("Bump Node");
    expect(waiting.textContent).toContain("Waiting for the Machine");
    expect(within(waiting).queryByRole("button", { name: "Dismiss" })).toBeNull();

    await user.click(within(refused).getByRole("button", { name: "Copy" }));
    expect(await navigator.clipboard.readText()).toBe("Fix the login");
    expect(within(refused).getByRole("button", { name: "Copied" })).toBeTruthy();
    await user.click(within(refused).getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(screen.queryByText("Fix the login")).toBeNull());
    expect(screen.getByText("Bump Node")).toBeTruthy();
  });

  it("is not there for a Plain VM", async () => {
    await openDetails(managed({ localPort: null, paired: false }));
    expect(button("Wake and Enable T3 Code")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^(Pair with|Open in) T3 Code$/ })).toBeNull();
  });
});

it("says what to remove in T3 Code once a paired Machine is deleted", async () => {
  await openDetails(managed());
  await userEvent.click(button("Delete Machine…"));
  await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" }));
  const notice = await screen.findByRole("group", { name: "Remove calm-otter from T3 Code" });
  expect(notice.textContent).toContain("Remove calm-otter in T3 Code under Settings → Environments.");
  await userEvent.click(within(notice).getByRole("button", { name: "Dismiss" }));
  await waitFor(() => expect(screen.queryByRole("group", { name: /from T3 Code/ })).toBeNull());
});

it("saves when an idle tunnel closes", async () => {
  const bridge = managed();
  const save = vi.spyOn(bridge, "updateSettings");
  await renderApp(bridge);
  await userEvent.click(button("Settings"));
  await userEvent.selectOptions(await screen.findByLabelText("Idle Tunnel Teardown after"), "10");
  expect(save).toHaveBeenCalledWith(expect.objectContaining({ idleTeardownMinutes: 10 }));
});
