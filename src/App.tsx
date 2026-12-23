import { useState } from "react";
import { useTopic } from "./api/bridge";
import { DetailsView } from "./components/DetailsView";
import { FleetView } from "./components/FleetView";
import { OnboardingView } from "./components/OnboardingView";
import { SettingsView } from "./components/SettingsView";

type Route = { view: "fleet" } | { view: "settings" } | { view: "details"; id: string };

export function App() {
  const setup = useTopic("setup");
  const fleet = useTopic("fleet");
  const [route, setRoute] = useState<Route>({ view: "fleet" });
  const back = () => setRoute({ view: "fleet" });

  if (!setup) return null;
  if (!setup.cliInstalled || setup.auth !== "signedIn") return <OnboardingView setup={setup} />;
  if (route.view === "settings") return <SettingsView onBack={back} />;
  if (route.view === "details") {
    const machine = fleet?.machines.find((m) => m.id === route.id);
    // Back to the fleet when the Machine is gone.
    if (machine) return <DetailsView machine={machine} onBack={back} />;
  }
  return (
    <FleetView
      fleet={fleet}
      onOpen={(machine) => setRoute({ view: "details", id: machine.id })}
      onSettings={() => setRoute({ view: "settings" })}
    />
  );
}
