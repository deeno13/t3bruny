import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, mockMachine } from "../../api/mock";
import { detailsPanels } from "../slots";
import syncPanel from "./sync.panel";

function renderPanel(bridge = createMockBridge(), machine = mockMachine({ name: "calm-otter" })) {
  const Component = syncPanel.Component;
  return render(
    <BridgeProvider value={bridge}>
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

  it("switches to Pull mode and pulls remote artifacts", async () => {
    const bridge = createMockBridge();
    const pullSpy = vi.spyOn(bridge, "pullFolder").mockResolvedValue({
      vmName: "calm-otter",
      remotePath: "work/my-app/dist",
      localPath: "/Users/me/out",
      output: "",
    });

    renderPanel(bridge);

    await userEvent.click(screen.getByRole("button", { name: "Pull" }));
    await userEvent.type(screen.getByLabelText("Remote path"), "work/my-app/dist");
    await userEvent.type(screen.getByLabelText("Local folder"), "/Users/me/out");
    await userEvent.click(screen.getByRole("button", { name: "Pull folder" }));

    expect(pullSpy).toHaveBeenCalledWith(
      "vm-calm-otter",
      "work/my-app/dist",
      "/Users/me/out",
    );
    expect((await screen.findByRole("status")).textContent).toBe(
      "Pulled work/my-app/dist to /Users/me/out.",
    );
  });

  it("lists ADR-0002 default excludes in the disclosure", () => {
    renderPanel();
    const text = document.body.textContent ?? "";
    expect(text).toContain("**/bruny/config.json");
    expect(text).toContain("credentials.yml.enc");
    expect(text).toContain(".env.*");
    expect(text).toContain(".DS_Store");
  });
});
