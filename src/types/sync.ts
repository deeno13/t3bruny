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
  output: string;
}
