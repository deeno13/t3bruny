import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, mockMachine } from "../../api/mock";
import { detailsPanels } from "../slots";
import projectsPanel from "./projects.panel";

function renderPanel(
  bridge = createMockBridge(),
  machine = mockMachine({ name: "calm-otter", powerState: "running", status: "running", localPort: 42700 }),
) {
  const Component = projectsPanel.Component;
  return render(
    <BridgeProvider value={bridge}>
      <Component machine={machine} />
    </BridgeProvider>,
  );
}

describe("add project panel", () => {
  it("is auto-discovered by slots", () => {
    expect(detailsPanels.map((p) => p.id)).toContain("./details/projects.panel.tsx");
  });

  it("hides on Plain VMs without T3 Code enabled", () => {
    const { container } = renderPanel(createMockBridge(), mockMachine({ name: "plain-vm", localPort: null }));
    expect(container.innerHTML).toBe("");
  });

  it("keeps the Include .env files checkbox unchecked by default", () => {
    renderPanel();
    const checkbox = screen.getByRole("checkbox", {
      name: "Include .env files (BRUNY_API_KEY / abx_* scrubbed)",
    }) as HTMLInputElement;
    expect(checkbox.checked).toBe(false);
  });

  it("inspects a local repo and displays the sanitized HTTPS remote and branch", async () => {
    const bridge = createMockBridge();
    const inspectSpy = vi.spyOn(bridge, "inspectLocalProject").mockResolvedValue({
      projectName: "demo-app",
      remoteUrl: "https://github.com/org/demo-app.git",
      branch: "main",
      pushed: true,
      unpushedCommits: 3,
      destinationPath: "~/work/demo-app",
      envFiles: [".env", ".env.local"],
    });

    renderPanel(bridge);

    await userEvent.type(screen.getByLabelText("Local Git repository"), "/Users/me/demo-app");
    await userEvent.click(screen.getByRole("button", { name: "Inspect" }));

    expect(inspectSpy).toHaveBeenCalledWith("/Users/me/demo-app");
    expect(await screen.findByText("https://github.com/org/demo-app.git")).toBeTruthy();
    expect(screen.getByText("main (3 commits not pushed)")).toBeTruthy();
    expect(screen.getByText("~/work/demo-app")).toBeTruthy();
    expect(screen.getByText(".env, .env.local")).toBeTruthy();
  });

  it("adds a project with includeEnvFiles false by default and true when checked", async () => {
    const bridge = createMockBridge();
    const addSpy = vi.spyOn(bridge, "addProject").mockResolvedValue({
      projectId: "p-1",
      projectName: "demo-app",
      remoteUrl: "https://github.com/org/demo-app.git",
      branch: "main",
      unpushedCommits: 0,
      cwd: "~/work/demo-app",
      envFilesWritten: [],
      envLinesScrubbed: 0,
      failedEnvFiles: [],
    });

    renderPanel(bridge);

    await userEvent.type(screen.getByLabelText("Local Git repository"), "/Users/me/demo-app");
    await userEvent.click(screen.getByRole("button", { name: "Add Project" }));

    expect(addSpy).toHaveBeenNthCalledWith(1, "vm-calm-otter", "/Users/me/demo-app", false);
    expect((await screen.findByRole("status")).textContent).toBe("Added demo-app at ~/work/demo-app.");

    addSpy.mockResolvedValueOnce({
      projectId: "p-1",
      projectName: "demo-app",
      remoteUrl: "https://github.com/org/demo-app.git",
      branch: "main",
      unpushedCommits: 1,
      cwd: "~/work/demo-app",
      envFilesWritten: [".env"],
      envLinesScrubbed: 2,
      failedEnvFiles: [],
    });

    await userEvent.click(
      screen.getByRole("checkbox", { name: "Include .env files (BRUNY_API_KEY / abx_* scrubbed)" }),
    );
    await userEvent.click(screen.getByRole("button", { name: "Add Project" }));

    expect(addSpy).toHaveBeenNthCalledWith(2, "vm-calm-otter", "/Users/me/demo-app", true);
    expect((await screen.findByRole("status")).textContent).toBe(
      "Added demo-app at ~/work/demo-app. Left out 1 commit not pushed to origin. Copied .env (2 scrubbed).",
    );
  });

  it("shows unpushed-branch and gh auth login guidance and redacts leaked abx_ tokens", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "inspectLocalProject").mockRejectedValueOnce(
      new Error("Branch 'feat/x' has not been pushed to origin. Run `git push -u origin feat/x` first."),
    );
    vi.spyOn(bridge, "addProject").mockRejectedValueOnce(
      new Error("Authentication failed abx_secret_99. Run `gh auth login` inside calm-otter."),
    );

    renderPanel(bridge);

    await userEvent.type(screen.getByLabelText("Local Git repository"), "/Users/me/repo");
    await userEvent.click(screen.getByRole("button", { name: "Inspect" }));
    expect((await screen.findByRole("alert")).textContent).toContain("git push -u origin feat/x");

    await userEvent.click(screen.getByRole("button", { name: "Add Project" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("gh auth login");
    expect(alert.textContent).not.toContain("abx_secret_99");
    expect(alert.textContent).toContain("abx_[redacted]");

    await userEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
