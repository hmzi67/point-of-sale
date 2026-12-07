import { useEffect, useRef, useState, type FormEvent } from "react";
import { Navigate, useNavigate } from "react-router-dom";
import { CheckCircle2, KeyRound, Loader2, Monitor, Store } from "lucide-react";
import { getAppConfig } from "../services/configService";
import { openExternal } from "../services/externalLink";
import { connectWorkspace, downloadFromWorkspace } from "../services/workspaceService";
import { useAppStore, useLicenseStore } from "../store";
import type { WorkspaceConnectOutcome } from "../types";

const WEBSITE = "https://diwan.codehunts.co.uk";

type Phase =
  | { kind: "key" }
  | { kind: "connecting" }
  | { kind: "downloading"; outcome: WorkspaceConnectOutcome }
  | { kind: "joined"; outcome: WorkspaceConnectOutcome }
  | { kind: "newBusiness"; outcome: WorkspaceConnectOutcome }
  | { kind: "wait"; outcome: WorkspaceConnectOutcome };

/**
 * The first screen of a fresh install: one licence key decides everything.
 * With the key this PC joins the business the key belongs to (its products,
 * stock, sales, staff and settings arrive, and it shows up as the next
 * counter here and on the web), or — if that business has no data yet —
 * starts it through the ordinary setup wizard.
 *
 * Presentation only: what a signed-out caller may do on a fresh install is
 * decided in Rust (`commands::require_admin_or_fresh_install`), and joining
 * a business only ever happens through the licence server.
 */
export function WelcomePage() {
  const navigate = useNavigate();
  const [fresh, setFresh] = useState<boolean | null>(null);
  const licenseState = useLicenseStore((state) => state.state);
  const initLicense = useLicenseStore((state) => state.init);
  const licenseBusy = useLicenseStore((state) => state.isBusy);
  const activateLicense = useLicenseStore((state) => state.activate);
  const loadConfig = useAppStore((state) => state.load);

  const [licenseKey, setLicenseKey] = useState("");
  const [phase, setPhase] = useState<Phase>({ kind: "key" });
  const [error, setError] = useState<string | null>(null);
  /** A connection attempt is running or was started: the effect below must not start a second one. */
  const started = useRef(false);
  const inFlight = useRef(false);

  useEffect(() => {
    void initLicense();
    void getAppConfig()
      .then((config) => setFresh(!config.onboardingCompleted))
      .catch(() => setFresh(false));
  }, [initLicense]);

  /** Registers this PC as a counter of the key's business, then does what the business needs. */
  const proceed = async () => {
    // One at a time: two connections would each register this PC and the
    // second token would cancel the first, failing the download.
    if (inFlight.current) return;
    inFlight.current = true;
    setError(null);
    setPhase({ kind: "connecting" });
    try {
      const outcome = await connectWorkspace(null);
      if (outcome.next === "download") {
        setPhase({ kind: "downloading", outcome });
        await downloadFromWorkspace();
        await loadConfig();
        setPhase({ kind: "joined", outcome });
      } else if (outcome.next === "upload") {
        setPhase({ kind: "newBusiness", outcome });
      } else if (outcome.next === "wait") {
        setPhase({ kind: "wait", outcome });
      } else {
        navigate("/login", { replace: true, state: { skipWelcome: true } });
      }
    } catch (e) {
      setError((e as Error).message);
      setPhase({ kind: "key" });
    } finally {
      inFlight.current = false;
    }
  };

  // A licence that is already active (the app was closed halfway, or it was
  // activated earlier): carry on from the connection step, no key to retype.
  useEffect(() => {
    if (fresh && licenseState?.kind === "ok" && !started.current) {
      started.current = true;
      void proceed();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fresh, licenseState]);

  if (fresh === false) return <Navigate to="/login" replace />;
  if (fresh === null) return null;

  const activate = async (e: FormEvent) => {
    e.preventDefault();
    if (licenseKey.trim().length < 10 || licenseBusy) return;
    setError(null);
    // Before activating: the licence turning "ok" must not also start the effect above.
    started.current = true;
    try {
      // Already active on this device (a retry after an error): just connect.
      if (licenseState?.kind !== "ok") await activateLicense(licenseKey);
      setLicenseKey("");
      await proceed();
    } catch (err) {
      started.current = false;
      setError((err as Error).message);
    }
  };

  const busy = phase.kind === "connecting" || phase.kind === "downloading";

  return (
    <div className="flex min-h-dvh items-center justify-center bg-bg p-4">
      <div className="w-full max-w-md rounded-2xl bg-surface p-7 shadow-soft-lg">
        <div className="mb-5 flex flex-col items-center text-center">
          <span className="mb-3 flex h-12 w-12 items-center justify-center rounded-full bg-accent">
            <Store className="h-6 w-6 text-accent-ink" />
          </span>
          <h1 className="text-xl font-semibold text-fg">Welcome to Diwan</h1>
          <p className="mt-1.5 text-sm text-fg-2">Enter your licence key and this PC sets itself up with your business.</p>
        </div>

        {phase.kind === "key" && (
          <form onSubmit={(e) => void activate(e)} className="space-y-3">
            <label className="block text-xs font-medium text-fg-muted" htmlFor="welcome-key">
              Licence key
            </label>
            <div className="relative">
              <KeyRound className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-fg-muted" />
              <input
                id="welcome-key"
                value={licenseKey}
                onChange={(e) => setLicenseKey(e.target.value.toUpperCase())}
                placeholder="DIWAN-XXXX-XXXX-XXXX-XXXX"
                autoFocus
                autoCapitalize="characters"
                autoCorrect="off"
                spellCheck={false}
                className="w-full rounded-xl border border-line-strong bg-surface py-3 pl-10 pr-3 font-mono text-sm uppercase focus:border-accent focus:outline-none focus:ring-2 focus:ring-accent/40"
              />
            </div>
            {error && (
              <p role="alert" className="rounded-md bg-danger-soft px-3 py-2 text-sm text-danger-text">
                {error}
              </p>
            )}
            <button
              type="submit"
              disabled={licenseBusy || (licenseState?.kind !== "ok" && licenseKey.trim().length < 10)}
              className="w-full rounded-xl bg-accent px-4 py-3 text-sm font-semibold text-accent-ink hover:bg-accent-hover disabled:opacity-50"
            >
              {licenseBusy ? "Checking your licence…" : licenseState?.kind === "ok" ? "Try again" : "Continue"}
            </button>
            <p className="text-center text-xs text-fg-muted">
              From your purchase email. Needs the internet this once; after that the till works offline.
            </p>
            <div className="flex flex-col items-center gap-1 border-t border-line pt-3 text-xs">
              <button type="button" className="font-medium text-accent-text hover:underline" onClick={() => void openExternal(WEBSITE)}>
                No licence yet? Get one at diwan.codehunts.co.uk
              </button>
              <button
                type="button"
                className="text-fg-muted hover:underline"
                onClick={() => navigate("/login", { state: { skipWelcome: true } })}
              >
                I'm setting this up for a customer (sign in)
              </button>
            </div>
          </form>
        )}

        {busy && (
          <div role="status" className="space-y-3 text-center">
            <Loader2 className="mx-auto h-7 w-7 animate-spin text-accent-text" />
            {phase.kind === "connecting" ? (
              <p className="text-sm text-fg-2">Finding your business…</p>
            ) : (
              <>
                <p className="text-sm font-medium text-fg">{phase.outcome.businessName}</p>
                <p className="text-sm text-fg-2">
                  Joining as <strong>{phase.outcome.counterName}</strong> and loading your products, stock, staff and settings…
                </p>
                <div className="h-1.5 overflow-hidden rounded-full bg-surface-3">
                  <div className="h-full w-1/3 animate-[welcome-slide_1.4s_ease-in-out_infinite] rounded-full bg-accent" />
                </div>
                <p className="text-xs text-fg-muted">This can take a minute for a big shop. Keep the internet on.</p>
              </>
            )}
          </div>
        )}

        {phase.kind === "joined" && (
          <div className="space-y-4 text-center">
            <CheckCircle2 className="mx-auto h-9 w-9 text-success-text" />
            <div>
              <p className="text-base font-semibold text-fg">{phase.outcome.businessName}</p>
              <p className="mt-1 flex items-center justify-center gap-1.5 text-sm text-fg-2">
                <Monitor className="h-4 w-4" />
                This PC is now <strong>{phase.outcome.counterName}</strong> ({phase.outcome.counters} of {phase.outcome.maxCounters})
              </p>
            </div>
            <button
              type="button"
              onClick={() => navigate("/login", { replace: true, state: { skipWelcome: true } })}
              className="w-full rounded-xl bg-accent px-4 py-3 text-sm font-semibold text-accent-ink hover:bg-accent-hover"
            >
              Sign in with your staff PIN
            </button>
          </div>
        )}

        {phase.kind === "newBusiness" && (
          <div className="space-y-4 text-center">
            <CheckCircle2 className="mx-auto h-9 w-9 text-success-text" />
            <div>
              <p className="text-base font-semibold text-fg">Licence active</p>
              <p className="mt-1 text-sm text-fg-2">
                {phase.outcome.businessName} has no data yet, so this PC starts it. Sign in as the Owner and complete the short setup; it then becomes{" "}
                <strong>{phase.outcome.counterName}</strong> and other PCs can join.
              </p>
            </div>
            <button
              type="button"
              onClick={() => navigate("/login", { replace: true, state: { skipWelcome: true } })}
              className="w-full rounded-xl bg-accent px-4 py-3 text-sm font-semibold text-accent-ink hover:bg-accent-hover"
            >
              Continue to sign in
            </button>
          </div>
        )}

        {phase.kind === "wait" && (
          <div className="space-y-4 text-center">
            <Loader2 className="mx-auto h-7 w-7 text-warning-text" />
            <p className="text-sm text-fg-2">
              Another PC is still uploading {phase.outcome.businessName}'s data. Try again in a minute, once it shows its data is saved.
            </p>
            <button
              type="button"
              onClick={() => void proceed()}
              className="w-full rounded-xl bg-accent px-4 py-3 text-sm font-semibold text-accent-ink hover:bg-accent-hover"
            >
              Check again
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
