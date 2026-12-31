import { type ReactNode, useEffect, useRef, useState } from "react";
import type { Machine } from "../types";
import { Header } from "./Header";
import { PowerBadge } from "./PowerBadge";
import { type DetailsPanel, detailsPanels, type Entry } from "./slots";

type RowPanel = Extract<Entry<DetailsPanel>, { zone: "row" }>;

const inZone = (zone: DetailsPanel["zone"]) => detailsPanels.filter((panel) => panel.zone === zone);
const actions = inZone("actions");
const live = inZone("live");
const rows = detailsPanels.filter((panel): panel is RowPanel => panel.zone === "row");

interface Props {
  machine: Machine;
  onBack: () => void;
  /** Ids of the rows that are open, for whichever Machine is shown. */
  openRows: ReadonlySet<string>;
  onToggleRow: (id: string, open: boolean) => void;
}

export function DetailsView({ machine, onBack, openRows, onToggleRow }: Props) {
  const view = (
    <>
      <Header title={machine.name} onBack={onBack}>
        <PowerBadge machine={machine} />
      </Header>
      <main>
        <div className="machine-actions">
          {actions.map(({ id, Component }) => (
            <Component key={id} machine={machine} />
          ))}
        </div>
        <div className="attention">
          {detailsPanels.map(({ id, Attention }) => Attention && <Attention key={id} machine={machine} />)}
        </div>
        <div className="live">
          {live.map(({ id, Component }) => (
            <Component key={id} machine={machine} />
          ))}
        </div>
        <div className="rows">
          {rows.map((panel) => (
            <Row
              key={panel.id}
              panel={panel}
              machine={machine}
              open={openRows.has(panel.id)}
              onToggle={(open) => onToggleRow(panel.id, open)}
            />
          ))}
        </div>
      </main>
    </>
  );
  return detailsPanels.reduceRight<ReactNode>(
    (inner, { Provider }) => (Provider ? <Provider machine={machine}>{inner}</Provider> : inner),
    view,
  );
}

interface RowProps {
  panel: RowPanel;
  machine: Machine;
  open: boolean;
  onToggle: (open: boolean) => void;
}

function Row({ panel: { title, useRow, Component }, machine, open, onToggle }: RowProps) {
  const { hidden, value, failed } = useRow?.(machine) ?? {};
  const [opened, setOpened] = useState(open);
  if (open && !opened) setOpened(true);

  // What was just opened may be below the edge.
  const row = useRef<HTMLDetailsElement>(null);
  const wasOpen = useRef(open);
  useEffect(() => {
    if (open && !wasOpen.current) row.current?.scrollIntoView({ block: "nearest" });
    wasOpen.current = open;
  }, [open]);

  if (hidden) return null;
  return (
    <details
      ref={row}
      className="row"
      open={open}
      onToggle={(event) => {
        // React also hears of one inside, such as the default excludes.
        if (event.target === event.currentTarget) onToggle(event.currentTarget.open);
      }}
    >
      <summary>
        <span className="row-title">{title}</span>
        {value && <span className={failed ? "row-value destructive" : "row-value"}>{value}</span>}
      </summary>
      {opened && <Component machine={machine} />}
    </details>
  );
}
