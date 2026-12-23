import { useBridge } from "../api/bridge";

export function CleanupWarnings({ names }: { names: string[] }) {
  const bridge = useBridge();
  return names.map((name) => (
    <p key={name} role="alert">
      {name} is still listed by Bruny 15 minutes after deletion.{" "}
      <button type="button" className="link" onClick={() => void bridge.openUrl("https://app.bruny.dev/")}>
        Delete it in the dashboard
      </button>
    </p>
  ));
}
