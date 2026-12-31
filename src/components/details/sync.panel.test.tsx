import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, type MockBridge, mockMachine } from "../../api/mock";
import type { PullResult, PullState } from "../../types";
import { detailsPanels } from "../slots";
import syncPanel from "./sync.panel";

function renderPanel(bridge = createMockBridge(), machine = mockMachine({ name: "calm-otter" })) {
  const { Component, Attention } = syncPanel;
  return render(
    <BridgeProvider value={bridge}>
      {Attention && <Attention machine={machine} />}
      <Component machine={machine} />
    </BridgeProvider>,
  );
}

describe("folder sync panel", () => {
  it("is auto-discovered by slots", () => {
    expect(detailsPanels.map((p) => p.id)).toContain("./details/sync.panel.tsx");
  });

  it("pushes a local folder with optional remote path and extra excludes", async () => {
    const bridge = createMockBridge();
    const pushSpy = vi.spyOn(bridge, "pushFolder").mockResolvedValue({
      vmName: "calm-otter",
      remotePath: "work/my-app",
      fileCount: 4,
      excludedCount: 2,
      skippedSymlinks: 0,
      output: "",
    });

    renderPanel(bridge);

    await userEvent.type(screen.getByLabelText("Local folder"), "/Users/me/my-app");
    await userEvent.type(screen.getByLabelText("Remote path"), "work/my-app");
    await userEvent.type(screen.getByLabelText("Extra excludes"), "*.log, dist");
    await userEvent.click(screen.getByRole("button", { name: "Push folder" }));

    expect(pushSpy).toHaveBeenCalledWith(
      "vm-calm-otter",
      "/Users/me/my-app",
      "work/my-app",
      ["*.log", "dist"],
    );
    expect((await screen.findByRole("status")).textContent).toBe(
      "Pushed 4 files to work/my-app (2 excluded).",
    );
  });

  it("displays offending path cleanly when abx_ secret blocks a transfer", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "pushFolder").mockRejectedValue(
      new Error('Transfer blocked: found Bruny API key prefix in "src/leak.txt"'),
    );

    renderPanel(bridge);

    await userEvent.type(screen.getByLabelText("Local folder"), "/Users/me/my-app");
    await userEvent.click(screen.getByRole("button", { name: "Push folder" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("src/leak.txt");
    expect(alert.textContent).toContain("Transfer blocked");
  });

  it("redacts any leaked abx_ value from error alerts", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "pushFolder").mockRejectedValue(
      new Error("unexpected key abx_super_secret_99 in cli stderr"),
    );

    renderPanel(bridge);

    await userEvent.type(screen.getByLabelText("Local folder"), "/Users/me/my-app");
    await userEvent.click(screen.getByRole("button", { name: "Push folder" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).not.toContain("abx_super_secret_99");
    expect(alert.textContent).toContain("abx_[redacted]");
  });

  const question = (pullId: string, replacedCount: number, replaced: string[]): PullState => ({
    kind: "needsConfirmation",
    pullId,
    replacedCount,
    replaced,
  });
  const pulled = (change: Partial<PullResult> = {}): PullState => ({
    kind: "pulled",
    vmName: "calm-otter",
    remotePath: "work/my-app/",
    localPath: "/Users/me/out",
    fileCount: 4,
    excludedCount: 0,
    skippedSymlinks: 0,
    output: "",
    ...change,
  });
  const pullWith = async (bridge: MockBridge, states: PullState[]) => {
    const next = async () => bridge.send("pulls", { "vm-calm-otter": states.shift()! });
    const pull = vi.spyOn(bridge, "pullFolder").mockImplementation(next);
    const confirm = vi.spyOn(bridge, "confirmPull").mockImplementation(next);
    renderPanel(bridge);
    await userEvent.click(screen.getByRole("button", { name: "Pull" }));
    await userEvent.type(screen.getByLabelText("Remote path"), "work/my-app/");
    await userEvent.type(screen.getByLabelText("Local folder"), "/Users/me/out");
    await userEvent.click(screen.getByRole("button", { name: "Pull folder" }));
    return { pull, confirm };
  };

  it.each([
    [{ fileCount: 1 }, "Pulled 1 file to /Users/me/out."],
    [
      { excludedCount: 3, skippedSymlinks: 2 },
      "Pulled 4 files to /Users/me/out (3 excluded, 2 symlinks skipped).",
    ],
    [
      { fileCount: 0, excludedCount: 1 },
      "Nothing to pull to /Users/me/out: every file is excluded or already the same (1 excluded).",
    ],
  ])("pulls and says what was left out: %o", async (result, status) => {
    const { pull } = await pullWith(createMockBridge(), [pulled(result)]);
    expect(pull).toHaveBeenCalledWith("vm-calm-otter", "work/my-app/", "/Users/me/out");
    expect((await screen.findByRole("status")).textContent).toBe(status);
  });

  it("replaces local files only once that is confirmed", async () => {
    const bridge = createMockBridge();
    const cancel = vi.spyOn(bridge, "cancelPull");
    const { confirm } = await pullWith(bridge, [
      question("pull-1", 3, ["README.md", "src/app.ts"]),
      question("pull-2", 3, ["README.md", "src/app.ts"]),
      // A file changed while the dialog was open.
      question("pull-3", 1, ["package.json"]),
      pulled(),
    ]);
    let dialog = await screen.findByRole("dialog", { name: "Replace 3 local files?" });
    expect(within(dialog).getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      "README.md",
      "src/app.ts",
      "and 1 more",
    ]);
    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(cancel).toHaveBeenCalledExactlyOnceWith("vm-calm-otter");
    expect(confirm).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Pull folder" }));
    dialog = await screen.findByRole("dialog", { name: "Replace 3 local files?" });
    await userEvent.click(within(dialog).getByRole("button", { name: "Replace" }));
    dialog = await screen.findByRole("dialog", { name: "Replace 1 local file?" });
    await userEvent.click(within(dialog).getByRole("button", { name: "Replace" }));
    expect((await screen.findByRole("status")).textContent).toBe("Pulled 4 files to /Users/me/out.");
    expect(confirm.mock.calls).toEqual([
      ["vm-calm-otter", "pull-2"],
      ["vm-calm-otter", "pull-3"],
    ]);
  });

  it("cancels a running pull, but not one that is writing", async () => {
    const bridge = createMockBridge({ pulls: { "vm-calm-otter": { kind: "running" } } });
    const cancel = vi.spyOn(bridge, "cancelPull");
    renderPanel(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    expect(cancel).toHaveBeenCalledExactlyOnceWith("vm-calm-otter");
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    expect(screen.getByRole("button", { name: "Push" }).hasAttribute("disabled")).toBe(false);

    act(() => bridge.send("pulls", { "vm-calm-otter": { kind: "writing" } }));
    expect(screen.getByRole("button", { name: "Pulling…" }).hasAttribute("disabled")).toBe(true);
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("shows a pull that went on while the page was closed", async () => {
    const bridge = createMockBridge({
      pulls: { "vm-calm-otter": { kind: "running" }, "vm-worker-01": question("other", 9, []) },
    });
    let fail!: (reason: string) => void;
    const confirm = vi
      .spyOn(bridge, "confirmPull")
      .mockReturnValue(new Promise((_, reject) => (fail = reject)));
    const page = renderPanel(bridge);
    expect((await screen.findByRole("button", { name: "Pulling…" })).hasAttribute("disabled")).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();

    page.unmount();
    bridge.send("pulls", { "vm-calm-otter": question("pull-1", 1, ["README.md"]) });
    renderPanel(bridge).unmount();
    const again = renderPanel(bridge);
    const dialog = await screen.findByRole("dialog", { name: "Replace 1 local file?" });
    await userEvent.click(within(dialog).getByRole("button", { name: "Replace" }));
    expect(confirm).toHaveBeenCalledExactlyOnceWith("vm-calm-otter", "pull-1");

    again.unmount();
    bridge.send("pulls", { "vm-calm-otter": { kind: "failed", error: "the Machine is gone" } });
    fail("the Machine is gone");
    renderPanel(bridge);
    expect((await screen.findByRole("alert")).textContent).toBe("the Machine is gone");
  });

  it.each(["Push", "Pull"])("lists ADR-0002 default excludes in the disclosure for %s", async (mode) => {
    renderPanel();
    await userEvent.click(screen.getByRole("button", { name: mode }));
    const text = document.body.textContent ?? "";
    expect(text).toContain("**/bruny/config.json");
    expect(text).toContain("credentials.yml.enc");
    expect(text).toContain(".env.*");
    expect(text).toContain(".DS_Store");
  });
});
