export type McpClient = "claudeCode" | "codex" | "antigravity";

export interface McpStatus {
  port: number;
  endpoint: string;
  /** Why the server is not listening. */
  error: string | null;
  clients: { client: McpClient; registered: boolean; error: string | null }[];
}
