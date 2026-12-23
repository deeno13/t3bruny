export type Ide = "cursor" | "vscode";

export type PreferredTerminal = "auto" | "ghostty" | "iTerm2" | "terminalApp";

export interface DetectedLaunchers {
  terminals: Exclude<PreferredTerminal, "auto">[];
  resolvedTerminal: Exclude<PreferredTerminal, "auto"> | null;
  cursor: boolean;
  vscode: boolean;
}

export interface SshConfigConsentRequiredError {
  code: "sshConfigConsentRequired";
  ide: Ide;
  vmName: string;
  message: string;
}

export function isSshConfigConsentRequired(error: unknown): error is SshConfigConsentRequiredError {
  return (
    typeof error === "object" &&
    error !== null &&
    (error as { code?: unknown }).code === "sshConfigConsentRequired"
  );
}

export function launcherErrorMessage(error: unknown): string {
  if (typeof error === "object" && error !== null && typeof (error as { message?: unknown }).message === "string") {
    return (error as { message: string }).message;
  }
  return String(error);
}

export function terminalLabel(terminal: PreferredTerminal): string {
  switch (terminal) {
    case "auto":
      return "Auto";
    case "ghostty":
      return "Ghostty";
    case "iTerm2":
      return "iTerm2";
    case "terminalApp":
      return "Terminal.app";
  }
}

export function ideLabel(ide: Ide): string {
  return ide === "cursor" ? "Cursor" : "VS Code";
}
