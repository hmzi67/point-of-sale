//! Stock quotas, the counter's side. For an item set to "sell only this
//! counter's share" (`items.offline_quota`), the Main Counter shares the
//! stock out ahead of time (`hub_store::rebalance_quotas`). A counter that
//! cannot get a reservation — the Main Counter is unreachable, or the shared
//! pool is empty because the stock sits in shares — sells from its own share,
//! and only while it lasts, so the business never sells more than it has.
//!
//! Running totals only grow: `granted` comes from the Main Counter
//! (`sync_quota_all`), `taken` is counted here (`sync_quota_local`) the moment
//! this counter sells from its share or gives some back. What is left is
//! `granted - taken`. Every take is also a stock entry keyed `quota:<install>:…`
//! that adds the units back to the shared balance: the sale itself took them
//! from it, and the share was already out of it.

use rusqlite::{params, Connection, OptionalExtension};

use super::local;

/// The pseudo-record the Main Counter sends each share in (`hub_store`).
pub const ENTITY: &str = "stock_quota";
pub const KEY_PREFIX: &str = "quota:";

fn gid_of(conn: &Connection, item_id: i64) -> Result<Option<String>, rusqlite::Error> {
    conn.query_row("SELECT gid FROM items WHERE id = ?1", params![item_id], |r| r.get(0)).optional().map(Option::flatten)
}

/// This counter's own share of an item still unsold.
pub fn left_gid(conn: &Connection, item_gid: &str) -> Result<f64, rusqlite::Error> {
    let me = local::install_id(conn)?;
    let granted: f64 = conn
        .query_row("SELECT granted FROM sync_quota_all WHERE item_gid = ?1 AND install = ?2", params![item_gid, me], |r| r.get(0))
        .optional()?
        .unwrap_or(0.0);
    let taken: f64 =
        conn.query_row("SELECT taken FROM sync_quota_local WHERE item_gid = ?1", params![item_gid], |r| r.get(0)).optional()?.unwrap_or(0.0);
    Ok((granted - taken).max(0.0))
}

pub fn left(conn: &Connection, item_id: i64) -> Result<f64, rusqlite::Error> {
    match gid_of(conn, item_id)? {
        Some(gid) => left_gid(conn, &gid),
        None => Ok(0.0),
    }
}

/// How much of this item sits in other counters' shares, and with whom.
pub fn held_elsewhere(conn: &Connection, item_gid: &str) -> Result<Vec<(String, f64)>, rusqlite::Error> {
    let me = local::install_id(conn)?;
    let mut stmt = conn.prepare(
        "SELECT COALESCE(t.name, 'another counter'), q.granted - q.taken FROM sync_quota_all q
           LEFT JOIN sync_terminals t ON t.install_id = q.install
          WHERE q.item_gid = ?1 AND q.install <> ?2 AND q.granted - q.taken > 0.0001 ORDER BY 2 DESC",
    )?;
    let rows = stmt.query_map(params![item_gid, me], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub fn is_quota_item(conn: &Connection, item_id: i64) -> Result<bool, rusqlite::Error> {
    conn.query_row("SELECT offline_quota = 1 AND is_service = 0 FROM items WHERE id = ?1", params![item_id], |r| r.get(0))
        .optional()
        .map(|v| v.unwrap_or(false))
}

/// Takes `qty` from this counter's share: counted at once, and a keyed stock
/// entry for the Main Counter. Not applied (returns false) if not enough is left.
fn take(conn: &Connection, item_id: i64, qty: f64) -> Result<bool, rusqlite::Error> {
    let Some(gid) = gid_of(conn, item_id)? else { return Ok(false) };
    if left_gid(conn, &gid)? + 1e-9 < qty {
        return Ok(false);
    }
    let key = format!("{KEY_PREFIX}{}:{}", local::install_id(conn)?, local::random_hex16());
    conn.execute(
        "INSERT INTO sync_quota_local (item_gid, taken) VALUES (?1, ?2) ON CONFLICT (item_gid) DO UPDATE SET taken = taken + excluded.taken",
        params![gid, qty],
    )?;
    conn.execute("INSERT INTO sync_outbox (kind, entity, row_id, qty, tag) VALUES ('stock', 'items', ?1, ?2, ?3)", params![item_id, qty, key])?;
    Ok(true)
}

/// A sale about to sell `lines` from this counter's shares (`reserve_for_sale`).
pub fn plan(conn: &Connection, key: &str, lines: &[(i64, f64)]) -> Result<(), rusqlite::Error> {
    for (item_id, qty) in lines {
        conn.execute("INSERT INTO sync_quota_pending (key, item_id, qty) VALUES (?1, ?2, ?3)", params![key, item_id, qty])?;
    }
    Ok(())
}

/// Inside the sale's transaction: takes what `plan` set aside.
pub fn commit(conn: &Connection, key: &str) -> Result<(), rusqlite::Error> {
    let lines: Vec<(i64, f64)> = conn
        .prepare("SELECT item_id, qty FROM sync_quota_pending WHERE key = ?1")?
        .query_map(params![key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (item_id, qty) in lines {
        take(conn, item_id, qty)?;
    }
    conn.execute("DELETE FROM sync_quota_pending WHERE key = ?1", params![key])?;
    Ok(())
}

/// The sale did not happen: nothing is taken.
pub fn forget(conn: &Connection, key: &str) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM sync_quota_pending WHERE key = ?1", params![key])?;
    Ok(())
}

/// Gives back what is above the Main Counter's target for this counter (it
/// shrinks a share only by asking; the counter decides, so nothing it is
/// selling right now can be pulled from under it). Returns items touched.
pub fn give_back_excess(conn: &Connection) -> Result<Vec<i64>, rusqlite::Error> {
    let me = local::install_id(conn)?;
    let rows: Vec<(String, f64)> = conn
        .prepare("SELECT item_gid, target FROM sync_quota_all WHERE install = ?1")?
        .query_map(params![me], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut touched = Vec::new();
    for (gid, target) in rows {
        let excess = left_gid(conn, &gid)? - target.max(0.0);
        if excess > 1e-9 {
            if let Some(id) = super::codec::local_id(conn, "items", &gid)? {
                if take(conn, id, excess)? {
                    touched.push(id);
                }
            }
        }
    }
    Ok(touched)
}

/// Leaving a Main Counter's quotas (Wi-Fi sync off, or a hub that knows
/// nothing of them): everything still in this counter's shares goes back.
pub fn give_back_all(conn: &Connection) -> Result<(), rusqlite::Error> {
    let gids: Vec<String> = {
        let me = local::install_id(conn)?;
        conn.prepare("SELECT item_gid FROM sync_quota_all WHERE install = ?1")?
            .query_map(params![me], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for gid in gids {
        let left = left_gid(conn, &gid)?;
        if left > 1e-9 {
            if let Some(id) = super::codec::local_id(conn, "items", &gid)? {
                take(conn, id, left)?;
            }
        }
    }
    conn.execute_batch("DELETE FROM sync_quota_all; DELETE FROM sync_quota_local;")
}

/// A share as the Main Counter sends it (`ENTITY` records), into `sync_quota_all`.
pub fn apply_share(conn: &Connection, data: &serde_json::Map<String, serde_json::Value>) -> Result<Option<String>, rusqlite::Error> {
    let (Some(gid), Some(install)) = (data.get("item_gid").and_then(|v| v.as_str()), data.get("install").and_then(|v| v.as_str())) else {
        return Ok(None);
    };
    let num = |k: &str| data.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
    conn.execute(
        "INSERT INTO sync_quota_all (item_gid, install, granted, taken, target) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (item_gid, install) DO UPDATE SET granted = excluded.granted, taken = excluded.taken, target = excluded.target",
        params![gid, install, num("granted"), num("taken"), num("target")],
    )?;
    Ok(Some(gid.to_string()))
}
