import { BILLING_URL } from "../format";
import type {
  ActivityItem,
  Catalog,
  ConnectStatus,
  Machine,
  McpStatus,
  PortLink,
  PullState,
  Settings,
  Snapshot,
  StayAwake,
} from "../types";
import type { Bridge, Topics } from "./bridge";

export const DEFAULT_SETTINGS: Settings = {
  launchAtLogin: false,
  planTier: "auto",
  idleNudgeMinutes: 15,
  idleTeardownMinutes: 3,
  billing: {
    hourlyRatesUsd: {
      "tiny-2g": 0.018,
      "small-4g": 0.033,
      "medium-8g": 0.072,
      "large-16g": 0.168,
    },
    fallbackHourlyRateUsd: 0.072,
    currency: "USD",
    usdToMyr: 4.45,
    showQuotaGauge: true,
    maxVms: 3,
    maxRunningRamGb: 16,
  },
  launchers: {
    preferredTerminal: "auto",
    sshConfigConsentGranted: false,
  },
  mcpPort: 42699,
  workerPool: {
    enabled: false,
    lockHost: "",
    workers: ["worker-01", "worker-02"],
    goldenSnapshot: "dev-golden",
    maxVms: 3,
    leaseTtlSecs: 7200,
  },
};

export function mockMachine(machine: Partial<Machine> & { name: string }): Machine {
  return {
    id: `vm-${machine.name}`,
    region: "kul1",
    plan: "medium-8g",
    image: "debian-13-desktop",
    powerState: "paused",
    status: "stopped",
    locked: false,
    createdAt: "2026-12-23T08:00:00Z",
    localPort: null,
    t3ServerVersion: null,
    paired: false,
    cacheStale: false,
    latestThread: null,
    undelivered: [],
    ...machine,
  };
}

const DEFAULT_ACTIVITY: ActivityItem[] = [
  {
    id: "ev-1",
    action: "vm.start.succeeded",
    summary: "vm.start.succeeded · calm-otter",
    actorType: "user",
    targetType: "vm",
    targetId: "vm-calm-otter",
    createdAt: "2026-12-23T08:00:00Z",
  },
];

const DEFAULT_SNAPSHOTS: Snapshot[] = [
  {
    id: "snap-golden",
    name: "dev-golden",
    description: "",
    kind: "manual",
    status: "ready",
    region: "kul1",
    plan: "medium-8g",
    image: "debian-13-desktop",
    sourceVmId: "vm-calm-otter",
    sourceVmName: "calm-otter",
    instant: true,
    createdAt: "2026-12-23T08:00:00Z",
    readyAt: "2026-12-23T08:00:10Z",
    expiresAt: null,
    machines: 1,
  },
];

const CATALOG: Catalog = {
  regions: [
    { id: "kul1", name: "Kuala Lumpur 1", available: true },
    { id: "sgp1", name: "Singapore 1", available: false },
  ],
  plans: [
    { id: "medium", name: "Medium", vcpus: null, memoryMb: 12288, diskGb: 120, available: false },
    { id: "default-4g", name: "Small", vcpus: 2, memoryMb: 4096, diskGb: 40, available: true },
    { id: "medium-8g", name: "Medium", vcpus: 4, memoryMb: 8192, diskGb: 60, available: true },
  ],
  images: [{ id: "debian-13-desktop", name: "Debian 13 desktop (XFCE)" }],
};

const TOPICS: Topics = {
  setup: { cliInstalled: true, auth: "signedIn", authSource: "cliConfig" },
  fleet: {
    machines: [
      mockMachine({ name: "worker-02" }),
      mockMachine({ name: "calm-otter", powerState: "running", status: "running", localPort: 42700, t3ServerVersion: "0.1.17", paired: true, latestThread: "thread-1" }),
      mockMachine({ name: "worker-01", powerState: "waking" }),
      mockMachine({
        name: "brave-heron",
        localPort: 42701,
        paired: true,
        cacheStale: true,
        latestThread: "thread-2",
        undelivered: [
          {
            id: "message-1",
            text: "Fix the flaky login test, then run the whole suite and open a pull request.",
            reason: "Thread thread-1 is archived.",
          },
          { id: "message-2", text: "Bump the Node version in CI.", reason: null },
        ],
      }),
    ],
    refreshedAt: "2026-12-23T08:00:00Z",
    error: null,
  },
  settings: DEFAULT_SETTINGS,
  billing: {
    estimate: {
      todayUsd: 0.14,
      monthUsd: 1.26,
      today: 0.14,
      month: 1.26,
      currency: "USD",
      usdToMyr: 4.45,
      runningHoursToday: 2,
      runningHoursMonth: 17.5,
      since: null,
      billingUrl: BILLING_URL,
    },
    quota: {
      activeVms: 2,
      maxVms: 3,
      runningRamGb: 8,
      maxRunningRamGb: 16,
      show: true,
    },
  },
  telemetry: null,
  connect: null,
  provisioning: { desktopVersion: "0.1.17", machines: [] },
  idlePolicy: {
    planOverride: "auto",
    detectedPlan: null,
    effectivePlan: "trial",
    idlePauseMinutes: {},
    stayAwake: {},
    notificationsRefused: false,
  },
  idleNudge: [],
  pulls: {},
};

const mcpStatus = (port: number): McpStatus => ({
  port,
  endpoint: `http://127.0.0.1:${port}/mcp`,
  error: null,
  clients: (["claudeCode", "codex", "antigravity"] as const).map((client) => ({
    client,
    registered: false,
    error: null,
  })),
});

export interface MockBridge extends Bridge {
  /** Sends a topic's new value, as the backend would. */
  send<T extends keyof Topics>(topic: T, value: Topics[T]): void;
}

/** A backend in memory: the same start and the same answers every time. */
export function createMockBridge(start: Partial<Topics> = {}): MockBridge {
  const topics: Topics = { ...TOPICS, ...start };
  const listeners = new Map<keyof Topics, Set<(value: never) => void>>();
  const send: MockBridge["send"] = (topic, value) => {
    topics[topic] = value;
    for (const listener of listeners.get(topic) ?? []) listener(value as never);
  };
  const setSetup = (change: Partial<Topics["setup"]>) => {
    send("setup", { ...topics.setup, ...change });
    return topics.setup;
  };
  const setMachines = (machines: Machine[]) => send("fleet", { ...topics.fleet, machines });
  const change = (id: string, to: Partial<Machine>) =>
    setMachines(topics.fleet.machines.map((m) => (m.id === id ? { ...m, ...to } : m)));
  const named = (id: string) => topics.fleet.machines.find((m) => m.id === id)?.name ?? id;
  const setIdlePolicy = (to: Partial<Topics["idlePolicy"]>) => send("idlePolicy", { ...topics.idlePolicy, ...to });
  const pause = (id: string) => change(id, { powerState: "paused", status: "stopped" });
  const answerNudge = (id: string) => send("idleNudge", topics.idleNudge.filter((n) => n.vmId !== id));
  let pulled: PullState | null = null;
  const setPull = (vmId: string, pull: PullState | null) => {
    const { [vmId]: _, ...others } = topics.pulls;
    send("pulls", pull ? { ...others, [vmId]: pull } : others);
  };
  const connectByVm = new Map<string, ConnectStatus>();
  const getConnect = (vmId: string): ConnectStatus => {
    const existing = connectByVm.get(vmId);
    if (existing) return existing;
    const initial: ConnectStatus = {
      vmId,
      connectEnabled: false,
      problem: null,
      agents: [
        { provider: "claude", source: "unknown", needsSignIn: false },
        { provider: "codex", source: "unknown", needsSignIn: false },
      ],
      login: null,
    };
    connectByVm.set(vmId, initial);
    return initial;
  };
  let mcp = mcpStatus(topics.settings.mcpPort);
  return {
    send,
    get: async (topic) => topics[topic],
    subscribe(topic, listener) {
      const set = listeners.get(topic) ?? new Set();
      listeners.set(topic, set.add(listener));
      return () => void set.delete(listener);
    },
    recheckSetup: async () => topics.setup,
    installCli: async () => setSetup({ cliInstalled: true }),
    signIn: async () => setSetup({ auth: "signedIn", authSource: "cliConfig" }),
    refreshFleet: async () => {},
    updateSettings: async (settings) => {
      send("settings", settings);
      const { planTier } = settings;
      const effectivePlan = planTier === "auto" ? (topics.idlePolicy.detectedPlan ?? "trial") : planTier;
      setIdlePolicy({ planOverride: planTier, effectivePlan });
      const { currency, usdToMyr, showQuotaGauge, maxVms, maxRunningRamGb } = settings.billing;
      const factor = currency === "MYR" ? usdToMyr : 1;
      send("billing", {
        estimate: {
          ...topics.billing.estimate,
          currency,
          usdToMyr,
          today: topics.billing.estimate.todayUsd * factor,
          month: topics.billing.estimate.monthUsd * factor,
        },
        quota: {
          ...topics.billing.quota,
          show: showQuotaGauge && effectivePlan === "trial",
          maxVms,
          maxRunningRamGb,
        },
      });
    },
    openUrl: async () => {},
    listPortLinks: async () => [],
    createPortLink: async (vmName, port): Promise<PortLink> => ({
      id: `${vmName}-${port}`,
      vmName,
      port,
      url: `https://${vmName}-${port}.bruny.link?_token=mock`,
      public: false,
      subdomain: `${vmName}-${port}`,
      visits: 0,
      createdAt: "2026-12-23T08:00:00Z",
    }),
    deletePortLink: async () => {},
    setPortLinkPublic: async (vmName, portOrId, isPublic, confirmed): Promise<PortLink> => {
      if (isPublic && !confirmed) {
        throw new Error("explicit confirmation is required before making a Port Link public");
      }
      const port = Number.parseInt(portOrId, 10) || 3000;
      return {
        id: `${vmName}-${port}`,
        vmName,
        port,
        url: isPublic
          ? `https://${vmName}-${port}.bruny.link`
          : `https://${vmName}-${port}.bruny.link?_token=mock`,
        public: isPublic,
        subdomain: `${vmName}-${port}`,
        visits: 0,
        createdAt: "2026-12-23T08:00:00Z",
      };
    },
    renamePortLink: async (vmName, portOrId, subdomain): Promise<PortLink> => {
      const port = Number.parseInt(portOrId, 10) || 3000;
      return {
        id: `${vmName}-${port}`,
        vmName,
        port,
        url: `https://${subdomain}.bruny.link?_token=mock`,
        public: false,
        subdomain,
        visits: 0,
        createdAt: "2026-12-23T08:00:00Z",
      };
    },
    listSnapshots: async () => DEFAULT_SNAPSHOTS,
    createSnapshot: async (vmId, name, description) => ({
      id: "snap-new",
      name: name ?? `${named(vmId)}-snapshot`,
      description: description ?? "",
      kind: "manual",
      status: "ready",
      region: "kul1",
      plan: "medium-8g",
      image: "debian-13-desktop",
      sourceVmId: vmId,
      sourceVmName: named(vmId),
      instant: true,
      createdAt: "2026-12-23T08:00:00Z",
      readyAt: "2026-12-23T08:00:00Z",
      expiresAt: null,
      machines: 0,
    }),
    forkFromMachine: async (_vmId, { newName }) => [{ id: "vm-fork", name: newName ?? "swift-ibis" }],
    forkFromSnapshot: async (_snapshot, { newName }) => [{ id: "vm-fork", name: newName ?? "swift-ibis" }],
    restoreSnapshot: async (_vmId, _snapshot, confirmed) => {
      if (!confirmed) throw new Error("Restoring a Snapshot needs confirmation");
    },
    wakeMachine: async (id) => change(id, { powerState: "running", status: "running" }),
    pauseMachine: async (id) => {
      pause(id);
      return { kind: "paused", vmName: named(id) };
    },
    pauseAll: async () => {
      const awake = topics.fleet.machines.filter((m) => m.powerState === "running" || m.powerState === "waking");
      for (const machine of awake) pause(machine.id);
      return { paused: awake.map((m) => m.name), skippedForeign: [], failed: [] };
    },
    foreignLeases: async () => [],
    setDeleteLock: async (id, locked) => change(id, { locked }),
    deleteMachine: async (id) => {
      const { machines, t3Removals = [] } = topics.fleet;
      const paired = machines.filter((m) => m.id === id && m.paired).map((m) => m.name);
      const left = machines.filter((m) => m.id !== id);
      send("fleet", { ...topics.fleet, machines: left, t3Removals: [...t3Removals, ...paired] });
    },
    getCatalog: async () => CATALOG,
    createMachine: async (machine) => {
      const name = machine.name ?? "swift-ibis";
      const { region, plan, image } = machine;
      const localPort = machine.enableT3Code ? 42702 : null;
      const created = mockMachine({ name, region, plan, image, localPort, powerState: "running", status: "running" });
      setMachines([...topics.fleet.machines, created]);
      return { id: created.id, name };
    },
    enableT3Code: async (id) => {
      const known = topics.fleet.machines.find((m) => m.id === id)?.localPort;
      change(id, { localPort: known ?? 42702, t3ServerVersion: topics.provisioning.desktopVersion });
    },
    openInT3Code: async (id) => change(id, { paired: true }),
    wakeAndRefresh: async (id) => change(id, { powerState: "running", status: "running", cacheStale: false }),
    dismissMessage: async (vmId, id) => {
      const undelivered = topics.fleet.machines.find((m) => m.id === vmId)?.undelivered ?? [];
      change(vmId, { undelivered: undelivered.filter((message) => message.id !== id) });
    },
    dismissT3Removal: async (name) =>
      send("fleet", { ...topics.fleet, t3Removals: topics.fleet.t3Removals?.filter((n) => n !== name) }),
    getConnectStatus: async (vmId) => getConnect(vmId),
    enableT3Connect: async (vmId) => {
      change(vmId, { powerState: "running", status: "running" });
      const next: ConnectStatus = { ...getConnect(vmId), connectEnabled: true, login: null };
      connectByVm.set(vmId, next);
      send("connect", next);
      return next;
    },
    disableT3Connect: async (vmId) => {
      const next: ConnectStatus = { ...getConnect(vmId), connectEnabled: false, login: null };
      connectByVm.set(vmId, next);
      send("connect", next);
      return next;
    },
    startAgentSignIn: async (vmId, provider) => {
      const current = getConnect(vmId);
      const next: ConnectStatus = {
        ...current,
        login: null,
        agents: current.agents.map((a) =>
          a.provider === provider ? { provider, source: "cli", needsSignIn: false } : a,
        ),
      };
      connectByVm.set(vmId, next);
      send("connect", next);
      return next;
    },
    openApprovalPage: async () => {},
    cancelSignIn: async (vmId) => {
      const next: ConnectStatus = { ...getConnect(vmId), login: null };
      connectByVm.set(vmId, next);
      send("connect", next);
    },
    inspectLocalProject: async (localPath) => {
      const name = localPath.split("/").filter(Boolean).pop() || "project";
      return {
        projectName: name,
        remoteUrl: `https://github.com/example/${name}.git`,
        branch: "main",
        pushed: true,
        unpushedCommits: 0,
        destinationPath: `~/work/${name}`,
        envFiles: [".env"],
      };
    },
    addProject: async (_vmId, localPath, includeEnvFiles) => {
      const name = localPath.split("/").filter(Boolean).pop() || "project";
      return {
        projectId: `proj-${name}`,
        projectName: name,
        remoteUrl: `https://github.com/example/${name}.git`,
        branch: "main",
        unpushedCommits: 0,
        cwd: `~/work/${name}`,
        envFilesWritten: includeEnvFiles ? [".env"] : [],
        envLinesScrubbed: includeEnvFiles ? 1 : 0,
        failedEnvFiles: [],
      };
    },
    pushFolder: async (vmId, _localPath, remotePath) => ({
      vmName: named(vmId),
      remotePath: remotePath?.trim() || "~/sync",
      fileCount: 3,
      excludedCount: 2,
      skippedSymlinks: 0,
      output: "",
    }),
    pullFolder: async (vmId, remotePath, localPath) => {
      pulled = {
        kind: "pulled",
        vmName: named(vmId),
        remotePath,
        localPath,
        fileCount: 9,
        excludedCount: 2,
        skippedSymlinks: 1,
        output: "",
      };
      setPull(vmId, {
        kind: "needsConfirmation",
        pullId: "pull-1",
        replacedCount: 7,
        replaced: ["README.md", "package.json", "src/app.ts", "src/index.css", "src/main.ts"],
      });
    },
    confirmPull: async (vmId) => setPull(vmId, pulled),
    cancelPull: async (vmId) => setPull(vmId, null),
    detectLaunchers: async () => ({
      terminals: ["ghostty", "iTerm2", "terminalApp"],
      resolvedTerminal:
        topics.settings.launchers.preferredTerminal === "auto"
          ? "ghostty"
          : topics.settings.launchers.preferredTerminal,
      cursor: true,
      vscode: true,
    }),
    launchBrunyDesktop: async (vmId) => {
      change(vmId, { powerState: "running", status: "running" });
      return `https://app.bruny.dev/machines/${encodeURIComponent(vmId)}/workspace`;
    },
    launchTerminal: async (vmId) => change(vmId, { powerState: "running", status: "running" }),
    launchIde: async (vmId, ide, grantSshConfigConsent) => {
      const { launchers } = topics.settings;
      if (!launchers.sshConfigConsentGranted && !grantSshConfigConsent) {
        const err = {
          code: "sshConfigConsentRequired" as const,
          ide,
          vmName: named(vmId),
          message: `consent required before running \`bruny ssh-config\` to update ~/.ssh/config for ${ide}`,
        };
        throw err;
      }
      if (!launchers.sshConfigConsentGranted && grantSshConfigConsent) {
        send("settings", {
          ...topics.settings,
          launchers: { ...launchers, sshConfigConsentGranted: true },
        });
      }
      change(vmId, { powerState: "running", status: "running" });
    },
    watchVmMetrics: async (vmId) => (vmId && topics.telemetry?.vmId === vmId ? topics.telemetry : null),
    setNativeIdlePause: async (vmId, minutes) =>
      setIdlePolicy({ idlePauseMinutes: { ...topics.idlePolicy.idlePauseMinutes, [vmId]: minutes } }),
    startStayAwake: async (vmId, minutes) => {
      const mode: StayAwake["mode"] =
        topics.idlePolicy.effectivePlan === "workAndCompany"
          ? { kind: "workOverride", previousIdlePauseMinutes: topics.idlePolicy.idlePauseMinutes[vmId] ?? null }
          : { kind: "trialSuppress" };
      const until = new Date(Date.now() + minutes * 60_000).toISOString();
      setIdlePolicy({ stayAwake: { ...topics.idlePolicy.stayAwake, [vmId]: { vmId, until, mode } } });
    },
    cancelStayAwake: async (vmId) => {
      const { [vmId]: _, ...stayAwake } = topics.idlePolicy.stayAwake;
      setIdlePolicy({ stayAwake });
    },
    nudgePauseMachine: async (vmId) => {
      pause(vmId);
      answerNudge(vmId);
    },
    nudgeSnoozeMachine: async (vmId) => answerNudge(vmId),
    getActivity: async (vmId, limit = 30) =>
      DEFAULT_ACTIVITY.filter((item) => !vmId || item.targetId === vmId).slice(0, limit),
    getMcpStatus: async () => mcp,
    registerMcpClient: async (client) => {
      const clients = mcp.clients.map((c) => (c.client === client ? { ...c, registered: true } : c));
      mcp = { ...mcp, clients };
      return mcp;
    },
    setMcpPort: async (port) => {
      // Registrations still name the old port.
      mcp = mcpStatus(port);
      send("settings", { ...topics.settings, mcpPort: port });
      return mcp;
    },
    poolStatus: async () => {
      const { enabled, workers } = topics.settings.workerPool;
      return {
        enabled,
        brunyPoolDetected: false,
        source: enabled ? "local" : null,
        usingFallback: false,
        fallbackReason: null,
        workers: enabled ? workers.map((name) => ({ name, configured: true, lease: null })) : [],
      };
    },
    poolAcquire: async (worker) => ({ kind: "acquired", worker: worker ?? "worker-01" }),
    poolBurstFork: async () => {
      const name = "burst-1224-020000";
      const created = mockMachine({ name, powerState: "running", status: "running" });
      setMachines([...topics.fleet.machines, created]);
      return { kind: "acquired", worker: name };
    },
    poolRelease: async (worker) => ({ kind: "released", worker }),
    poolForceUnlock: async (worker) => ({ kind: "released", worker }),
  };
}
