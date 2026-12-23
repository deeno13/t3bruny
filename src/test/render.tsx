import { render, screen } from "@testing-library/react";
import { App } from "../App";
import { type Bridge, BridgeProvider } from "../api/bridge";

/** The whole popover on a mock backend, once it shows its first view. */
export async function renderApp(bridge: Bridge) {
  render(
    <BridgeProvider value={bridge}>
      <App />
    </BridgeProvider>,
  );
  await screen.findByRole("heading", { level: 1 });
}
