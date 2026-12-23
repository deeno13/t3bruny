import { Header } from "./Header";
import { settingsSections } from "./slots";

export function SettingsView({ onBack }: { onBack: () => void }) {
  return (
    <>
      <Header title="Settings" onBack={onBack} />
      <main>
        {settingsSections.map(({ id, Component }) => (
          <section key={id}>
            <Component />
          </section>
        ))}
      </main>
    </>
  );
}
