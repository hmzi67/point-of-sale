//! Multi-counter simulator: one Main Counter answering on a real local
//! socket, N counter databases, and the app's own sale path
//! (`runtime::reserve_for_sale` → `record_sale` → `sales::create_sale`) and
//! sync path (`runtime::sync_target`, `hub::local_round`). After every
//! scenario every counter must agree with the Main Counter: same stock, same
//! sales, nothing waiting, nothing parked.
//!
//! Opt-in (they open sockets and take a while):
//!
//! ```text
//! cargo test --lib workspace::sim -- --ignored --nocapture --test-threads=1
//! DIWAN_SIM_COUNTERS=10 cargo test --lib workspace::sim -- --ignored --nocapture --test-threads=1
//! ```
//!
//! "Router down" points the counters at a closed port, so every call fails
//! at once, exactly like a network that is gone.
#![cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]


use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};

use super::client::{self, HubLink, Target};
use super::engine;
use super::hub;
use super::lan_crypto::LanKey;
use super::local;
use super::media::MediaDirs;
use super::runtime;
use crate::db::sales::{self, CartLine, CreateSaleInput};
use crate::db::Db;

const LICENCE: &str = "DWN-SIM-0000-0001";
const DOWN: &str = "127.0.0.1:1";

fn counters_wanted() -> usize {
    std::env::var("DIWAN_SIM_COUNTERS").ok().and_then(|v| v.parse().ok()).filter(|n| (1..=50).contains(n)).unwrap_or(4)
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    std::env::temp_dir().join(format!("diwan-sim-{label}-{}-{nanos}", std::process::id()))
}

fn add_licence(db: &Db) {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO license_status (id, license_key, payload_b64, signature_b64, kid, server_issued_at, high_water_local_ts, last_online_check)
             VALUES (1, ?1, '', '', '', 0, 0, 0)",
            [LICENCE],
        )
    })
    .unwrap();
}

struct Shop {
    main: Arc<Db>,
    addr: String,
    counters: Vec<Counter>,
    dirs: Vec<std::path::PathBuf>,
}

struct Counter {
    name: String,
    db: Arc<Db>,
}

impl Shop {
    /// A Main Counter on a free local port, and `n` counters that joined it
    /// over the network.
    fn open(n: usize) -> Shop {
        let main_dir = temp_dir("main");
        let main = Arc::new(Db::open(main_dir.clone()).unwrap());
        add_licence(&main);
        main.with_conn(|conn| {
            conn.execute("UPDATE sync_state SET mode = 'connected', terminal_name = 'Main Counter' WHERE id = 1", [])?;
            conn.execute("DELETE FROM sync_outbox", [])?;
            conn.execute("INSERT INTO sync_central_stock (item_gid, qty) SELECT gid, stock_qty FROM items WHERE is_service = 0", [])?;
            let me = local::install_id(conn)?;
            conn.execute("UPDATE app_config SET lan_hub = ?1", [&me])?;
            Ok(())
        })
        .unwrap();
        hub::local_round(&main).unwrap();

        let addr = serve(Arc::clone(&main), MediaDirs::new(&main_dir));
        let mut shop = Shop { main, addr, counters: Vec::new(), dirs: vec![main_dir] };
        for i in 0..n {
            shop.join(&format!("Counter {}", i + 2));
        }
        shop
    }
}

/// A Main Counter answering on a free local port, one thread per request
/// like `hub_server`. Returns its address.
fn serve(served: Arc<Db>, dirs: MediaDirs) -> String {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap().to_string();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let (served, dirs) = (Arc::clone(&served), dirs.clone());
                std::thread::spawn(move || {
                let header = |name: &str| {
                    request.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string())
                };
                let (path, from) = (request.url().to_string(), header("X-Diwan-From").unwrap_or_default());
                let ts = header("X-Diwan-Ts").and_then(|t| t.parse().ok()).unwrap_or(0);
                let mut sealed = Vec::new();
                let _ = request.as_reader().read_to_end(&mut sealed);
                let (status, body, _) = super::hub_server::answer(&served, &dirs, &path, &from, ts, &sealed);
                let _ = request.respond(tiny_http::Response::from_data(body).with_status_code(status));
                });
            }
        });
        addr
}

impl Shop {

    fn link(&self, counter: &Counter) -> HubLink {
        let addr: String = counter.db.with_conn(|c| c.query_row("SELECT hub_addr FROM sync_state WHERE id = 1", [], |r| r.get(0))).unwrap();
        let from = counter.db.with_conn(local::install_id).unwrap();
        HubLink { addr, key: LanKey::from_license_key(LICENCE), from }
    }

    fn join(&mut self, name: &str) {
        let dir = temp_dir("counter");
        let db = Arc::new(Db::open(dir.clone()).unwrap());
        add_licence(&db);
        let from = db.with_conn(local::install_id).unwrap();
        let link = HubLink { addr: self.addr.clone(), key: LanKey::from_license_key(LICENCE), from };
        tauri::async_runtime::block_on(async {
            db.with_conn(engine::clear_staging).unwrap();
            let mut since = 0;
            let last = loop {
                let page = Target::Hub(&link).pull(since, 1000, 0, None).await.unwrap();
                db.with_transaction(|tx| engine::stage_page(tx, &page)).unwrap();
                since = page.cursor;
                if !page.more {
                    break page;
                }
            };
            db.try_transaction(|tx| engine::replace_with_staged(tx, &last)).unwrap().unwrap();
            db.with_conn(|c| {
                c.execute("UPDATE sync_state SET hub_addr = ?1, hub_epoch = ?2, terminal_name = ?3 WHERE id = 1", params![self.addr, last.epoch, name])
            })
            .unwrap();
        });
        self.dirs.push(dir);
        self.counters.push(Counter { name: name.into(), db });
    }

    /// Router off (`false`) or back on.
    fn network(&self, up: bool) {
        for c in &self.counters {
            let addr = if up { self.addr.as_str() } else { DOWN };
            c.db.with_conn(|conn| conn.execute("UPDATE sync_state SET hub_addr = ?1 WHERE id = 1", [addr])).unwrap();
        }
    }

    /// Every counter syncs, the Main Counter takes it in, twice over, so
    /// everyone has seen everyone.
    fn sync_all(&self) {
        for _ in 0..3 {
            hub::local_round(&self.main).unwrap();
            for c in &self.counters {
                let link = self.link(c);
                if link.addr == DOWN {
                    continue;
                }
                tauri::async_runtime::block_on(async {
                    let hello = client::hub_hello(&link, Duration::from_secs(3)).await.unwrap();
                    runtime::adopt_hub_epoch(&c.db, &hello).unwrap();
                    runtime::sync_target(&c.db, &Target::Hub(&link)).await.unwrap();
                });
            }
        }
        hub::local_round(&self.main).unwrap();
    }

    fn gid(&self, name: &str) -> String {
        self.main.with_conn(|c| c.query_row("SELECT gid FROM items WHERE name = ?1", [name], |r| r.get(0))).unwrap()
    }

    fn hub_stock(&self, gid: &str) -> f64 {
        self.main.with_conn(|c| c.query_row("SELECT qty FROM sync_hub_stock WHERE item_gid = ?1", [gid], |r| r.get(0))).unwrap()
    }

    /// Sets an item's stock on the Main Counter the way an adjustment does
    /// (a signed change), then shares it.
    fn set_stock(&self, name: &str, qty: f64) {
        self.main
            .with_conn(|c| c.execute("UPDATE items SET stock_qty = stock_qty + (?1 - stock_qty) WHERE name = ?2", params![qty, name]))
            .unwrap();
        self.sync_all();
    }

    /// The invariants: every counter equals the Main Counter.
    fn assert_converged(&self, scenario: &str) {
        self.sync_all();
        let snapshot = |db: &Db| -> (Vec<(String, f64)>, Vec<String>, i64, i64) {
            db.with_conn(|c| {
                // What a counter shows is the shared pool plus its own share
                // (`quota`); the pool part must be the same everywhere.
                let rows: Vec<(String, f64)> = c
                    .prepare("SELECT gid, stock_qty FROM items WHERE is_service = 0 ORDER BY gid")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                let mut stock = Vec::with_capacity(rows.len());
                for (gid, qty) in rows {
                    let share = super::quota::left_gid(c, &gid)?;
                    stock.push((gid, ((qty - share) * 1000.0).round() / 1000.0));
                }
                let sales = c.prepare("SELECT gid FROM sales ORDER BY gid")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                let pending = engine::pending_count(c)?;
                let parked: i64 = c.query_row("SELECT COUNT(*) FROM sync_parked", [], |r| r.get(0))?;
                Ok((stock, sales, pending, parked))
            })
            .unwrap()
        };
        let main = snapshot(&self.main);
        for (gid, qty) in &main.0 {
            let central: Option<f64> =
                self.main.with_conn(|c| c.query_row("SELECT qty FROM sync_hub_stock WHERE item_gid = ?1", [gid], |r| r.get(0)).optional()).unwrap();
            if let Some(central) = central {
                assert!((central - qty).abs() < 1e-6, "[{scenario}] Main Counter's own stock of {gid} is {qty}, its hub copy says {central}");
            }
        }
        for c in &self.counters {
            let here = snapshot(&c.db);
            assert_eq!(here.2, 0, "[{scenario}] {} still has {} change(s) waiting", c.name, here.2);
            assert_eq!(here.3, 0, "[{scenario}] {} has records it could not apply", c.name);
            assert_eq!(here.1.len(), main.1.len(), "[{scenario}] {} has {} sales, the Main Counter {}", c.name, here.1.len(), main.1.len());
            assert_eq!(here.1, main.1, "[{scenario}] {} and the Main Counter hold different sales", c.name);
            for ((gid, a), (_, b)) in here.0.iter().zip(&main.0) {
                assert!((a - b).abs() < 1e-6, "[{scenario}] {}: stock of {gid} is {a}, the Main Counter says {b}", c.name);
            }
        }
        println!("  ✔ {scenario}: {} counter(s) agree with the Main Counter ({} sales)", self.counters.len(), main.1.len());
    }

    /// The Main Counter dies (nobody reaches it) and counter `i` wins the
    /// election for `term` (`election::Action::BecomeMain`). The old one is
    /// kept, cut off, as the last counter: `old_main_returns` brings it back.
    fn take_over(&mut self, i: usize, term: i64) {
        let new = self.counters.remove(i);
        new.db
            .with_conn(|c| {
                let me = local::install_id(c)?;
                c.execute("UPDATE sync_state SET lan_term = ?1 WHERE id = 1", [term])?;
                c.execute("UPDATE app_config SET lan_hub = ?1", [me])
            })
            .unwrap();
        hub::local_round(&new.db).unwrap();
        let dir = self.dirs.last().cloned().unwrap();
        let addr = serve(Arc::clone(&new.db), MediaDirs::new(&dir));
        let old = std::mem::replace(&mut self.main, Arc::clone(&new.db));
        old.with_conn(|c| c.execute("UPDATE sync_state SET hub_addr = ?1 WHERE id = 1", [DOWN])).unwrap();
        self.counters.push(Counter { name: "Old Main Counter".into(), db: old });
        self.addr = addr;
        self.network(true);
        let last = self.counters.len() - 1;
        self.counters[last].db.with_conn(|c| c.execute("UPDATE sync_state SET hub_addr = ?1 WHERE id = 1", [DOWN])).unwrap();
    }

    /// The old Main Counter is back: it hears the new one's higher term and
    /// follows it (`election::Action::Follow`).
    fn old_main_returns(&self, new_main: &str, term: i64) {
        let old = &self.counters.last().unwrap().db;
        old.with_conn(|c| {
            local::set_applying(c, true)?;
            c.execute("UPDATE app_config SET lan_hub = ?1", [new_main])?;
            local::set_applying(c, false)?;
            c.execute("UPDATE sync_state SET lan_term = ?1, hub_addr = ?2 WHERE id = 1", params![term, self.addr])
        })
        .unwrap();
    }

    fn sales(&self, db: &Db) -> i64 {
        db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0))).unwrap()
    }

    fn oversold_issues(&self) -> i64 {
        self.main.with_conn(|c| c.query_row("SELECT COUNT(*) FROM sync_issues WHERE kind = 'oversold'", [], |r| r.get(0))).unwrap()
    }
}

impl Drop for Shop {
    fn drop(&mut self) {
        for dir in &self.dirs {
            std::fs::remove_dir_all(dir).ok();
        }
    }
}

/// `billing_create_sale`, minus the Tauri state: reserve, then record.
async fn sell(db: &Db, item_id: i64, qty: f64) -> Result<i64, String> {
    let lines = vec![(item_id, qty)];
    let reservation = runtime::reserve_for_sale(db, &lines).await?;
    let input = CreateSaleInput { items: vec![CartLine { item_id, qty, notes: None }], payment_method: "cash".into(), ..Default::default() };
    let sale = db
        .try_transaction(|tx| runtime::record_sale(tx, reservation.as_deref(), |tx| sales::create_sale(tx, input)))
        .map_err(|e| e.to_string())?;
    match sale {
        Ok(sale) => Ok(sale.id),
        Err(e) => {
            if let Some(key) = &reservation {
                runtime::abandon_sale(db, key);
            }
            Err(e.to_string())
        }
    }
}

fn item_id(db: &Db, gid: &str) -> i64 {
    db.with_conn(|c| c.query_row("SELECT id FROM items WHERE gid = ?1", [gid], |r| r.get(0))).unwrap()
}

#[test]
#[ignore = "simulator: cargo test --lib workspace::sim -- --ignored --nocapture"]
fn sim_every_counter_sells_and_all_end_with_the_same_stock_and_sales() {
    let shop = Shop::open(counters_wanted());
    let gids = [shop.gid("Cola 500ml"), shop.gid("Instant Noodles")];
    shop.set_stock("Cola 500ml", 500.0);
    shop.set_stock("Instant Noodles", 500.0);
    for round in 0..3 {
        for (i, c) in shop.counters.iter().enumerate() {
            let gid = &gids[(i + round) % 2];
            tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, gid), 1.0 + (i % 3) as f64)).unwrap();
        }
        tauri::async_runtime::block_on(sell(&shop.main, item_id(&shop.main, &gids[round % 2]), 1.0)).unwrap();
        shop.sync_all();
    }
    shop.assert_converged("sales on every counter");
}

#[test]
#[ignore = "simulator"]
fn sim_all_counters_race_for_the_last_units_and_only_that_many_sell() {
    let n = counters_wanted().max(3);
    let shop = Shop::open(n);
    let cola = shop.gid("Cola 500ml");
    let units = 2.0;
    shop.set_stock("Cola 500ml", units);
    assert!(shop.counters.iter().all(|c| item_stock(&c.db, &cola) == units), "every screen shows {units}");

    // Everyone presses "Complete sale" at the same moment.
    let results: Vec<Result<i64, String>> = tauri::async_runtime::block_on(async {
        let mut set = tokio::task::JoinSet::new();
        for c in &shop.counters {
            let db = Arc::clone(&c.db);
            let id = item_id(&db, &cola);
            set.spawn(async move { sell(&db, id, 1.0).await });
        }
        let mut out = Vec::new();
        while let Some(r) = set.join_next().await {
            out.push(r.unwrap());
        }
        out
    });
    let sold = results.iter().filter(|r| r.is_ok()).count();
    let refused: Vec<&String> = results.iter().filter_map(|r| r.as_ref().err()).collect();
    println!("  {n} counters, {units} units: {sold} sold, {} refused ({:?})", refused.len(), refused.first());
    assert_eq!(sold as f64, units, "exactly the units in stock were sold");
    assert!(refused.iter().all(|e| e.contains("Not enough stock")), "a clear message for the others: {refused:?}");
    assert_eq!(shop.hub_stock(&cola), 0.0);
    shop.assert_converged("race for the last units");
    assert_eq!(shop.oversold_issues(), 0);
}

fn item_stock(db: &Db, gid: &str) -> f64 {
    db.with_conn(|c| c.query_row("SELECT stock_qty FROM items WHERE gid = ?1", [gid], |r| r.get(0))).unwrap()
}

#[test]
#[ignore = "simulator"]
fn sim_router_down_sales_continue_and_reconcile_when_it_is_back() {
    let shop = Shop::open(counters_wanted().max(2));
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 2.0);
    let sales_before: i64 = shop.main.with_conn(|c| c.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0))).unwrap();

    shop.network(false);
    let started = std::time::Instant::now();
    for c in &shop.counters {
        tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &cola), 1.0)).expect("billing never stops");
    }
    let per_sale = started.elapsed() / shop.counters.len() as u32;
    println!("  offline sale took {per_sale:?} each");
    assert!(per_sale < Duration::from_secs(3), "an unreachable Main Counter must not hold a cashier up");

    shop.network(true);
    shop.assert_converged("router back after an outage");
    let sales_after: i64 = shop.main.with_conn(|c| c.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0))).unwrap();
    assert_eq!(sales_after - sales_before, shop.counters.len() as i64, "no sale lost");
    let expected = 2.0 - shop.counters.len() as f64;
    assert_eq!(shop.hub_stock(&cola), expected);
    if expected < 0.0 {
        assert!(shop.oversold_issues() > 0, "the oversell is flagged");
    }
}

#[test]
#[ignore = "simulator"]
fn sim_an_online_only_item_is_refused_while_the_main_counter_is_unreachable() {
    let shop = Shop::open(1);
    let cola = shop.gid("Cola 500ml");
    shop.main.with_conn(|c| c.execute("UPDATE items SET online_only = 1 WHERE gid = ?1", [&cola])).unwrap();
    shop.sync_all();
    let c = &shop.counters[0];
    shop.network(false);
    let err = tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &cola), 1.0)).unwrap_err();
    assert!(err.contains("can only be sold when stock can be checked"), "{err}");
    shop.network(true);
    tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &cola), 1.0)).expect("sells again once the Main Counter answers");
    shop.assert_converged("online-only item");
}

#[test]
#[ignore = "simulator"]
fn sim_a_table_order_on_one_counter_blocks_a_second_order_on_another() {
    let shop = Shop::open(2);
    let (a, b) = (&shop.counters[0], &shop.counters[1]);
    let table: i64 = a.db.with_conn(|c| c.query_row("SELECT id FROM tables ORDER BY id LIMIT 1", [], |r| r.get(0))).unwrap();
    a.db.try_transaction(|tx| crate::db::orders::create_order(tx, "sim-a", "dine_in", Some(table), None, None, None, None, None, None))
        .unwrap()
        .unwrap();
    shop.sync_all();
    let table_gid: String = a.db.with_conn(|c| c.query_row("SELECT gid FROM tables WHERE id = ?1", [table], |r| r.get(0))).unwrap();
    let table_there: i64 = b.db.with_conn(|c| c.query_row("SELECT id FROM tables WHERE gid = ?1", [&table_gid], |r| r.get(0))).unwrap();
    let second = b
        .db
        .try_transaction(|tx| crate::db::orders::create_order(tx, "sim-b", "dine_in", Some(table_there), None, None, None, None, None, None))
        .unwrap();
    assert!(matches!(second, Err(crate::db::orders::OrderError::TableHasOrder(..))), "{second:?}");
    shop.assert_converged("one order per table across counters");
}

#[test]
#[ignore = "simulator"]
fn sim_a_deal_made_on_the_main_counter_sells_on_another_and_moves_component_stock_everywhere() {
    let shop = Shop::open(2);
    let (cola, noodles) = (shop.gid("Cola 500ml"), shop.gid("Instant Noodles"));
    shop.set_stock("Cola 500ml", 50.0);
    shop.set_stock("Instant Noodles", 50.0);
    let deal = shop
        .main
        .try_transaction(|tx| {
            crate::db::deals::save_deal(
                tx,
                None,
                crate::db::deals::DealInput {
                    name: "Sim meal".into(),
                    price_minor: 10_000,
                    category_id: None,
                    description: None,
                    counter_id: None,
                    discount_percent: 10.0,
                    is_active: true,
                    deal_days: None,
                    deal_time_from: None,
                    deal_time_to: None,
                    components: vec![
                        crate::db::deals::DealComponentInput { item_id: item_id_conn(tx, &cola), qty: 1.0 },
                        crate::db::deals::DealComponentInput { item_id: item_id_conn(tx, &noodles), qty: 2.0 },
                    ],
                },
            )
        })
        .unwrap()
        .unwrap();
    let deal_gid: String = shop.main.with_conn(|c| c.query_row("SELECT gid FROM items WHERE id = ?1", [deal.item.id], |r| r.get(0))).unwrap();
    shop.sync_all();
    let c = &shop.counters[1];
    let sale = tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &deal_gid), 2.0)).unwrap();
    let total: i64 = c.db.with_conn(|x| x.query_row("SELECT total_minor FROM sales WHERE id = ?1", [sale], |r| r.get(0))).unwrap();
    assert_eq!(total, 18_000, "the deal's own discount applies on another counter");
    shop.assert_converged("deal across counters");
    assert_eq!((shop.hub_stock(&cola), shop.hub_stock(&noodles)), (48.0, 46.0));
}

fn item_id_conn(conn: &rusqlite::Connection, gid: &str) -> i64 {
    conn.query_row("SELECT id FROM items WHERE gid = ?1", [gid], |r| r.get(0)).unwrap()
}

#[test]
#[ignore = "simulator"]
fn sim_a_late_joiner_gets_everything_sold_before_it_arrived() {
    let mut shop = Shop::open(1);
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 100.0);
    for _ in 0..5 {
        let c = &shop.counters[0];
        tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &cola), 1.0)).unwrap();
    }
    shop.sync_all();
    shop.join("Late counter");
    shop.assert_converged("late joiner");
    let hello = tauri::async_runtime::block_on(client::hub_hello(&shop.link(&shop.counters[1]), Duration::from_secs(2))).unwrap();
    assert!(hello.main);
}

#[test]
#[ignore = "simulator"]
fn sim_the_main_counter_dies_holding_unread_sales_and_the_stalest_counter_takes_over_without_losing_or_doubling_any() {
    let mut shop = Shop::open(3);
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 10.0);
    let start_sales = shop.sales(&shop.main);
    let sell_on = |shop: &Shop, i: usize, qty: f64| {
        let c = &shop.counters[i];
        tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &cola), qty)).unwrap();
    };
    let push_only = |shop: &Shop, i: usize| {
        // Reaches the Main Counter, but nobody else reads it before it dies.
        let c = &shop.counters[i];
        let link = shop.link(c);
        tauri::async_runtime::block_on(runtime::sync_target(&c.db, &Target::Hub(&link))).unwrap();
    };

    sell_on(&shop, 0, 1.0);
    sell_on(&shop, 1, 1.0);
    shop.sync_all(); // everyone has read up to here
    sell_on(&shop, 1, 2.0);
    push_only(&shop, 1);
    sell_on(&shop, 2, 1.0);
    push_only(&shop, 2);
    let main_install = shop.main.with_conn(local::install_id).unwrap();
    assert_eq!(shop.hub_stock(&cola), 5.0, "the old Main Counter had all four sales");

    // It dies. Counter 0 — the one that read the least — wins term 2.
    shop.take_over(0, 2);
    let new_install = shop.main.with_conn(local::install_id).unwrap();
    assert_ne!(new_install, main_install);
    shop.sync_all();
    assert_eq!(shop.hub_stock(&cola), 5.0, "the sales only the dead Main Counter had were sent again, once");
    assert_eq!(shop.sales(&shop.main) - start_sales, 4, "no sale lost");

    // Selling goes on under the new Main Counter.
    tauri::async_runtime::block_on(sell(&shop.counters[0].db, item_id(&shop.counters[0].db, &cola), 1.0)).unwrap();
    shop.sync_all();
    assert_eq!(shop.hub_stock(&cola), 4.0);

    // The old one comes back and follows.
    shop.old_main_returns(&new_install, 2);
    shop.assert_converged("takeover after the Main Counter died");
    assert_eq!(shop.hub_stock(&cola), 4.0, "the old Main Counter coming back counts nothing twice");
    assert_eq!(shop.sales(&shop.main) - start_sales, 5);
}

fn share_of(db: &Db, gid: &str) -> f64 {
    db.with_conn(|c| super::quota::left_gid(c, gid)).unwrap()
}

impl Shop {
    /// Pool plus every counter's share: the business's real stock.
    fn total_stock(&self, gid: &str) -> f64 {
        let shares: f64 = self.counters.iter().map(|c| share_of(&c.db, gid)).sum::<f64>() + share_of(&self.main, gid);
        self.hub_stock(gid) + shares
    }

    fn use_quota(&self, name: &str) {
        self.main.with_conn(|c| c.execute("UPDATE items SET offline_quota = 1 WHERE name = ?1", [name])).unwrap();
        self.sync_all();
        self.sync_all(); // shares are handed out once every counter has been seen
    }
}

#[test]
#[ignore = "simulator"]
fn sim_quota_shares_the_last_units_so_cut_off_counters_sell_exactly_what_exists() {
    let shop = Shop::open(3); // 4 counters with the Main Counter
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 8.0);
    shop.use_quota("Cola 500ml");
    let shares: Vec<f64> = shop.counters.iter().map(|c| share_of(&c.db, &cola)).collect();
    println!("  shares {shares:?}, Main {}, pool {}", share_of(&shop.main, &cola), shop.hub_stock(&cola));
    assert!(shares.iter().all(|s| *s == 2.0), "each counter holds 2: {shares:?}");
    assert_eq!(share_of(&shop.main, &cola), 2.0);
    assert_eq!(shop.hub_stock(&cola), 0.0, "all 8 are shared out");
    assert_eq!(item_stock(&shop.counters[0].db, &cola), 2.0, "a counter sees its own share as stock");
    assert_eq!(shop.total_stock(&cola), 8.0);

    // Router down: every counter sells, but only its own share.
    shop.network(false);
    for c in &shop.counters {
        let id = item_id(&c.db, &cola);
        tauri::async_runtime::block_on(sell(&c.db, id, 2.0)).expect("its share sells offline");
        let err = tauri::async_runtime::block_on(sell(&c.db, id, 1.0)).unwrap_err();
        assert!(err.contains("own share"), "the third one is refused: {err}");
    }
    tauri::async_runtime::block_on(sell(&shop.main, item_id(&shop.main, &cola), 2.0)).expect("the Main Counter sells its share too");
    shop.network(true);
    shop.assert_converged("quota after an outage");
    assert_eq!(shop.total_stock(&cola), 0.0, "8 sold, 8 existed");
    assert_eq!(shop.oversold_issues(), 0, "never more than exists");
}

#[test]
#[ignore = "simulator"]
fn sim_quota_an_online_counter_with_an_empty_pool_sells_from_its_share_and_the_others_are_told_where_stock_is() {
    let shop = Shop::open(2);
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 3.0);
    shop.use_quota("Cola 500ml");
    assert_eq!(shop.hub_stock(&cola), 0.0);
    let (a, b) = (&shop.counters[0], &shop.counters[1]);
    tauri::async_runtime::block_on(sell(&a.db, item_id(&a.db, &cola), 1.0)).expect("online, pool empty: from its share");
    shop.sync_all();
    tauri::async_runtime::block_on(sell(&b.db, item_id(&b.db, &cola), 1.0)).expect("b sells its own");
    shop.sync_all();
    // With 1 left for 3 counters the target drops to 0: the share comes
    // back to the pool, and an online counter can still sell it.
    tauri::async_runtime::block_on(sell(&b.db, item_id(&b.db, &cola), 1.0)).expect("the last one, from the pool");
    shop.sync_all();
    let err = tauri::async_runtime::block_on(sell(&b.db, item_id(&b.db, &cola), 1.0)).unwrap_err();
    println!("  {err}");
    assert!(err.contains("Not enough stock"), "{err}");
    shop.assert_converged("quota online");
    assert_eq!(shop.total_stock(&cola), 0.0, "3 existed, 3 sold");
}

#[test]
#[ignore = "simulator"]
fn sim_quota_switched_off_every_share_goes_back_to_the_pool() {
    let shop = Shop::open(2);
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 9.0);
    shop.use_quota("Cola 500ml");
    assert_eq!(shop.hub_stock(&cola), 0.0);
    shop.main.with_conn(|c| c.execute("UPDATE items SET offline_quota = 0 WHERE gid = ?1", [&cola])).unwrap();
    shop.sync_all();
    shop.sync_all();
    assert_eq!(shop.hub_stock(&cola), 9.0, "all back in the pool");
    assert!(shop.counters.iter().all(|c| share_of(&c.db, &cola) == 0.0));
    shop.assert_converged("quota off");
}

#[test]
#[ignore = "simulator"]
fn sim_quota_survives_a_main_counter_takeover() {
    let mut shop = Shop::open(3);
    let cola = shop.gid("Cola 500ml");
    shop.set_stock("Cola 500ml", 8.0);
    shop.use_quota("Cola 500ml");
    shop.network(false);
    let c = &shop.counters[1];
    tauri::async_runtime::block_on(sell(&c.db, item_id(&c.db, &cola), 1.0)).unwrap();
    shop.network(true);
    shop.take_over(0, 2);
    shop.sync_all();
    shop.sync_all();
    let total = shop.total_stock(&cola);
    println!("  after takeover: pool {}, total {total}", shop.hub_stock(&cola));
    // The old Main Counter's own share is out of reach while it is gone.
    assert!(total <= 7.0 && total >= 5.0, "never more than exists: {total}");
    let new_main = shop.main.with_conn(local::install_id).unwrap();
    shop.old_main_returns(&new_main, 2);
    shop.assert_converged("quota through a takeover");
    assert_eq!(shop.total_stock(&cola), 7.0, "8 minus the one sold, nothing lost or doubled");
}

#[test]
#[ignore = "simulator"]
fn sim_a_fresh_install_that_joins_is_already_set_up_with_the_business_staff_and_no_wizard() {
    let mut shop = Shop::open(1);
    // The Main Counter's business has its own staff.
    shop.main
        .with_conn(|c| crate::db::users::create(c, "Sana", "4321", crate::db::users::Role::Cashier).map(|_| ()).map_err(|_| rusqlite::Error::InvalidQuery))
        .unwrap();
    shop.sync_all();
    // A brand-new install: not set up, only its own seeded Owner.
    let dir = temp_dir("fresh");
    let db = Arc::new(Db::open(dir.clone()).unwrap());
    assert!(!db.with_conn(|c| c.query_row("SELECT onboarding_completed FROM app_config", [], |r| r.get::<_, bool>(0))).unwrap());
    add_licence(&db);
    let from = db.with_conn(local::install_id).unwrap();
    let link = HubLink { addr: shop.addr.clone(), key: LanKey::from_license_key(LICENCE), from };
    tauri::async_runtime::block_on(async {
        db.with_conn(engine::clear_staging).unwrap();
        let mut since = 0;
        let last = loop {
            let page = Target::Hub(&link).pull(since, 1000, 0, None).await.unwrap();
            db.with_transaction(|tx| engine::stage_page(tx, &page)).unwrap();
            since = page.cursor;
            if !page.more {
                break page;
            }
        };
        db.try_transaction(|tx| engine::replace_with_staged(tx, &last)).unwrap().unwrap();
    });
    let (setup_done, sana, owners): (bool, i64, i64) = db
        .with_conn(|c| {
            Ok((
                c.query_row("SELECT onboarding_completed FROM app_config", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM users WHERE name = 'Sana'", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM users WHERE role = 'owner'", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert!(setup_done, "joining a business that has data skips the setup wizard");
    assert_eq!(sana, 1, "the business's staff can log in here");
    assert_eq!(owners, 1, "its own seeded Owner was replaced, not added to");
    assert_eq!(
        db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))).unwrap(),
        shop.main.with_conn(|c| c.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))).unwrap()
    );
    std::fs::remove_dir_all(dir).ok();
}
