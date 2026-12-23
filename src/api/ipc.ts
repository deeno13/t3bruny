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
  listPortLinks: (vmName) => invoke("list_port_links", { vmName }),
  createPortLink: (vmName, port) => invoke("create_port_link", { vmName, port }),
  deletePortLink: (vmName, portOrId) => invoke("delete_port_link", { vmName, portOrId }),
  setPortLinkPublic: (vmName, portOrId, isPublic, confirmed) =>
    invoke("set_port_link_public", { vmName, portOrId, public: isPublic, confirmed }),
  renamePortLink: (vmName, portOrId, subdomain) =>
    invoke("rename_port_link", { vmName, portOrId, subdomain }),
  wakeMachine: (vmId) => invoke("wake_machine", { vmId }),
  pauseMachine: (vmId, includeForeignLeased) => invoke("pause_machine", { vmId, includeForeignLeased }),
  pauseAll: (includeForeignLeased) => invoke("pause_all", { includeForeignLeased }),
  foreignLeases: () => invoke("foreign_leases"),
  setDeleteLock: (vmId, locked, confirmed) => invoke("set_delete_lock", { vmId, locked, confirmed }),
  deleteMachine: (vmId, confirmed) => invoke("delete_machine", { vmId, confirmed }),
};
