import type { Machine } from "../../types";
import { useOpenInT3Code } from "../machine-actions";
import type { DetailsPanel } from "../slots";

function LastThread({ machine }: { machine: Machine }) {
  const { running, open } = useOpenInT3Code(machine);
  const { localPort, paired, latestThread } = machine;
  if (localPort === null || !paired || !latestThread) return null;
  return (
    <button
      type="button"
      className="link last-thread"
      aria-label="Open last thread in T3 Code"
      title="Open last thread in T3 Code"
      aria-disabled={running}
      onClick={() => open(latestThread)}
    >
      Last thread
    </button>
  );
}

const lastThread: DetailsPanel = { order: 30, zone: "actions", Component: LastThread };

export default lastThread;
