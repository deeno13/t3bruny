import type { ComponentType, ReactNode } from "react";
import type { Machine } from "../types";

/**
 * A feature adds a panel to Machine Details with a file `details/<name>.panel.tsx`, and a section
 * to Settings with `settings/<name>.section.tsx`, that has a slot as its default export. The files
 * are found by name, so features never edit the views or each other's files.
 */
export interface Slot<Props = object> {
  /** Lowest first. No two panels, and no two sections, share one. */
  order: number;
  Component: ComponentType<Props>;
}

export type SettingsSection = Slot;

type OfMachine = { machine: Machine };

export interface RowState {
  /** Leaves the row out, such as T3 Connect on a Plain VM. */
  hidden?: boolean;
  /** Shown at the right of the row, so only what is known without asking for it. */
  value?: string;
  /** Shows `value` as a failure. */
  failed?: boolean;
}

/**
 * Where a panel goes in Machine Details, from the top:
 * - `actions`: only buttons, always visible.
 * - `live`: what changes while the Machine runs.
 * - `row`: everything else, closed under its `title`. `Component` is mounted when the row is first
 *   opened, so that is when it may ask Bruny, and stays mounted when it is closed again.
 */
type Zone = { zone: "actions" | "live" } | { zone: "row"; title: string; useRow?: (machine: Machine) => RowState };

export type DetailsPanel = Slot<OfMachine> &
  Zone & {
    /** Shown under the actions, for what must not hide in a closed row; null when there is nothing. */
    Attention?: ComponentType<OfMachine>;
    /** Around the whole view, for state that the parts above share. */
    Provider?: ComponentType<OfMachine & { children: ReactNode }>;
  };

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
