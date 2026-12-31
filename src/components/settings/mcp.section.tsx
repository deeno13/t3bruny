import { type FormEvent, useEffect, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { McpClient, McpStatus } from "../../types";
import type { SettingsSection } from "../slots";

const CLIENTS: Record<McpClient, string> = {
  claudeCode: "Claude Code",
  codex: "Codex",
  antigravity: "Antigravity",
};

function Mcp() {
  const bridge = useBridge();
  const [status, setStatus] = useState<McpStatus | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = (answer: Promise<McpStatus>) => {
    setError(null);
    answer.then(setStatus, (reason) => setError(String(reason)));
  };
  useEffect(() => load(bridge.getMcpStatus()), [bridge]);

  if (!status) return error && <p role="alert">{error}</p>;

  const savePort = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const port = Number(new FormData(event.currentTarget).get("port"));
    // The same port again is a retry, after what had it let go.
    if (port !== status.port || status.error) load(bridge.setMcpPort(port));
  };

  return (
    <div className="panel mcp">
      <div className="panel-header">
        <h2>MCP server</h2>
        <code>{status.endpoint}</code>
      </div>
      {status.error && <p role="alert">{status.error}</p>}

      <form className="setting-row" key={status.port} onSubmit={savePort}>
        <label htmlFor="mcp-port">Port</label>
        <input
          id="mcp-port"
          name="port"
          type="number"
          min="1024"
          max="65535"
          required
          defaultValue={status.port}
          // An invalid one would take the focus back.
          onBlur={({ currentTarget }) => currentTarget.validity.valid && currentTarget.form?.requestSubmit()}
        />
      </form>

      {status.clients.map(({ client, registered, error }) => (
        <div key={client}>
          <div className="setting-row">
            {CLIENTS[client]}
            <button
              type="button"
              disabled={registered}
              aria-label={`${registered ? "Registered with" : "Register with"} ${CLIENTS[client]}`}
              onClick={() => load(bridge.registerMcpClient(client))}
            >
              {registered ? "Registered" : "Register"}
            </button>
          </div>
          {error && <p role="alert">{error}</p>}
        </div>
      ))}

      {/* A retry that fails the same way is already shown above. */}
      {error && error !== status.error && <p role="alert">{error}</p>}
    </div>
  );
}

const mcp: SettingsSection = { order: 20, Component: Mcp };

export default mcp;
