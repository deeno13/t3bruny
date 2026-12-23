import type { Machine } from "../types";
import { Header } from "./Header";
import { PowerBadge } from "./PowerBadge";
import { detailsPanels } from "./slots";

export function DetailsView({ machine, onBack }: { machine: Machine; onBack: () => void }) {
  return (
    <>
      <Header title={machine.name} onBack={onBack}>
        <PowerBadge machine={machine} />
      </Header>
      <main>
        {detailsPanels.map(({ id, Component }) => (
          <section key={id}>
            <Component machine={machine} />
          </section>
        ))}
      </main>
    </>
  );
}
