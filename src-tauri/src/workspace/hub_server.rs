//! The Main Counter's listener for the shop's other counters (TCP
//! `hub::PORT`). Every body is sealed (`lan_crypto`); anything that does not
//! open with this business's key is refused before it is read as JSON. Each
//! request gets its own short thread, and every one of them goes through the
//! single `Db` connection, so they are applied one at a time.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::hub;
use super::lan_crypto::{request_aad, response_aad, MAX_SKEW_SECS};
use super::media::MediaDirs;
use crate::db::Db;

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Starts listening, once. If the port is taken (another copy of the app) or
/// blocked, the other counters simply cannot reach this one; say so in the log.
pub fn ensure_started(app: &AppHandle) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("workspace-hub".into()).spawn(move || {
        let server = match tiny_http::Server::http(("0.0.0.0", hub::PORT)) {
            Ok(server) => server,
            Err(e) => {
                crate::startup_log::warn(&format!("workspace: Main Counter could not listen on port {}: {e}", hub::PORT));
                RUNNING.store(false, Ordering::SeqCst);
                return;
            }
        };
        crate::startup_log::log(&format!("workspace: Main Counter listening on port {}", hub::PORT));
        for request in server.incoming_requests() {
            let app = app.clone();
            let _ = std::thread::Builder::new().name("workspace-hub-req".into()).spawn(move || serve(&app, request));
        }
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn header(request: &tiny_http::Request, name: &str) -> Option<String> {
    request.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string())
}

fn plain(status: u16) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    tiny_http::Response::from_data(Vec::new()).with_status_code(status)
}

fn serve(app: &AppHandle, mut request: tiny_http::Request) {
    let path = request.url().split('?').next().unwrap_or_default().to_string();
    let from = header(&request, "X-Diwan-From").unwrap_or_default();
    let timestamp: i64 = header(&request, "X-Diwan-Ts").and_then(|t| t.parse().ok()).unwrap_or(0);
    if *request.method() != tiny_http::Method::Post {
        let _ = request.respond(plain(405));
        return;
    }
    let mut sealed = Vec::new();
    if request.as_reader().take(hub::MAX_BODY as u64 + 1).read_to_end(&mut sealed).is_err() || sealed.len() > hub::MAX_BODY {
        let _ = request.respond(plain(413));
        return;
    }
    let Ok(dir) = crate::profile::data_dir(app) else {
        let _ = request.respond(plain(500));
        return;
    };
    let (status, body, changed) = answer(&app.state::<Db>(), &MediaDirs::new(&dir), &path, &from, timestamp, &sealed);
    if changed {
        // The others (and this counter's own screens) pick it up now.
        super::lan::announce();
        super::runtime::nudge();
    }
    let _ = request.respond(tiny_http::Response::from_data(body).with_status_code(status));
}

/// One sealed request in, one sealed answer out (an empty body for a request
/// that did not open). Also returns whether data changed.
pub fn answer(db: &Db, dirs: &MediaDirs, path: &str, from: &str, timestamp: i64, sealed: &[u8]) -> (u16, Vec<u8>, bool) {
    let Ok(Some(key)) = db.with_conn(hub::lan_key) else {
        return (503, Vec::new(), false);
    };
    if from.len() > 64 || (chrono::Utc::now().timestamp() - timestamp).abs() > MAX_SKEW_SECS {
        return (401, Vec::new(), false);
    }
    let Some((nonce, plain_body)) = key.open(&request_aad(path, from, timestamp), sealed) else {
        return (401, Vec::new(), false); // another business, or not a counter at all
    };
    let body: Value = serde_json::from_slice(&plain_body).unwrap_or(Value::Null);
    let (status, reply, changed) = match hub::handle(db, dirs, path, &body, from) {
        Ok((reply, changed)) => (200, reply, changed),
        Err((status, code, message)) => (status, json!({ "error": message, "code": code }), false),
    };
    let (_, sealed_reply) = key.seal(&response_aad(&nonce), reply.to_string().as_bytes());
    (status, sealed_reply, changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::client::{self, HubLink, Target};
    use crate::workspace::lan_crypto::LanKey;
    use std::time::Duration;

    const LICENCE: &str = "DWN-TEST-LAN-0001";

    fn temp_db(label: &str) -> (Db, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("diwan-hub-{label}-{}-{nanos}", std::process::id()));
        (Db::open(dir.clone()).unwrap(), dir)
    }

    /// A Main Counter answering on a real local port, like `ensure_started`.
    fn start_main() -> (String, std::path::PathBuf) {
        let (db, dir) = temp_db("main");
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO license_status (id, license_key, payload_b64, signature_b64, kid, server_issued_at, high_water_local_ts, last_online_check)
                 VALUES (1, ?1, '', '', '', 0, 0, 0)",
                [LICENCE],
            )?;
            conn.execute("UPDATE sync_state SET mode = 'connected' WHERE id = 1", [])?;
            conn.execute("INSERT INTO sync_central_stock (item_gid, qty) SELECT gid, stock_qty FROM items WHERE is_service = 0", [])?;
            let me = crate::workspace::local::install_id(conn)?;
            conn.execute("UPDATE app_config SET lan_hub = ?1", [me])?;
            Ok(())
        })
        .unwrap();
        hub::local_round(&db).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap().to_string();
        let dirs = MediaDirs::new(&dir);
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let path = request.url().to_string();
                let from = header(&request, "X-Diwan-From").unwrap_or_default();
                let ts = header(&request, "X-Diwan-Ts").and_then(|t| t.parse().ok()).unwrap_or(0);
                let mut sealed = Vec::new();
                request.as_reader().read_to_end(&mut sealed).unwrap();
                let (status, body, _) = answer(&db, &dirs, &path, &from, ts, &sealed);
                let _ = request.respond(tiny_http::Response::from_data(body).with_status_code(status));
            }
        });
        (addr, dir)
    }

    #[test]
    fn a_counter_reaches_the_main_counter_over_a_real_socket_and_a_stranger_is_refused() {
        let (addr, dir) = start_main();
        let link = HubLink { addr: addr.clone(), key: LanKey::from_license_key(LICENCE), from: "counter2".into() };
        tauri::async_runtime::block_on(async {
            let hello = client::hub_hello(&link, Duration::from_secs(5)).await.unwrap();
            assert!(hello.main && hello.epoch.is_some());

            let page = Target::Hub(&link).pull(0, 50, 0, None).await.unwrap();
            assert!(!page.changes.is_empty() && page.epoch == hello.epoch, "the business arrives over the network");

            let gid = page.changes.iter().find(|c| c.entity == "items").unwrap().gid.clone();
            let reply = Target::Hub(&link).reserve("sale:counter2:0001", &[(gid, 1.0)]).await.unwrap();
            assert_eq!(reply.status, "ok");

            let photo = vec![0xffu8, 0xd8, 0xff, 1, 2, 3];
            Target::Hub(&link).media_upload("item-test01.jpg", photo.clone()).await.unwrap();
            assert_eq!(Target::Hub(&link).media_missing(&["item-test01.jpg".into(), "item-nope.jpg".into()]).await.unwrap(), vec!["item-nope.jpg"]);
            assert_eq!(Target::Hub(&link).media_fetch("item-test01.jpg").await.unwrap(), Some(photo));

            let stranger = HubLink { addr, key: LanKey::from_license_key("DWN-SOMEONE-ELSE"), from: "guest".into() };
            let refused = client::hub_hello(&stranger, Duration::from_secs(5)).await.unwrap_err();
            assert_eq!(refused.code(), Some("other_business"), "a device without the licence gets nothing");
        });
        std::fs::remove_dir_all(dir).ok();
    }
}
