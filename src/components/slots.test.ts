import { expect, it } from "vitest";
import { collect, detailsPanels, settingsSections } from "./slots";

it("orders slots by their order, then by file", () => {
  const slot = (order: number) => ({ order });
  const ids = collect({ "b.tsx": slot(1), "c.tsx": slot(0), "a.tsx": slot(1) }).map((s) => s.id);
  expect(ids).toEqual(["c.tsx", "a.tsx", "b.tsx"]);
});

it("finds the slot files", () => {
  expect(detailsPanels.map((s) => s.id)).toContain("./details/overview.panel.tsx");
  expect(detailsPanels.map((s) => s.id)).toContain("./details/adopt.panel.tsx");
  expect(detailsPanels.map((s) => s.id)).toContain("./details/launchers.panel.tsx");
  expect(detailsPanels.map((s) => s.id)).toContain("./details/telemetry.panel.tsx");
  expect(detailsPanels.map((s) => s.id)).toContain("./details/activity.panel.tsx");
  expect(settingsSections.map((s) => s.id)).toContain("./settings/general.section.tsx");
  expect(settingsSections.map((s) => s.id)).toContain("./settings/launchers.section.tsx");
  expect(settingsSections.map((s) => s.id)).toContain("./settings/billing.section.tsx");
});
