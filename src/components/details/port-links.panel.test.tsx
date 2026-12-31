import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import capability from "../../../src-tauri/capabilities/default.json";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge, mockMachine } from "../../api/mock";
import type { PortLink } from "../../types";
import portLinksPanel from "./port-links.panel";

const PROTECTED_LINK: PortLink = {
  id: "lnk-1",
  vmName: "calm-otter",
  port: 3000,
  url: "https://calm-otter-7k2q.bruny.link?_token=secret_tok_123",
  public: false,
  subdomain: "calm-otter-7k2q",
  visits: 5,
  createdAt: "2026-12-23T08:00:00Z",
};

function renderPanel(bridge = createMockBridge(), machine = mockMachine({ name: "calm-otter" })) {
  const Component = portLinksPanel.Component;
  return render(
    <BridgeProvider value={bridge}>
      <Component machine={machine} />
    </BridgeProvider>,
  );
}

/** As Tauri's opener does: the whole URL against each glob pattern, where `*` also matches `/`. */
function mayOpen(url: string) {
  const opener = capability.permissions.find((p) => typeof p === "object");
  return opener!.allow.some(({ url: pattern }) => {
    const literals = pattern.split("*").map((part) => part.replace(/[.?/]/g, "\\$&"));
    return new RegExp(`^${literals.join(".*")}$`).test(url);
  });
}

describe("port-links panel", () => {
  it("opens links in the form that the app's URL permission allows", async () => {
    const bridge = createMockBridge();
    const publicLink = {
      ...PROTECTED_LINK,
      id: "lnk-2",
      port: 8080,
      url: "https://calm-otter-8080.bruny.link",
    };
    vi.spyOn(bridge, "listPortLinks").mockResolvedValue([PROTECTED_LINK, publicLink]);
    const openUrl = vi.spyOn(bridge, "openUrl");
    renderPanel(bridge);

    for (const button of await screen.findAllByRole("button", { name: /^Open/ })) {
      await userEvent.click(button);
    }
    const opened = openUrl.mock.calls.map(([url]) => url);
    expect(opened).toEqual([
      "https://calm-otter-7k2q.bruny.link/?_token=secret_tok_123",
      "https://calm-otter-8080.bruny.link/",
    ]);
    expect(opened.every(mayOpen)).toBe(true);
    expect(mayOpen(PROTECTED_LINK.url)).toBe(false);
  });

  it("lists links without exposing raw _token query secrets in visible text", async () => {
    const bridge = createMockBridge();
    const listPortLinks = vi.spyOn(bridge, "listPortLinks").mockResolvedValue([PROTECTED_LINK]);

    renderPanel(bridge);

    expect(await screen.findByText(":3000")).toBeTruthy();
    expect(screen.getByText("calm-otter-7k2q.bruny.link")).toBeTruthy();
    expect(screen.getByText("Protected")).toBeTruthy();
    expect(screen.getByText("5 visits")).toBeTruthy();
    expect(document.body.textContent).not.toContain("secret_tok_123");
    expect(listPortLinks).toHaveBeenCalledTimes(1);
    expect(listPortLinks).toHaveBeenCalledWith("calm-otter");
  });

  it("creates a token-protected Port Link and deletes it", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "listPortLinks").mockResolvedValue([]);
    const createSpy = vi.spyOn(bridge, "createPortLink").mockResolvedValue({
      ...PROTECTED_LINK,
      port: 8080,
      subdomain: "calm-otter-8080",
    });
    const deleteSpy = vi.spyOn(bridge, "deletePortLink").mockResolvedValue();

    renderPanel(bridge);
    expect(await screen.findByText("No port links")).toBeTruthy();

    await userEvent.type(screen.getByLabelText("Port"), "8080");
    await userEvent.click(screen.getByRole("button", { name: "Add Port Link" }));

    expect(createSpy).toHaveBeenCalledWith("calm-otter", 8080);
    expect(await screen.findByText(":8080")).toBeTruthy();

    await userEvent.click(screen.getByRole("button", { name: "Delete port 8080 link" }));
    expect(deleteSpy).toHaveBeenCalledWith("calm-otter", "8080");
    expect(await screen.findByText("No port links")).toBeTruthy();
  });

  it("requires explicit confirmation warning about public access and auto-wake billing before making a link public", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "listPortLinks").mockResolvedValue([PROTECTED_LINK]);
    const setPublicSpy = vi.spyOn(bridge, "setPortLinkPublic").mockResolvedValue({
      ...PROTECTED_LINK,
      public: true,
      url: "https://calm-otter-7k2q.bruny.link",
    });

    renderPanel(bridge);
    expect(await screen.findByText(":3000")).toBeTruthy();

    // First attempt: click Make public, then Cancel -> backend MUST NOT be called
    await userEvent.click(screen.getByRole("button", { name: "Make public" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toMatch(/without a token/i);
    expect(dialog.textContent).toMatch(/wakes the Machine and starts billing/i);
    expect(dialog.textContent).toContain("auto_wake");
    expect(setPublicSpy).not.toHaveBeenCalled();

    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(setPublicSpy).not.toHaveBeenCalled();

    // Second attempt: confirm -> calls setPortLinkPublic(..., true, true)
    await userEvent.click(screen.getByRole("button", { name: "Make public" }));
    const confirmDialog = await screen.findByRole("dialog");
    await userEvent.click(within(confirmDialog).getByRole("button", { name: "Make public" }));

    expect(setPublicSpy).toHaveBeenCalledTimes(1);
    expect(setPublicSpy).toHaveBeenCalledWith("calm-otter", "3000", true, true);
    expect(await screen.findByText("Public")).toBeTruthy();
  });

  it("cancels a rename on Escape", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "listPortLinks").mockResolvedValue([PROTECTED_LINK]);
    const rename = vi.spyOn(bridge, "renamePortLink");
    renderPanel(bridge);
    await userEvent.click(await screen.findByRole("button", { name: "Rename" }));
    await userEvent.type(screen.getByLabelText("Subdomain for port 3000"), "-two{Escape}");
    expect(screen.queryByLabelText("Subdomain for port 3000")).toBeNull();
    expect(rename).not.toHaveBeenCalled();
  });

  it("renames a Port Link and redacts _token values from error messages", async () => {
    const bridge = createMockBridge();
    vi.spyOn(bridge, "listPortLinks").mockResolvedValue([PROTECTED_LINK]);
    const renameSpy = vi
      .spyOn(bridge, "renamePortLink")
      .mockRejectedValue(
        new Error("paid plan required for https://calm-otter-7k2q.bruny.link?_token=leaked_err"),
      );

    renderPanel(bridge);
    await screen.findByText(":3000");

    await userEvent.click(screen.getByRole("button", { name: "Rename" }));
    const input = screen.getByLabelText("Subdomain for port 3000");
    await userEvent.clear(input);
    await userEvent.type(input, "my-app");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));

    expect(renameSpy).toHaveBeenCalledWith("calm-otter", "3000", "my-app");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).not.toContain("leaked_err");
    expect(alert.textContent).toContain("_token=[REDACTED]");
  });
});
