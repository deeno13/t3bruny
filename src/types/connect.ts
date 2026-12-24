export type AgentProvider = "claude" | "codex";

export type AgentLoginSource = "unknown" | "dashboard" | "cli" | "none";

export interface AgentLoginStatus {
  provider: AgentProvider;
  source: AgentLoginSource;
  /** True only when checked while running and no dashboard or CLI login was detected. */
  needsSignIn: boolean;
}

export type LoginKind = "t3Connect" | "claude" | "codex";

export type LoginStep = "waking" | "starting" | "browser" | "finishing";

export interface LoginView {
  kind: LoginKind;
  step: LoginStep;
  approvalUrl: string | null;
}

export interface ConnectStatus {
  vmId: string;
  connectEnabled: boolean;
  /** Why other devices cannot reach the Machine although T3 Connect is on. */
  problem: string | null;
  agents: AgentLoginStatus[];
  login: LoginView | null;
}
