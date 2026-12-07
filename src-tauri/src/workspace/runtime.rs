//! The network half: connecting this counter to its business, the first
//! upload or the first download, the background sync loop, and the stock
//! reservation an online sale takes before it is recorded.
//!
//! Nothing here holds the database lock across an `await`: every step reads
//! or writes in its own short `Db` call, so a slow connection never blocks
//! the till.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use super::client::{self, HubLink, Target, WsError};
use super::engine;
use super::hub::{self, Role};
use super::hub_store;
use super::lan;
use super::local;
use super::quota;
use super::media::{self, MediaDirs};
use super::vault;
use crate::db::Db;
use crate::license::runtime::LicenseRuntime;
use crate::session::Session;

/// `WorkspaceInfo` after anything changed.
pub const STATUS_EVENT: &str = "workspace:status";
/// Downloaded changes landed: open screens should reload their data.
pub const APPLIED_EVENT: &str = "workspace:applied";
/// This counter's data was replaced by the business data: sign out.
pub const REPLACED_EVENT: &str = "workspace:replaced";

const PULL_LIMIT: i64 = 1000;
/// A file no record uses is deleted after this long (`media::sweep`).
const MEDIA_GRACE: Duration = Duration::from_secs(24 * 3600);

static ROUND_RUNNING: AtomicBool = AtomicBool::new(false);
/// Whether the last round reached the server.
static ONLINE: AtomicBool = AtomicBool::new(false);
/// A connect / seed / download in progress (the loop stays out of its way).
static SETUP_RUNNING: AtomicBool = AtomicBool::new(false);

fn wake() -> &'static Notify {
    static WAKE: OnceLock<Notify> = OnceLock::new();
    WAKE.get_or_init(Notify::new)
}

fn started() -> Instant {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

/// Milliseconds after `started()` of the last sign of activity: a local
/// write, downloaded changes, or a nudge from a counter nearby.
static LAST_ACTIVITY_MS: AtomicU64 = AtomicU64::new(0);

fn note_activity() {
    LAST_ACTIVITY_MS.store(started().elapsed().as_millis() as u64, Ordering::Relaxed);
}

/// How long the loop waits when nothing wakes it: every 2 seconds while the
/// business is busy, slowing to 30 seconds after an hour of quiet. Most of a
/// day is quiet, so a shared server answers far fewer polls, and a busy
/// counter still sees the others' sales within seconds.
fn poll_interval(idle: Duration) -> Duration {
    match idle.as_secs() {
        0..=59 => Duration::from_secs(2),
        60..=599 => Duration::from_secs(5),
        600..=3599 => Duration::from_secs(15),
        _ => Duration::from_secs(30),
    }
}

fn idle_for() -> Duration {
    started().elapsed().saturating_sub(Duration::from_millis(LAST_ACTIVITY_MS.load(Ordering::Relaxed)))
}

/// What the UI shows: Settings → Business & counters, and the top bar.
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    /// standalone | pending | connected
    pub mode: String,
    /// synced | pending | offline | error | seeding | standalone | setup
    pub state: String,
    pub business_name: Option<String>,
    pub counter_name: Option<String>,
    pub counter_code: Option<String>,
    pub pending: i64,
    pub parked: i64,
    pub last_ok_at: Option<String>,
    pub last_error: Option<String>,
    pub seeding: bool,
    pub counters: Vec<CounterInfo>,
    pub issues: Vec<Issue>,
    /// Wi-Fi sync with a Main Counter.
    pub lan: LanInfo,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LanInfo {
    /// none (sync with the cloud) | main (this is the Main Counter) | counter
    pub role: String,
    pub main_name: Option<String>,
    /// A counter: the Main Counter answered the last round.
    pub main_found: bool,
    pub main_address: Option<String>,
    /// The Main Counter: changes the cloud has not taken yet, and why.
    pub cloud_pending: i64,
    pub cloud_error: Option<String>,
    /// Automatic takeover: the election term, how many counters are on the
    /// network, and whether the Main Counter still sees most of them.
    pub term: i64,
    pub members_seen: usize,
    pub quorum: bool,
}

/// Whether the last round reached the Main Counter (a counter) — or, on the
/// Main Counter, the cloud's last error.
static MAIN_FOUND: AtomicBool = AtomicBool::new(false);
static CLOUD_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// This counter is the Main Counter (read by the heartbeat thread).
static IS_MAIN: AtomicBool = AtomicBool::new(false);

fn lan_info(conn: &Connection) -> Result<LanInfo, rusqlite::Error> {
    let role = hub::role(conn)?;
    let main_name = match &role {
        Role::Cloud => None,
        Role::Main => conn.query_row("SELECT terminal_name FROM sync_state WHERE id = 1", [], |r| r.get(0))?,
        Role::Counter(main) => conn
            .query_row("SELECT name FROM sync_terminals WHERE install_id = ?1", params![main], |r| r.get(0))
            .optional()?
            .or_else(|| Some("Main Counter".into())),
    };
    let main_address: Option<String> = conn.query_row("SELECT hub_addr FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
    let is_main = role == Role::Main;
    Ok(LanInfo {
        role: match role {
            Role::Cloud => "none",
            Role::Main => "main",
            Role::Counter(_) => "counter",
        }
        .into(),
        main_name,
        main_found: !is_main && MAIN_FOUND.load(Ordering::SeqCst),
        main_address: if is_main { None } else { main_address },
        cloud_pending: if is_main && hub_store::is_ready(conn)? { hub_store::pending_upstream(conn)? } else { 0 },
        cloud_error: if is_main { CLOUD_ERROR.lock().ok().and_then(|e| e.clone()) } else { None },
        term: conn.query_row("SELECT lan_term FROM sync_state WHERE id = 1", [], |r| r.get(0))?,
        members_seen: NODE.lock().ok().and_then(|n| n.as_ref().map(|n| n.members(now_ms()))).unwrap_or(0),
        quorum: hub::has_quorum(),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CounterInfo {
    pub code: String,
    pub name: String,
    pub active: bool,
    pub last_seen_at: Option<String>,
    pub this_counter: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub id: i64,
    pub kind: String,
    pub detail: String,
    pub created_at: String,
}

struct StateRow {
    mode: String,
    business_name: Option<String>,
    counter_name: Option<String>,
    counter_code: Option<String>,
    seeding: bool,
    last_ok_at: Option<String>,
    last_error: Option<String>,
    install_id: String,
}

pub fn info(conn: &Connection) -> Result<WorkspaceInfo, rusqlite::Error> {
    let state = conn.query_row(
        "SELECT mode, business_name, terminal_name, terminal_code, seed_pending, last_ok_at, last_error, install_id
           FROM sync_state WHERE id = 1",
        [],
        |row| {
            Ok(StateRow {
                mode: row.get(0)?,
                business_name: row.get(1)?,
                counter_name: row.get(2)?,
                counter_code: row.get(3)?,
                seeding: row.get(4)?,
                last_ok_at: row.get(5)?,
                last_error: row.get(6)?,
                install_id: row.get(7)?,
            })
        },
    )?;
    let StateRow { mode, business_name, counter_name, counter_code, seeding, last_ok_at, last_error, install_id } = state;
    let pending = engine::pending_count(conn)?;
    let parked: i64 = conn.query_row("SELECT COUNT(*) FROM sync_parked", [], |row| row.get(0))?;

    let counters = conn
        .prepare("SELECT code, name, active, last_seen_at, install_id FROM sync_terminals ORDER BY name")?
        .query_map([], |row| {
            Ok(CounterInfo {
                code: row.get(0)?,
                name: row.get(1)?,
                active: row.get(2)?,
                last_seen_at: row.get(3)?,
                this_counter: row.get::<_, String>(4)? == install_id,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut issues = conn
        .prepare("SELECT id, kind, detail, created_at FROM sync_issues WHERE resolved_at IS NULL ORDER BY id DESC LIMIT 50")?
        .query_map([], |row| Ok(Issue { id: row.get(0)?, kind: row.get(1)?, detail: row.get(2)?, created_at: row.get(3)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    let parked_rows = conn
        .prepare("SELECT entity, reason, first_seen FROM sync_parked ORDER BY first_seen LIMIT 20")?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (entity, reason, first_seen) in parked_rows {
        issues.push(Issue {
            id: 0,
            kind: "waiting".into(),
            detail: format!("A {} record from another counter is not applied yet: {reason}.", entity.replace('_', " ")),
            created_at: first_seen,
        });
    }

    let state = match mode.as_str() {
        _ if SETUP_RUNNING.load(Ordering::SeqCst) => "setup",
        "standalone" => "standalone",
        "pending" => "setup",
        _ if seeding => "seeding",
        _ if last_error.is_some() && !ONLINE.load(Ordering::SeqCst) => "offline",
        _ if last_error.is_some() => "error",
        _ if pending > 0 => "pending",
        _ => "synced",
    };
    let lan = lan_info(conn)?;
    // The Main Counter's own data never waits on the network.
    let state = if lan.role == "main" && mode == "connected" && !seeding && pending == 0 { "synced" } else { state };
    Ok(WorkspaceInfo {
        lan,
        mode,
        state: state.into(),
        business_name,
        counter_name,
        counter_code,
        pending,
        parked,
        last_ok_at,
        last_error,
        seeding,
        counters,
        issues,
    })
}

fn db_err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn emit_status(app: &AppHandle) {
    if let Ok(info) = app.state::<Db>().with_conn(info) {
        let _ = app.emit(STATUS_EVENT, &info);
    }
}

fn token(db: &Db) -> Result<Option<String>, String> {
    db.with_conn(vault::read)
        .map_err(db_err)
}

fn require_token(db: &Db) -> Result<String, String> {
    token(db)?.ok_or_else(|| "This counter is not connected to a business yet.".to_string())
}

/// A connected counter's sync was refused for good (its token, its slot or
/// its licence): say so plainly; everything stays queued.
fn record_error(db: &Db, error: &WsError) {
    ONLINE.store(!matches!(error, WsError::Offline(_)), Ordering::SeqCst);
    let message = match error.code() {
        Some("terminal_revoked") | Some("unauthenticated") => {
            "This counter was disconnected from the business. Reconnect it in Settings → Business & counters.".to_string()
        }
        _ => error.to_string(),
    };
    let _ = db.with_conn(|conn| {
        conn.execute(
            "UPDATE sync_state SET last_error = ?1, last_error_at = datetime('now', 'localtime') WHERE id = 1",
            params![crate::startup_log::clip(&message)],
        )
    });
}

/// Outcome of `connect`: what the person has to choose next.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectOutcome {
    /// `upload` (empty business: this counter's data can start it),
    /// `download` (use the business data here), `wait` (another counter is
    /// still uploading), `connected` (already set up — nothing to choose).
    pub next: String,
    pub business_name: String,
    pub counter_name: String,
    pub counters: i64,
    pub max_counters: i64,
    pub plan: Option<String>,
    /// Records on this counter that `download` would replace (they are
    /// backed up first).
    pub local_records: i64,
}

fn local_record_count(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row(
        "SELECT (SELECT COUNT(*) FROM items) + (SELECT COUNT(*) FROM sales) + (SELECT COUNT(*) FROM customers)
              + (SELECT COUNT(*) FROM expenses) + (SELECT COUNT(*) FROM suppliers)",
        [],
        |row| row.get(0),
    )
}

/// Registers this device (which must hold an activated licence) as a counter
/// of the licence's business. Nothing local changes yet beyond remembering
/// the connection; the next step is `upload` or `download`.
pub async fn connect(app: &AppHandle, counter_name: Option<String>) -> Result<ConnectOutcome, String> {
    // One registration at a time: each one issues a new token and cancels the
    // last, so two at once (a double click, two screens) would leave one
    // caller holding a token the server no longer knows.
    let _guard = SetupGuard::take()?;
    let db = app.state::<Db>();
    let license = app.state::<LicenseRuntime>();
    let license_key = db
        .with_conn(|conn| crate::db::license::get(conn).map(|r| r.map(|r| r.license_key)))
        .map_err(db_err)?
        .ok_or("Activate the licence on this device first (Settings → Licence & Sync).")?;
    let fingerprint = license.device_fingerprint()?;
    let mode: String = db.with_conn(|conn| conn.query_row("SELECT mode FROM sync_state WHERE id = 1", [], |row| row.get(0))).map_err(db_err)?;
    // Connected already: re-registering keeps its place (same install id).
    // Otherwise: a fresh identity first (see `engine::fresh_identity`).
    let install_id = if mode == "connected" {
        db.with_conn(local::install_id).map_err(db_err)?
    } else {
        db.with_transaction(|tx| engine::fresh_identity(tx)).map_err(db_err)?
    };
    let name = counter_name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());

    let registration = client::register(&license_key, &fingerprint, &install_id, name.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    // Still connected and still joined (same database): just a new token.
    let next_mode = if mode == "connected" && registration.terminal.joined { "connected" } else { "pending" };
    let local_records = db
        .with_conn(|conn| {
            vault::write(conn, Some(&registration.token))?;
            conn.execute(
                "UPDATE sync_state SET mode = ?1, business_id = ?2, business_name = ?3,
                                       terminal_code = ?4, terminal_name = ?5, last_error = NULL WHERE id = 1",
                params![
                    next_mode,
                    registration.business.id,
                    registration.business.name,
                    registration.terminal.code,
                    registration.terminal.name
                ],
            )?;
            local_record_count(conn)
        })
        .map_err(db_err)?;
    emit_status(app);
    if next_mode == "connected" {
        nudge();
    }

    let business = registration.business;
    Ok(ConnectOutcome {
        next: if next_mode == "connected" {
            "connected"
        } else if business.has_data {
            "download"
        } else if business.seeding {
            "wait"
        } else {
            "upload"
        }
        .into(),
        business_name: business.name,
        counter_name: registration.terminal.name,
        counters: business.counters,
        max_counters: business.max_counters,
        plan: business.plan,
        local_records,
    })
}

struct SetupGuard;
impl SetupGuard {
    fn take() -> Result<Self, String> {
        if SETUP_RUNNING.swap(true, Ordering::SeqCst) {
            return Err("Already setting this counter up — wait for it to finish.".into());
        }
        Ok(SetupGuard)
    }
}
impl Drop for SetupGuard {
    fn drop(&mut self) {
        SETUP_RUNNING.store(false, Ordering::SeqCst);
    }
}

fn require_mode(db: &Db, wanted: &str) -> Result<(), String> {
    let mode: String = db.with_conn(|conn| conn.query_row("SELECT mode FROM sync_state WHERE id = 1", [], |r| r.get(0))).map_err(db_err)?;
    if mode != wanted {
        return Err(match mode.as_str() {
            "connected" => "This counter is already connected to the business.".into(),
            _ => "Connect this counter to the business first.".into(),
        });
    }
    Ok(())
}

/// The business is empty: this counter's data becomes the business data.
pub async fn upload(app: &AppHandle) -> Result<WorkspaceInfo, String> {
    let _guard = SetupGuard::take()?;
    let db = app.state::<Db>();
    require_mode(&db, "pending")?;
    let token = require_token(&db)?;
    client::action(&token, "claim_seed", None).await.map_err(|e| e.to_string())?;
    let queued = db.with_transaction(|tx| engine::start_seed(tx)).map_err(db_err)?;
    crate::startup_log::log(&format!("workspace: seeding the business with {queued} local changes"));
    drop(_guard);
    nudge();
    emit_status(app);
    db.with_conn(info).map_err(db_err)
}

/// Copies the database file aside before it is replaced.
fn backup(app: &AppHandle, db: &Db) -> Result<String, String> {
    let dir = crate::profile::data_dir(app).map_err(db_err)?.join("backups");
    std::fs::create_dir_all(&dir).map_err(db_err)?;
    let path = dir.join(format!("pos-before-business-data-{}.db", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let target = path.to_string_lossy().to_string();
    db.with_conn(|conn| conn.execute("VACUUM INTO ?1", params![target])).map_err(db_err)?;
    Ok(target)
}

/// Replaces this counter's data with the business data. The whole business
/// is downloaded first (into staging tables) and only then applied, in one
/// transaction, after the current database file is backed up. Signs out:
/// the staff accounts are now the business's.
pub async fn download(app: &AppHandle) -> Result<String, String> {
    let _guard = SetupGuard::take()?;
    let db = app.state::<Db>();
    require_mode(&db, "pending")?;
    let token = require_token(&db)?;

    db.with_conn(engine::clear_staging).map_err(db_err)?;
    let mut since = 0;
    let last = loop {
        let page = client::pull(&token, since, PULL_LIMIT).await.map_err(|e| e.to_string())?;
        db.with_transaction(|tx| engine::stage_page(tx, &page)).map_err(db_err)?;
        since = page.cursor;
        if !page.more {
            break page;
        }
    };

    let backup_path = backup(app, &db)?;
    let stats = db
        .try_transaction(|tx| engine::replace_with_staged(tx, &last))
        .map_err(db_err)?
        .map_err(|e| e.to_string())?;
    crate::startup_log::log(&format!(
        "workspace: replaced local data with the business data ({} records, {} waiting); backup at {backup_path}",
        stats.applied, stats.parked
    ));

    if let Err(e) = client::action(&token, "joined", None).await {
        record_error(&db, &e); // retried by the loop
    }
    app.state::<Session>().clear();
    drop(_guard);
    let _ = app.emit(REPLACED_EVENT, ());
    let _ = app.emit(APPLIED_EVENT, ());
    emit_status(app);
    nudge();
    Ok(backup_path)
}

/// Stops syncing. The data stays; only a counter with nothing left to send
/// may disconnect, so no sale is ever stranded.
pub fn disconnect(db: &Db) -> Result<(), String> {
    let pending = db.with_conn(engine::pending_count).map_err(db_err)?;
    if pending > 0 {
        return Err(format!("{pending} change(s) on this counter have not reached the business yet. Sync first, then disconnect."));
    }
    db.with_conn(|conn| {
        vault::write(conn, None)?;
        conn.execute("UPDATE sync_state SET mode = 'standalone', seed_pending = 0, last_error = NULL WHERE id = 1", [])
    })
    .map_err(db_err)?;
    Ok(())
}

pub async fn rename(app: &AppHandle, name: String) -> Result<WorkspaceInfo, String> {
    let db = app.state::<Db>();
    let token = require_token(&db)?;
    let status = client::action(&token, "rename", Some(name.trim())).await.map_err(|e| e.to_string())?;
    db.with_conn(|conn| conn.execute("UPDATE sync_state SET terminal_name = ?1 WHERE id = 1", params![status.terminal.name]))
        .map_err(db_err)?;
    emit_status(app);
    db.with_conn(info).map_err(db_err)
}

/// Wakes the loop for a sync soon (after a local write).
pub fn nudge() {
    note_activity();
    wake().notify_one();
}

pub fn spawn_loop(app: AppHandle) {
    note_activity();
    if let Err(e) = app.state::<Db>().with_conn(vault::migrate) {
        crate::startup_log::warn(&format!("workspace: could not move the counter token to the credential store: {e}"));
    }
    lan::spawn_listener(nudge, on_election_packet);
    spawn_election(app.clone());
    tauri::async_runtime::spawn(async move {
        let mut last_sweep: Option<Instant> = None;
        loop {
            if last_sweep.is_none_or(|t| t.elapsed() >= Duration::from_secs(3600)) {
                last_sweep = Some(Instant::now());
                sweep_media(&app);
            }
            // Whichever comes first: the interval, or a write.
            let _ = tokio::time::timeout(poll_interval(idle_for()), wake().notified()).await;
            // Let a burst of writes (a sale is several) settle into one push.
            tokio::time::sleep(Duration::from_millis(300)).await;
            if let Err(e) = round(&app).await {
                crate::startup_log::warn(&format!("workspace sync: {}", crate::startup_log::clip(&e)));
            }
        }
    });
}

fn media_dirs(app: &AppHandle) -> Result<MediaDirs, String> {
    Ok(MediaDirs::new(&crate::profile::data_dir(app).map_err(db_err)?))
}

/// Deletes photo files no record uses any more (standalone counters too).
fn sweep_media(app: &AppHandle) {
    let Ok(dirs) = media_dirs(app) else { return };
    match app.state::<Db>().with_conn(|conn| media::sweep(conn, &dirs, MEDIA_GRACE)) {
        Ok(0) => {}
        Ok(n) => crate::startup_log::log(&format!("workspace: deleted {n} unused image file(s)")),
        Err(e) => crate::startup_log::warn(&format!("workspace: image clean-up failed: {e}")),
    }
}

/// One sync round: send everything queued, then read everything new.
pub async fn round(app: &AppHandle) -> Result<(), String> {
    if SETUP_RUNNING.load(Ordering::SeqCst) || ROUND_RUNNING.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let result = round_inner(app).await;
    ROUND_RUNNING.store(false, Ordering::SeqCst);
    emit_status(app);
    result
}

async fn round_inner(app: &AppHandle) -> Result<(), String> {
    let db = app.state::<Db>();
    let connected = db.with_conn(local::is_connected).map_err(db_err)?;
    if !connected {
        return Ok(());
    }
    let token = require_token(&db)?;
    db.with_conn(engine::sweep_stale_reservations).map_err(db_err)?;
    let (business_id, install_id) = db
        .with_conn(|conn| conn.query_row("SELECT business_id, install_id FROM sync_state WHERE id = 1", [], |r| Ok((r.get(0)?, r.get::<_, String>(1)?))))
        .map_err(db_err)?;
    lan::set_identity(business_id, &install_id);
    let dirs = media_dirs(app)?;

    let role = db.with_conn(hub::role).map_err(db_err)?;
    IS_MAIN.store(role == Role::Main, Ordering::SeqCst);
    // A former Main Counter first hands the cloud whatever it still holds.
    if role != Role::Main && db.with_conn(hub_store::is_ready).map_err(db_err)? {
        drain_former_hub(&db, &token, &role).await;
    }
    match role {
        Role::Main => return main_round(app, &db, &token, &dirs).await,
        Role::Counter(main) => return counter_round(app, &db, &token, &main, &install_id, &dirs).await,
        Role::Cloud => {
            // Back from Wi-Fi sync: every stock share goes back, and the cursor
            // was the Main Counter's, so the cloud is read again.
            db.with_transaction(|conn| {
                let was_on: Option<String> = conn.query_row("SELECT hub_epoch FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
                if was_on.is_some() {
                    quota::give_back_all(conn)?;
                    conn.execute("UPDATE sync_state SET cursor = 0, hub_epoch = NULL WHERE id = 1", [])?;
                }
                Ok(())
            })
            .map_err(db_err)?;
        }
    }

    let outcome = match upload_media(&db, &token, &dirs).await {
        Ok(()) => sync_with(&db, &token).await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(stats) => {
            ONLINE.store(true, Ordering::SeqCst);
            if stats.pushed > 0 {
                lan::announce();
            }
            let downloaded = download_media(&db, &token, &dirs).await;
            let applied = stats.applied + downloaded;
            if applied > 0 {
                note_activity();
            }
            db.with_conn(|conn| {
                conn.execute(
                    "UPDATE sync_state SET last_ok_at = datetime('now', 'localtime'), last_error = NULL WHERE id = 1",
                    [],
                )
            })
            .map_err(db_err)?;
            if applied > 0 {
                let _ = app.emit(APPLIED_EVENT, ());
            }
            Ok(())
        }
        Err(e) => {
            record_error(&db, &e);
            Err(e.to_string())
        }
    }
}

/// What one `sync_with` did.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SyncStats {
    /// Changes the server took from this counter.
    pub pushed: usize,
    /// Downloaded records applied here.
    pub applied: usize,
}

/// Offers the server the photos and logo this counter's records use, and
/// uploads the ones it lacks — before the records are pushed. A file the
/// server refuses (not an image, too large) is reported once and not
/// offered again; no answer stops the round like any sync error.
pub(crate) async fn upload_media(db: &Db, token: &str, dirs: &MediaDirs) -> Result<(), WsError> {
    upload_media_to(db, &Target::Cloud(token), dirs).await
}

pub(crate) async fn upload_media_to(db: &Db, target: &Target<'_>, dirs: &MediaDirs) -> Result<(), WsError> {
    let local_err = |e: crate::db::DbError| WsError::Server(e.to_string());
    let files = db.with_conn(|conn| media::to_upload(conn, dirs)).map_err(local_err)?;
    for chunk in files.chunks(200) {
        let names: Vec<String> = chunk.iter().map(|f| f.name.clone()).collect();
        let missing = target.media_missing(&names).await?;
        for file in chunk {
            if missing.contains(&file.name) {
                let outcome = match media::upload_bytes(file) {
                    Ok(bytes) => target.media_upload(&file.name, bytes).await,
                    Err(e) => Err(WsError::Refused { status: 422, code: "bad_image".into(), message: e.to_string() }),
                };
                match outcome {
                    Ok(()) => {}
                    Err(WsError::Refused { message, .. }) => {
                        db.with_conn(|conn| {
                            conn.execute(
                                "INSERT INTO sync_issues (kind, detail) VALUES ('media', ?1)",
                                params![format!("A photo could not be shared with the other counters ({}): {message}", file.name)],
                            )
                        })
                        .map_err(local_err)?;
                    }
                    Err(e) => return Err(e),
                }
            }
            db.with_conn(|conn| media::mark_on_server(conn, &file.name)).map_err(local_err)?;
        }
    }
    Ok(())
}

/// Downloads the photos and logo this counter's records name but does not
/// have. Best effort: whatever fails is tried again on a later round.
/// Returns how many files arrived.
pub(crate) async fn download_media(db: &Db, token: &str, dirs: &MediaDirs) -> usize {
    download_media_from(db, &Target::Cloud(token), dirs).await
}

pub(crate) async fn download_media_from(db: &Db, target: &Target<'_>, dirs: &MediaDirs) -> usize {
    let Ok(files) = db.with_conn(|conn| media::to_download(conn, dirs)) else { return 0 };
    let mut arrived = 0;
    for file in files {
        match target.media_fetch(&file.name).await {
            Ok(Some(bytes)) => {
                if let Err(e) = crate::images::write_atomically(&file.path, &bytes) {
                    crate::startup_log::warn(&format!("workspace: could not save {}: {e}", file.name));
                    continue;
                }
                let _ = db.with_conn(|conn| media::mark_on_server(conn, &file.name));
                arrived += 1;
            }
            Ok(None) | Err(WsError::Refused { .. }) => {
                let _ = db.with_conn(|conn| media::mark_unavailable(conn, &file.name));
            }
            Err(_) => break, // offline: next round
        }
    }
    arrived
}

/// Push until the outbox is empty, finish a seed, then pull until caught
/// up.
pub(crate) async fn sync_with(db: &Db, token: &str) -> Result<SyncStats, WsError> {
    sync_target(db, &Target::Cloud(token)).await
}

/// Push until the outbox is empty, then pull until caught up — with the cloud
/// (which also finishes a seed) or with the Main Counter.
pub(crate) async fn sync_target(db: &Db, target: &Target<'_>) -> Result<SyncStats, WsError> {
    let local_err = |e: String| WsError::Server(e);
    let last_error: Option<String> =
        db.with_conn(|conn| conn.query_row("SELECT last_error FROM sync_state WHERE id = 1", [], |r| r.get(0))).map_err(|e| local_err(e.to_string()))?;

    let mut pushed = 0;
    for _ in 0..50 {
        let plan = db.with_conn(|conn| engine::build_push(conn, last_error.as_deref())).map_err(|e| local_err(e.to_string()))?;
        if plan.is_empty() {
            break;
        }
        let response = match (target.push(&plan.body).await, target) {
            // Only a counter that is connected locally gets here, which means
            // it uploaded or downloaded the business data; if the server
            // missed the "joined" that followed a download, send it again.
            (Err(e), Target::Cloud(token)) if e.code() == Some("not_joined") => {
                client::action(token, "joined", None).await?;
                client::push(token, &plan.body).await?
            }
            (other, _) => other?,
        };
        db.with_transaction(|tx| match target {
            Target::Hub(_) => {
                let epoch: Option<String> = tx.query_row("SELECT hub_epoch FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
                engine::ack_push_logged(tx, &plan, &response, &epoch.unwrap_or_default())
            }
            Target::Cloud(_) => engine::ack_push(tx, &plan, &response),
        })
        .map_err(|e| local_err(e.to_string()))?;
        pushed += response.accepted.len() + response.stock_accepted.len() + response.releases_accepted.len();
    }

    let (seeding, pending) = db
        .with_conn(|conn| Ok((conn.query_row("SELECT seed_pending FROM sync_state WHERE id = 1", [], |r| r.get::<_, bool>(0))?, engine::pending_count(conn)?)))
        .map_err(|e| local_err(e.to_string()))?;
    if let (true, 0, Target::Cloud(token)) = (seeding, pending, target) {
        client::action(token, "complete_seed", None).await?;
        db.with_conn(|conn| conn.execute("UPDATE sync_state SET seed_pending = 0 WHERE id = 1", [])).map_err(|e| local_err(e.to_string()))?;
        crate::startup_log::log("workspace: the business data is uploaded; other counters can join");
    }

    let mut applied = 0;
    for _ in 0..100 {
        let since: i64 = db.with_conn(|conn| conn.query_row("SELECT cursor FROM sync_state WHERE id = 1", [], |r| r.get(0))).map_err(|e| local_err(e.to_string()))?;
        let pending = db.with_conn(engine::pending_count).map_err(|e| local_err(e.to_string()))?;
        let page = target.pull(since, PULL_LIMIT, pending, last_error.as_deref()).await?;
        let stats = db.with_transaction(|tx| engine::apply_page(tx, &page)).map_err(|e| local_err(e.to_string()))?;
        applied += stats.applied;
        if !page.more {
            break;
        }
    }
    if let Target::Hub(_) = target {
        // A share above what the Main Counter now wants here goes back to the pool.
        let gave_back = db.with_transaction(|tx| quota::give_back_excess(tx)).map_err(|e| local_err(e.to_string()))?;
        if !gave_back.is_empty() {
            note_activity();
            nudge();
        }
    }
    Ok(SyncStats { pushed, applied })
}

/// Before an online sale is recorded: takes its stock from the central
/// balance. `Ok(Some(key))` — record the sale under this key (also when the
/// server could not be asked: the sale then goes through offline and its
/// stock syncs later). `Ok(None)` — not connected. `Err` — not enough stock
/// across the business; nothing was taken and nothing should be recorded.
pub async fn reserve_for_sale(db: &Db, lines: &[(i64, f64)]) -> Result<Option<String>, String> {
    let prepared = db
        .with_conn(|conn| {
            if !local::is_connected(conn)? {
                return Ok(None);
            }
            let token = vault::read(conn)?;
            let key = format!("sale:{}:{}", local::install_id(conn)?, local::random_hex16());
            conn.execute("INSERT INTO sync_reservations (key, status) VALUES (?1, 'pending')", params![key])?;
            // Items set to "sell only this counter's share" (`quota`), by component for a deal.
            let mut quota_lines = Vec::new();
            for (item_id, qty) in crate::db::deals::expand_stock_lines(conn, lines)? {
                if quota::is_quota_item(conn, item_id)? {
                    quota_lines.push((item_id, qty));
                }
            }
            Ok(Some((key, token, engine::reservation_lines(conn, lines)?, hub::role(conn)?, local::install_id(conn)?, quota_lines)))
        })
        .map_err(db_err)?;
    let Some((key, token, gid_lines, role, me, quota_lines)) = prepared else {
        return Ok(None);
    };
    if gid_lines.is_empty() {
        mark(db, &key, "offline")?;
        return Ok(Some(key));
    }

    let mut reply = ask_for_stock(db, &role, &me, token.as_deref(), &key, &gid_lines).await;

    // The pool is short, but the short items are ones this counter holds a
    // share of: sell those from the share, and reserve only the rest.
    if let Ok(r) = &reply {
        if r.status == "insufficient" && !quota_lines.is_empty() && share_covers(db, &quota_lines, &r.shortages)? {
            let quota_gids = gids_of(db, &quota_lines)?;
            let rest: Vec<(String, f64)> = gid_lines.iter().filter(|(g, _)| !quota_gids.contains(g)).cloned().collect();
            db.with_conn(|c| quota::plan(c, &key, &quota_lines)).map_err(db_err)?;
            if rest.is_empty() {
                mark(db, &key, "offline")?;
                return Ok(Some(key));
            }
            reply = ask_for_stock(db, &role, &me, token.as_deref(), &key, &rest).await;
        }
    }

    match reply {
        Ok(reply) if reply.status == "ok" => {
            db.with_transaction(|tx| engine::confirm_reservation(tx, &key, &reply.taken, &reply.balances)).map_err(db_err)?;
            if role == Role::Main {
                lan::announce(); // the others see the new stock now
            }
            Ok(Some(key))
        }
        Ok(reply) if reply.status == "insufficient" => {
            mark(db, &key, "failed")?;
            let _ = db.with_conn(|c| quota::forget(c, &key));
            db.with_transaction(|tx| engine::refresh_balances(tx, &reply.balances)).map_err(db_err)?;
            let detail = db
                .with_conn(|conn| {
                    let mut parts = Vec::new();
                    for shortage in &reply.shortages {
                        let name: Option<String> = conn
                            .query_row("SELECT name FROM items WHERE gid = ?1", params![shortage.item_gid], |r| r.get(0))
                            .optional()?;
                        let mut part = format!("{} has {} left", name.unwrap_or_else(|| "An item".into()), format_qty(shortage.available));
                        let elsewhere = quota::held_elsewhere(conn, &shortage.item_gid)?;
                        if !elsewhere.is_empty() {
                            let at: Vec<String> = elsewhere.iter().map(|(who, qty)| format!("{} at {who}", format_qty(*qty))).collect();
                            part.push_str(&format!(" here ({} — shared out for offline selling)", at.join(", ")));
                        }
                        parts.push(part);
                    }
                    Ok(parts.join(", "))
                })
                .map_err(db_err)?;
            Err(format!("Not enough stock across the business: {detail}. Another counter may have just sold it."))
        }
        // No answer: record the sale and sync its stock later — unless the
        // business chose to stop selling while a counter is offline, an item
        // must never be sold unchecked, or an item may only be sold from this
        // counter's share and the share is too small.
        Ok(_) | Err(_) => {
            if !quota_lines.is_empty() {
                let short = db
                    .with_conn(|conn| {
                        let mut short = Vec::new();
                        for (item_id, qty) in &quota_lines {
                            let left = quota::left(conn, *item_id)?;
                            if left + 1e-9 < *qty {
                                let name: String = conn.query_row("SELECT name FROM items WHERE id = ?1", params![item_id], |r| r.get(0))?;
                                short.push(format!("{name} ({} left in this counter's share)", format_qty(left)));
                            }
                        }
                        Ok(short)
                    })
                    .map_err(db_err)?;
                if !short.is_empty() {
                    mark(db, &key, "failed")?;
                    let _ = db.with_conn(|c| quota::forget(c, &key));
                    return Err(format!(
                        "Stock can't be checked right now, and this counter may only sell its own share of: {}. Another counter may still have some.",
                        short.join(", ")
                    ));
                }
                db.with_conn(|c| {
                    quota::forget(c, &key)?;
                    quota::plan(c, &key, &quota_lines)
                })
                .map_err(db_err)?;
            }
            let (block, online_only) = db
                .with_conn(|conn| {
                    let block: bool = conn.query_row("SELECT offline_sales = 'block' FROM app_config WHERE id = 1", [], |r| r.get(0))?;
                    let mut names = Vec::new();
                    for (item_id, _) in lines {
                        let row: Option<String> = conn
                            .query_row("SELECT name FROM items WHERE id = ?1 AND online_only = 1", params![item_id], |r| r.get(0))
                            .optional()?;
                        names.extend(row);
                    }
                    Ok((block, names))
                })
                .map_err(db_err)?;
            if block || !online_only.is_empty() {
                mark(db, &key, "failed")?;
                let _ = db.with_conn(|c| quota::forget(c, &key));
                if !online_only.is_empty() && !block {
                    return Err(format!(
                        "{} can only be sold when stock can be checked, and the {} cannot be reached right now. Try again in a moment.",
                        online_only.join(", "),
                        if matches!(role, Role::Counter(_)) { "Main Counter" } else { "business server" }
                    ));
                }
                return Err(OFFLINE_BLOCKED.to_string());
            }
            mark(db, &key, "offline")?;
            Ok(Some(key))
        }
    }
}

/// One reservation from whoever decides stock for this counter: its own hub
/// copy (the Main Counter), the Main Counter over Wi-Fi (an address found
/// earlier; a sale never waits for a scan), or the cloud.
async fn ask_for_stock(db: &Db, role: &Role, me: &str, token: Option<&str>, key: &str, gid_lines: &[(String, f64)]) -> Result<client::Reservation, WsError> {
    match role {
        // Cut off from most counters (another may have been elected): no
        // stock decision here either; the sale is recorded offline.
        Role::Main if !hub::has_quorum() => Err(WsError::Offline("the Main Counter lost touch with most counters".into())),
        Role::Main if db.with_conn(hub_store::is_ready).unwrap_or(false) => db
            .with_transaction(|tx| hub_store::reserve(tx, key, gid_lines))
            .map_err(|e| WsError::Server(e.to_string()))
            .and_then(|v| serde_json::from_value(v).map_err(|e| WsError::Server(e.to_string()))),
        // Straight to where the Main Counter was last seen: no extra round
        // trip per sale (the answer is sealed, so a wrong host cannot fake one).
        Role::Counter(main) => match main_addr(db, main) {
            Some(addr) => {
                let link = HubLink { addr, key: super::lan_crypto::LanKey::from_license_key(&license_key(db).unwrap_or_default()), from: me.to_string() };
                Target::Hub(&link).reserve(key, gid_lines).await
            }
            None => Err(WsError::Offline("Main Counter not found".into())),
        },
        _ => match token {
            Some(token) => client::reserve(token, key, gid_lines).await,
            None => Err(WsError::Offline("no token".into())),
        },
    }
}

fn gids_of(db: &Db, lines: &[(i64, f64)]) -> Result<Vec<String>, String> {
    db.with_conn(|conn| {
        let mut gids = Vec::new();
        for (id, _) in lines {
            if let Some(gid) = conn.query_row("SELECT gid FROM items WHERE id = ?1", params![id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten() {
                gids.push(gid);
            }
        }
        Ok(gids)
    })
    .map_err(db_err)
}

/// Every short item is one this counter may sell from its share, and its
/// share covers the whole quantity.
fn share_covers(db: &Db, quota_lines: &[(i64, f64)], shortages: &[client::Shortage]) -> Result<bool, String> {
    let quota_gids = gids_of(db, quota_lines)?;
    if !shortages.iter().all(|s| quota_gids.contains(&s.item_gid)) {
        return Ok(false);
    }
    db.with_conn(|conn| {
        for (item_id, qty) in quota_lines {
            if quota::left(conn, *item_id)? + 1e-9 < *qty {
                return Ok(false);
            }
        }
        Ok(true)
    })
    .map_err(db_err)
}

pub const OFFLINE_BLOCKED: &str = "This counter can't reach the business server, so stock can't be checked across counters. \
Sales are set to stop while offline (Settings → Business & counters). Check the internet connection and try again.";

// ---------------------------------------------------------------------------
// Wi-Fi sync (see `hub`)
// ---------------------------------------------------------------------------

fn set_cloud_error(error: Option<String>) {
    if let Ok(mut e) = CLOUD_ERROR.lock() {
        *e = error;
    }
}

fn clear_error(db: &Db) -> Result<(), String> {
    db.with_conn(|conn| conn.execute("UPDATE sync_state SET last_ok_at = datetime('now', 'localtime'), last_error = NULL WHERE id = 1", []))
        .map_err(db_err)?;
    Ok(())
}

/// The Main Counter: its own data with its hub copy (no network), then the
/// hub copy with the cloud when there is internet.
async fn main_round(app: &AppHandle, db: &Db, token: &str, dirs: &MediaDirs) -> Result<(), String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    super::hub_server::ensure_started(app);
    ONLINE.store(true, Ordering::SeqCst);

    let mut applied = hub::local_round(db)?;
    match upstream(db, token, dirs).await {
        Ok(from_cloud) => {
            set_cloud_error(None);
            if from_cloud > 0 {
                applied += hub::local_round(db)?;
                lan::announce(); // the cloud brought something: the counters read it now
            }
        }
        Err(e) => set_cloud_error(Some(e.to_string())),
    }
    clear_error(db)?;
    if applied > 0 {
        note_activity();
        let _ = app.emit(APPLIED_EVENT, ());
    }
    Ok(())
}

/// The hub copy and the cloud: photos up, the hub's changes up, the cloud's
/// news down, photos down. Returns how many hub records the cloud changed.
async fn upstream(db: &Db, token: &str, dirs: &MediaDirs) -> Result<usize, WsError> {
    let local_err = |e: crate::db::DbError| WsError::Server(e.to_string());
    upload_media(db, token, dirs).await?;
    for _ in 0..50 {
        let plan = db.with_conn(hub_store::build_upstream).map_err(local_err)?;
        if plan.is_empty() {
            break;
        }
        let response = match client::push(token, &plan.body).await {
            Err(e) if e.code() == Some("not_joined") => {
                client::action(token, "joined", None).await?;
                client::push(token, &plan.body).await?
            }
            other => other?,
        };
        db.with_transaction(|tx| hub_store::ack_upstream(tx, &plan, &response)).map_err(local_err)?;
    }
    let mut changed = 0;
    for _ in 0..100 {
        let since: i64 = db.with_conn(|c| c.query_row("SELECT up_cursor FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0))).map_err(local_err)?;
        let pending = db.with_conn(hub_store::pending_upstream).map_err(local_err)?;
        let page = client::pull_reporting(token, since, PULL_LIMIT, pending, None).await?;
        changed += db.with_transaction(|tx| hub_store::apply_upstream(tx, &page)).map_err(local_err)?;
        if !page.more {
            break;
        }
    }
    download_media(db, token, dirs).await;
    Ok(changed)
}

/// A counter that was the Main Counter: gives the cloud what the hub copy
/// still holds, then drops the copy. Until the cloud has it all (no
/// internet) the copy stays and this is tried again every round.
async fn drain_former_hub(db: &Db, token: &str, role: &Role) {
    IS_MAIN.store(false, Ordering::SeqCst);
    let result: Result<(), WsError> = async {
        let local_err = |e: crate::db::DbError| WsError::Server(e.to_string());
        for _ in 0..50 {
            let plan = db.with_conn(hub_store::build_upstream).map_err(local_err)?;
            if plan.is_empty() {
                break;
            }
            let response = client::push(token, &plan.body).await?;
            db.with_transaction(|tx| hub_store::ack_upstream(tx, &plan, &response)).map_err(local_err)?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        set_cloud_error(Some(e.to_string()));
        return;
    }
    let to_cloud = *role == Role::Cloud;
    let cleared = db.with_transaction(|tx| {
        if hub_store::pending_upstream(tx)? > 0 {
            return Ok(false);
        }
        let up_cursor: i64 = tx.query_row("SELECT up_cursor FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0))?;
        hub_store::clear(tx)?;
        // Back on the cloud: this counter is in step with it up to where the
        // hub read it. Under another Main Counter: it reads that one afresh.
        if to_cloud {
            tx.execute("UPDATE sync_state SET cursor = ?1, hub_epoch = NULL WHERE id = 1", params![up_cursor])?;
        } else {
            tx.execute("UPDATE sync_state SET hub_epoch = NULL WHERE id = 1", [])?;
        }
        Ok(true)
    });
    if let Ok(true) = cleared {
        set_cloud_error(None);
        crate::startup_log::log("workspace: this counter is no longer the Main Counter; its hub copy reached the cloud and was dropped");
    }
}

/// A counter: sync with the Main Counter over the shop network.
async fn counter_round(app: &AppHandle, db: &Db, token: &str, main: &str, me: &str, dirs: &MediaDirs) -> Result<(), String> {
    let Some(link) = find_main(db, main, me, true).await else {
        MAIN_FOUND.store(false, Ordering::SeqCst);
        let error = WsError::Offline(
            "The Main Counter is not reachable on this network. Sales are saved on this counter and sync when it is back.".into(),
        );
        record_error(db, &error);
        return Err(error.to_string());
    };
    let target = Target::Hub(&link);
    let hello = match client::hub_hello(&link, Duration::from_secs(3)).await {
        Ok(hello) => hello,
        Err(e) => {
            MAIN_FOUND.store(false, Ordering::SeqCst);
            record_error(db, &e);
            return Err(e.to_string());
        }
    };
    MAIN_FOUND.store(true, Ordering::SeqCst);
    // First time on this Main Counter (or it rebuilt its copy): read it all.
    let first_time = db
        .with_conn(|conn| {
            let current: Option<String> = conn.query_row("SELECT hub_epoch FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
            Ok(current.is_none())
        })
        .map_err(db_err)?;
    if first_time {
        // Coming from the cloud: hand it what is queued here first, if it can
        // be reached, so nothing reserved there is counted again here.
        let _ = sync_with(db, token).await;
    }
    adopt_hub_epoch(db, &hello).map_err(db_err)?;

    let outcome = match upload_media_to(db, &target, dirs).await {
        Ok(()) => sync_target(db, &target).await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(stats) => {
            ONLINE.store(true, Ordering::SeqCst);
            let applied = stats.applied + download_media_from(db, &target, dirs).await;
            clear_error(db)?;
            if applied > 0 {
                note_activity();
                let _ = app.emit(APPLIED_EVENT, ());
            }
            Ok(())
        }
        Err(e) => {
            if matches!(e, WsError::Offline(_)) {
                MAIN_FOUND.store(false, Ordering::SeqCst);
            }
            record_error(db, &e);
            Err(e.to_string())
        }
    }
}

/// A Main Counter with another epoch than the one this counter read: read it
/// from the start, and if it took over from the one this counter used, send
/// again what that one got after the new one last read it.
pub(crate) fn adopt_hub_epoch(db: &Db, hello: &client::HubHello) -> Result<(), crate::db::DbError> {
    db.with_transaction(|tx| {
        let current: Option<String> = tx.query_row("SELECT hub_epoch FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
        if current == hello.epoch || hello.epoch.is_none() {
            return Ok(());
        }
        let took_over_from_ours = matches!((&current, &hello.parent), (Some(old), Some(parent)) if &parent.epoch == old);
        if let (true, Some(old), Some(parent)) = (took_over_from_ours, &current, &hello.parent) {
            let queued = engine::requeue_after_takeover(tx, old, parent.cursor)?;
            if queued > 0 {
                crate::startup_log::log(&format!("workspace: sending {queued} change(s) again to the new Main Counter"));
            }
        } else if current.is_some() {
            // A Main Counter that knows nothing of the shares handed out before.
            quota::give_back_all(tx)?;
        }
        tx.execute("UPDATE sync_state SET cursor = 0, hub_epoch = ?1 WHERE id = 1", params![hello.epoch])?;
        Ok(())
    })
}

/// When the last network scan ran (one at most every 30 seconds).
static LAST_SCAN_MS: AtomicU64 = AtomicU64::new(0);

/// Finds the Main Counter: where its heartbeat came from, where it was last
/// time, and (when `may_scan`) every address of this network. Never an
/// address typed by a person: the router may change it at any time.
async fn find_main(db: &Db, main: &str, me: &str, may_scan: bool) -> Option<HubLink> {
    let (license, last): (Option<String>, Option<String>) = db
        .with_conn(|conn| {
            let license = crate::db::license::get(conn)?.map(|l| l.license_key);
            let last = conn.query_row("SELECT hub_addr FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
            Ok((license, last))
        })
        .ok()?;
    let license = license?;
    let link = |addr: String| HubLink { addr, key: super::lan_crypto::LanKey::from_license_key(&license), from: me.to_string() };
    let my_term: i64 = db.with_conn(|c| c.query_row("SELECT lan_term FROM sync_state WHERE id = 1", [], |r| r.get(0))).unwrap_or(0);
    // The one this counter follows, or one elected since (a higher term) —
    // how a phone, which hears no election, learns of a takeover.
    let is_it = |hello: &client::HubHello| hello.main && (hello.install == main || hello.term as i64 > my_term);

    let mut candidates = Vec::new();
    if let Some(ip) = lan::hub_heard(main, Duration::from_secs(10)) {
        candidates.push(format!("{ip}:{}", hub::PORT));
    }
    if let Some(last) = last.filter(|l| !candidates.contains(l)) {
        candidates.push(last);
    }
    for addr in candidates {
        let candidate = link(addr.clone());
        if let Ok(h) = client::hub_hello(&candidate, Duration::from_millis(1200)).await {
            if is_it(&h) {
                remember_main_addr(db, &addr);
                follow_if_new(db, &h);
                return Some(candidate);
            }
        }
    }
    if !may_scan {
        return None;
    }
    let now = started().elapsed().as_millis() as u64;
    let last_scan = LAST_SCAN_MS.load(Ordering::Relaxed);
    if last_scan != 0 && now.saturating_sub(last_scan) < 30_000 {
        return None;
    }
    LAST_SCAN_MS.store(now.max(1), Ordering::Relaxed);
    let own = lan::local_ipv4()?;
    let [a, b, c, _] = own.octets();
    let mut scans = tokio::task::JoinSet::new();
    // This computer's own address too: with test profiles (`profile`) the
    // Main Counter may be another window on the same machine.
    let addresses = (1..=254u8).map(|host| format!("{a}.{b}.{c}.{host}")).chain(std::iter::once("127.0.0.1".to_string()));
    for ip in addresses {
        let candidate = link(format!("{ip}:{}", hub::PORT));
        let main = main.to_string();
        scans.spawn(async move {
            match client::hub_hello(&candidate, Duration::from_millis(900)).await {
                Ok(h) if h.main && (h.install == main || h.term as i64 > my_term) => Some((candidate, h)),
                _ => None,
            }
        });
    }
    while let Some(result) = scans.join_next().await {
        if let Ok(Some((found, hello))) = result {
            scans.abort_all();
            remember_main_addr(db, &found.addr);
            follow_if_new(db, &hello);
            crate::startup_log::log(&format!("workspace: found the Main Counter at {} by scanning the network", found.addr));
            return Some(found);
        }
    }
    None
}

/// Where the Main Counter was heard or last answered.
fn main_addr(db: &Db, main: &str) -> Option<String> {
    if let Some(ip) = lan::hub_heard(main, Duration::from_secs(10)) {
        return Some(format!("{ip}:{}", hub::PORT));
    }
    db.with_conn(|conn| conn.query_row("SELECT hub_addr FROM sync_state WHERE id = 1", [], |r| r.get(0))).ok().flatten()
}

fn license_key(db: &Db) -> Option<String> {
    db.with_conn(|conn| crate::db::license::get(conn).map(|l| l.map(|l| l.license_key))).ok().flatten()
}

/// A Main Counter of a newer term than the one in the settings: follow it.
fn follow_if_new(db: &Db, hello: &client::HubHello) {
    let _ = db.with_conn(|conn| {
        let current = hub::main_install(conn)?;
        if current.as_deref() != Some(hello.install.as_str()) {
            follow(conn, &hello.install, hello.term)?;
        }
        Ok(())
    });
}

/// Records `main` as the Main Counter of `term` here only (every counter
/// learns it by itself; the new Main Counter's own change is the one that
/// travels).
fn follow(conn: &Connection, main: &str, term: u64) -> Result<(), rusqlite::Error> {
    local::set_applying(conn, true)?;
    conn.execute("UPDATE app_config SET lan_hub = ?1 WHERE id = 1", params![main])?;
    local::set_applying(conn, false)?;
    conn.execute("UPDATE sync_state SET lan_term = MAX(lan_term, ?1) WHERE id = 1", params![term as i64])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Automatic takeover: the election loop (`election`)
// ---------------------------------------------------------------------------

use super::election::{Action, Msg, Node};

static NODE: std::sync::Mutex<Option<Node>> = std::sync::Mutex::new(None);
/// The latest counter of each sender, so a recorded packet played back later is ignored.
static LAST_SEQ: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);
static ELECTION_APP: OnceLock<AppHandle> = OnceLock::new();
const ELECTION_AAD: &str = "diwan-election-v1";

fn now_ms() -> u64 {
    started().elapsed().as_millis() as u64
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn election_key(db: &Db) -> Option<super::lan_crypto::LanKey> {
    db.with_conn(hub::lan_key).ok().flatten()
}

/// Opens one packet from the network and hands it to the election.
fn on_election_packet(body: &[u8], ip: std::net::IpAddr) {
    let Some(app) = ELECTION_APP.get() else { return };
    let db = app.state::<Db>();
    let Some(key) = election_key(&db) else { return };
    let msg = {
        let Ok(mut seen) = LAST_SEQ.lock() else { return };
        match open_packet(&key, body, seen.get_or_insert_with(Default::default)) {
            Some(msg) => msg,
            None => return,
        }
    };
    if let Msg::Hub { from, .. } = &msg {
        lan::remember_hub(from.clone(), ip);
    }
    let actions = {
        let Ok(mut guard) = NODE.lock() else { return };
        match guard.as_mut() {
            Some(node) => node.on_msg(&msg, now_ms()),
            None => return,
        }
    };
    execute(&db, actions);
}

/// One sealed election packet: the message, unless it was not sealed with
/// this business's key or is not newer than the last one from its sender
/// (a recorded packet played back later).
fn open_packet(key: &super::lan_crypto::LanKey, body: &[u8], seen: &mut std::collections::HashMap<String, u64>) -> Option<Msg> {
    let (_, plain) = key.open(ELECTION_AAD, body)?;
    let envelope = serde_json::from_slice::<serde_json::Value>(&plain).ok()?;
    let seq = envelope["seq"].as_u64()?;
    let msg = serde_json::from_value::<Msg>(envelope["msg"].clone()).ok()?;
    let from = match &msg {
        Msg::Hub { from, .. } | Msg::Member { from, .. } | Msg::Elect { from, .. } | Msg::Vote { from, .. } => from.clone(),
    };
    if seen.get(&from).is_some_and(|last| *last >= seq) {
        return None;
    }
    seen.insert(from, seq);
    Some(msg)
}

/// Carries out what the election decided.
fn execute(db: &Db, actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Send(msg) => {
                if let Some(key) = election_key(db) {
                    let envelope = serde_json::json!({ "seq": wall_ms(), "msg": msg });
                    let (_, sealed) = key.seal(ELECTION_AAD, envelope.to_string().as_bytes());
                    lan::broadcast_packet(&sealed);
                }
            }
            Action::Persist { term, voted_for } => {
                let _ = db.with_conn(|c| c.execute("UPDATE sync_state SET lan_term = ?1, lan_voted = ?2 WHERE id = 1", params![term as i64, voted_for]));
            }
            Action::BecomeMain { term } => {
                crate::startup_log::log(&format!("workspace: elected Main Counter for term {term}"));
                let _ = db.with_conn(|c| {
                    let me = local::install_id(c)?;
                    c.execute("UPDATE sync_state SET lan_term = ?1 WHERE id = 1", params![term as i64])?;
                    // Queued: this is the change that tells the cloud and late counters.
                    c.execute("UPDATE app_config SET lan_hub = ?1 WHERE id = 1", params![me])
                });
                nudge();
            }
            Action::Follow { main, term } => {
                crate::startup_log::log(&format!("workspace: following the Main Counter of term {term}"));
                let _ = db.with_conn(|c| follow(c, &main, term));
                MAIN_FOUND.store(false, Ordering::SeqCst);
                nudge();
            }
            Action::StepDown { term } => {
                crate::startup_log::log(&format!("workspace: another counter is Main Counter (term {term}); this one steps down"));
                IS_MAIN.store(false, Ordering::SeqCst);
            }
        }
    }
}

/// The election's clock: every quarter second, with the node's view of this
/// counter refreshed from the database every two seconds. Desktop only (a
/// phone cannot hear or send broadcasts; it follows whichever Main Counter
/// answers with the highest term, see `find_main`).
fn spawn_election(app: AppHandle) {
    if cfg!(any(target_os = "android", target_os = "ios")) || ELECTION_APP.set(app.clone()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("workspace-election".into()).spawn(move || {
        let db = app.state::<Db>();
        let mut ticks: u64 = 0;
        loop {
            if ticks % 8 == 0 {
                refresh_node(&db);
            }
            ticks += 1;
            let (actions, quorum) = {
                let mut guard = NODE.lock().unwrap_or_else(|p| p.into_inner());
                match guard.as_mut() {
                    Some(node) => {
                        let now = now_ms();
                        let actions = node.tick(now);
                        (actions, !node.is_main() || node.has_quorum(now))
                    }
                    None => (Vec::new(), true),
                }
            };
            hub::set_quorum(quorum);
            execute(&db, actions);
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

fn refresh_node(db: &Db) {
    let state = db.with_conn(|c| {
        if !local::is_connected(c)? {
            return Ok(None);
        }
        let (term, voted, members, data_term, cursor): (i64, Option<String>, i64, i64, i64) = c.query_row(
            "SELECT lan_term, lan_voted, lan_members, hub_data_term, cursor FROM sync_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        Ok(Some((local::install_id(c)?, hub::main_install(c)?, term.max(0) as u64, voted, members.max(0) as usize, data_term.max(0) as u64, cursor)))
    });
    let Ok(guard) = NODE.lock() else { return };
    let mut guard = guard;
    let Ok(Some((me, main, term, voted, members, data_term, cursor))) = state else {
        *guard = None; // not connected: no part in elections
        return;
    };
    let node = match guard.as_mut() {
        Some(node) if node.me == me => node,
        _ => guard.insert(Node::new(&me, term, voted, main.clone(), now_ms())),
    };
    node.main = main;
    node.term = node.term.max(term);
    node.known_members = node.known_members.max(members);
    // The Main Counter's data is the freshest there is.
    let is_main = node.is_main();
    node.data_term = if is_main { node.term } else { data_term };
    node.cursor = if is_main { i64::MAX } else { cursor };
    let seen = node.members(now_ms());
    drop(guard);
    if seen > members {
        let _ = db.with_conn(|c| c.execute("UPDATE sync_state SET lan_members = ?1 WHERE id = 1", params![seen as i64]));
    }
}

fn remember_main_addr(db: &Db, addr: &str) {
    let _ = db.with_conn(|conn| conn.execute("UPDATE sync_state SET hub_addr = ?1 WHERE id = 1 AND hub_addr IS NOT ?1", params![addr]));
}

/// Makes this counter the Main Counter, or ends that (`hub::set_main`).
pub fn set_main(app: &AppHandle, on: bool) -> Result<WorkspaceInfo, String> {
    let db = app.state::<Db>();
    db.with_conn(|conn| {
        if !local::is_connected(conn)? {
            return Ok(Err("Connect this counter to the business first (Settings → Business & counters).".to_string()));
        }
        Ok(hub::set_main(conn, on))
    })
    .map_err(db_err)??;
    // A new term, so the old Main Counter (if any) steps down and every
    // counter follows this one.
    // Lock order is always database, then election node — never both here.
    let actions = {
        let mut guard = NODE.lock().map_err(db_err)?;
        match guard.as_mut() {
            Some(node) if on => {
                node.main = Some(node.me.clone());
                Some(node.force_main(now_ms()))
            }
            Some(node) => {
                node.main = None;
                Some(Vec::new())
            }
            None => None,
        }
    };
    match actions {
        Some(actions) => execute(&db, actions),
        None if on => {
            db.with_conn(|c| c.execute("UPDATE sync_state SET lan_term = lan_term + 1 WHERE id = 1", [])).map_err(db_err)?;
        }
        None => {}
    }
    nudge();
    emit_status(app);
    db.with_conn(info).map_err(db_err)
}

fn format_qty(qty: f64) -> String {
    if qty.fract() == 0.0 {
        format!("{qty:.0}")
    } else {
        format!("{qty:.2}")
    }
}

fn mark(db: &Db, key: &str, status: &str) -> Result<(), String> {
    db.with_conn(|conn| conn.execute("UPDATE sync_reservations SET status = ?1 WHERE key = ?2", params![status, key]))
        .map_err(db_err)?;
    Ok(())
}

/// Runs a sale's write with its stock changes tagged by `key` and marks the
/// reservation used, all inside the sale's own transaction.
pub fn record_sale<T, E: From<rusqlite::Error>>(
    tx: &rusqlite::Transaction,
    key: Option<&str>,
    write: impl FnOnce(&rusqlite::Transaction) -> Result<T, E>,
) -> Result<T, E> {
    let Some(key) = key else {
        return write(tx);
    };
    local::set_stock_tag(tx, Some(key))?;
    tx.execute("UPDATE sync_reservations SET status = 'used' WHERE key = ?1", params![key])?;
    let result = write(tx)?;
    local::set_stock_tag(tx, None)?;
    // What the sale takes from this counter's own shares, in the same transaction.
    quota::commit(tx, key)?;
    Ok(result)
}

/// The sale was not recorded after all: give its reservation back.
pub fn abandon_sale(db: &Db, key: &str) {
    let _ = db.with_conn(|conn| quota::forget(conn, key));
    if let Err(e) = db.with_conn(|conn| engine::release_reservation(conn, key)) {
        crate::startup_log::warn(&format!("workspace: could not queue a stock release: {e}"));
    }
    nudge();
}

#[cfg(test)]
mod poll_tests {
    use super::*;

    #[test]
    fn an_election_packet_opens_once_and_only_with_the_business_key() {
        let key = crate::workspace::lan_crypto::LanKey::from_license_key("DWN-EL-1");
        let seal = |seq: u64| {
            let envelope = serde_json::json!({ "seq": seq, "msg": Msg::Hub { from: "main".into(), term: 3 } });
            key.seal(ELECTION_AAD, envelope.to_string().as_bytes()).1
        };
        let mut seen = std::collections::HashMap::new();
        assert_eq!(open_packet(&key, &seal(100), &mut seen), Some(Msg::Hub { from: "main".into(), term: 3 }));
        assert_eq!(open_packet(&key, &seal(100), &mut seen), None, "a replayed packet is ignored");
        assert_eq!(open_packet(&key, &seal(90), &mut seen), None, "an older one too");
        assert!(open_packet(&key, &seal(101), &mut seen).is_some());
        let stranger = crate::workspace::lan_crypto::LanKey::from_license_key("DWN-OTHER");
        assert_eq!(open_packet(&stranger, &seal(200), &mut seen), None, "another business cannot vote or pose as the Main Counter");
    }

    #[test]
    fn a_busy_business_is_polled_every_2_seconds_and_a_quiet_one_backs_off_to_30() {
        let at = |secs| poll_interval(Duration::from_secs(secs)).as_secs();
        assert_eq!((at(0), at(59)), (2, 2));
        assert_eq!((at(60), at(599)), (5, 5));
        assert_eq!((at(600), at(3599)), (15, 15));
        assert_eq!(at(3600 * 8), 30);
    }
}
