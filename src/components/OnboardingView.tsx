import { type FormEvent, type ReactNode, useState } from "react";
import { useBridge } from "../api/bridge";
import type { Setup } from "../types";
import { Disclaimer } from "./Disclaimer";
import { Header } from "./Header";

const API_KEYS = "https://app.bruny.dev/api-keys";

type Job = "install" | "signIn" | "recheck";

export function OnboardingView({ setup }: { setup: Setup }) {
  const bridge = useBridge();
  const [busy, setBusy] = useState<Job | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function run(job: Job, work: () => Promise<Setup>, unfinished?: (setup: Setup) => string | null) {
    setBusy(job);
    setError(null);
    try {
      const now = await work();
      if (unfinished) setError(unfinished(now));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(null);
    }
  }

  function signIn(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const key = String(new FormData(event.currentTarget).get("key"));
    void run("signIn", () => bridge.signIn(key));
  }

  return (
    <>
      <Header title="Set up Bruny" />
      <main className="onboarding">
        <ol>
          <Step title="Install the bruny CLI" done={setup.cliInstalled}>
            <code>curl -fsSL https://bruny.dev/install | sh</code>
            <button
              type="button"
              className="primary"
              disabled={busy !== null}
              onClick={() =>
                run("install", bridge.installCli, (now) =>
                  now.cliInstalled ? null : "The installer finished, but bruny was not found.",
                )
              }
            >
              {busy === "install" ? "Installing…" : "Install"}
            </button>
          </Step>
          <Step title="Sign in" done={setup.auth === "signedIn"}>
            {setup.auth === "rejected" && setup.authSource === "environment" ? (
              <p>Bruny did not accept BRUNY_API_KEY. Change or unset it, then reopen t3bruny.</p>
            ) : (
              <>
                {setup.auth === "rejected" && <p>Bruny did not accept the saved API key.</p>}
                <p>
                  Run <code>bruny login</code> in a terminal or paste an{" "}
                  <button type="button" className="link" onClick={() => bridge.openUrl(API_KEYS)}>
                    API key
                  </button>
                </p>
                <form onSubmit={signIn}>
                  <input
                    name="key"
                    type="password"
                    aria-label="API key"
                    placeholder="abx_…"
                    autoComplete="off"
                    required
                    disabled={!setup.cliInstalled}
                  />
                  <button type="submit" className="primary" disabled={!setup.cliInstalled || busy !== null}>
                    {busy === "signIn" ? "Signing in…" : "Sign in"}
                  </button>
                </form>
              </>
            )}
          </Step>
        </ol>
        {error && <p role="alert">{error}</p>}
        <button type="button" disabled={busy !== null} onClick={() => run("recheck", bridge.recheckSetup)}>
          {busy === "recheck" ? "Checking…" : "Check again"}
        </button>
      </main>
      <Disclaimer />
    </>
  );
}

function Step({ title, done, children }: { title: string; done: boolean; children: ReactNode }) {
  return (
    <li className={done ? "done" : undefined}>
      <h2>
        {title}
        {done && <span className="check"> ✓<span className="visually-hidden"> Done</span></span>}
      </h2>
      {!done && children}
    </li>
  );
}
