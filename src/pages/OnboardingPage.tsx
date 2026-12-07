import { useState, type FormEvent } from "react";
import { Navigate, useNavigate } from "react-router-dom";
import { BadgeCheck, Store } from "lucide-react";
import { useAppConfig } from "../hooks/useAppConfig";
import { useAppStore, useLicenseStore, useModuleStore } from "../store";
import type { BusinessType } from "../types";
import { BUSINESS_TYPES } from "../utils/businessType";
import { runAction } from "../utils/runAction";
import { reportWarning } from "../services/logService";
import { getWorkspaceInfo, uploadToWorkspace } from "../services/workspaceService";

const CURRENCY_SUGGESTIONS = ["PKR", "USD", "INR", "AED", "GBP", "EUR"];

/**
 * First-time setup, run once per installation (Phase 14). Gated by
 * `RequireOnboarding`: unreachable once `app_config.onboarding_completed`
 * is true, except by navigating here directly, which just bounces back out
 * via the redirect below.
 *
 * Deliberately calls the two commands that already existed
 * (`config_update`, `config_toggle_module`) rather than adding a new one —
 * this is one-time, low-stakes config, not a business write that needs its
 * own atomic transaction the way a sale or a salary payment does.
 *
 * The licence step is the exception to "low-stakes": setup cannot finish
 * without a licence that verifies for this device, and that rule is
 * enforced in Rust (`commands::config_update` → `require_license`),
 * not by the disabled button below — same arrangement as the vendor gate.
 * Activation needs the internet once; everything after that works offline.
 */
export function OnboardingPage() {
  const { config } = useAppConfig();
  const save = useAppStore((state) => state.save);
  const toggleModule = useModuleStore((state) => state.toggle);
  const loadModules = useModuleStore((state) => state.load);
  const navigate = useNavigate();

  const [businessName, setBusinessName] = useState("");
  const [businessType, setBusinessType] = useState<BusinessType>("retail");
  const [currency, setCurrency] = useState("PKR");
  const [taxPercent, setTaxPercent] = useState("0");
  const [isSaving, setIsSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const licenseState = useLicenseStore((state) => state.state);
  const licenseBusy = useLicenseStore((state) => state.isBusy);
  const activateLicense = useLicenseStore((state) => state.activate);
  const [licenseKey, setLicenseKey] = useState("");
  const [licenseError, setLicenseError] = useState<string | null>(null);
  const licenseOk = licenseState?.kind === "ok";

  if (config.onboardingCompleted) return <Navigate to="/" replace />;

  const activate = async () => {
    if (!licenseKey.trim() || licenseBusy) return;
    setLicenseError(null);
    try {
      await activateLicense(licenseKey);
      setLicenseKey("");
    } catch (err) {
      setLicenseError((err as Error).message);
    }
  };

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!businessName.trim() || !currency.trim() || !licenseOk) return;

    await runAction(setIsSaving, setError, async () => {
      await save({
        businessName: businessName.trim(),
        businessType,
        currency: currency.trim().toUpperCase(),
        taxPercent: Number(taxPercent) || 0,
        onboardingCompleted: true,
    });

    // Restaurants get dine-in tables out of the box. Which modules a business
    // type has at all is decided in Rust, so a store just re-reads the list.
    if (businessType === "restaurant") {
      await toggleModule("tables", true);
    } else {
      await loadModules();
    }

    // This PC joined the key's business with no data in it yet (Welcome page):
    // what was just set up becomes the business's first data, and this PC its
    // first counter. A failure is not fatal — Settings → Business & counters
    // offers the same upload again.
    try {
      if ((await getWorkspaceInfo()).mode === "pending") await uploadToWorkspace();
    } catch (uploadError) {
      reportWarning(`onboarding: could not upload the business data yet: ${(uploadError as Error).message}`);
    }

    navigate("/settings", { replace: true });
    });
  };

  return (
    <div className="flex h-full items-center justify-center overflow-y-auto bg-bg p-6">
      <div className="w-full max-w-lg rounded-xl bg-surface p-6 shadow-soft-lg">
        <div className="mb-1 flex items-center gap-2">
          <Store className="h-6 w-6 text-accent-text" />
          <h1 className="text-lg font-semibold text-fg">Welcome — let's set up your shop</h1>
        </div>
        <p className="mb-6 text-sm text-fg-muted">
          Just a few basics to get started. Everything here can be changed later in Settings.
        </p>

        <form onSubmit={(e) => void submit(e)} className="space-y-5">
          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="business-name">
              Business name
            </label>
            <input
              id="business-name"
              value={businessName}
              onChange={(e) => setBusinessName(e.target.value)}
              placeholder="e.g. Al-Noor Store"
              autoFocus
              className="mt-1 w-full rounded-md border border-line-strong px-3 py-2 text-sm"
            />
          </div>

          <div>
            <span className="block text-xs font-medium text-fg-muted">What kind of business is this?</span>
            <div className="mt-2 space-y-2">
              {BUSINESS_TYPES.map((type) => (
                <label
                  key={type.value}
                  className={[
                    "flex cursor-pointer items-start gap-3 rounded-md border p-3 text-sm transition-colors",
                    businessType === type.value ? "border-accent bg-accent-soft" : "border-line hover:bg-surface-2",
                  ].join(" ")}
                >
                  <input
                    type="radio"
                    name="businessType"
                    value={type.value}
                    checked={businessType === type.value}
                    onChange={() => setBusinessType(type.value)}
                    className="mt-0.5"
                  />
                  <span>
                    <span className="block font-medium text-fg">{type.label}</span>
                    <span className="text-xs text-fg-muted">{type.hint}</span>
                  </span>
                </label>
              ))}
            </div>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="currency">
                Currency
              </label>
              <input
                id="currency"
                list="currency-suggestions"
                value={currency}
                onChange={(e) => setCurrency(e.target.value)}
                placeholder="PKR"
                className="mt-1 w-full rounded-md border border-line-strong px-3 py-2 text-sm"
              />
              <datalist id="currency-suggestions">
                {CURRENCY_SUGGESTIONS.map((code) => (
                  <option key={code} value={code} />
                ))}
              </datalist>
            </div>

            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="tax-percent">
                Tax rate (%)
              </label>
              <input
                id="tax-percent"
                type="number"
                min={0}
                step="0.01"
                value={taxPercent}
                onChange={(e) => setTaxPercent(e.target.value)}
                className="mt-1 w-full rounded-md border border-line-strong px-3 py-2 text-sm"
              />
            </div>
          </div>

          <div className="rounded-md border border-line bg-surface-2 p-3">
            <span className="flex items-center gap-1.5 text-xs font-medium text-fg-muted">
              <BadgeCheck className="h-3.5 w-3.5" />
              Licence key
            </span>
            {licenseOk ? (
              <p className="mt-1 text-sm font-medium text-success-text">Licence active on this device.</p>
            ) : (
              <>
                <div className="mt-1 flex gap-2">
                  <input
                    id="license-key"
                    value={licenseKey}
                    onChange={(e) => setLicenseKey(e.target.value.toUpperCase())}
                    onKeyDown={(e) => {
                      // Enter here activates the licence; it must not submit
                      // the whole wizard (which is disabled anyway until it's ok).
                      if (e.key === "Enter") {
                        e.preventDefault();
                        void activate();
                      }
                    }}
                    placeholder="DIWAN-XXXX-XXXX-XXXX-XXXX"
                    autoCapitalize="characters"
                    autoCorrect="off"
                    spellCheck={false}
                    className="min-w-0 flex-1 rounded-md border border-line-strong bg-surface px-3 py-2 font-mono text-sm uppercase"
                  />
                  <button
                    type="button"
                    onClick={() => void activate()}
                    disabled={licenseBusy || licenseKey.trim().length < 10}
                    className="shrink-0 rounded-md border border-accent px-3 py-2 text-sm font-semibold text-accent-text hover:bg-accent-soft disabled:opacity-50"
                  >
                    {licenseBusy ? "Activating…" : "Activate"}
                  </button>
                </div>
                <p className="mt-1.5 text-xs text-fg-muted">
                  From your purchase email. Activating binds it to this device and needs an internet
                  connection — just this once.
                </p>
                {licenseError && <p className="mt-1.5 text-xs text-danger-text">{licenseError}</p>}
              </>
            )}
          </div>

          {error && <p className="rounded-md bg-danger-soft px-3 py-2 text-sm text-danger-text">{error}</p>}

          <button
            type="submit"
            disabled={isSaving || !businessName.trim() || !currency.trim() || !licenseOk}
            className="w-full rounded-md bg-accent py-2.5 text-sm font-semibold text-accent-ink hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-50"
          >
            {isSaving ? "Setting up…" : "Continue to module setup"}
          </button>
        </form>
      </div>
    </div>
  );
}
