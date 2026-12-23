export interface Setup {
  cliInstalled: boolean;
  auth: "missing" | "rejected" | "signedIn";
  authSource: "environment" | "cliConfig" | null;
}
