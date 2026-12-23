export interface LocalProject {
  projectName: string;
  remoteUrl: string;
  branch: string;
  pushed: boolean;
  destinationPath: string;
  envFiles: string[];
}

export interface AddProjectResult {
  projectId: string;
  projectName: string;
  remoteUrl: string;
  branch: string;
  cwd: string;
  envFilesWritten: string[];
  envLinesScrubbed: number;
  failedEnvFiles: string[];
}
