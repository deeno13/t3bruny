import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { Bridge } from "./bridge";

const GET = {
  setup: "get_setup",
  fleet: "get_fleet",
  settings: "get_settings",
} as const;

export const ipc: Bridge = {
  get: (topic) => invoke(GET[topic]),
  subscribe(topic, listener) {
    const unlisten = listen(topic, (event) => listener(event.payload as Parameters<typeof listener>[0]));
    return () => void unlisten.then((stop) => stop());
  },
  recheckSetup: () => invoke("recheck_setup"),
  installCli: () => invoke("install_cli"),
  signIn: (apiKey) => invoke("sign_in", { apiKey }),
  refreshFleet: () => invoke("refresh_fleet"),
  updateSettings: (settings) => invoke("update_settings", { settings }),
  openUrl: (url) => openUrl(url),
};
