//! Deals (bundles): one item sold at one price that is made of other items.
//!
//! A deal is an ordinary `items` row with `is_deal = 1` and `is_service = 1`,
//! so pricing, carts, orders, receipts, tokens, refunds and sync treat it like
//! any other line, and it never holds stock of its own. What it is made of is
//! `deal_items`; selling it takes its components' stock (`take_stock`, from
//! `sales::insert_priced_sale`), refunding puts it back (`return_stock`), and a
//! connected counter reserves the components centrally (`expand_stock_lines`).

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::items::{self, Item, ItemError};
use super::sales::SaleError;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DealComponentInput {
    pub item_id: i64,
    pub qty: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DealComponent {
    pub item_id: i64,
    pub name: String,
    pub qty: f64,
    pub unit: Option<String>,
}

/// A deal as the screens show it: the item plus what it is made of.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deal {
    #[serde(flatten)]
    pub item: Item,
    pub components: Vec<DealComponent>,
}

/// Everything the deal form submits — a full replace, like `ItemInput`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DealInput {
    pub name: String,
    pub price_minor: i64,
    pub category_id: Option<i64>,
    pub description: Option<String>,
    pub counter_id: Option<i64>,
    #[serde(default)]
    pub discount_percent: f64,
    #[serde(default = "yes")]
    pub is_active: bool,
    #[serde(default)]
    pub deal_days: Option<i64>,
    #[serde(default)]
    pub deal_time_from: Option<String>,
    #[serde(default)]
    pub deal_time_to: Option<String>,
    pub components: Vec<DealComponentInput>,
}

fn valid_hhmm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && s[..2].bytes().all(|c| c.is_ascii_digit())
        && s[3..].bytes().all(|c| c.is_ascii_digit())
        && s[..2].parse::<u32>().is_ok_and(|h| h < 24)
        && s[3..].parse::<u32>().is_ok_and(|m| m < 60)
}

fn yes() -> bool {
    true
}

pub fn components(conn: &Connection, deal_id: i64) -> Result<Vec<DealComponent>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT d.item_id, i.name, d.qty, i.unit FROM deal_items d JOIN items i ON i.id = d.item_id
          WHERE d.deal_id = ?1 ORDER BY d.id",
    )?;
    let rows = stmt.query_map(params![deal_id], |row| {
        Ok(DealComponent { item_id: row.get(0)?, name: row.get(1)?, qty: row.get(2)?, unit: row.get(3)? })
    })?;
    rows.collect()
}

/// "1× Burger, 2× Fries" for a deal line's receipt/token sub-line; `None` for an ordinary item.
// shortcut: reprints show the deal's components as they are now, not as sold; snapshot them per sale line if deals get edited often.
pub fn contents(conn: &Connection, item_id: i64) -> Option<String> {
    let parts = components(conn, item_id).ok()?;
    if parts.is_empty() {
        return None;
    }
    let text = |c: &DealComponent| {
        let qty = crate::printer::layout::format_qty(c.qty);
        match &c.unit {
            Some(unit) => format!("{qty} {unit}× {}", c.name),
            None => format!("{qty}× {}", c.name),
        }
    };
    Some(parts.iter().map(text).collect::<Vec<_>>().join(", "))
}

/// Every deal, by name. Archived ones only with `include_inactive`.
pub fn list_deals(conn: &Connection, include_inactive: bool) -> Result<Vec<Deal>, rusqlite::Error> {
    let ids: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT id FROM items WHERE is_deal = 1 AND (?1 = 1 OR is_active = 1) ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map(params![include_inactive as i64], |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut deals = Vec::with_capacity(ids.len());
    for id in ids {
        let item = match items::get_item(conn, id) {
            Ok(item) => item,
            Err(ItemError::Sqlite(e)) => return Err(e),
            Err(_) => continue,
        };
        deals.push(Deal { components: components(conn, id)?, item });
    }
    Ok(deals)
}

/// Creates (`id = None`) or replaces a deal and its components.
pub fn save_deal(tx: &Transaction, id: Option<i64>, input: DealInput) -> Result<Deal, ItemError> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(ItemError::Validation("Deal name cannot be empty".into()));
    }
    if input.price_minor < 0 {
        return Err(ItemError::Validation("Price cannot be negative".into()));
    }
    if !input.discount_percent.is_finite() || !(0.0..=100.0).contains(&input.discount_percent) {
        return Err(ItemError::Validation("Discount must be between 0 and 100%".into()));
    }
    let days = input.deal_days.filter(|d| *d != 0);
    if input.deal_days.is_some_and(|d| !(0..=127).contains(&d)) {
        return Err(ItemError::Validation("Deal days are not valid".into()));
    }
    let blank = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (time_from, time_to) = (blank(&input.deal_time_from), blank(&input.deal_time_to));
    if time_from.is_some() != time_to.is_some() {
        return Err(ItemError::Validation("Set both the From and To time, or leave both empty".into()));
    }
    if time_from.iter().chain(time_to.iter()).any(|t| !valid_hhmm(t)) {
        return Err(ItemError::Validation("Deal times must look like 18:00".into()));
    }
    if input.components.is_empty() {
        return Err(ItemError::Validation("Add at least one item to the deal".into()));
    }
    if let Some(category_id) = input.category_id {
        let exists: bool =
            tx.query_row("SELECT EXISTS(SELECT 1 FROM categories WHERE id = ?1)", params![category_id], |r| r.get(0))?;
        if !exists {
            return Err(ItemError::UnknownCategory(category_id));
        }
    }
    if let Some(counter_id) = input.counter_id {
        let exists: bool =
            tx.query_row("SELECT EXISTS(SELECT 1 FROM counters WHERE id = ?1)", params![counter_id], |r| r.get(0))?;
        if !exists {
            return Err(ItemError::UnknownCounter(counter_id));
        }
    }

    // One row per component; the same item picked twice is one line.
    let mut wanted: Vec<DealComponentInput> = Vec::new();
    for c in &input.components {
        if !c.qty.is_finite() || c.qty <= 0.0 {
            return Err(ItemError::Validation("Each deal item needs a quantity above zero".into()));
        }
        if Some(c.item_id) == id {
            return Err(ItemError::Validation("A deal cannot contain itself".into()));
        }
        let row: Option<(String, bool)> = tx
            .query_row("SELECT name, is_deal FROM items WHERE id = ?1", params![c.item_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (component_name, is_deal) = row.ok_or_else(|| ItemError::Validation(format!("Item {} no longer exists", c.item_id)))?;
        if is_deal {
            return Err(ItemError::Validation(format!("{component_name} is a deal; a deal can't contain another deal")));
        }
        match wanted.iter_mut().find(|w| w.item_id == c.item_id) {
            Some(w) => w.qty += c.qty,
            None => wanted.push(c.clone()),
        }
    }

    let description = input.description.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let deal_id = match id {
        None => {
            tx.execute(
                "INSERT INTO items (name, price_minor, category_id, description, counter_id, discount_percent, is_active,
                                    is_service, is_deal, deal_days, deal_time_from, deal_time_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 1, ?8, ?9, ?10)",
                params![name, input.price_minor, input.category_id, description, input.counter_id, input.discount_percent, input.is_active, days, time_from, time_to],
            )?;
            tx.last_insert_rowid()
        }
        Some(id) => {
            let changed = tx.execute(
                "UPDATE items SET name = ?1, price_minor = ?2, category_id = ?3, description = ?4, counter_id = ?5,
                        discount_percent = ?6, is_active = ?7, deal_days = ?9, deal_time_from = ?10, deal_time_to = ?11,
                        updated_at = datetime('now', 'localtime')
                  WHERE id = ?8 AND is_deal = 1",
                params![name, input.price_minor, input.category_id, description, input.counter_id, input.discount_percent, input.is_active, id, days, time_from, time_to],
            )?;
            if changed == 0 {
                return Err(ItemError::NotFound);
            }
            id
        }
    };

    // Diff instead of delete-all + insert, so a synced counter sees only
    // what changed.
    let existing: Vec<(i64, i64, f64)> = {
        let mut stmt = tx.prepare("SELECT id, item_id, qty FROM deal_items WHERE deal_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map(params![deal_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut kept: Vec<i64> = Vec::new();
    for (row_id, item_id, qty) in existing {
        match wanted.iter().find(|w| w.item_id == item_id) {
            Some(w) if !kept.contains(&item_id) => {
                if (w.qty - qty).abs() > f64::EPSILON {
                    tx.execute("UPDATE deal_items SET qty = ?1 WHERE id = ?2", params![w.qty, row_id])?;
                }
                kept.push(item_id);
            }
            _ => {
                tx.execute("DELETE FROM deal_items WHERE id = ?1", params![row_id])?;
            }
        }
    }
    for w in wanted.iter().filter(|w| !kept.contains(&w.item_id)) {
        tx.execute("INSERT INTO deal_items (deal_id, item_id, qty) VALUES (?1, ?2, ?3)", params![deal_id, w.item_id, w.qty])?;
    }

    Ok(Deal { item: items::get_item(tx, deal_id)?, components: components(tx, deal_id)? })
}

/// (component id, qty per deal) of the stocked components of `item_id` —
/// empty for anything that is not a deal.
fn stocked_components(conn: &Connection, item_id: i64) -> Result<Vec<(i64, String, f64)>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.item_id, i.name, d.qty FROM deal_items d JOIN items i ON i.id = d.item_id
          WHERE d.deal_id = ?1 AND i.is_service = 0 ORDER BY d.id",
    )?;
    let rows = stmt.query_map(params![item_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect()
}

/// Takes the stock of `qty` deals' components. A no-op for a plain item.
pub fn take_stock(tx: &Transaction, item_id: i64, qty: f64) -> Result<(), SaleError> {
    for (component_id, name, per_deal) in stocked_components(tx, item_id)? {
        let need = per_deal * qty;
        let changed = tx.execute(
            "UPDATE items SET stock_qty = stock_qty - ?1 WHERE id = ?2 AND stock_qty >= ?1",
            params![need, component_id],
        )?;
        if changed == 0 {
            let available: f64 = tx.query_row("SELECT stock_qty FROM items WHERE id = ?1", params![component_id], |r| r.get(0))?;
            return Err(SaleError::InsufficientStock { name, available, requested: need });
        }
    }
    Ok(())
}

/// The inverse of `take_stock`, for a refunded deal.
// shortcut: uses the deal's components as they are now, not as sold; snapshot them per sale line if deals get edited often.
pub fn return_stock(tx: &Transaction, item_id: i64, qty: f64) -> Result<(), rusqlite::Error> {
    for (component_id, _, per_deal) in stocked_components(tx, item_id)? {
        tx.execute("UPDATE items SET stock_qty = stock_qty + ?1 WHERE id = ?2", params![per_deal * qty, component_id])?;
    }
    Ok(())
}

/// A cart's (item, qty) lines with each deal replaced by its components —
/// the stock a sale will really take.
pub fn expand_stock_lines(conn: &Connection, lines: &[(i64, f64)]) -> Result<Vec<(i64, f64)>, rusqlite::Error> {
    let mut out = Vec::with_capacity(lines.len());
    for &(item_id, qty) in lines {
        let parts = stocked_components(conn, item_id)?;
        if parts.is_empty() {
            out.push((item_id, qty));
        } else {
            out.extend(parts.into_iter().map(|(id, _, per_deal)| (id, per_deal * qty)));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::test_conn;
    use crate::db::test_support::{in_tx, item_id, one_line_sale, stock};

    fn combo(conn: &mut rusqlite::Connection) -> Deal {
        let cola = item_id(conn, "Cola 500ml");
        let noodles = item_id(conn, "Instant Noodles");
        in_tx(conn, |tx| {
            save_deal(
                tx,
                None,
                DealInput {
                    name: "Lunch deal".into(),
                    price_minor: 12000,
                    category_id: None,
                    description: None,
                    counter_id: None,
                    discount_percent: 0.0,
                    is_active: true,
                    deal_days: None,
                    deal_time_from: None,
                    deal_time_to: None,
                    components: vec![
                        DealComponentInput { item_id: cola, qty: 1.0 },
                        DealComponentInput { item_id: noodles, qty: 2.0 },
                    ],
                },
            )
        })
        .unwrap()
    }

    #[test]
    fn a_deal_line_carries_its_contents_on_the_sale_and_the_token() {
        let mut conn = test_conn();
        let deal = combo(&mut conn);
        let sale = in_tx(&mut conn, |tx| crate::db::sales::create_sale(tx, one_line_sale(deal.item.id, 1.0))).unwrap();
        let expected = Some("1× Cola 500ml, 2× Instant Noodles".to_string());
        assert_eq!(sale.items[0].deal_contents, expected);
        let cola = item_id(&conn, "Cola 500ml");
        let plain = in_tx(&mut conn, |tx| crate::db::sales::create_sale(tx, one_line_sale(cola, 1.0))).unwrap();
        assert_eq!(plain.items[0].deal_contents, None);
        assert_eq!(contents(&conn, deal.item.id), expected);
    }

    #[test]
    fn selling_a_deal_takes_its_components_stock_and_a_refund_puts_it_back() {
        let mut conn = test_conn();
        let deal = combo(&mut conn);
        assert!(deal.item.is_deal && deal.item.is_service);
        assert_eq!(deal.components.len(), 2);
        let (cola0, noodles0) = (stock(&conn, "Cola 500ml"), stock(&conn, "Instant Noodles"));

        let sale = in_tx(&mut conn, |tx| crate::db::sales::create_sale(tx, one_line_sale(deal.item.id, 1.0))).unwrap();
        assert_eq!(sale.total_minor, 12000);
        assert_eq!(stock(&conn, "Cola 500ml"), cola0 - 1.0);
        assert_eq!(stock(&conn, "Instant Noodles"), noodles0 - 2.0);

        in_tx(&mut conn, |tx| return_stock(tx, deal.item.id, 1.0)).unwrap();
        assert_eq!(stock(&conn, "Instant Noodles"), noodles0);

        let lines = expand_stock_lines(&conn, &[(deal.item.id, 1.0)]).unwrap();
        assert_eq!(lines.len(), 2, "a deal reserves its components, not itself");
    }

    #[test]
    fn a_deal_refuses_the_sale_when_a_component_runs_short_and_rolls_back() {
        let mut conn = test_conn();
        let deal = combo(&mut conn);
        let cola0 = stock(&conn, "Cola 500ml");
        let noodles0 = stock(&conn, "Instant Noodles");
        let qty = (noodles0 / 2.0).floor() + 1.0;
        let err = in_tx(&mut conn, |tx| crate::db::sales::create_sale(tx, one_line_sale(deal.item.id, qty))).unwrap_err();
        assert!(matches!(err, SaleError::InsufficientStock { .. }));
        assert_eq!(stock(&conn, "Cola 500ml"), cola0, "nothing taken");
    }

    #[test]
    fn editing_a_deal_replaces_its_components_and_rejects_bad_input() {
        let mut conn = test_conn();
        let deal = combo(&mut conn);
        let cola = item_id(&conn, "Cola 500ml");
        let edit = |components| DealInput {
            name: "Lunch deal".into(),
            price_minor: 9000,
            category_id: None,
            description: None,
            counter_id: None,
            discount_percent: 10.0,
            is_active: true,
            deal_days: None,
            deal_time_from: None,
            deal_time_to: None,
            components,
        };
        let saved = in_tx(&mut conn, |tx| save_deal(tx, Some(deal.item.id), edit(vec![DealComponentInput { item_id: cola, qty: 3.0 }]))).unwrap();
        assert_eq!(saved.components.len(), 1);
        assert_eq!(saved.components[0].qty, 3.0);
        assert_eq!(saved.item.sell_price_minor, 8100);

        assert!(in_tx(&mut conn, |tx| save_deal(tx, Some(deal.item.id), edit(vec![]))).is_err());
        let nested = vec![DealComponentInput { item_id: deal.item.id, qty: 1.0 }];
        assert!(in_tx(&mut conn, |tx| save_deal(tx, None, edit(nested))).is_err(), "no deal inside a deal");
        assert_eq!(list_deals(&conn, false).unwrap().len(), 1);
    }

    #[test]
    fn availability_window_round_trips_and_is_validated() {
        let mut conn = test_conn();
        let deal = combo(&mut conn);
        let cola = item_id(&conn, "Cola 500ml");
        let with = |days, from: Option<&str>, to: Option<&str>| DealInput {
            name: "Happy hour".into(),
            price_minor: 100,
            category_id: None,
            description: None,
            counter_id: None,
            discount_percent: 0.0,
            is_active: true,
            deal_days: days,
            deal_time_from: from.map(Into::into),
            deal_time_to: to.map(Into::into),
            components: vec![DealComponentInput { item_id: cola, qty: 1.0 }],
        };
        let mut save = |input| in_tx(&mut conn, |tx| save_deal(tx, Some(deal.item.id), input));
        let ok = save(with(Some(48), Some("18:00"), Some("21:00"))).unwrap().item;
        assert_eq!((ok.deal_days, ok.deal_time_from.as_deref(), ok.deal_time_to.as_deref()), (Some(48), Some("18:00"), Some("21:00")));
        assert!(save(with(None, Some("18:00"), None)).is_err());
        assert!(save(with(None, Some("25:00"), Some("21:00"))).is_err());
        assert!(save(with(Some(128), None, None)).is_err());
        let cleared = save(with(Some(0), None, None)).unwrap().item;
        assert_eq!((cleared.deal_days, cleared.deal_time_from), (None, None));
    }
}
