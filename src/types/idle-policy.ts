export type PlanTier = "trial" | "workAndCompany";
export type PlanTierOverride = "auto" | PlanTier;

export interface StayAwake {
  vmId: string;
  until: string;
  mode: { kind: "trialSuppress" } | { kind: "workOverride"; previousIdlePauseMinutes: number | null };
}

export interface IdlePolicy {
  planOverride: PlanTierOverride;
  /** What Bruny says of the account; null is unknown. */
  detectedPlan: PlanTier | null;
  /** What t3bruny acts on: unknown is Trial. */
  effectivePlan: PlanTier;
  /** Each machine's own idle time by VM id: null is the account's default, 0 is never. */
  idlePauseMinutes: Record<string, number | null>;
  stayAwake: Record<string, StayAwake>;
  /** Idle Nudges reach the popover only. */
  notificationsRefused: boolean;
}
