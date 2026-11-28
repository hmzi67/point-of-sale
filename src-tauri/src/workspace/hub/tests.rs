//! A Main Counter and its counters, with no network and no cloud: real
//! counter databases synced through the real `hub_store`, exactly what the
//! Wi-Fi server answers. A second hub store stands in for the cloud, since
//! the cloud follows the same rules.

use std::collections::BTreeMap;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::super::engine::{self, PullPage, PushResponse};
use super::super::{hub_store, local, runtime};
use crate::db::sales::{self, CartLine, CreateSaleInput};
use crate::db::schema::test_conn;

/// A Main Counter whose data is in step with the cloud (every item's stock
/// is its central balance).
fn main_counter() -> Connection {
    let conn = test_conn();
    conn.execute("UPDATE sync_state SET mode = 'connected' WHERE id = 1", []).unwrap();
    conn.execute("INSERT INTO sync_central_stock (item_gid, qty) SELECT gid, stock_qty FROM items WHERE is_service = 0", []).unwrap();
    let me = local::install_id(&conn).unwrap();
    conn.execute("UPDATE app_config SET lan_hub = ?1", params![me]).unwrap();
    conn.execute("DELETE FROM sync_outbox", []).unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    hub_store::bootstrap(&tx).unwrap();
    tx.commit().unwrap();
    conn
}

fn pull_page(hub: &Connection, since: i64) -> PullPage {
    serde_json::from_value(hub_store::pull(hub, since, 1000).unwrap()).unwrap()
}

/// A counter joining over Wi-Fi: downloads the whole business from the hub.
fn join(hub: &Connection) -> Connection {
    let mut conn = test_conn();
    let mut since = 0;
    let last = loop {
        let page = pull_page(hub, since);
        engine::stage_page(&conn, &page).unwrap();
        since = page.cursor;
        if !page.more {
            break page;
        }
    };
    let tx = conn.transaction().unwrap();
    engine::replace_with_staged(&tx, &last).unwrap();
    tx.commit().unwrap();
    conn.execute("UPDATE sync_state SET hub_epoch = ?1", params![last.epoch]).unwrap();
    conn
}

/// One round of a counter with the hub: push everything, pull everything.
fn sync(counter: &mut Connection, hub: &Connection) {
    loop {
        let plan = engine::build_push(counter, None).unwrap();
        if plan.is_empty() {
            break;
        }
        let answer = hub_store::push(hub, &plan.body, "a counter").unwrap();
        let response: PushResponse = serde_json::from_value(answer).unwrap();
        let tx = counter.transaction().unwrap();
        engine::ack_push(&tx, &plan, &response).unwrap();
        tx.commit().unwrap();
    }
    loop {
        let since: i64 = counter.query_row("SELECT cursor FROM sync_state", [], |r| r.get(0)).unwrap();
        let page = pull_page(hub, since);
        let tx = counter.transaction().unwrap();
        engine::apply_page(&tx, &page).unwrap();
        tx.commit().unwrap();
        if !page.more {
            break;
        }
    }
}

fn gid_of(conn: &Connection, name: &str) -> String {
    conn.query_row("SELECT gid FROM items WHERE name = ?1", params![name], |r| r.get(0)).unwrap()
}

fn id_of(conn: &Connection, gid: &str) -> i64 {
    conn.query_row("SELECT id FROM items WHERE gid = ?1", params![gid], |r| r.get(0)).unwrap()
}

fn stock(conn: &Connection, gid: &str) -> f64 {
    conn.query_row("SELECT stock_qty FROM items WHERE gid = ?1", params![gid], |r| r.get(0)).unwrap()
}

fn hub_balance(hub: &Connection, gid: &str) -> f64 {
    hub.query_row("SELECT qty FROM sync_hub_stock WHERE item_gid = ?1", params![gid], |r| r.get(0)).unwrap()
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// What `reserve_for_sale` + `billing_create_sale` do on a counter whose
/// Main Counter answered: reserve on the hub, then record the sale. `None`:
/// the hub said there is not enough.
fn sell_reserved(counter: &mut Connection, hub: &Connection, item_gid: &str, qty: f64) -> Option<i64> {
    let key = format!("sale:{}:{}", local::install_id(counter).unwrap(), local::random_hex16());
    counter.execute("INSERT INTO sync_reservations (key, status) VALUES (?1, 'pending')", params![key]).unwrap();
    let reply = hub_store::reserve(hub, &key, &[(item_gid.to_string(), qty)]).unwrap();
    if reply["status"] != "ok" {
        return None;
    }
    let taken: BTreeMap<String, f64> = serde_json::from_value(reply["taken"].clone()).unwrap();
    let balances: BTreeMap<String, f64> = serde_json::from_value(reply["balances"].clone()).unwrap();
    let tx = counter.transaction().unwrap();
    engine::confirm_reservation(&tx, &key, &taken, &balances).unwrap();
    let item = id_of(&tx, item_gid);
    let sale = runtime::record_sale(&tx, Some(&key), |tx| sales::create_sale(tx, one_line(item, qty))).unwrap();
    tx.commit().unwrap();
    Some(sale.id)
}

/// A sale with no Main Counter to ask (router off): recorded, synced later.
fn sell_offline(counter: &mut Connection, item_gid: &str, qty: f64) {
    let tx = counter.transaction().unwrap();
    let item = id_of(&tx, item_gid);
    runtime::record_sale(&tx, None, |tx| sales::create_sale(tx, one_line(item, qty))).unwrap();
    tx.commit().unwrap();
}

fn one_line(item_id: i64, qty: f64) -> CreateSaleInput {
    CreateSaleInput { items: vec![CartLine { item_id, qty, notes: None }], payment_method: "cash".into(), ..Default::default() }
}

#[test]
fn a_sale_on_one_counter_reaches_the_main_counter_and_the_others_over_wifi() {
    let hub = main_counter();
    let cola = gid_of(&hub, "Cola 500ml");
    let start = stock(&hub, &cola);
    let mut two = join(&hub);
    let mut three = join(&hub);
    let sales_before = count(&three, "SELECT COUNT(*) FROM sales");
    assert_eq!(stock(&two, &cola), start, "a joined counter has the business's stock");
    assert_eq!(count(&two, "SELECT COUNT(*) FROM items"), count(&hub, "SELECT COUNT(*) FROM items"));

    sell_reserved(&mut two, &hub, &cola, 3.0).unwrap();
    sync(&mut two, &hub);
    sync(&mut three, &hub);
    assert_eq!(hub_balance(&hub, &cola), start - 3.0);
    assert_eq!((stock(&two, &cola), stock(&three, &cola)), (start - 3.0, start - 3.0));
    assert_eq!(count(&three, "SELECT COUNT(*) FROM sales"), sales_before + 1, "the sale itself is on every counter");

    // The Main Counter's own data follows its hub copy the same way.
    let mut main = hub;
    let hub_view = main_counter_view(&mut main);
    assert_eq!(hub_view, start - 3.0);

    // Syncing again changes nothing (no echo, no double count).
    sync(&mut two, &main);
    sync(&mut three, &main);
    assert_eq!((stock(&two, &cola), stock(&three, &cola)), (start - 3.0, start - 3.0));
}

/// The Main Counter is also a counter: its own outbox goes into its hub copy
/// and the others' sales come back into its tables (`hub::local_round`,
/// without the `Db` wrapper).
fn main_counter_view(main: &mut Connection) -> f64 {
    let since: i64 = main.query_row("SELECT cursor FROM sync_state", [], |r| r.get(0)).unwrap();
    let page = pull_page(main, since);
    let tx = main.transaction().unwrap();
    engine::apply_page(&tx, &page).unwrap();
    tx.commit().unwrap();
    let cola = gid_of(main, "Cola 500ml");
    stock(main, &cola)
}

#[test]
fn five_counters_after_the_last_two_units_get_two_sales_and_three_clear_refusals() {
    let hub = main_counter();
    let cola = gid_of(&hub, "Cola 500ml");
    hub.execute("UPDATE sync_hub_stock SET qty = 2 WHERE item_gid = ?1", params![cola]).unwrap();
    let mut counters: Vec<Connection> = (0..5).map(|_| join(&hub)).collect();
    assert!(counters.iter().all(|c| stock(c, &cola) == 2.0), "every screen shows 2");

    let sold: Vec<bool> = counters.iter_mut().map(|c| sell_reserved(c, &hub, &cola, 1.0).is_some()).collect();
    assert_eq!(sold.iter().filter(|s| **s).count(), 2, "only two sales go through");
    assert_eq!(hub_balance(&hub, &cola), 0.0, "never below zero");
    for c in &mut counters {
        sync(c, &hub);
    }
    assert!(counters.iter().all(|c| stock(c, &cola) == 0.0), "every screen shows 0 now");
    assert_eq!(count(&hub, "SELECT COUNT(*) FROM sync_issues WHERE kind = 'oversold'"), 0);
}

#[test]
fn sales_made_while_the_main_counter_was_unreachable_land_once_and_an_oversell_is_flagged() {
    let hub = main_counter();
    let cola = gid_of(&hub, "Cola 500ml");
    hub.execute("UPDATE sync_hub_stock SET qty = 2 WHERE item_gid = ?1", params![cola]).unwrap();
    let mut two = join(&hub);
    let mut three = join(&hub);
    let sales_before = count(&two, "SELECT COUNT(*) FROM sales");

    // Router restarting: both sell without asking; 3 sold, 2 in the system.
    sell_offline(&mut two, &cola, 2.0);
    sell_offline(&mut three, &cola, 1.0);
    sync(&mut two, &hub);
    sync(&mut three, &hub);
    sync(&mut two, &hub);
    assert_eq!(hub_balance(&hub, &cola), -1.0);
    assert_eq!((stock(&two, &cola), stock(&three, &cola)), (-1.0, -1.0), "everyone agrees on the shortfall");
    assert_eq!(count(&two, "SELECT COUNT(*) FROM sales"), sales_before + 2, "no sale lost");
    let issue: String = hub.query_row("SELECT detail FROM sync_issues WHERE kind = 'oversold'", [], |r| r.get(0)).unwrap();
    assert!(issue.contains("Cola 500ml") && issue.contains("below zero"), "{issue}");
}

#[test]
fn a_repeated_request_never_applies_twice() {
    let hub = main_counter();
    let cola = gid_of(&hub, "Cola 500ml");
    let start = hub_balance(&hub, &cola);
    let body = json!({ "changes": [], "stock": [{ "key": "d:abc:1", "item_gid": cola, "qty": -1.0 }], "releases": [] });
    hub_store::push(&hub, &body, "x").unwrap();
    hub_store::push(&hub, &body, "x").unwrap(); // the answer was lost and the counter sent it again
    assert_eq!(hub_balance(&hub, &cola), start - 1.0);

    let first = hub_store::reserve(&hub, "sale:abc:0001", &[(cola.clone(), 1.0)]).unwrap();
    let again = hub_store::reserve(&hub, "sale:abc:0001", &[(cola.clone(), 1.0)]).unwrap();
    assert_eq!((first["status"].clone(), again["status"].clone()), (json!("ok"), json!("ok")));
    assert_eq!(hub_balance(&hub, &cola), start - 2.0, "a retried reservation takes stock once");

    let release = json!({ "changes": [], "stock": [], "releases": ["sale:abc:0001"] });
    hub_store::push(&hub, &release, "x").unwrap();
    hub_store::push(&hub, &release, "x").unwrap();
    assert_eq!(hub_balance(&hub, &cola), start - 1.0, "released once");
}

#[test]
fn two_counters_editing_different_fields_of_a_product_both_keep_their_edit() {
    let hub = main_counter();
    let cola = gid_of(&hub, "Cola 500ml");
    let mut two = join(&hub);
    let mut three = join(&hub);
    two.execute("UPDATE items SET price_minor = 9900 WHERE gid = ?1", params![cola]).unwrap();
    three.execute("UPDATE items SET name = 'Cola 0.5L' WHERE gid = ?1", params![cola]).unwrap();
    sync(&mut two, &hub);
    sync(&mut three, &hub);
    sync(&mut two, &hub);
    let read = |c: &Connection| -> (String, i64) {
        c.query_row("SELECT name, price_minor FROM items WHERE gid = ?1", params![cola], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    assert_eq!(read(&two), ("Cola 0.5L".to_string(), 9900));
    assert_eq!(read(&three), ("Cola 0.5L".to_string(), 9900));
}

/// The cloud follows the same rules as a hub store, so another one stands in.
fn cloud() -> Connection {
    let conn = test_conn();
    conn.execute("UPDATE sync_state SET mode = 'connected' WHERE id = 1", []).unwrap();
    conn.execute("DELETE FROM sync_outbox", []).unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    hub_store::bootstrap(&tx).unwrap();
    tx.execute("DELETE FROM sync_hub_rows", []).unwrap();
    tx.execute("DELETE FROM sync_hub_stock", []).unwrap();
    tx.commit().unwrap();
    conn
}

fn upstream(hub: &Connection, cloud: &Connection) -> usize {
    loop {
        let plan = hub_store::build_upstream(hub).unwrap();
        if plan.is_empty() {
            break;
        }
        let answer = hub_store::push(cloud, &plan.body, "Main Counter").unwrap();
        let response: PushResponse = serde_json::from_value(answer).unwrap();
        hub_store::ack_upstream(hub, &plan, &response).unwrap();
    }
    let mut changed = 0;
    loop {
        let since: i64 = hub.query_row("SELECT up_cursor FROM sync_hub_meta", [], |r| r.get(0)).unwrap();
        let page = pull_page(cloud, since);
        changed += hub_store::apply_upstream(hub, &page).unwrap();
        if !page.more {
            break;
        }
    }
    changed
}

#[test]
fn the_main_counter_takes_wifi_sales_to_the_cloud_later_and_brings_web_edits_back() {
    let hub = main_counter();
    let cloud = cloud();
    let cola = gid_of(&hub, "Cola 500ml");
    let start = hub_balance(&hub, &cola);
    // The cloud already had the business (the hub copy came from data in step with it).
    hub.execute("UPDATE sync_hub_rows SET up_fields = '*', up_seq = 1", []).unwrap();
    for (gid, qty) in hub.prepare("SELECT item_gid, qty FROM sync_hub_stock").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))).unwrap().map(Result::unwrap) {
        cloud.execute("INSERT INTO sync_hub_stock (item_gid, qty, version) VALUES (?1, ?2, 0)", params![gid, qty]).unwrap();
    }
    upstream(&hub, &cloud);

    // No internet all day: two sales over Wi-Fi.
    let mut two = join(&hub);
    let cloud_sales = count(&cloud, "SELECT COUNT(*) FROM sync_hub_rows WHERE entity = 'sales'");
    sell_reserved(&mut two, &hub, &cola, 2.0).unwrap();
    sync(&mut two, &hub);
    sell_offline(&mut two, &cola, 1.0);
    sync(&mut two, &hub);
    assert!(hub_store::pending_upstream(&hub).unwrap() > 0, "waiting for the internet");
    assert_eq!(hub_balance(&cloud, &cola), start, "the cloud has not heard yet");

    // Internet back.
    upstream(&hub, &cloud);
    assert_eq!(hub_store::pending_upstream(&hub).unwrap(), 0);
    assert_eq!(hub_balance(&cloud, &cola), start - 3.0, "the cloud has both sales' stock, once");
    assert_eq!(hub_balance(&hub, &cola), start - 3.0);
    assert_eq!(count(&cloud, "SELECT COUNT(*) FROM sync_hub_rows WHERE entity = 'sales'"), cloud_sales + 2, "and the sales");

    // The owner changes a price on the web dashboard.
    let edit = json!({ "changes": [{ "id": 1, "entity": "items", "gid": cola, "op": "upsert", "data": { "price_minor": 12345 }, "fields": ["price_minor"] }], "stock": [], "releases": [] });
    hub_store::push(&cloud, &edit, "web").unwrap();
    assert!(upstream(&hub, &cloud) > 0);
    sync(&mut two, &hub);
    let price: i64 = two.query_row("SELECT price_minor FROM items WHERE gid = ?1", params![cola], |r| r.get(0)).unwrap();
    assert_eq!(price, 12345, "the web edit reached the counter through the Main Counter");
    assert_eq!(upstream(&hub, &cloud), 0, "nothing echoes back and forth");
}

#[test]
fn a_change_made_on_the_main_counter_while_the_cloud_changed_the_same_record_keeps_both_fields() {
    let hub = main_counter();
    let cloud = cloud();
    let cola = gid_of(&hub, "Cola 500ml");
    hub.execute("UPDATE sync_hub_rows SET up_fields = '*', up_seq = 1", []).unwrap();
    upstream(&hub, &cloud);

    let mut two = join(&hub);
    two.execute("UPDATE items SET name = 'Cola (shop)' WHERE gid = ?1", params![cola]).unwrap();
    sync(&mut two, &hub); // waiting to go up: name
    let web = json!({ "changes": [{ "id": 1, "entity": "items", "gid": cola, "op": "upsert", "data": { "price_minor": 7000 }, "fields": ["price_minor"] }], "stock": [], "releases": [] });
    hub_store::push(&cloud, &web, "web").unwrap();

    upstream(&hub, &cloud);
    sync(&mut two, &hub);
    let read = |c: &Connection| -> (String, i64) {
        c.query_row("SELECT name, price_minor FROM items WHERE gid = ?1", params![cola], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    assert_eq!(read(&two), ("Cola (shop)".to_string(), 7000));
    let cloud_row: String = cloud.query_row("SELECT data FROM sync_hub_rows WHERE entity = 'items' AND gid = ?1", params![cola], |r| r.get(0)).unwrap();
    let cloud_row: Value = serde_json::from_str(&cloud_row).unwrap();
    assert_eq!((cloud_row["name"].as_str(), cloud_row["price_minor"].as_i64()), (Some("Cola (shop)"), Some(7000)));
}

#[test]
fn a_rebuilt_hub_copy_has_a_new_epoch_and_the_main_counter_reads_nothing_twice() {
    let hub = main_counter();
    let first = hub_store::epoch(&hub).unwrap().unwrap();
    let head: i64 = hub.query_row("SELECT version FROM sync_hub_meta", [], |r| r.get(0)).unwrap();
    let cursor: i64 = hub.query_row("SELECT cursor FROM sync_state", [], |r| r.get(0)).unwrap();
    assert_eq!(cursor, head, "the Main Counter's own data is already at the hub's head");
    let tx = hub.unchecked_transaction().unwrap();
    let second = hub_store::bootstrap(&tx).unwrap();
    tx.commit().unwrap();
    assert_ne!(first, second);
    assert_eq!(pull_page(&hub, 0).epoch.as_deref(), Some(second.as_str()));
}

#[test]
fn ending_wifi_sync_waits_until_the_cloud_has_everything() {
    let hub = main_counter();
    hub.execute("UPDATE sync_hub_rows SET up_fields = '*', up_seq = 1 WHERE rowid = (SELECT MIN(rowid) FROM sync_hub_rows)", []).unwrap();
    assert!(super::set_main(&hub, false).unwrap_err().contains("cloud has not received"));
    hub.execute("UPDATE sync_hub_rows SET up_fields = NULL, up_seq = NULL", []).unwrap();
    super::set_main(&hub, false).unwrap();
    assert_eq!(super::role(&hub).unwrap(), super::Role::Cloud);
}

#[test]
fn a_photo_name_is_checked_before_it_touches_the_disk() {
    let dirs = super::super::media::MediaDirs { items: "/tmp/items".into(), logo: "/tmp/logo".into() };
    assert!(super::media_path(&dirs, "item-abc.jpg").unwrap().starts_with("/tmp/items"));
    assert!(super::media_path(&dirs, "logo-abc.png").unwrap().starts_with("/tmp/logo"));
    for bad in ["../../etc/passwd", "a/b.jpg", "x.exe", ""] {
        assert!(super::media_path(&dirs, bad).is_none(), "{bad}");
    }
}
