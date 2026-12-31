import { useEffect, useState } from "react";
import { useBridge, useTopic } from "./api/bridge";
import { DetailsView } from "./components/DetailsView";
import { FleetView } from "./components/FleetView";
import { NewMachineView } from "./components/NewMachineView";
import { OnboardingView } from "./components/OnboardingView";
import { SettingsView } from "./components/SettingsView";
import type { NewMachine } from "./types";

type Route = { view: "fleet" } | { view: "settings" } | { view: "new" } | { view: "details"; id: string };

const isTextField = (target: EventTarget | null): target is HTMLElement =>
  target instanceof HTMLTextAreaElement || (target instanceof HTMLInputElement && target.type !== "checkbox");

export function App() {
  const bridge = useBridge();
  const setup = useTopic("setup");
  const fleet = useTopic("fleet");
  const [route, setRoute] = useState<Route>({ view: "fleet" });
  /** The view the fleet was last returned to from, so the focus goes back to what opened it. */
  const [left, setLeft] = useState<Route | null>(null);
  const [openRows, setOpenRows] = useState<ReadonlySet<string>>(new Set());

  // These go on while another view is shown, which would lose how they ended.
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [pausingAll, setPausingAll] = useState(false);
  const [pauseProblems, setPauseProblems] = useState<string[]>([]);

  const back = () => {
    // It was shown there.
    if (route.view === "new") setCreateError(null);
    setLeft(route);
    setRoute({ view: "fleet" });
  };
  const create = async (machine: NewMachine) => {
    setCreateError(null);
    setCreating(true);
    try {
      const { id } = await bridge.createMachine(machine);
      setRoute((now) => (now.view === "new" ? { view: "details", id } : now));
    } catch (reason) {
      setCreateError(String(reason));
    } finally {
      setCreating(false);
    }
  };
  const toggleRow = (id: string, open: boolean) =>
    setOpenRows((rows) => new Set(open ? [...rows, id] : [...rows].filter((row) => row !== id)));

  const onboarding = Boolean(setup && (!setup.cliInstalled || setup.auth !== "signedIn"));
  const activeMachine = route.view === "details" ? fleet?.machines.find((m) => m.id === route.id) : undefined;
  const pageTitle = !setup
    ? "t3bruny"
    : onboarding
      ? "Set up Bruny | t3bruny"
      : route.view === "settings"
        ? "Settings | t3bruny"
        : route.view === "new"
          ? "New Machine | t3bruny"
          : activeMachine
            ? `${activeMachine.name} | t3bruny`
            : "Machines | t3bruny";

  useEffect(() => {
    document.title = pageTitle;
  }, [pageTitle]);

  useEffect(() => {
    if (onboarding || route.view === "fleet") return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (document.querySelector("dialog[open]")) return;
      // Leaving the field first saves what is saved on leaving it. A second Escape goes back.
      if (isTextField(event.target)) return event.target.blur();
      back();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onboarding, route]);

  if (!setup) return null;
  if (onboarding) return <OnboardingView setup={setup} />;
  if (route.view === "settings") return <SettingsView onBack={back} />;
  if (route.view === "new") {
    return <NewMachineView creating={creating} error={createError} onCreate={create} onBack={back} />;
  }
  if (activeMachine) {
    return <DetailsView machine={activeMachine} onBack={back} openRows={openRows} onToggleRow={toggleRow} />;
  }
  return (
    <FleetView
      fleet={fleet}
      left={left?.view === "details" ? left.id : (left?.view ?? null)}
      createError={createError}
      onDismissCreateError={() => setCreateError(null)}
      pausingAll={pausingAll}
      onPausingAll={setPausingAll}
      pauseProblems={pauseProblems}
      onPauseProblems={setPauseProblems}
      onOpen={(machine) => setRoute({ view: "details", id: machine.id })}
      onNew={() => {
        setCreateError(null);
        setRoute({ view: "new" });
      }}
      onSettings={() => setRoute({ view: "settings" })}
    />
  );
}
