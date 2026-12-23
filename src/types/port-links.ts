export interface PortLink {
  id: string | null;
  vmName: string;
  port: number;
  url: string;
  public: boolean;
  subdomain: string | null;
  visits: number | null;
  createdAt: string | null;
}
