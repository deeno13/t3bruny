import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, test, vi } from "vitest";
import { type Bridge, BridgeProvider } from "../../api/bridge";
import { createMockBridge } from "../../api/mock";
import section from "./mcp.section";

const show = (bridge: Bridge) =>
  render(
    <BridgeProvider value={bridge}>
      <section.Component />
    </BridgeProvider>,
  );

describe("MCP server settings", () => {
  test("shows the endpoint and registers one agent at a time", async () => {
    const bridge = createMockBridge();
    const register = vi.spyOn(bridge, "registerMcpClient");
    show(bridge);

    expect(await screen.findByText("http://127.0.0.1:42699/mcp")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Register with Codex" }));

    expect(register).toHaveBeenCalledExactlyOnceWith("codex");
    const registered = await screen.findByRole("button", { name: "Registered with Codex" });
    expect((registered as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByRole("button", { name: "Register with Claude Code" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Register with Antigravity" })).toBeTruthy();
  });

  test("moves to the port typed", async () => {
    const bridge = createMockBridge();
    const setPort = vi.spyOn(bridge, "setMcpPort");
    show(bridge);
    const input = await screen.findByLabelText("Port");

    await userEvent.tab();
    await userEvent.tab();
    expect(setPort).not.toHaveBeenCalled();

    await userEvent.clear(input);
    await userEvent.type(input, "43000{Enter}");

    expect(await screen.findByText("http://127.0.0.1:43000/mcp")).toBeTruthy();
    expect(setPort).toHaveBeenCalledExactlyOnceWith(43000);
  });

  test("tries the same port again after it could not listen", async () => {
    const bridge = createMockBridge();
    const status = await bridge.getMcpStatus();
    bridge.getMcpStatus = async () => ({ ...status, error: "could not listen on 127.0.0.1:42699" });
    const setPort = vi.spyOn(bridge, "setMcpPort");
    show(bridge);

    await userEvent.type(await screen.findByLabelText("Port"), "{Enter}");

    expect(setPort).toHaveBeenCalledExactlyOnceWith(42699);
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  });

  test("says what went wrong", async () => {
    const bridge = createMockBridge();
    bridge.registerMcpClient = async () => {
      throw "~/.claude.json is not valid JSON";
    };
    show(bridge);

    await userEvent.click(await screen.findByRole("button", { name: "Register with Claude Code" }));

    expect((await screen.findByRole("alert")).textContent).toContain("not valid JSON");
  });
});
