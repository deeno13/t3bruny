export interface PushResult {
  vmName: string;
  remotePath: string;
  fileCount: number;
  excludedCount: number;
  skippedSymlinks: number;
  output: string;
}

export interface PullResult {
  vmName: string;
  remotePath: string;
  localPath: string;
  fileCount: number;
  /** Without those that `bruny pull` itself left out, which it does not tell. */
  excludedCount: number;
  skippedSymlinks: number;
  output: string;
}

/** How the latest pull from a Machine goes. */
export type PullState =
  | { kind: "running" }
  /** Past the point where it can be cancelled. */
  | { kind: "writing" }
  | ({ kind: "pulled" } & PullResult)
  /** Local files would be replaced: ask, then answer with `confirmPull` or `cancelPull`. */
  | {
      kind: "needsConfirmation";
      pullId: string;
      replacedCount: number;
      /** The first few of them. */
      replaced: string[];
    }
  | { kind: "failed"; error: string };
