import { useEffect } from "react";
import { HashRouter, Navigate, Route, Routes } from "react-router-dom";
import { AreaPinGate } from "./components/auth/AreaPinGate";
import { ModuleRoute } from "./components/auth/ModuleRoute";
import { RequireAuth } from "./components/auth/RequireAuth";
import { RequireOnboarding } from "./components/auth/RequireOnboarding";
import { FreshInstallRedirect } from "./components/auth/FreshInstallRedirect";
import { VendorGate } from "./components/auth/VendorGate";
import { AppLayout } from "./components/layout/AppLayout";
import { useAppStore, useAuthStore, useLicenseStore, useModuleStore, useUiPrefsStore, useWorkspaceStore } from "./store";
import {
  AttendancePage,
  BillingPage,
  CustomersPage,
  DashboardPage,
  EmployeesPage,
  ExpensesPage,
  InventoryPage,
  LedgerPage,
  LoginPage,
  NotFoundPage,
  OnboardingPage,
  PurchasingPage,
  ReportsPage,
  SalaryPage,
  SettingsPage,
  ShiftsPage,
  TablesPage,
  UserManagementPage,
  WelcomePage,
} from "./pages";

/**
 * Loads the installation config once someone is signed in. Doing it after login
 * (rather than at boot) keeps the login screen usable even if config reads fail.
 */
function useBootstrap() {
  const userId = useAuthStore((state) => state.user?.id ?? null);
  const loadConfig = useAppStore((state) => state.load);
  const loadModules = useModuleStore((state) => state.load);
  const initLicense = useLicenseStore((state) => state.init);
  const initUiPrefs = useUiPrefsStore((state) => state.init);
  const initWorkspace = useWorkspaceStore((state) => state.init);

  // Display preferences (theme, sidebar) are the one thing read *before*
  // login — the login screen is themed too. They fall back to defaults if
  // the read fails, so can't make login unusable the way a failed config
  // read could.
  useEffect(() => {
    void initUiPrefs();
  }, [initUiPrefs]);

  useEffect(() => {
    if (userId === null) return;
    void loadConfig();
    void loadModules();
    // Licence state was already computed in Rust before the window existed;
    // this just reads it and subscribes to changes (see `licenseStore`).
    void initLicense();
    // This counter's place among the business's counters (top bar, Settings).
    void initWorkspace();
  }, [userId, loadConfig, loadModules, initLicense, initWorkspace]);
}

export function App() {
  useBootstrap();

  // Hash routing: Tauri serves the bundle over a custom protocol in production,
  // where a reload on a deep path would otherwise 404.
  return (
    <HashRouter>
      <Routes>
        <Route path="/welcome" element={<WelcomePage />} />
        <Route
          path="/login"
          element={
            <FreshInstallRedirect>
              <LoginPage />
            </FreshInstallRedirect>
          }
        />

        <Route element={<RequireAuth />}>
          {/* Reachable as soon as someone's logged in, regardless of
              onboarding status — it's the only way out of "not onboarded".
              `VendorGate` fronts it on a fresh install: setup can't be
              completed until the vendor password is entered. That guard is
              presentational; the binding check is in Rust
              (`commands::config_update`), so reaching this route by any
              other means still can't finish setup. */}
          <Route element={<VendorGate />}>
            <Route path="onboarding" element={<OnboardingPage />} />
          </Route>

          {/* Everything else waits on setup having actually finished. */}
          <Route element={<RequireOnboarding />}>
            <Route element={<AppLayout />}>
              {/* Every module screen goes through the same guard: enabled for
                  this installation AND permitted for the signed-in role. */}
              <Route
                index
                element={
                  <ModuleRoute moduleKey="dashboard">
                    <DashboardPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="billing"
                element={
                  <ModuleRoute moduleKey="billing">
                    <BillingPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="inventory"
                element={
                  <ModuleRoute moduleKey="inventory">
                    <InventoryPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="customers"
                element={
                  <ModuleRoute moduleKey="customers">
                    <CustomersPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="purchasing"
                element={
                  <ModuleRoute moduleKey="purchasing">
                    <PurchasingPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="ledger"
                element={
                  <ModuleRoute moduleKey="ledger">
                    <LedgerPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="reports"
                element={
                  <ModuleRoute moduleKey="reports">
                    <AreaPinGate key="reports" label="Reports">
                      <ReportsPage />
                    </AreaPinGate>
                  </ModuleRoute>
                }
              />
              <Route
                path="tables"
                element={
                  <ModuleRoute moduleKey="tables">
                    <TablesPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="attendance"
                element={
                  <ModuleRoute moduleKey="attendance">
                    <AreaPinGate key="attendance" label="Attendance">
                      <AttendancePage />
                    </AreaPinGate>
                  </ModuleRoute>
                }
              />
              <Route
                path="expenses"
                element={
                  <ModuleRoute moduleKey="expenses">
                    <AreaPinGate key="expenses" label="Expenses">
                      <ExpensesPage />
                    </AreaPinGate>
                  </ModuleRoute>
                }
              />
              <Route
                path="salary"
                element={
                  <ModuleRoute moduleKey="salary">
                    <AreaPinGate key="salary" label="Salary">
                      <SalaryPage />
                    </AreaPinGate>
                  </ModuleRoute>
                }
              />
              <Route
                path="shifts"
                element={
                  <ModuleRoute moduleKey="shifts">
                    <ShiftsPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="settings"
                element={
                  <ModuleRoute moduleKey="settings" adminOnly>
                    <SettingsPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="users"
                element={
                  <ModuleRoute moduleKey="users" adminOnly>
                    <UserManagementPage />
                  </ModuleRoute>
                }
              />
              <Route
                path="employees"
                element={
                  <ModuleRoute moduleKey="employees">
                  <AreaPinGate key="employees" label="Employees">
                    <EmployeesPage />
                  </AreaPinGate>
                  </ModuleRoute>
                }
              />
              <Route path="unavailable" element={<div className="rounded-2xl border border-line bg-surface p-8 text-center"><h2 className="text-lg font-semibold text-fg">No sections available</h2><p className="mt-2 text-sm text-fg-muted">Contact your vendor to enable access for this device.</p></div>} />
              <Route path="404" element={<NotFoundPage />} />
              <Route path="*" element={<Navigate to="/404" replace />} />
            </Route>
          </Route>
        </Route>
      </Routes>
    </HashRouter>
  );
}
