export interface LocalProject {
  projectName: string;
  remoteUrl: string;
  branch: string;
  pushed: boolean;
  unpushedCommits: number;
  destinationPath: string;
  envFiles: string[];
}

export interface AddProjectResult {
  projectId: string;
  projectName: string;
  remoteUrl: string;
  branch: string;
  unpushedCommits: number;
  cwd: string;
  envFilesWritten: string[];
  envLinesScrubbed: number;
  failedEnvFiles: string[];
}
