---
name: diwan-multi-counter-test
description: Test Diwan POS across several counters (Wi-Fi sync with a Main Counter, cloud sync, stock races, router outages, table orders, deals) and fix the bugs found. Use when asked to test multi-counter behaviour, check that counters stay in sync, reproduce a sync/stock bug, or verify a change to billing, stock, orders or `src-tauri/src/workspace/`.
---

# Diwan multi-counter testing

Three layers, cheapest first. Run layer 1 for every change that touches selling, stock, orders, deals or sync; layer 2 when a scenario needs the real screens.

## Layer 1 — the simulator (no network, no cloud, ~1 min)

`src-tauri/src/workspace/sim.rs`: a real Main Counter on a local socket, N counter databases, and the app's own sale path (`runtime::reserve_for_sale` → `record_sale` → `sales::create_sale`) and sync path (`runtime::sync_target`, `hub::local_round`). `Shop::assert_converged` checks after every scenario that every counter equals the Main Counter: same stock per item, same sales, empty outbox, nothing parked.

```bash
cd src-tauri && cargo test --lib workspace::sim -- --ignored --nocapture --test-threads=1
cd src-tauri && DIWAN_SIM_COUNTERS=20 cargo test --lib workspace::sim -- --ignored --nocapture --test-threads=1
```

Always run with 4 and with 20 counters: load bugs (timeouts turning into unchecked sales) only show with many counters at once.

Scenarios present: stock quotas (shared out, cut-off counters sell exactly their share, an online counter with an empty pool sells from its share, quota switched off returns every share, quotas through a takeover — compare `Shop::total_stock`, pool plus every share); the Main Counter dies holding sales nobody else read and the *stalest* counter takes over (`Shop::take_over`, `old_main_returns` — nothing may be lost or doubled); sales on every counter; all counters racing for the last units (`JoinSet`, truly concurrent); router down then back (`Shop::network(false)` points counters at a closed port); online-only item refused offline; one order per table across counters; deal sold on another counter; late joiner. Add one for every new bug or feature — build it from `Shop::open`, `sell`, `set_stock`, `network`, `sync_all`, `assert_converged`.

The other automated layers, run after a fix:

```bash
cd src-tauri && cargo test --lib workspace::hub      # counters through the real hub store
cd src-tauri && cargo test --lib hub_server          # sealed requests over a real socket
cd src-tauri && cargo test --lib workspace::election # takeover: deaths, returns, split networks, Wi-Fi blips
cd src-tauri && cargo test --lib                     # everything (~12 min: run in the background)
npm test && npm run build                            # frontend logic + typecheck
```

## Layer 2 — real windows on one computer

Debug builds read `DIWAN_PROFILE=<name>` (`src-tauri/src/profile.rs`): that window keeps its own database under `<app data>/profiles/<name>/` and counts as its own device for the licence. Release builds ignore it.

1. Start the UI server once and build the debug binary: `npm run dev` in one terminal tab, `cd src-tauri && cargo build` once.
2. Start each counter in its own terminal tab: `DIWAN_PROFILE=main src-tauri/target/debug/tauri-app`, then `DIWAN_PROFILE=c2 …`, `DIWAN_PROFILE=c3 …`.
3. Connecting a counter to a business needs the licence server. Use a local one (see CLAUDE.md): `php -S 127.0.0.1:8099 router.php` in the backend repo's `backend/public/`, and start each window with `DIWAN_LICENSE_API_BASE=http://127.0.0.1:8099/api` as well. Use a test licence with enough device slots; never a customer's.
4. In `main`: activate the licence, Settings → Business & counters → Connect → upload, then **Make this the Main Counter**. In `c2`/`c3`: activate the same licence, Connect → download. They find the Main Counter by scanning (127.0.0.1 is included), since only one window can hold the UDP heartbeat port.
5. Drive the scenario on the screens, then compare Inventory stock and Reports on every window.

Only one window can be the Main Counter (TCP 47292). Stopping the `main` process is the "Main Counter off" test: with 3+ counters one of the others must take over within ~15 s; with 2 they keep billing offline and catch up when it is back. On one computer only one window holds the UDP port (47291), so elections need real machines (layer 3); layer 2 checks everything else.

## Layer 3 — real machines

Same steps on 2–3 computers on one Wi-Fi. Extra checks: the OS firewall prompt (allow private networks), a router restart (new IPs: counters must find the Main Counter again within seconds), clocks more than 15 minutes apart (refused, with a message about the clock).

## Bug loop

1. Reproduce it as a simulator scenario (or a `workspace/hub/tests.rs` test) that fails. No fix without a failing test first.
2. Find the root cause in shared code (`hub_store`, `runtime`, `engine`, `client`, `db::*`), never by special-casing the scenario.
3. Fix, rerun layer 1 with 4 and 20 counters, then the full Rust suite and `npm run build`.
4. Report: what failed, the cause, the fix, which commands passed, and what was not checked (layers 2–3 need a person or real hardware).

## Known limits to check against, not to "fix" silently

- With the Main Counter unreachable, an ordinary item can be oversold; that is by design (flagged as `oversold` and in Inventory's banner). `items.online_only` refuses instead.
- Switching the Main Counter or turning Wi-Fi sync off reaches the other counters through the cloud, so it needs internet.
- Automatic takeover needs 3+ desktop counters on the network; phones follow but never vote or lead.
- A counter's displayed stock includes its own quota share, so counters legitimately show different numbers for a quota item; compare pool + shares, not raw `stock_qty`.
- If the Main Counter crashes seconds after granting a share and before the new one read it, that grant is unknown to the new one: a few units can be counted back. Rare; flag it, don't hide it.
