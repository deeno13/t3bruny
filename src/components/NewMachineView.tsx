import { type FormEvent, useCallback, useEffect, useState } from "react";
import { useBridge } from "../api/bridge";
import type { Catalog, NewMachine, Plan, StarterPackage } from "../types";
import { Header } from "./Header";

const STARTERS: { id: StarterPackage; name: string }[] = [
  { id: "default", name: "None" },
  { id: "laravel", name: "Laravel" },
  { id: "typescript", name: "TypeScript" },
  { id: "java", name: "Java" },
  { id: "motion", name: "Motion" },
  { id: "marketing", name: "Marketing" },
];

const size = (plan: Plan) =>
  [plan.name, plan.vcpus && `${plan.vcpus} vCPU`, `${plan.memoryMb / 1024} GB`].filter(Boolean).join(" · ");

interface Props {
  creating: boolean;
  /** Why the last one was not created. */
  error: string | null;
  onCreate: (machine: NewMachine) => void;
  onBack: () => void;
}

export function NewMachineView({ creating, error, onCreate, onBack }: Props) {
  const bridge = useBridge();
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [catalogError, setCatalogError] = useState<string | null>(null);

  const load = useCallback(() => {
    setCatalogError(null);
    bridge.getCatalog().then(setCatalog, (reason) => setCatalogError(String(reason)));
  }, [bridge]);
  useEffect(load, [load]);

  const create = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const text = (field: string) => String(form.get(field) ?? "").trim();
    onCreate({
      name: text("name") || null,
      region: text("region"),
      plan: text("plan"),
      image: text("image"),
      starter: (text("starter") || null) as StarterPackage | null,
      enableT3Code: form.has("enableT3Code"),
    });
  };

  const plans = catalog?.plans.filter((plan) => plan.available) ?? [];
  return (
    <>
      <Header title="New Machine" onBack={onBack} />
      <main>
        {!catalog && !catalogError && <p className="empty">Loading…</p>}
        {catalog && (
          <form className="new-machine" onSubmit={create}>
            <label>
              Name
              <input name="name" placeholder="Picked by Bruny" autoComplete="off" autoCapitalize="none" spellCheck={false} />
            </label>
            <label>
              Region
              <select name="region" required>
                {catalog.regions
                  .filter((region) => region.available)
                  .map((region) => (
                    <option key={region.id} value={region.id}>
                      {region.name}
                    </option>
                  ))}
              </select>
            </label>
            <label>
              Size
              {/* Small is what Bruny itself starts with. */}
              <select name="plan" required defaultValue={plans.find((plan) => plan.name === "Small")?.id}>
                {plans.map((plan) => (
                  <option key={plan.id} value={plan.id}>
                    {size(plan)}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Image
              <select name="image" required>
                {catalog.images.map((image) => (
                  <option key={image.id} value={image.id}>
                    {image.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Starter Package
              <select name="starter">
                <option value="">Dashboard choice</option>
                {STARTERS.map((starter) => (
                  <option key={starter.id} value={starter.id}>
                    {starter.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Enable T3 Code
              <input type="checkbox" role="switch" name="enableT3Code" defaultChecked />
            </label>
            <button type="submit" className="primary" disabled={creating}>
              {creating ? "Creating…" : "Create Machine"}
            </button>
          </form>
        )}
        {catalogError && (
          <div className="notice">
            <p role="alert">{catalogError}</p>
            <button type="button" onClick={load}>
              Try again
            </button>
          </div>
        )}
        {error && <p role="alert">{error}</p>}
      </main>
    </>
  );
}
