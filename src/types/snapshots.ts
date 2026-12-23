export interface Snapshot {
  id: string;
  name: string;
  description: string;
  kind: string;
  status: string;
  region: string;
  plan: string;
  image: string;
  sourceVmId: string | null;
  sourceVmName: string;
  /** Whether a fork resumes its memory rather than booting from its disk. */
  instant: boolean;
  createdAt: string;
  readyAt: string | null;
  expiresAt: string | null;
  /** How many machines were made from it. */
  machines: number;
}

export interface ForkOptions {
  /** Bruny picks one for null; several are numbered after it. */
  newName: string | null;
  count: number;
  enableT3Code: boolean;
}
