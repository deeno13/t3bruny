/** A running Machine that has been idle, waiting for the user's answer. */
export interface IdleNudge {
  vmId: string;
  vmName: string;
  idleMinutes: number;
}
