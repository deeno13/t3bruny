import { act, render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import { BridgeProvider } from "../../api/bridge";
import { createMockBridge } from "../../api/mock";
import type { IdlePolicy } from "../../types";
import section from "./idle-policy.section";

test("says on Trial that notifications are off", async () => {
  const policy: IdlePolicy = {
    planOverride: "auto",
    detectedPlan: null,
    effectivePlan: "trial",
    idlePauseMinutes: {},
    stayAwake: {},
    notificationsRefused: false,
  };
  const bridge = createMockBridge({ idlePolicy: policy });
  render(
    <BridgeProvider value={bridge}>
      <section.Component />
    </BridgeProvider>,
  );
  await screen.findByLabelText("Idle Nudge after");
  const note = () => screen.queryByText(/^Notifications are off/);
  expect(note()).toBeNull();

  act(() => bridge.send("idlePolicy", { ...policy, notificationsRefused: true }));
  expect(note()).toBeTruthy();

  act(() => bridge.send("idlePolicy", { ...policy, effectivePlan: "workAndCompany", notificationsRefused: true }));
  expect(note()).toBeNull();
});
