//! Wi-Fi sync: which counter is the Main Counter, how it syncs its own data
//! with its hub copy (`hub_store`) without the network, and what it answers
//! the other counters (`hub_server` on desktop, `client::HubLink` on the
//! other side).
//!
//! The business picks one Main Counter (`app_config.lan_hub`, a shared
//! setting). Every other counter then syncs only with it, over the shop's
//! network; the Main Counter keeps the cloud up to date whenever it has
//! internet. With no Main Counter set, counters sync with the cloud directly,
//! as before.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::engine::{self, PullPage, PushResponse};
use super::hub_store;
use super::lan_crypto::LanKey;
use super::local;
use super::media::MediaDirs;
use crate::db::Db;

/// Whether this Main Counter still sees a majority of the counters
/// (`election::Node::has_quorum`), set by the election loop. Without it, it
/// does not decide stock: another one may have been elected meanwhile.
static QUORUM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn has_quorum() -> bool {
    QUORUM.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn set_quorum(ok: bool) {
    QUORUM.store(ok, std::sync::atomic::Ordering::SeqCst);
}

/// TCP port the Main Counter listens on (UDP 47291 is the nudge/heartbeat).
pub const PORT: u16 = 47_292;
/// Largest request body (a photo, base64 inside JSON).
pub const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_PHOTO: usize = 6 * 1024 * 1024;

/// This counter's part in Wi-Fi sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// No Main Counter: sync with the cloud.
    Cloud,
    /// This is the Main Counter.
    Main,
    /// Sync with the Main Counter whose install id this is.
    Counter(String),
}

pub fn main_install(conn: &Connection) -> Result<Option<String>, rusqlite::Error> {
    let main: Option<String> = conn.query_row("SELECT lan_hub FROM app_config WHERE id = 1", [], |r| r.get(0)).optional()?.flatten();
    Ok(main.filter(|m| !m.trim().is_empty()))
}

pub fn role(conn: &Connection) -> Result<Role, rusqlite::Error> {
    Ok(match main_install(conn)? {
        None => Role::Cloud,
        Some(main) if main == local::install_id(conn)? => Role::Main,
        Some(main) => Role::Counter(main),
    })
}

pub fn lan_key(conn: &Connection) -> Result<Option<LanKey>, rusqlite::Error> {
    Ok(crate::db::license::get(conn)?.map(|l| LanKey::from_license_key(&l.license_key)))
}

/// The Main Counter's own data in step with its hub copy: its changes in,
/// everyone else's out. No network; one transaction per step.
pub fn local_round(db: &Db) -> Result<usize, String> {
    let e = |e: crate::db::DbError| e.to_string();
    db.with_transaction(|tx| {
        let (term, was_on, cursor, up): (i64, Option<String>, i64, Option<i64>) = tx.query_row(
            "SELECT lan_term, hub_epoch, cursor, hub_up_cursor FROM sync_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let term = term.max(0) as u64;
        if !hub_store::is_ready(tx)? || hub_store::term(tx)? != Some(term) {
            // Taking over: what this counter gave the old Main Counter after
            // it last read it goes into the new copy too.
            if let Some(old) = &was_on {
                engine::requeue_after_takeover(tx, old, cursor)?;
            }
            let takeover = hub_store::Takeover { term, parent_epoch: was_on.clone(), parent_cursor: was_on.as_ref().map(|_| cursor), up_cursor: up };
            let epoch = hub_store::bootstrap_for(tx, &takeover)?;
            crate::startup_log::log(&format!("workspace: this counter is now the Main Counter (term {term}, hub {epoch})"));
        }
        Ok(())
    })
    .map_err(e)?;
    let me = db.with_conn(local::install_id).map_err(e)?;
    for _ in 0..50 {
        let done = db
            .with_transaction(|tx| {
                let plan = engine::build_push(tx, None)?;
                if plan.is_empty() {
                    return Ok(true);
                }
                let answer = hub_store::push(tx, &plan.body, &counter_name(tx, &me)?)?;
                let response: PushResponse = serde_json::from_value(answer).unwrap_or_default();
                let epoch = hub_store::epoch(tx)?.unwrap_or_default();
                engine::ack_push_logged(tx, &plan, &response, &epoch)?;
                Ok(false)
            })
            .map_err(e)?;
        if done {
            break;
        }
    }
    // Share stock out for offline selling (only with a majority: a cut-off
    // Main Counter must not hand out stock another may be deciding).
    if has_quorum() {
        let shared = db
            .with_transaction(|tx| {
                let members = hub_store::recent_members(tx)?;
                hub_store::rebalance_quotas(tx, &members)
            })
            .map_err(e)?;
        if shared > 0 {
            super::lan::announce();
        }
    }
    let mut applied = 0;
    for _ in 0..100 {
        let more = db
            .with_transaction(|tx| {
                let since: i64 = tx.query_row("SELECT cursor FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
                let page: PullPage = serde_json::from_value(hub_store::pull(tx, since, 1000)?).unwrap_or_default();
                applied += engine::apply_page(tx, &page)?.applied;
                Ok(page.more)
            })
            .map_err(e)?;
        if !more {
            break;
        }
    }
    // This counter's own shares: give back what is above its target.
    db.with_transaction(|tx| super::quota::give_back_excess(tx).map(|_| ())).map_err(e)?;
    Ok(applied)
}

/// The counter's name for messages ("Counter 2"), from its install id.
fn counter_name(conn: &Connection, install: &str) -> Result<String, rusqlite::Error> {
    let name: Option<String> =
        conn.query_row("SELECT name FROM sync_terminals WHERE install_id = ?1", params![install], |r| r.get(0)).optional()?;
    Ok(name.unwrap_or_else(|| "a counter".into()))
}

/// A refusal the other counter shows: HTTP status, code, message.
pub type Refusal = (u16, &'static str, String);

/// Answers one request from another counter (already opened and checked).
/// Returns the answer and whether data changed (so the others are nudged).
pub fn handle(db: &Db, dirs: &MediaDirs, path: &str, body: &Value, from: &str) -> Result<(Value, bool), Refusal> {
    let internal = |e: crate::db::DbError| (500, "internal", e.to_string());
    let (is_main, epoch, install, business, term, parent) = db
        .with_conn(|conn| {
            let business: Option<String> = conn.query_row("SELECT business_name FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
            let parent: Option<(Option<String>, Option<i64>)> =
                conn.query_row("SELECT parent_epoch, parent_cursor FROM sync_hub_meta WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let parent = parent.and_then(|(e, c)| e.map(|e| json!({ "epoch": e, "cursor": c.unwrap_or(0) })));
            Ok((role(conn)? == Role::Main, hub_store::epoch(conn)?, local::install_id(conn)?, business, hub_store::term(conn)?.unwrap_or(0), parent))
        })
        .map_err(internal)?;
    if path == "/hello" {
        return Ok((json!({ "install": install, "main": is_main, "epoch": epoch, "business": business, "term": term, "parent": parent }), false));
    }
    if !is_main || epoch.is_none() {
        return Err((409, "not_main", "This counter is not the Main Counter (any more).".into()));
    }
    if !from.is_empty() {
        db.with_conn(|c| hub_store::seen(c, from)).map_err(internal)?;
    }
    match path {
        "/push" => {
            let answer = db.with_transaction(|tx| hub_store::push(tx, body, &counter_name(tx, from)?)).map_err(internal)?;
            let changed = ["accepted", "stock_accepted", "releases_accepted"].iter().any(|k| answer[k].as_array().is_some_and(|a| !a.is_empty()));
            Ok((answer, changed))
        }
        "/pull" => {
            let since = body["since"].as_i64().unwrap_or(0);
            let limit = body["limit"].as_i64().unwrap_or(1000);
            Ok((db.with_conn(|conn| hub_store::pull(conn, since, limit)).map_err(internal)?, false))
        }
        "/reserve" => {
            if !has_quorum() {
                return Err((409, "no_quorum", "The Main Counter has lost touch with most counters, so it is not deciding stock right now.".into()));
            }
            let key = body["key"].as_str().unwrap_or_default();
            if key.len() < 8 || key.len() > 100 {
                return Err((422, "bad_request", "Invalid reservation key.".into()));
            }
            let lines: Vec<(String, f64)> = body["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| Some((l["item_gid"].as_str()?.to_string(), l["qty"].as_f64()?)))
                .collect();
            let answer = db.with_transaction(|tx| hub_store::reserve(tx, key, &lines)).map_err(internal)?;
            let changed = answer["status"] == "ok";
            Ok((answer, changed))
        }
        "/media/missing" => {
            let missing: Vec<&str> = body["names"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|name| media_path(dirs, name).is_some_and(|p| !p.is_file()))
                .collect();
            Ok((json!({ "missing": missing }), false))
        }
        "/media/upload" => {
            let name = body["name"].as_str().unwrap_or_default();
            let path = media_path(dirs, name).ok_or((422, "bad_request", "Invalid file name.".into()))?;
            let bytes = BASE64
                .decode(body["data"].as_str().unwrap_or_default())
                .map_err(|_| (422, "bad_request", "Invalid file.".to_string()))?;
            if bytes.is_empty() || bytes.len() > MAX_PHOTO {
                return Err((422, "bad_request", "The photo is empty or too large.".into()));
            }
            crate::images::write_atomically(&path, &bytes).map_err(|e| (500, "internal", e.to_string()))?;
            Ok((json!({ "ok": true }), false))
        }
        "/media/fetch" => {
            let name = body["name"].as_str().unwrap_or_default();
            let data = media_path(dirs, name).and_then(|p| std::fs::read(p).ok()).map(|b| BASE64.encode(b));
            Ok((json!({ "data": data }), false))
        }
        _ => Err((404, "not_found", "Unknown request.".into())),
    }
}

/// Where a shared file of this name lives here, if the name is valid.
pub fn media_path(dirs: &MediaDirs, name: &str) -> Option<std::path::PathBuf> {
    if !crate::images::is_valid_name(name) {
        return None;
    }
    Some(if name.starts_with("logo-") { dirs.logo.join(name) } else { dirs.items.join(name) })
}

/// Makes this counter the Main Counter (`true`) or ends that (`false`).
/// Ending it is refused while the hub still holds changes the cloud does not
/// have, so nothing a counter sold over Wi-Fi is left behind.
pub fn set_main(conn: &Connection, on: bool) -> Result<(), String> {
    if on {
        let me = local::install_id(conn).map_err(|e| e.to_string())?;
        conn.execute("UPDATE app_config SET lan_hub = ?1 WHERE id = 1", params![me]).map_err(|e| e.to_string())?;
        return Ok(());
    }
    if role(conn).map_err(|e| e.to_string())? == Role::Main && hub_store::is_ready(conn).map_err(|e| e.to_string())? {
        let waiting = hub_store::pending_upstream(conn).map_err(|e| e.to_string())?;
        if waiting > 0 {
            return Err(format!(
                "The Main Counter still holds {waiting} change(s) the cloud has not received. Connect it to the internet and wait for it to finish, then try again."
            ));
        }
    }
    conn.execute("UPDATE app_config SET lan_hub = NULL WHERE id = 1", []).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests;
