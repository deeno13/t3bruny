import { BILLING_URL } from "../format";
import type { ActivityItem, Machine, PortLink, Settings } from "../types";
import type { Bridge, Topics } from "./bridge";

export const DEFAULT_SETTINGS: Settings = {
  launchAtLogin: false,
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

const TOPICS: Topics = {
  setup: { cliInstalled: true, auth: "signedIn", authSource: "cliConfig" },
  fleet: {
    machines: [
      mockMachine({ name: "worker-02" }),
      mockMachine({ name: "calm-otter", powerState: "running", status: "running", localPort: 42700 }),
      mockMachine({ name: "worker-01", powerState: "waking" }),
      mockMachine({ name: "brave-heron", localPort: 42701 }),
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
};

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
  const pause = (id: string) => change(id, { powerState: "paused", status: "stopped" });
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
          show: showQuotaGauge,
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
    deleteMachine: async (id) => setMachines(topics.fleet.machines.filter((m) => m.id !== id)),
    watchVmMetrics: async (vmId) => (vmId && topics.telemetry?.vmId === vmId ? topics.telemetry : null),
    getActivity: async (vmId, limit = 30) =>
      DEFAULT_ACTIVITY.filter((item) => !vmId || item.targetId === vmId).slice(0, limit),
  };
}
