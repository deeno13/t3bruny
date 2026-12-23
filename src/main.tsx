import { isTauri } from "@tauri-apps/api/core";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { type Bridge, BridgeProvider } from "./api/bridge";
import "./styles.css";

/** The mock is for a plain browser in development and is left out of the built app. */
async function loadBridge(): Promise<Bridge> {
  if (import.meta.env.DEV && !isTauri()) return (await import("./api/mock")).createMockBridge();
  return (await import("./api/ipc")).ipc;
}

const bridge = await loadBridge();
createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <BridgeProvider value={bridge}>
      <App />
    </BridgeProvider>
  </StrictMode>,
);
