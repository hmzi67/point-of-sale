//! The Main Counter's copy of the business: the same rules the cloud's
//! `Diwan\Workspace\SyncEngine` follows, kept in this counter's own SQLite
//! (`sync_hub_*`), so the shop's counters can sync over Wi-Fi with no
//! internet.
//!
//! - **Rows**: last write per field wins, every write gets the next version,
//!   and a counter pulls everything after its cursor.
//! - **Stock** moves only by keyed changes (`sync_hub_ledger`, a replayed key
//!   is a no-op), and a reservation takes stock all or nothing.
//! - **Up to the cloud**: what changed here waits in `up_fields` /
//!   `up_acked` and is pushed by `build_upstream`; what the cloud has that is
//!   new (web edits, a counter that synced straight to the cloud) comes back
//!   through `apply_upstream`. The hub's balance of an item is the cloud's
//!   plus the changes the cloud has not taken yet, the same rule a counter
//!   uses for its own stock.
//!
//! Every function runs on the one `Db` connection, so two counters' requests
//! are applied one after the other — a reservation can never be split.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use super::codec;
use super::engine::PullPage;
use super::local;
use super::spec::TABLES;

const MAX_CHANGES: usize = 500;
const MAX_STOCK: usize = 5000;
pub const UP_BATCH: i64 = 300;
const UP_STOCK_BATCH: i64 = 4000;

pub fn is_ready(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM sync_hub_meta WHERE id = 1)", [], |r| r.get(0))
}

pub fn epoch(conn: &Connection) -> Result<Option<String>, rusqlite::Error> {
    conn.query_row("SELECT epoch FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0)).optional()
}

fn next_version(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("UPDATE sync_hub_meta SET version = version + 1 WHERE id = 1 RETURNING version", [], |r| r.get(0))
}

fn next_up_seq(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("UPDATE sync_hub_meta SET up_seq = up_seq + 1 WHERE id = 1 RETURNING up_seq", [], |r| r.get(0))
}

/// How a new hub copy relates to the one before it, when this counter
/// takes over from another Main Counter (`election`).
#[derive(Debug, Clone, Default)]
pub struct Takeover {
    pub term: u64,
    /// The old Main Counter's epoch and how far this counter had read it:
    /// the others resend whatever they gave it after that.
    pub parent_epoch: Option<String>,
    pub parent_cursor: Option<i64>,
    /// How far the old Main Counter had read the cloud.
    pub up_cursor: Option<i64>,
}

pub fn term(conn: &Connection) -> Result<Option<u64>, rusqlite::Error> {
    conn.query_row("SELECT term FROM sync_hub_meta WHERE id = 1", [], |r| r.get::<_, i64>(0)).optional().map(|t| t.map(|t| t as u64))
}

/// Builds the hub copy from this counter's own data (call inside a
/// transaction). This counter is already in step with the cloud (or with the
/// Main Counter it takes over from) up to its cursor, so the hub reads the
/// cloud from there; its own unsent changes are still in its outbox and
/// arrive like any counter's. A copy left from an earlier term keeps what it
/// still owed the cloud. Returns the new epoch.
#[cfg_attr(not(test), allow(dead_code))] // the tests build a plain hub copy
pub fn bootstrap(conn: &Connection) -> Result<String, rusqlite::Error> {
    bootstrap_for(conn, &Takeover::default())
}

pub fn bootstrap_for(conn: &Connection, takeover: &Takeover) -> Result<String, rusqlite::Error> {
    // Owed to the cloud by an older copy: kept (its effect is already in this
    // counter's data, which the new copy is built from).
    let owed_rows: Vec<(String, String, String)> = conn
        .prepare("SELECT entity, gid, up_fields FROM sync_hub_rows WHERE up_seq IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let owed_stock: Vec<(String, String, f64)> = conn
        .prepare("SELECT key, item_gid, qty FROM sync_hub_ledger WHERE up_acked = 0")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let old_up_cursor: Option<i64> = conn.query_row("SELECT up_cursor FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0)).optional()?;
    conn.execute_batch(
        "DELETE FROM sync_hub_rows; DELETE FROM sync_hub_stock; DELETE FROM sync_hub_ledger;
         DELETE FROM sync_hub_reservations; DELETE FROM sync_hub_meta;",
    )?;
    let epoch = format!("{}-{}", local::install_id(conn)?, local::random_hex16());
    let (cursor, was_on_hub): (i64, Option<String>) =
        conn.query_row("SELECT cursor, hub_epoch FROM sync_state WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    // On the cloud until now: the cursor is the cloud's. Under another Main
    // Counter: that one's view of the cloud, or a full (deduplicated) re-read.
    let up_cursor = match (&was_on_hub, takeover.up_cursor, old_up_cursor) {
        (None, _, _) => cursor,
        (Some(_), Some(up), _) => up,
        (Some(_), None, Some(old)) => old,
        (Some(_), None, None) => 0,
    };
    conn.execute(
        "INSERT INTO sync_hub_meta (id, epoch, version, up_cursor, term, parent_epoch, parent_cursor) VALUES (1, ?1, 0, ?2, ?3, ?4, ?5)",
        params![epoch, up_cursor, takeover.term as i64, takeover.parent_epoch, takeover.parent_cursor],
    )?;
    let mut insert = conn.prepare("INSERT INTO sync_hub_rows (entity, gid, data, version) VALUES (?1, ?2, ?3, ?4)")?;
    for table in TABLES {
        let ids: Vec<i64> = conn
            .prepare(&format!("SELECT {pk} FROM {t} ORDER BY {pk}", pk = table.pk, t = table.name))?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in ids {
            if let Some((gid, data)) = codec::read_row(conn, table, id)? {
                insert.execute(params![table.name, gid, Value::Object(data).to_string(), next_version(conn)?])?;
            }
        }
    }
    // Records this counter received but could not apply yet are the business's too.
    let parked: Vec<(String, String, Option<String>, bool)> = conn
        .prepare("SELECT entity, gid, data, deleted FROM sync_parked")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (entity, gid, data, deleted) in parked {
        conn.execute(
            "INSERT OR REPLACE INTO sync_hub_rows (entity, gid, data, deleted, version) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![entity, gid, data, deleted, next_version(conn)?],
        )?;
    }
    let balances: Vec<(String, f64)> = conn
        .prepare("SELECT item_gid, qty FROM sync_central_stock")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (gid, qty) in balances {
        conn.execute("INSERT INTO sync_hub_stock (item_gid, qty, version) VALUES (?1, ?2, ?3)", params![gid, qty, next_version(conn)?])?;
    }
    // Shares as this counter last heard them (a takeover keeps them).
    conn.execute("DELETE FROM sync_hub_quota", [])?;
    conn.execute("INSERT INTO sync_hub_quota (item_gid, install, granted, taken, target) SELECT item_gid, install, granted, taken, target FROM sync_quota_all", [])?;
    let shares: Vec<(String, String)> = conn
        .prepare("SELECT item_gid, install FROM sync_hub_quota")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (gid, install) in shares {
        write_share(conn, &gid, &install)?;
    }
    for (entity, gid, up_fields) in owed_rows {
        let seq = next_up_seq(conn)?;
        conn.execute(
            "UPDATE sync_hub_rows SET up_fields = ?1, up_seq = ?2 WHERE entity = ?3 AND gid = ?4",
            params![up_fields, seq, entity, gid],
        )?;
    }
    for (key, gid, qty) in owed_stock {
        conn.execute("INSERT OR IGNORE INTO sync_hub_ledger (key, item_gid, qty, up_acked) VALUES (?1, ?2, ?3, 0)", params![key, gid, qty])?;
    }
    // Everything here is at the hub's head now: nothing to read back.
    let head: i64 = conn.query_row("SELECT version FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0))?;
    conn.execute("UPDATE sync_state SET cursor = ?1, hub_epoch = ?2, hub_data_term = ?3 WHERE id = 1", params![head, epoch, takeover.term as i64])?;
    Ok(epoch)
}

/// Stops being the hub: the copy is dropped (whatever it held for the cloud
/// must already be there — see `pending_upstream`).
pub fn clear(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "DELETE FROM sync_hub_rows; DELETE FROM sync_hub_stock; DELETE FROM sync_hub_ledger;
         DELETE FROM sync_hub_reservations; DELETE FROM sync_hub_meta; DELETE FROM sync_hub_quota; DELETE FROM sync_hub_seen;",
    )
}

/// Records and stock changes the cloud has not taken yet.
pub fn pending_upstream(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row(
        "SELECT (SELECT COUNT(*) FROM sync_hub_rows WHERE up_seq IS NOT NULL) + (SELECT COUNT(*) FROM sync_hub_ledger WHERE up_acked = 0)",
        [],
        |r| r.get(0),
    )
}

fn balance(conn: &Connection, gid: &str) -> Result<Option<f64>, rusqlite::Error> {
    conn.query_row("SELECT qty FROM sync_hub_stock WHERE item_gid = ?1", params![gid], |r| r.get(0)).optional()
}

fn write_balance(conn: &Connection, gid: &str, qty: f64) -> Result<(), rusqlite::Error> {
    let qty = (qty * 10_000.0).round() / 10_000.0;
    conn.execute(
        "INSERT INTO sync_hub_stock (item_gid, qty, version) VALUES (?1, ?2, ?3)
         ON CONFLICT (item_gid) DO UPDATE SET qty = excluded.qty, version = excluded.version",
        params![gid, qty, next_version(conn)?],
    )?;
    Ok(())
}

/// One stock change, once per (key, item). Returns the hub version it
/// landed at (the first time it came, for a repeat).
fn ledger(conn: &Connection, key: &str, gid: &str, qty: f64, _from: &str) -> Result<i64, rusqlite::Error> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO sync_hub_ledger (key, item_gid, qty) VALUES (?1, ?2, ?3)",
        params![key, gid, qty],
    )? > 0;
    if !inserted {
        return conn.query_row("SELECT version FROM sync_hub_ledger WHERE key = ?1 AND item_gid = ?2", params![key, gid], |r| r.get(0));
    }
    {
        let after = balance(conn, gid)?.unwrap_or(0.0) + qty;
        write_balance(conn, gid, after)?;
        let version: i64 = conn.query_row("SELECT version FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0))?;
        conn.execute("UPDATE sync_hub_ledger SET version = ?1 WHERE key = ?2 AND item_gid = ?3", params![version, key, gid])?;
        // A counter selling from, or giving back, its share (`quota`).
        if let Some(install) = key.strip_prefix(super::quota::KEY_PREFIX).and_then(|rest| rest.split(':').next()) {
            if qty > 0.0 {
                conn.execute(
                    "INSERT INTO sync_hub_quota (item_gid, install, taken) VALUES (?1, ?2, ?3)
                     ON CONFLICT (item_gid, install) DO UPDATE SET taken = taken + excluded.taken",
                    params![gid, install, qty],
                )?;
                write_share(conn, gid, install)?;
            }
        }
        Ok(version)
    }
}

/// An oversell, once a push is in (so an entry that only moves stock
/// between a share and the pool in the same push never reads as one).
fn flag_oversold(conn: &Connection, gid: &str, from: &str) -> Result<(), rusqlite::Error> {
    let after = balance(conn, gid)?.unwrap_or(0.0);
    {
        if after < -1e-9 {
            let name: Option<String> =
                conn.query_row("SELECT name FROM items WHERE gid = ?1", params![gid], |r| r.get(0)).optional()?;
            conn.execute(
                "INSERT INTO sync_issues (kind, entity, gid, detail) VALUES ('oversold', 'items', ?1, ?2)",
                params![
                    gid,
                    format!(
                        "{} went below zero ({}) after a sale on {from} that could not check stock first. Count it and adjust the stock.",
                        name.unwrap_or_else(|| "An item".into()),
                        (after * 100.0).round() / 100.0
                    )
                ],
            )?;
        }
        Ok(())
    }
}

/// The record a share travels in to every counter (`quota::ENTITY`).
fn write_share(conn: &Connection, gid: &str, install: &str) -> Result<(), rusqlite::Error> {
    let (granted, taken, target): (f64, f64, f64) = conn.query_row(
        "SELECT granted, taken, target FROM sync_hub_quota WHERE item_gid = ?1 AND install = ?2",
        params![gid, install],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let data = json!({ "item_gid": gid, "install": install, "granted": granted, "taken": taken, "target": target });
    conn.execute(
        "INSERT INTO sync_hub_rows (entity, gid, data, deleted, version) VALUES (?1, ?2, ?3, 0, ?4)
         ON CONFLICT (entity, gid) DO UPDATE SET data = excluded.data, version = excluded.version",
        params![super::quota::ENTITY, format!("{gid}|{install}"), data.to_string(), next_version(conn)?],
    )?;
    Ok(())
}

/// Shares the stock of every "sell only this counter's share" item evenly
/// between the counters seen in the last 10 minutes (`members`, the Main
/// Counter included): each gets `floor(total / counters)`, topped up from the
/// shared pool. A share is never cut here — a counter over its target gives
/// the excess back itself (`quota::give_back_excess`) — and a counter not
/// seen lately is set to 0 for when it returns. Returns how many shares
/// changed. Call only with a majority (`hub::has_quorum`).
pub fn rebalance_quotas(conn: &Connection, members: &[String]) -> Result<usize, rusqlite::Error> {
    if members.is_empty() {
        return Ok(0);
    }
    let managed: Vec<String> = conn
        .prepare("SELECT gid FROM items WHERE offline_quota = 1 AND is_service = 0 AND sold_by_amount = 0 AND is_active = 1 AND gid IS NOT NULL")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut changed = 0;
    // Items no longer managed: every share's target goes to 0.
    let stale: Vec<(String, String)> = conn
        .prepare("SELECT item_gid, install FROM sync_hub_quota WHERE target > 0")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (gid, install) in stale {
        if !managed.contains(&gid) || !members.contains(&install) {
            conn.execute("UPDATE sync_hub_quota SET target = 0 WHERE item_gid = ?1 AND install = ?2", params![gid, install])?;
            write_share(conn, &gid, &install)?;
            changed += 1;
        }
    }
    for gid in managed {
        let Some(mut pool) = balance(conn, &gid)? else { continue };
        let left_of = |conn: &Connection, install: &str| -> Result<f64, rusqlite::Error> {
            Ok(conn
                .query_row("SELECT MAX(granted - taken, 0) FROM sync_hub_quota WHERE item_gid = ?1 AND install = ?2", params![gid, install], |r| r.get(0))
                .optional()?
                .unwrap_or(0.0))
        };
        let mut lefts = Vec::with_capacity(members.len());
        for m in members {
            lefts.push(left_of(conn, m)?);
        }
        let total = pool.max(0.0) + lefts.iter().sum::<f64>();
        let target = (total / members.len() as f64).floor();
        for (m, left) in members.iter().zip(lefts) {
            let grant = (target - left).min(pool).floor();
            let current_target: Option<f64> =
                conn.query_row("SELECT target FROM sync_hub_quota WHERE item_gid = ?1 AND install = ?2", params![gid, m], |r| r.get(0)).optional()?;
            if grant < 1.0 && current_target == Some(target) {
                continue;
            }
            conn.execute(
                "INSERT INTO sync_hub_quota (item_gid, install, target) VALUES (?1, ?2, ?3)
                 ON CONFLICT (item_gid, install) DO UPDATE SET target = excluded.target",
                params![gid, m, target],
            )?;
            if grant >= 1.0 {
                ledger(conn, &format!("qgrant:{m}:{}", local::random_hex16()), &gid, -grant, "")?;
                conn.execute("UPDATE sync_hub_quota SET granted = granted + ?1 WHERE item_gid = ?2 AND install = ?3", params![grant, gid, m])?;
                pool -= grant;
            }
            write_share(conn, &gid, m)?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// Remembers that a counter was heard (for `rebalance_quotas`).
pub fn seen(conn: &Connection, install: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO sync_hub_seen (install, at) VALUES (?1, strftime('%s', 'now')) ON CONFLICT (install) DO UPDATE SET at = excluded.at",
        params![install],
    )?;
    Ok(())
}

/// Counters heard in the last 10 minutes, and this one.
pub fn recent_members(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let me = local::install_id(conn)?;
    let mut members: Vec<String> = conn
        .prepare("SELECT install FROM sync_hub_seen WHERE at >= strftime('%s', 'now') - 600 ORDER BY install")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if !members.contains(&me) {
        members.push(me);
    }
    members.sort();
    Ok(members)
}

fn merge_fields(current: Option<&str>, incoming: Option<&[String]>) -> String {
    let Some(incoming) = incoming else { return "*".into() };
    match current {
        Some("*") => "*".into(),
        current => {
            let mut fields: Vec<String> = current.unwrap_or_default().split(',').filter(|f| !f.is_empty()).map(str::to_string).collect();
            for f in incoming {
                if !fields.contains(f) {
                    fields.push(f.clone());
                }
            }
            format!(",{},", fields.join(","))
        }
    }
}

/// A counter's push. Same body and answer as `pos-sync-push.php`.
pub fn push(conn: &Connection, body: &Value, from: &str) -> Result<Value, rusqlite::Error> {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    let mut versions = Map::new();
    let mut stock_versions = Map::new();
    for change in body["changes"].as_array().into_iter().flatten().take(MAX_CHANGES) {
        let Some(id) = change["id"].as_i64() else { continue };
        let (Some(entity), Some(gid), Some(op)) = (change["entity"].as_str(), change["gid"].as_str(), change["op"].as_str()) else {
            rejected.push(json!({ "id": id, "error": "Invalid change." }));
            continue;
        };
        if !TABLES.iter().any(|t| t.name == entity) {
            rejected.push(json!({ "id": id, "error": "Unknown record type." }));
            continue;
        }
        let current: Option<(Option<String>, bool, Option<String>)> = conn
            .query_row(
                "SELECT data, deleted, up_fields FROM sync_hub_rows WHERE entity = ?1 AND gid = ?2",
                params![entity, gid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let version = next_version(conn)?;
        let up_seq = next_up_seq(conn)?;
        if op == "delete" {
            conn.execute(
                "INSERT INTO sync_hub_rows (entity, gid, data, deleted, version, up_fields, up_seq) VALUES (?1, ?2, NULL, 1, ?3, '*', ?4)
                 ON CONFLICT (entity, gid) DO UPDATE SET deleted = 1, version = excluded.version, up_fields = '*', up_seq = excluded.up_seq",
                params![entity, gid, version, up_seq],
            )?;
            accepted.push(id);
            versions.insert(id.to_string(), json!(version));
            continue;
        }
        let Some(incoming) = change["data"].as_object() else {
            rejected.push(json!({ "id": id, "error": "Invalid record contents." }));
            continue;
        };
        let fields: Option<Vec<String>> =
            change["fields"].as_array().map(|list| list.iter().filter_map(|f| f.as_str().map(str::to_string)).collect());
        let mut merged: Map<String, Value> = match &current {
            Some((Some(data), false, _)) => serde_json::from_str(data).unwrap_or_default(),
            _ => Map::new(),
        };
        match &fields {
            Some(list) => {
                for f in list {
                    if let Some(v) = incoming.get(f) {
                        merged.insert(f.clone(), v.clone());
                    }
                }
            }
            None => merged.extend(incoming.clone()),
        }
        // A whole row the cloud has never had goes up whole.
        let up = match &current {
            None | Some((_, true, _)) => "*".to_string(),
            Some((_, false, up)) => merge_fields(up.as_deref(), fields.as_deref()),
        };
        conn.execute(
            "INSERT INTO sync_hub_rows (entity, gid, data, deleted, version, up_fields, up_seq) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)
             ON CONFLICT (entity, gid) DO UPDATE SET data = excluded.data, deleted = 0, version = excluded.version,
                                                    up_fields = excluded.up_fields, up_seq = excluded.up_seq",
            params![entity, gid, Value::Object(merged).to_string(), version, up, up_seq],
        )?;
        accepted.push(id);
        versions.insert(id.to_string(), json!(version));
    }

    let mut stock_accepted: Vec<String> = Vec::new();
    let mut sold_from: Vec<String> = Vec::new();
    for entry in body["stock"].as_array().into_iter().flatten().take(MAX_STOCK) {
        let (Some(key), Some(gid), Some(qty)) = (entry["key"].as_str(), entry["item_gid"].as_str(), entry["qty"].as_f64()) else { continue };
        if !qty.is_finite() || qty.abs() > 1e9 {
            continue;
        }
        if qty < 0.0 && !sold_from.iter().any(|g| g == gid) {
            sold_from.push(gid.to_string());
        }
        let version = ledger(conn, key, gid, (qty * 10_000.0).round() / 10_000.0, from)?;
        let highest = stock_versions.get(key).and_then(Value::as_i64).unwrap_or(0).max(version);
        stock_versions.insert(key.to_string(), json!(highest));
        if !stock_accepted.iter().any(|k| k == key) {
            stock_accepted.push(key.to_string());
        }
    }

    for gid in &sold_from {
        flag_oversold(conn, gid, from)?;
    }

    let mut releases_accepted = Vec::new();
    for key in body["releases"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        release(conn, key)?;
        releases_accepted.push(key.to_string());
    }
    Ok(json!({
        "accepted": accepted, "rejected": rejected, "stock_accepted": stock_accepted, "releases_accepted": releases_accepted,
        "versions": versions, "stock_versions": stock_versions,
    }))
}

/// Gives a reservation's stock back, once.
fn release(conn: &Connection, key: &str) -> Result<(), rusqlite::Error> {
    let lines: Option<String> = conn
        .query_row("SELECT lines FROM sync_hub_reservations WHERE key = ?1 AND released = 0", params![key], |r| r.get(0))
        .optional()?;
    let Some(lines) = lines else { return Ok(()) };
    let lines: BTreeMap<String, f64> = serde_json::from_str(&lines).unwrap_or_default();
    for (gid, qty) in lines {
        ledger(conn, &format!("release:{key}"), &gid, qty, "")?;
    }
    conn.execute("UPDATE sync_hub_reservations SET released = 1 WHERE key = ?1", params![key])?;
    Ok(())
}

/// Everything after `since`, oldest first. Same answer as `pos-sync-pull.php`,
/// plus the hub's `epoch`.
pub fn pull(conn: &Connection, since: i64, limit: i64) -> Result<Value, rusqlite::Error> {
    let limit = limit.clamp(1, 1000);
    let (head, epoch, term, up_cursor, parent_epoch, parent_cursor): (i64, String, i64, i64, Option<String>, Option<i64>) = conn.query_row(
        "SELECT version, epoch, term, up_cursor, parent_epoch, parent_cursor FROM sync_hub_meta WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    let rows: Vec<(String, String, Option<String>, bool, i64)> = conn
        .prepare("SELECT entity, gid, data, deleted, version FROM sync_hub_rows WHERE version > ?1 ORDER BY version LIMIT ?2")?
        .query_map(params![since, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    let cursor = if rows.len() as i64 == limit { rows.last().map_or(head, |r| r.4) } else { head };
    let changes: Vec<Value> = rows
        .into_iter()
        .map(|(entity, gid, data, deleted, _)| {
            let data = if deleted { Value::Null } else { data.and_then(|d| serde_json::from_str(&d).ok()).unwrap_or(Value::Null) };
            json!({ "entity": entity, "gid": gid, "deleted": deleted, "data": data })
        })
        .collect();
    let mut stock = Map::new();
    let mut stmt = conn.prepare("SELECT item_gid, qty FROM sync_hub_stock WHERE version > ?1 AND version <= ?2")?;
    for row in stmt.query_map(params![since, cursor], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))? {
        let (gid, qty) = row?;
        stock.insert(gid, json!(qty));
    }
    let terminals: Vec<Value> = conn
        .prepare("SELECT code, name, install_id, active, last_seen_at FROM sync_terminals ORDER BY seq, code")?
        .query_map([], |r| {
            Ok(json!({ "code": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "install_id": r.get::<_, String>(2)?,
                       "active": r.get::<_, bool>(3)?, "last_seen_at": r.get::<_, Option<String>>(4)? }))
        })?
        .collect::<Result<_, _>>()?;
    let business: Option<String> = conn.query_row("SELECT business_name FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
    Ok(json!({
        "changes": changes,
        "stock": stock,
        "cursor": cursor,
        "more": cursor < head,
        "terminals": terminals,
        "business": business.map(|name| json!({ "name": name })),
        "epoch": epoch,
        "term": term,
        "up_cursor": up_cursor,
        "parent": parent_epoch.map(|e| json!({ "epoch": e, "cursor": parent_cursor.unwrap_or(0) })),
    }))
}

/// Takes a sale's stock before it is recorded. All or nothing; items the hub
/// has no balance for are not checked. A repeated key gets the first answer.
pub fn reserve(conn: &Connection, key: &str, lines: &[(String, f64)]) -> Result<Value, rusqlite::Error> {
    let mut wanted: BTreeMap<String, f64> = BTreeMap::new();
    for (gid, qty) in lines {
        if qty.is_finite() && *qty > 0.0 {
            *wanted.entry(gid.clone()).or_default() += qty;
        }
    }
    let balances = |conn: &Connection| -> Result<Map<String, Value>, rusqlite::Error> {
        let mut out = Map::new();
        for gid in wanted.keys() {
            if let Some(qty) = balance(conn, gid)? {
                out.insert(gid.clone(), json!(qty));
            }
        }
        Ok(out)
    };
    let existing: Option<(String, bool)> = conn
        .query_row("SELECT lines, released FROM sync_hub_reservations WHERE key = ?1", params![key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((taken, released)) = existing {
        let taken: Value = serde_json::from_str(&taken).unwrap_or(json!({}));
        return Ok(json!({ "status": if released { "released" } else { "ok" }, "taken": taken, "balances": balances(conn)? }));
    }
    let mut shortages = Vec::new();
    let mut known = Vec::new();
    for (gid, qty) in &wanted {
        let Some(have) = balance(conn, gid)? else { continue };
        if have + 1e-9 < *qty {
            shortages.push(json!({ "item_gid": gid, "requested": qty, "available": have }));
        }
        known.push((gid.clone(), *qty));
    }
    if !shortages.is_empty() {
        return Ok(json!({ "status": "insufficient", "shortages": shortages, "balances": balances(conn)? }));
    }
    let mut taken = Map::new();
    for (gid, qty) in known {
        ledger(conn, key, &gid, -qty, "")?;
        taken.insert(gid, json!(qty));
    }
    conn.execute(
        "INSERT INTO sync_hub_reservations (key, lines) VALUES (?1, ?2)",
        params![key, Value::Object(taken.clone()).to_string()],
    )?;
    Ok(json!({ "status": "ok", "taken": taken, "balances": balances(conn)? }))
}

/// What one upstream push stands for.
#[derive(Debug, Default)]
pub struct UpPlan {
    pub body: Value,
    rows: HashMap<i64, (String, String, i64)>,
    keys: Vec<String>,
}

impl UpPlan {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.keys.is_empty()
    }
}

/// The hub's changes the cloud has not taken yet, as one push to the cloud.
pub fn build_upstream(conn: &Connection) -> Result<UpPlan, rusqlite::Error> {
    let mut plan = UpPlan::default();
    let base: i64 = conn.query_row("SELECT up_cursor FROM sync_hub_meta WHERE id = 1", [], |r| r.get(0))?;
    let rows: Vec<(i64, String, String, Option<String>, bool, String, i64)> = conn
        .prepare(
            "SELECT rowid, entity, gid, data, deleted, up_fields, up_seq FROM sync_hub_rows
              WHERE up_seq IS NOT NULL ORDER BY up_seq LIMIT ?1",
        )?
        .query_map(params![UP_BATCH], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
        .collect::<Result<_, _>>()?;
    let mut changes = Vec::new();
    for (rowid, entity, gid, data, deleted, up_fields, seq) in rows {
        if deleted {
            changes.push(json!({ "id": rowid, "entity": entity, "gid": gid, "op": "delete" }));
        } else {
            let data: Value = data.and_then(|d| serde_json::from_str(&d).ok()).unwrap_or(json!({}));
            let mut change = json!({ "id": rowid, "entity": entity, "gid": gid, "op": "upsert", "data": data });
            if up_fields != "*" {
                let names: Vec<&str> = up_fields.split(',').filter(|f| !f.is_empty()).collect();
                change["fields"] = json!(names);
                change["base"] = json!(base);
            }
            changes.push(change);
        }
        plan.rows.insert(rowid, (entity, gid, seq));
    }
    let stock: Vec<(String, String, f64)> = conn
        .prepare("SELECT key, item_gid, qty FROM sync_hub_ledger WHERE up_acked = 0 ORDER BY id LIMIT ?1")?
        .query_map(params![UP_STOCK_BATCH], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let stock: Vec<Value> = stock
        .into_iter()
        .map(|(key, gid, qty)| {
            if !plan.keys.contains(&key) {
                plan.keys.push(key.clone());
            }
            json!({ "key": key, "item_gid": gid, "qty": qty })
        })
        .collect();
    plan.body = json!({ "changes": changes, "stock": stock, "releases": [], "pending": pending_upstream(conn)? });
    Ok(plan)
}

/// Clears what the cloud took. A row changed again while the push was on its
/// way keeps waiting (its `up_seq` moved on), so nothing is lost.
pub fn ack_upstream(conn: &Connection, plan: &UpPlan, response: &super::engine::PushResponse) -> Result<(), rusqlite::Error> {
    let mut clear = conn.prepare("UPDATE sync_hub_rows SET up_fields = NULL, up_seq = NULL WHERE rowid = ?1 AND up_seq = ?2")?;
    for id in &response.accepted {
        if let Some((_, _, seq)) = plan.rows.get(id) {
            clear.execute(params![id, seq])?;
        }
    }
    for rejected in &response.rejected {
        if let Some((entity, gid, seq)) = plan.rows.get(&rejected.id) {
            clear.execute(params![rejected.id, seq])?;
            conn.execute(
                "INSERT INTO sync_issues (kind, entity, gid, detail) VALUES ('rejected', ?1, ?2, ?3)",
                params![entity, gid, format!("The cloud refused a change: {}", rejected.error)],
            )?;
        }
    }
    let mut acked = conn.prepare("UPDATE sync_hub_ledger SET up_acked = 1 WHERE key = ?1")?;
    for key in &response.stock_accepted {
        if plan.keys.contains(key) {
            acked.execute(params![key])?;
        }
    }
    Ok(())
}

/// Folds one page read from the cloud into the hub copy. A row with changes
/// still waiting to go up keeps them (they reach the cloud next and win
/// there too, as the last to arrive); an identical row is not re-versioned.
pub fn apply_upstream(conn: &Connection, page: &PullPage) -> Result<usize, rusqlite::Error> {
    let mut changed = 0;
    for change in &page.changes {
        let current: Option<(Option<String>, bool, Option<String>)> = conn
            .query_row(
                "SELECT data, deleted, up_fields FROM sync_hub_rows WHERE entity = ?1 AND gid = ?2",
                params![change.entity, change.gid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (mut data, deleted) = match (&change.data, change.deleted) {
            (_, true) | (None, _) => (None, true),
            (Some(d), false) => (Some(d.clone()), false),
        };
        if let Some((local, local_deleted, Some(up))) = &current {
            if up == "*" || *local_deleted {
                continue; // the whole row waits to go up: it stands
            }
            if let (Some(remote), Some(local)) = (data.as_mut(), local.as_deref().and_then(|l| serde_json::from_str::<Map<String, Value>>(l).ok())) {
                for field in up.split(',').filter(|f| !f.is_empty()) {
                    if let Some(v) = local.get(field) {
                        remote.insert(field.to_string(), v.clone());
                    }
                }
            }
        }
        let text = data.map(|d| Value::Object(d).to_string());
        if let Some((local, local_deleted, _)) = &current {
            let same = *local_deleted == deleted
                && match (local, &text) {
                    (Some(a), Some(b)) => serde_json::from_str::<Value>(a).ok() == serde_json::from_str::<Value>(b).ok(),
                    (None, None) => true,
                    _ => false,
                };
            if same {
                continue;
            }
        }
        conn.execute(
            "INSERT INTO sync_hub_rows (entity, gid, data, deleted, version) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (entity, gid) DO UPDATE SET data = excluded.data, deleted = excluded.deleted, version = excluded.version",
            params![change.entity, change.gid, text, deleted, next_version(conn)?],
        )?;
        changed += 1;
    }
    for (gid, cloud) in &page.stock {
        let unsent: f64 = conn.query_row(
            "SELECT COALESCE(SUM(qty), 0) FROM sync_hub_ledger WHERE item_gid = ?1 AND up_acked = 0",
            params![gid],
            |r| r.get(0),
        )?;
        let wanted = ((cloud + unsent) * 10_000.0).round() / 10_000.0;
        if balance(conn, gid)?.is_none_or(|have| (have - wanted).abs() > 1e-9) {
            write_balance(conn, gid, wanted)?;
            changed += 1;
        }
    }
    if !page.terminals.is_empty() {
        conn.execute("DELETE FROM sync_terminals", [])?;
        let mut insert = conn.prepare(
            "INSERT INTO sync_terminals (code, name, install_id, active, last_seen_at, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for (seq, t) in page.terminals.iter().enumerate() {
            insert.execute(params![t.code, t.name, t.install_id, t.active as i64, t.last_seen_at, seq as i64 + 1])?;
        }
    }
    if let Some(business) = &page.business {
        conn.execute("UPDATE sync_state SET business_name = ?1 WHERE id = 1", params![business.name])?;
    }
    conn.execute("UPDATE sync_hub_meta SET up_cursor = ?1 WHERE id = 1", params![page.cursor])?;
    Ok(changed)
}
