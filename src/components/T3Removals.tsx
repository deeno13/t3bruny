import { useBridge } from "../api/bridge";

/** T3 Code keeps its entry of a deleted Machine until the user removes it there. */
export function T3Removals({ names }: { names: string[] }) {
  const bridge = useBridge();
  return names.map((name) => (
    <div key={name} className="t3-removal" role="group" aria-label={`Remove ${name} from T3 Code`}>
      <p>
        Remove {name} in T3 Code under <em>Settings → Environments</em>.
      </p>
      <button type="button" onClick={() => void bridge.dismissT3Removal(name)}>
        Dismiss
      </button>
    </div>
  ));
}
