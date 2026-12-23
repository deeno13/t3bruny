import { useState } from "react";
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

  if (!setup) return null;
  if (!setup.cliInstalled || setup.auth !== "signedIn") return <OnboardingView setup={setup} />;
  if (route.view === "settings") return <SettingsView onBack={back} />;
  if (route.view === "new") return <NewMachineView onBack={back} onCreated={open} />;
  if (route.view === "details") {
    const machine = fleet?.machines.find((m) => m.id === route.id);
    // Back to the fleet when the Machine is gone.
    if (machine) return <DetailsView machine={machine} onBack={back} />;
  }
  return (
    <FleetView
      fleet={fleet}
      onOpen={(machine) => open(machine.id)}
      onNew={() => setRoute({ view: "new" })}
      onSettings={() => setRoute({ view: "settings" })}
    />
  );
}
