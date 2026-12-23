import { useEffect, useState } from "react";
import { useTopic } from "./api/bridge";
import { DetailsView } from "./components/DetailsView";
import { FleetView } from "./components/FleetView";
import { NewMachineView } from "./components/NewMachineView";
import { OnboardingView } from "./components/OnboardingView";
import { SettingsView } from "./components/SettingsView";

type Route = { view: "fleet" } | { view: "settings" } | { view: "new" } | { view: "details"; id: string };

export function App() {
  const setup = useTopic("setup");
  const fleet = useTopic("fleet");
  const [route, setRoute] = useState<Route>({ view: "fleet" });
  const open = (id: string) => setRoute({ view: "details", id });
  const back = () => setRoute({ view: "fleet" });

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
      setRoute({ view: "fleet" });
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onboarding, route.view]);

  if (!setup) return null;
  if (onboarding) return <OnboardingView setup={setup} />;
  if (route.view === "settings") return <SettingsView onBack={back} />;
  if (route.view === "new") return <NewMachineView onBack={back} onCreated={open} />;
  if (activeMachine) return <DetailsView machine={activeMachine} onBack={back} />;
  return (
    <FleetView
      fleet={fleet}
      onOpen={(machine) => open(machine.id)}
      onNew={() => setRoute({ view: "new" })}
      onSettings={() => setRoute({ view: "settings" })}
    />
  );
}
