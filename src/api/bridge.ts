import { createContext, useContext, useEffect, useState } from "react";
import type {
  ActivityItem,
  AddProjectResult,
  AgentProvider,
  BillingSummary,
  Catalog,
  ConnectStatus,
  DetectedLaunchers,
  Fleet,
  ForeignLease,
  ForkOptions,
  Ide,
  IdleNudge,
  IdlePolicy,
  LocalProject,
  McpClient,
  McpStatus,
  MetricsSnapshot,
  NewMachine,
  PauseAllSummary,
  PauseOutcome,
  PoolOutcome,
  PoolStatus,
  PortLink,
  Provisioning,
  PullState,
  PushResult,
  Settings,
  Setup,
  Snapshot,
} from "../types";

/** What the backend sends whenever it changes. */
export interface Topics {
  setup: Setup;
  fleet: Fleet;
  settings: Settings;
  billing: BillingSummary;
  telemetry: MetricsSnapshot | null;
  connect: ConnectStatus | null;
  provisioning: Provisioning;
  idlePolicy: IdlePolicy;
  idleNudge: IdleNudge[];
  /** By VM id. */
  pulls: Record<string, PullState>;
}

/** Everything the UI asks of the backend: `ipc.ts` in the app, `mock.ts` in tests and a browser. */
export interface Bridge {
  get<T extends keyof Topics>(topic: T): Promise<Topics[T]>;
  subscribe<T extends keyof Topics>(topic: T, listener: (value: Topics[T]) => void): () => void;

  recheckSetup(): Promise<Setup>;
  installCli(): Promise<Setup>;
  signIn(apiKey: string): Promise<Setup>;
  refreshFleet(): Promise<void>;
  updateSettings(settings: Settings): Promise<void>;
  openUrl(url: string): Promise<void>;
  listPortLinks(vmName: string): Promise<PortLink[]>;
  createPortLink(vmName: string, port: number): Promise<PortLink>;
  deletePortLink(vmName: string, portOrId: string): Promise<void>;
  setPortLinkPublic(vmName: string, portOrId: string, isPublic: boolean, confirmed: boolean): Promise<PortLink>;
  renamePortLink(vmName: string, portOrId: string, subdomain: string): Promise<PortLink>;

  listSnapshots(): Promise<Snapshot[]>;
  createSnapshot(vmId: string, name: string | null, description: string | null): Promise<Snapshot>;
  forkFromMachine(vmId: string, options: ForkOptions): Promise<{ id: string; name: string }[]>;
  forkFromSnapshot(snapshot: string, options: ForkOptions): Promise<{ id: string; name: string }[]>;
  restoreSnapshot(vmId: string, snapshot: string, confirmed: boolean): Promise<void>;

  wakeMachine(vmId: string): Promise<void>;
  pauseMachine(vmId: string, includeForeignLeased: boolean): Promise<PauseOutcome>;
  pauseAll(includeForeignLeased: boolean): Promise<PauseAllSummary>;
  /** The running machines Pause All would skip. */
  foreignLeases(): Promise<ForeignLease[]>;
  setDeleteLock(vmId: string, locked: boolean, confirmed: boolean): Promise<void>;
  deleteMachine(vmId: string, confirmed: boolean): Promise<void>;
  getCatalog(): Promise<Catalog>;
  /** Resolves once Bruny took the order; T3 Code is then set up in the background. */
  createMachine(machine: NewMachine): Promise<{ id: string; name: string }>;
  /** Only `switchVersion` replaces a T3 server with an older one. How it goes is in `provisioning`. */
  enableT3Code(vmId: string, switchVersion: boolean): Promise<void>;
  /** Until they are paired, T3 Code asks to add the machine instead of showing `threadId`. */
  openInT3Code(vmId: string, threadId: string | null): Promise<void>;
  wakeAndRefresh(vmId: string): Promise<void>;
  dismissMessage(vmId: string, id: string): Promise<void>;
  dismissT3Removal(name: string): Promise<void>;
  getConnectStatus(vmId: string): Promise<ConnectStatus>;
  enableT3Connect(vmId: string): Promise<ConnectStatus>;
  disableT3Connect(vmId: string): Promise<ConnectStatus>;
  startAgentSignIn(vmId: string, provider: AgentProvider): Promise<ConnectStatus>;
  /** Opens the page of the sign-in that is waiting for approval again. */
  openApprovalPage(vmId: string): Promise<void>;
  cancelSignIn(vmId: string): Promise<void>;
  inspectLocalProject(localPath: string): Promise<LocalProject>;
  addProject(vmId: string, localPath: string, includeEnvFiles: boolean): Promise<AddProjectResult>;
  pushFolder(
    vmId: string,
    localPath: string,
    remotePath: string | null,
    extraExcludes: string[],
  ): Promise<PushResult>;
  /** How it goes, and what it asks, is in `pulls`. */
  pullFolder(vmId: string, remotePath: string, localPath: string): Promise<void>;
  confirmPull(vmId: string, pullId: string): Promise<void>;
  /** Stops a pull that is running, or forgets the one that asks. */
  cancelPull(vmId: string): Promise<void>;
  detectLaunchers(): Promise<DetectedLaunchers>;
  launchBrunyDesktop(vmId: string): Promise<string>;
  launchTerminal(vmId: string): Promise<void>;
  launchIde(vmId: string, ide: Ide, grantSshConfigConsent: boolean): Promise<void>;
  watchVmMetrics(vmId: string | null): Promise<MetricsSnapshot | null>;
  getActivity(vmId?: string | null, limit?: number): Promise<ActivityItem[]>;
  /** null is the account's default, 0 is never. */
  setNativeIdlePause(vmId: string, minutes: number | null): Promise<void>;
  startStayAwake(vmId: string, minutes: number): Promise<void>;
  cancelStayAwake(vmId: string): Promise<void>;
  /** **Pause** and **Snooze 30m**, as answered on an Idle Nudge. */
  nudgePauseMachine(vmId: string): Promise<void>;
  nudgeSnoozeMachine(vmId: string): Promise<void>;

  getMcpStatus(): Promise<McpStatus>;
  registerMcpClient(client: McpClient): Promise<McpStatus>;
  setMcpPort(port: number): Promise<McpStatus>;

  poolStatus(): Promise<PoolStatus>;
  poolAcquire(
    worker: string | null,
    label: string | null,
    confirmLocalFallback: boolean,
    burst?: boolean,
  ): Promise<PoolOutcome>;
  poolBurstFork(label: string | null, confirmLocalFallback: boolean): Promise<PoolOutcome>;
  poolRelease(
    worker: string,
    force: boolean,
    confirmLocalFallback: boolean,
    confirmBurstDelete?: boolean,
  ): Promise<PoolOutcome>;
  poolForceUnlock(worker: string, confirmed: boolean): Promise<PoolOutcome>;
}

const BridgeContext = createContext<Bridge | null>(null);
export const BridgeProvider = BridgeContext.Provider;

export function useBridge(): Bridge {
  const bridge = useContext(BridgeContext);
  if (!bridge) throw new Error("useBridge needs a BridgeProvider");
  return bridge;
}

/** The topic's current value; null until it is there. */
export function useTopic<T extends keyof Topics>(topic: T): Topics[T] | null {
  const bridge = useBridge();
  const [value, setValue] = useState<Topics[T] | null>(null);
  useEffect(() => {
    // Anything sent since is newer than the answer to `get`.
    let sent = false;
    const unsubscribe = bridge.subscribe(topic, (next) => {
      sent = true;
      setValue(next);
    });
    bridge.get(topic).then(
      (first) => sent || setValue(first),
      (error) => console.error(`could not load ${topic}`, error),
    );
    return unsubscribe;
  }, [bridge, topic]);
  return value;
}
