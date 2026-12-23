export interface Catalog {
  regions: { id: string; name: string; available: boolean }[];
  plans: Plan[];
  images: { id: string; name: string }[];
}

export interface Plan {
  id: string;
  name: string;
  vcpus: number | null;
  memoryMb: number;
  diskGb: number;
  available: boolean;
}

export type StarterPackage = "default" | "laravel" | "typescript" | "java" | "motion" | "marketing";

export interface NewMachine {
  /** Bruny picks one for null. */
  name: string | null;
  region: string;
  plan: string;
  image: string;
  /** Null is the one chosen in Bruny's dashboard. */
  starter: StarterPackage | null;
  enableT3Code: boolean;
}

export type ProvisioningStep = "starting" | "connecting" | "installing" | "finishing";

export interface Provisioning {
  /** The version of T3 Code Desktop on this computer; null if it is not there. */
  desktopVersion: string | null;
  /** Machines being set up, and those where that failed, with an `error`. */
  machines: { vmId: string; step: ProvisioningStep; error: string | null }[];
}
