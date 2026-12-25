import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { Bridge } from "./bridge";

const GET = {
  setup: "get_setup",
  fleet: "get_fleet",
  settings: "get_settings",
  billing: "get_billing_summary",
  telemetry: "get_vm_metrics",
  connect: "get_connect_status",
  provisioning: "get_provisioning",
  idlePolicy: "get_idle_policy_state",
  idleNudge: "get_idle_nudges",
  pulls: "get_pulls",
} as const;

export const ipc: Bridge = {
  get: (topic) =>
    topic === "telemetry" || topic === "connect" ? Promise.resolve(null as never) : invoke(GET[topic]),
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
  listSnapshots: () => invoke("list_snapshots"),
  createSnapshot: (vmId, name, description) => invoke("create_snapshot", { vmId, name, description }),
  forkFromMachine: (vmId, options) => invoke("fork_from_machine", { vmId, ...options }),
  forkFromSnapshot: (snapshotName, options) => invoke("fork_from_snapshot", { snapshotName, ...options }),
  restoreSnapshot: (vmId, snapshotName, confirmed) =>
    invoke("restore_snapshot", { vmId, snapshotName, confirmed }),
  wakeMachine: (vmId) => invoke("wake_machine", { vmId }),
  pauseMachine: (vmId, includeForeignLeased) => invoke("pause_machine", { vmId, includeForeignLeased }),
  pauseAll: (includeForeignLeased) => invoke("pause_all", { includeForeignLeased }),
  foreignLeases: () => invoke("foreign_leases"),
  setDeleteLock: (vmId, locked, confirmed) => invoke("set_delete_lock", { vmId, locked, confirmed }),
  deleteMachine: (vmId, confirmed) => invoke("delete_machine", { vmId, confirmed }),
  getCatalog: () => invoke("get_catalog"),
  createMachine: (machine) => invoke("create_machine", { machine }),
  enableT3Code: (vmId, switchVersion) => invoke("enable_t3_code", { vmId, switchVersion }),
  openInT3Code: (vmId, threadId) => invoke("open_in_t3_code", { vmId, threadId }),
  wakeAndRefresh: (vmId) => invoke("wake_and_refresh", { vmId }),
  dismissMessage: (vmId, id) => invoke("dismiss_message", { vmId, id }),
  dismissT3Removal: (name) => invoke("dismiss_t3_removal", { name }),
  getConnectStatus: (vmId) => invoke("get_connect_status", { vmId }),
  enableT3Connect: (vmId) => invoke("enable_t3_connect", { vmId }),
  disableT3Connect: (vmId) => invoke("disable_t3_connect", { vmId }),
  startAgentSignIn: (vmId, provider) => invoke("start_agent_sign_in", { vmId, provider }),
  openApprovalPage: (vmId) => invoke("open_approval_page", { vmId }),
  cancelSignIn: (vmId) => invoke("cancel_sign_in", { vmId }),
  inspectLocalProject: (localPath) => invoke("inspect_local_project", { localPath }),
  addProject: (vmId, localPath, includeEnvFiles) =>
    invoke("add_project", { vmId, localPath, includeEnvFiles }),
  pushFolder: (vmId, localPath, remotePath, extraExcludes) =>
    invoke("push_folder", { vmId, localPath, remotePath, extraExcludes }),
  pullFolder: (vmId, remotePath, localPath) =>
    invoke("pull_folder", { vmId, remotePath, localPath }),
  confirmPull: (vmId, pullId) => invoke("confirm_pull", { vmId, pullId }),
  cancelPull: (vmId) => invoke("cancel_pull", { vmId }),
  detectLaunchers: () => invoke("detect_launchers"),
  launchBrunyDesktop: (vmId) => invoke("launch_bruny_desktop", { vmId }),
  launchTerminal: (vmId) => invoke("launch_terminal", { vmId }),
  launchIde: (vmId, ide, grantSshConfigConsent) =>
    invoke("launch_ide", { vmId, ide, grantSshConfigConsent }),
  watchVmMetrics: (vmId) => invoke("watch_vm_metrics", { vmId }),
  getActivity: (vmId = null, limit = 30) => invoke("get_activity", { vmId, limit }),
  setNativeIdlePause: (vmId, minutes) => invoke("set_native_idle_pause", { vmId, minutes }),
  startStayAwake: (vmId, minutes) => invoke("start_stay_awake", { vmId, minutes }),
  cancelStayAwake: (vmId) => invoke("cancel_stay_awake", { vmId }),
  nudgePauseMachine: (vmId) => invoke("nudge_pause_machine", { vmId }),
  nudgeSnoozeMachine: (vmId) => invoke("nudge_snooze_machine", { vmId }),
  getMcpStatus: () => invoke("get_mcp_status"),
  registerMcpClient: (client) => invoke("register_mcp_client", { client }),
  setMcpPort: (port) => invoke("set_mcp_port", { port }),
  poolStatus: () => invoke("pool_status"),
  poolAcquire: (worker, label, confirmLocalFallback, burst = false) =>
    invoke("pool_acquire", { worker, label, confirmLocalFallback, burst }),
  poolBurstFork: (label, confirmLocalFallback) =>
    invoke("pool_burst_fork", { label, confirmLocalFallback }),
  poolRelease: (worker, force, confirmLocalFallback, confirmBurstDelete = false) =>
    invoke("pool_release", { worker, force, confirmLocalFallback, confirmBurstDelete }),
  poolForceUnlock: (worker, confirmed) => invoke("pool_force_unlock", { worker, confirmed }),
};
