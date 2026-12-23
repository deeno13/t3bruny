import type { ComponentType } from "react";
import type { Machine } from "../types";

/**
 * A feature adds a panel to Machine Details with a file `details/<name>.panel.tsx`, and a section
 * to Settings with `settings/<name>.section.tsx`, that has a slot as its default export. The files
 * are found by name, so features never edit the views or each other's files.
 */
export interface Slot<Props = object> {
  /** Lowest first. */
  order: number;
  Component: ComponentType<Props>;
}

export type DetailsPanel = Slot<{ machine: Machine }>;
export type SettingsSection = Slot;

export type Entry<S> = S & { id: string };

export function collect<S extends { order: number }>(modules: Record<string, S>): Entry<S>[] {
  return Object.entries(modules)
    .map(([id, slot]) => ({ ...slot, id }))
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
}

export const detailsPanels = collect(
  import.meta.glob<DetailsPanel>("./details/*.panel.tsx", { eager: true, import: "default" }),
);

export const settingsSections = collect(
  import.meta.glob<SettingsSection>("./settings/*.section.tsx", { eager: true, import: "default" }),
);
