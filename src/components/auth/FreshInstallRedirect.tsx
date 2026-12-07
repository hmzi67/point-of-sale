import { useEffect, useState, type ReactNode } from "react";
import { Navigate, useLocation } from "react-router-dom";
import { getAppConfig } from "../../services/configService";

/**
 * Sits in front of the login screen: a fresh install (setup never finished)
 * starts at the Welcome page, where the licence key sets everything up. The
 * Welcome page links back with `state.skipWelcome` for the vendor who wants
 * the Owner PIN instead. A failed read never traps anyone: login shows.
 */
export function FreshInstallRedirect({ children }: { children: ReactNode }) {
  const location = useLocation();
  const [fresh, setFresh] = useState<boolean | null>(null);

  useEffect(() => {
    let cancelled = false;
    void getAppConfig()
      .then((config) => !cancelled && setFresh(!config.onboardingCompleted))
      .catch(() => !cancelled && setFresh(false));
    return () => {
      cancelled = true;
    };
  }, []);

  const skipped = (location.state as { skipWelcome?: boolean } | null)?.skipWelcome === true;
  if (fresh === null) return null;
  return fresh && !skipped ? <Navigate to="/welcome" replace /> : <>{children}</>;
}
