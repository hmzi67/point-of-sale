mod area_access_session;
mod attempt_limiter;
mod commands;
pub mod db;
mod iap;
pub mod images;
mod license;
mod printer;
mod profile;
mod product_owner_session;
mod session;
mod startup_log;
mod sync;
mod vendor_gate;
mod workspace;

use tauri::Manager;

use crate::area_access_session::AreaAccessSession;
use crate::db::Db;
use crate::license::runtime::LicenseRuntime;
use crate::product_owner_session::ProductOwnerSession;
use crate::vendor_gate::VendorGate;
use crate::session::Session;

/// Desktop splash duration bounds. The splash stays up until the main
/// window's frontend has rendered its first screen (`app_main_ready`), but
/// is on screen for at least `MIN_SPLASH_MS` from its own first paint —
/// long enough for its entrance animation to land rather than flash — and
/// is never held past `MAX_SPLASH_MS` from launch, the fallback if that
/// signal never comes (a bundle that failed to load). The
/// Android splash (`SplashGate.tsx`) is an in-app overlay with its own,
/// shorter bounds — Tauri's secondary-window pattern isn't available on
/// mobile.
const MIN_SPLASH_MS: u64 = 1200;
const MAX_SPLASH_MS: u64 = 12000;

/// Process-launch timestamp, managed as app state so both the
/// `app_splashscreen_ready` command (invoked by the splash's own script — see
/// `public/splashscreen.html`) and the `MAX_SPLASH_MS` watchdog thread below
/// measure the same clock.
struct LaunchedAt(std::time::Instant);

/// When the splash window reported its first paint (`app_splashscreen_ready`)
/// — what `MIN_SPLASH_MS` is measured from, since a cold start can spend a
/// good part of a second before the splash window even exists.
struct SplashPaintedAt(std::sync::Mutex<Option<std::time::Instant>>);

/// Guards `reveal_main_window` against actually revealing the window twice
/// — the splash's "I've painted" signal and the `MAX_SPLASH_MS` ceiling both
/// call it, and whichever one *successfully* reveals the window must win
/// outright, not both. Deliberately only flipped to `true` once a reveal has
/// actually happened (see `reveal_main_window`) — flipping it on a call that
/// merely raced `setup()` and found no window yet would permanently lock the
/// other caller out too, which is exactly the bug this used to have (see
/// that fn's doc comment).
struct SplashRevealed(std::sync::atomic::AtomicBool);

/// `main`'s configured size (must match the `WebviewWindowBuilder` call in
/// `setup()`) — used to force the window back to a sane size on reveal
/// rather than trusting whatever restore/default size the OS handed it.
const MAIN_WINDOW_WIDTH: f64 = 1280.0;
const MAIN_WINDOW_HEIGHT: f64 = 800.0;

/// The configured size, shrunk to fit the monitor's work area (screen minus
/// taskbar). Without this a 1280×800 window centred on a 1366×768 screen, or
/// on any screen with 125–150% Windows scaling, starts with its title bar
/// above the top edge — no minimize/maximize/close to reach.
fn main_window_size(main: &tauri::WebviewWindow) -> tauri::LogicalSize<f64> {
    let mut size = tauri::LogicalSize::new(MAIN_WINDOW_WIDTH, MAIN_WINDOW_HEIGHT);
    #[cfg(desktop)]
    if let Ok(Some(monitor)) = main.current_monitor().map(|m| m.or_else(|| main.primary_monitor().ok().flatten())) {
        let area = monitor.work_area().size.to_logical::<f64>(monitor.scale_factor());
        size.width = size.width.min(area.width);
        size.height = size.height.min(area.height);
    }
    #[cfg(mobile)]
    let _ = main;
    size
}

/// How long `reveal_main_window` will poll for "main" to exist before giving
/// up. Confirmed on Windows: `app_splashscreen_ready`'s IPC call can land before
/// `setup()` finishes `WebviewWindowBuilder::build()` for "main" — WebView2
/// can paint the splash and fire its `load` handler faster than `setup()`
/// gets through `Db::open()` + the window build on a slow disk/AV-scanned
/// first launch. Rather than treat a `None` from `get_webview_window` as
/// permanent failure, retry for a bit; `setup()` finishing is normally
/// ~100ms away at that point, so this essentially never has to wait the
/// full ceiling out in practice.
const REVEAL_POLL_INTERVAL_MS: u64 = 25;
const REVEAL_POLL_TIMEOUT_MS: u64 = 2000;

/// Closes the "splashscreen" window and reveals "main", polling for "main"
/// to exist first (see `REVEAL_POLL_TIMEOUT_MS`) rather than assuming
/// `setup()` has already built it. Idempotent — safe to call from both the
/// ready-signal path and the timeout path; only the call that actually
/// succeeds in finding and showing the window does anything, and only that
/// one flips `SplashRevealed`. A no-op on Android, where there is no
/// "splashscreen" window at all (see `run()`'s `#[cfg(not(target_os =
/// "android"))]` branch — "main" there is built already-visible, with no
/// separate secondary-window splash; Tauri's secondary-window pattern isn't
/// supported on mobile) — the Android splash experience is instead the
/// in-app `SplashGate` overlay on the frontend side, timed independently.
fn reveal_main_window(app: &tauri::AppHandle) {
    let already_revealed = app.state::<SplashRevealed>();
    if already_revealed.0.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }

    let mut waited_ms = 0u64;
    loop {
        // Show `main` *before* closing `splashscreen` — with only one
        // window open at a time, Tauri's default "exit when the last window
        // closes" behavior means closing splashscreen first, if showing
        // main were ever to silently no-op (a `None` from
        // `get_webview_window`, a `.show()` that errors), would leave the
        // app with zero visible windows and the whole process would exit —
        // exactly "splash appears, then the app closes entirely, never
        // reaching the main window." Every step below is logged with its
        // actual `Result`/state so a future regression shows up as a
        // specific failed call instead of a silent no-op.
        match app.get_webview_window("main") {
            Some(main) => {
                // Someone else (the other caller — ready-signal vs.
                // timeout) already won the race while we were polling.
                if already_revealed.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return;
                }

                let shown = main.show();
                // `unminimize`/`center` are desktop-only on `WebviewWindow`
                // (gated `#[cfg(desktop)]` inside the `tauri` crate itself —
                // there's no window manager concept of "minimized" or
                // "centered" for a single fullscreen mobile view) — this
                // whole function is already a runtime no-op on mobile (see
                // its doc comment), but it still has to *compile* there,
                // since `reveal_main_window` isn't itself behind a
                // `#[cfg(desktop)]`. (`desktop`/`mobile` are tauri-build's
                // cfg aliases; `mobile` covers Android and iOS.)
                #[cfg(desktop)]
                let unminimized = main.unminimize();
                #[cfg(mobile)]
                let unminimized: tauri::Result<()> = Ok(());
                // Force back to the configured size/position rather than
                // trusting whatever the OS restored — confirmed on Windows
                // that a window left in this state can end up visible but
                // sized ~15x15px in the top-left corner.
                let resized = main.set_size(tauri::Size::Logical(main_window_size(&main)));
                #[cfg(desktop)]
                let centered = main.center();
                #[cfg(mobile)]
                let centered: tauri::Result<()> = Ok(());
                // A till runs full screen; this also guarantees the title bar
                // (minimize / maximize / close) is on screen whatever its size.
                #[cfg(desktop)]
                let maximized = main.maximize();
                #[cfg(mobile)]
                let maximized: tauri::Result<()> = Ok(());
                let focused = main.set_focus();
                let visible_after = main.is_visible();
                let size_after = main.inner_size();
                let any_failed = shown.is_err()
                    || unminimized.is_err()
                    || resized.is_err()
                    || centered.is_err()
                    || maximized.is_err()
                    || focused.is_err()
                    || visible_after.is_err()
                    || size_after.is_err();
                let summary = format!(
                    "reveal_main_window: show={shown:?} unminimize={unminimized:?} \
                     set_size={resized:?} center={centered:?} maximize={maximized:?} focus={focused:?} \
                     is_visible={visible_after:?} inner_size={size_after:?}"
                );
                if any_failed {
                    startup_log::warn(&summary);
                } else {
                    startup_log::log(&summary);
                }

                match app.get_webview_window("splashscreen") {
                    Some(splash) => {
                        match splash.close() {
                            Ok(()) => startup_log::log("reveal_main_window: splashscreen closed"),
                            Err(e) => startup_log::warn(&format!("reveal_main_window: splashscreen close failed: {e:?}")),
                        }
                    }
                    None => startup_log::log(
                        "reveal_main_window: no \"splashscreen\" window found to close (already closed?)",
                    ),
                }
                return;
            }
            None => {
                if waited_ms >= REVEAL_POLL_TIMEOUT_MS {
                    startup_log::error(&format!(
                        "reveal_main_window: gave up after {waited_ms}ms — \"main\" window never appeared"
                    ));
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(REVEAL_POLL_INTERVAL_MS));
                waited_ms += REVEAL_POLL_INTERVAL_MS;
            }
        }
    }
}

/// Extracts a printable message from a `catch_unwind` payload — panics can
/// carry either a `&str` (the common `panic!("literal")` case) or a
/// `String` (`panic!("{}", x)`/`.expect(...)`), and anything else prints as
/// a fixed placeholder rather than nothing at all.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panicked with a non-string payload".to_string()
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let launched_at = std::time::Instant::now();
    startup_log::log("run() entered");

    // Installed here, deterministically, before anything else in the
    // process could touch TLS — rather than lazily inside
    // `license::client`'s first call, on whatever thread the background
    // refresh timer happens to fire on. `license::client::client()` still
    // calls `install_default()` too (belt and braces, and it's the only
    // caller on the doc-comment's original reasoning), but this is what
    // actually closes the race: on Android a panic anywhere aborts the
    // whole process (`tao`'s `ndk_glue` entry point converts any unwind to
    // `process::abort()` rather than let it cross the JNI boundary), so
    // reqwest's internal "no crypto provider installed" panic — normally
    // impossible to hit since every `reqwest::Client` this app builds goes
    // through `license::client::client()` — must never depend on install
    // timing.
    let provider_installed = rustls::crypto::ring::default_provider().install_default().is_ok();
    startup_log::log(&format!(
        "run(): rustls ring crypto provider installed={provider_installed} (already-present is also fine)"
    ));

    let builder = tauri::Builder::default()
        // `Session`/`ProductOwnerSession`/`LaunchedAt`/`SplashRevealed` need
        // nothing but their own constructors — no `AppHandle`, no filesystem
        // access — so they're managed here, directly on the builder, before
        // any window (and therefore any webview, and therefore any frontend
        // JS that might `invoke()` a command) exists at all. That's what
        // actually closes the "state not managed" race described below for
        // these four; `Db` still has to wait for `.setup()` since resolving
        // `app_data_dir()` needs an `AppHandle`.
        .manage(Session::new())
        .manage(ProductOwnerSession::new())
        .manage(AreaAccessSession::new())
        .manage(VendorGate::new())
        .manage(attempt_limiter::AttemptLimiter::new())
        .manage(iap::AppleAccount::new())
        .manage(LaunchedAt(launched_at))
        .manage(SplashRevealed(std::sync::atomic::AtomicBool::new(false)))
        .manage(SplashPaintedAt(std::sync::Mutex::new(None)))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_os::init())
        // Native "Save As" flow for exports (CSV/PDF reports) — the dialog
        // plugin shows the OS save picker (Storage Access Framework on
        // Android, the native panel on desktop) and returns a path; the fs
        // plugin then writes bytes to it. Replaces the old `<a download>`
        // blob trick, which desktop browsers handle but Android's WebView
        // does not (see `src/services/fileExportService.ts`).
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init());
    // App Store purchases + Sign in with Apple (`iap.rs`); the crate only
    // exists in iOS builds (see Cargo.toml).
    #[cfg(target_os = "ios")]
    let builder = builder.plugin(tauri_plugin_storekit::init());
    builder
        .setup(move |app| {
            // The whole body is wrapped in `catch_unwind`: every fallible
            // step below already returns a proper `Result` via `?` (nothing
            // here should ever panic), but this runs once, at startup,
            // where a panic is the single worst place for one to happen —
            // unwinding out of `setup()` and back into Tauri's own runtime
            // internals is exactly the kind of cross-callback-boundary
            // unwind that can abort the process outright on some platforms
            // instead of surfacing as an `Err` (see `startup_log`'s doc
            // comment), which would make even this logging useless. Belt
            // and braces, same pattern `printer::escpos::send_to_printer`
            // already uses for hardware I/O.
            let app_ref = &*app;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                move || -> Result<(), Box<dyn std::error::Error>> {
                    startup_log::log("setup(): entered");

                    let dir = profile::data_dir(app_ref.handle())?;
                    startup_log::set_log_dir(&dir);
                    startup_log::log("setup(): app_data_dir resolved");
                    startup_log::debug(&format!("setup(): app_data_dir is {}", dir.display()));

                    let db = Db::open(dir.clone())?;
                    startup_log::log("setup(): database opened and migrated");
                    // Licence state is evaluated here, offline, before the
                    // window exists — so the very first `license_get_state`
                    // the frontend makes already has the answer, and the
                    // enforcing commands never see an "unknown" state. The
                    // server refresh happens in the background afterwards.
                    let license = LicenseRuntime::load(&db, dir);
                    app_ref.manage(db);
                    app_ref.manage(license);
                    license::runtime::spawn_background_refresh(app_ref.handle().clone());
                    sync::spawn_background_sync(app_ref.handle().clone());
                    // Multi-counter sync with the business workspace (a no-op
                    // until this counter is connected in Settings).
                    workspace::runtime::spawn_loop(app_ref.handle().clone());
                    // iOS: redeem App Store purchases StoreKit is still
                    // holding (see `iap.rs`). A no-op everywhere else.
                    iap::spawn_unfinished_sweep(app_ref.handle().clone());

                    // The "main" window is built here — *after* `db` is
                    // managed — rather than left in `tauri.conf.json`'s
                    // static `windows` list. A statically-declared window's
                    // webview starts loading (and can fire its first
                    // `invoke()`) the moment the window is created, which
                    // happens before `.setup()` runs at all — so on a slow
                    // first launch (seen in practice on Windows: a fresh
                    // `app_data_dir`, antivirus scanning the newly-written
                    // SQLite file, a cold disk) the frontend's very first
                    // command call could land before `Db::open()` above had
                    // finished, failing with "state not managed for field
                    // `db` on command `users_list_active`" even though the app
                    // would have worked fine a moment later. Creating the
                    // window down here instead makes that ordering
                    // impossible: the webview simply doesn't exist yet for
                    // any JS inside it to run.
                    // Only reassigned on desktop (see below) — Android's
                    // branch never mutates it, hence `#[allow(unused_mut)]`
                    // rather than a `mut` that'd warn on that target.
                    #[allow(unused_mut)]
                    let mut main_window = tauri::WebviewWindowBuilder::new(
                        app_ref,
                        "main",
                        tauri::WebviewUrl::App("index.html".into()),
                    )
                    .title("Diwan");
                    // Desktop only: mobile has no splash *window* to reveal
                    // past (see `reveal_main_window`'s doc comment) —
                    // Android's and iOS's "main" is shown immediately and fills
                    // the screen — a fixed `inner_size` there would pin the
                    // webview to 1280×800 points instead.
                    #[cfg(desktop)]
                    {
                        main_window = main_window
                            .inner_size(1280.0, 800.0)
                            .min_inner_size(800.0, 560.0)
                            .visible(false);
                    }
                    main_window.build()?;
                    startup_log::log("setup(): \"main\" window built");

                    // Absolute ceiling, independent of whether the splash's
                    // own "I've painted" signal (`app_splashscreen_ready`, the
                    // primary path) ever arrives — so a splash that somehow
                    // never gets to render still can't hang the app open on
                    // it forever. A no-op on Android: no "splashscreen"
                    // window exists there to reveal past.
                    if app_ref.get_webview_window("splashscreen").is_some() {
                        let app_handle = app_ref.handle().clone();
                        std::thread::spawn(move || {
                            let remaining = MAX_SPLASH_MS.saturating_sub(launched_at.elapsed().as_millis() as u64);
                            std::thread::sleep(std::time::Duration::from_millis(remaining));
                            let revealed = app_handle.state::<SplashRevealed>();
                            if !revealed.0.load(std::sync::atomic::Ordering::SeqCst) {
                                startup_log::warn("MAX_SPLASH_MS ceiling reached before the app signalled ready — revealing main window");
                                reveal_main_window(&app_handle);
                            }
                        });
                    }

                    startup_log::log("setup(): complete");
                    Ok(())
                },
            ));

            match result {
                Ok(inner) => inner.map_err(|e| {
                    startup_log::error(&format!("setup() returned an error: {}", startup_log::clip(&e.to_string())));
                    e
                }),
                Err(panic) => {
                    let message = panic_message(&*panic);
                    startup_log::error(&format!("setup() PANICKED: {}", startup_log::clip(&message)));
                    Err(message.into())
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_ping,
            commands::app_splashscreen_ready,
            commands::app_main_ready,
            commands::app_log_frontend_error,
            commands::app_log_frontend_warning,
            commands::app_db_version,
            commands::app_db_tables,
            commands::config_get,
            commands::config_get_ui_prefs,
            commands::config_set_theme,
            commands::config_set_sidebar_collapsed,
            commands::config_update,
            commands::vendor_gate_status,
            commands::vendor_gate_verify,
            commands::license_get_state,
            commands::license_get_plan,
            commands::license_get_info,
            commands::license_refresh,
            commands::license_activate,
            commands::sync_now,
            commands::sync_get_status,
            commands::workspace_get_info,
            commands::workspace_connect,
            commands::workspace_upload,
            commands::workspace_download,
            commands::workspace_disconnect,
            commands::workspace_set_main,
            commands::workspace_rename_counter,
            commands::workspace_sync_now,
            commands::workspace_dismiss_issue,
            commands::iap_get_products,
            commands::iap_purchase,
            commands::iap_restore,
            commands::iap_apple_sign_in,
            commands::iap_apple_account,
            commands::iap_apple_sign_out,
            commands::iap_delete_account,
            commands::config_upload_logo,
            commands::config_get_logo,
            commands::config_get_enabled_modules,
            commands::config_toggle_module,
            commands::inventory_get_items,
            commands::inventory_add_item,
            commands::inventory_update_item,
            commands::inventory_delete_item,
            commands::inventory_suggest_short_code,
            commands::inventory_get_categories,
            commands::inventory_get_catalog,
            commands::inventory_set_item_catalog,
            commands::deals_list,
            commands::deals_save,
            commands::inventory_add_category,
            commands::inventory_update_category,
            commands::inventory_delete_category,
            commands::inventory_import_csv,
            commands::inventory_csv_template,
            commands::inventory_upload_image,
            commands::inventory_get_image,
            commands::inventory_get_best_selling_item_ids,
            commands::billing_search_items,
            commands::billing_add_outside_item,
            commands::billing_create_sale,
            commands::billing_next_order_no,
            commands::billing_get_sale,
            commands::billing_print_receipt_thermal,
            commands::printer_list_bluetooth_devices,
            commands::printer_bluetooth_permission_granted,
            commands::printer_request_bluetooth_permission,
            commands::printer_list_usb_devices,
            commands::printer_usb_permission_granted,
            commands::printer_request_usb_permission,
            commands::printer_list_windows_printers,
            commands::printer_print_diagnostic,
            commands::billing_list_recent_sales,
            commands::refunds_get_sale,
            commands::refunds_create,
            commands::refunds_get,
            commands::refunds_list_for_sale,
            commands::refunds_find_sales,
            commands::refunds_print_thermal,
            commands::shifts_get_open,
            commands::shifts_open,
            commands::shifts_get_summary,
            commands::shifts_close,
            commands::shifts_list_recent,
            commands::shifts_get_day_summary,
            commands::shifts_print_summary,
            commands::reports_get_sales_summary,
            commands::reports_get_top_items,
            commands::reports_get_sales_over_time,
            commands::reports_get_category_sales,
            commands::reports_print_category_sales,
            commands::reports_get_table_sales_summary,
            commands::reports_get_counter_sales_summary,
            commands::reports_print_table_sales_summary,
            commands::reports_get_refunds_summary,
            commands::reports_print_refunds_summary,
            commands::reports_get_delivery_report,
            commands::reports_get_full_report,
            commands::reports_print_full_report,
            commands::reports_get_product_sales_summary,
            commands::tables_get_tables,
            commands::tables_add_table,
            commands::tables_update_table,
            commands::tables_delete_table,
            commands::tables_update_table_status,
            commands::tables_assign_order_to_table,
            commands::tables_clear_table,
            commands::tables_attach_cart_to_table,
            commands::tables_get_parked_cart,
            commands::tables_shift_table_order,
            commands::counters_get_counters,
            commands::counters_add_counter,
            commands::counters_update_counter,
            commands::counters_set_active,
            commands::tokens_get_pending_items,
            commands::tokens_get_for_order,
            commands::tokens_print,
            commands::tokens_reprint,
            commands::tokens_get_adhoc_groups,
            commands::tokens_print_adhoc,
            commands::orders_create_and_hold,
            commands::orders_update_and_hold,
            commands::orders_list_active,
            commands::orders_get,
            commands::orders_resume,
            commands::orders_transition,
            commands::orders_update_prep_time,
            commands::orders_update_delivery_status,
            commands::orders_cancel,
            commands::orders_pay,
            commands::orders_print_token,
            commands::delivery_platforms_list,
            commands::delivery_platforms_list_active,
            commands::delivery_platforms_add,
            commands::delivery_platforms_update,
            commands::delivery_platforms_set_active,
            commands::delivery_platforms_get_recent_riders,
            commands::attendance_get_employees,
            commands::attendance_get_all_employees,
            commands::attendance_add_employee,
            commands::attendance_update_employee,
            commands::attendance_set_employee_active,
            commands::attendance_check_in,
            commands::attendance_check_out,
            commands::attendance_get_attendance,
            commands::attendance_get_monthly_summary,
            commands::expenses_add_expense,
            commands::expenses_get_expenses,
            commands::expenses_get_expense_categories,
            commands::expenses_get_totals_by_category,
            commands::salary_calculate_salary,
            commands::salary_get_monthly_overview,
            commands::salary_print_monthly_report,
            commands::salary_record_payment,
            commands::salary_get_payment_history,
            commands::dashboard_get_summary,
            commands::customers_list,
            commands::customers_search,
            commands::customers_get,
            commands::customers_add,
            commands::customers_update,
            commands::customers_set_active,
            commands::customers_get_credit_sales,
            commands::customers_get_payments,
            commands::customers_record_payment,
            commands::customers_get_statement,
            commands::customers_get_overdue,
            commands::customers_get_overdue_summary,
            commands::purchasing_list_suppliers,
            commands::purchasing_add_supplier,
            commands::purchasing_update_supplier,
            commands::purchasing_set_supplier_active,
            commands::purchasing_list_orders,
            commands::purchasing_create_order,
            commands::purchasing_update_order,
            commands::purchasing_set_order_status,
            commands::purchasing_get_incoming,
            commands::purchasing_receive_goods,
            commands::purchasing_list_receipts,
            commands::purchasing_record_payment,
            commands::purchasing_list_payments,
            commands::purchasing_get_statement,
            commands::ledger_get_summary,
            commands::stock_adjust,
            commands::stock_list_movements,
            commands::stock_submit_take,
            commands::stock_list_takes,
            commands::stock_get_take,
            commands::stock_generate_barcodes,
            commands::billing_lookup_scale_barcode,
            commands::reports_get_profit_loss,
            commands::reports_get_order_profit,
            commands::reports_get_payment_types,
            commands::reports_get_tax,
            commands::reports_get_voids,
            commands::reports_get_stock_levels,
            commands::reports_get_inventory_usage,
            commands::reports_get_expiry,
            commands::product_owner_get_status,
            commands::product_owner_setup,
            commands::product_owner_login,
            commands::product_owner_logout,
            commands::product_owner_get_modules,
            commands::product_owner_set_module,
            commands::users_list_active,
            commands::auth_login,
            commands::auth_logout,
            commands::users_create,
            commands::users_set_pin,
            commands::users_list_all,
            commands::users_update,
            commands::users_set_active,
            commands::security_verify_area_pin,
            commands::security_revoke_area_access,
            commands::security_get_default_credentials,
            commands::security_set_area_pin,
            commands::security_reset_sales,
            commands::security_replace_default_pins
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|error| {
            startup_log::error(&format!("run() returned a fatal error: {}", startup_log::clip(&error.to_string())));
            // A release build has no attached console, so a fatal startup
            // failure — no writable app-data folder, a database that won't
            // open, a missing WebView2 runtime on Windows, `setup()` erroring
            // for any reason — used to be completely invisible: the process
            // would just exit right after the splash window appeared, with
            // nothing on screen to say why (this is what "opens a dialog and
            // closes automatically, no idea why" on a Windows install turned
            // out to be — not the dialog itself failing, the *app* dying
            // moments later with the real reason going nowhere).
            //
            // `rfd` (not `tauri_plugin_dialog`) specifically because it's
            // fully standalone — it doesn't need a running Tauri app/event
            // loop, so it still works even when the failure happens this
            // early, before `.run()` ever gets an app instance off the
            // ground. Desktop-only: `rfd` has no backend implementation for
            // Android at all (a compile error, not a runtime gap — see
            // Cargo.toml's doc comment), so this falls back to `eprintln!`
            // there, which reaches `adb logcat`.
            #[cfg(desktop)]
            rfd::MessageDialog::new()
                .set_title("Diwan failed to start")
                .set_description(&format!(
                    "{error}\n\nDetails were written to:\n{}",
                    startup_log::active_log_path().display()
                ))
                .set_level(rfd::MessageLevel::Error)
                .show();
            #[cfg(mobile)]
            eprintln!(
                "Diwan failed to start: {}\n\nDetails were written to: {}",
                startup_log::clip(&error.to_string()),
                startup_log::active_log_path().display()
            );
            std::process::exit(1);
        });
}

/// Dedicated Windows print-worker entry point used before initializing Tauri.
#[cfg(target_os = "windows")]
pub fn run_print_worker_if_requested() -> Option<i32> {
    printer::windows_spool::run_worker_if_requested()
}
