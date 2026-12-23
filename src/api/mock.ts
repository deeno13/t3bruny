import type { Machine } from "../types";
import type { Bridge, Topics } from "./bridge";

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
  settings: { launchAtLogin: false },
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
    updateSettings: async (settings) => send("settings", settings),
    openUrl: async () => {},
  };
}
