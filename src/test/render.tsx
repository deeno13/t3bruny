import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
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

/** The Machine's row in the fleet. Its other buttons name the Machine too, but not first. */
export const findMachine = (name: string) => screen.findByRole("button", { name: new RegExp(`^${name}`) });

export async function openMachine(name: string) {
  await userEvent.click(await findMachine(name));
}

/** Opens or closes a row of Machine Details, or of Settings. */
export async function toggleRow(title: string) {
  await userEvent.click(await screen.findByText(title, { selector: "summary, summary > *" }));
}
