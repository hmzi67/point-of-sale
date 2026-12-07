//! Refunds against a completed sale — full or partial, line-by-line.
//!
//! A refund never edits the original sale/sale_items rows (those stay
//! immutable, same as everywhere else in the schema); it is its own ledger
//! entry that references them. `create_refund` mirrors `sales::create_sale`
//! in shape: re-validate everything against the live database inside one
//! transaction, insert the refund + its lines, and put the refunded
//! quantity back onto `items.stock_qty` — the exact inverse of what
//! `create_sale` decremented.

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Refundable-sale lookup — what the refund UI shows before anything is
// submitted, accounting for whatever a previous partial refund already took.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundableLine {
    pub sale_item_id: i64,
    pub item_id: i64,
    pub item_name: String,
    /// `f64`, not `i64` — matches `sale_items.qty` now that a
    /// `sold_by_amount` line's original sale qty can be fractional.
    pub qty: f64,
    pub price_at_sale_minor: i64,
    /// Summed from every previous refund against this line.
    pub qty_already_refunded: f64,
    /// `qty - qty_already_refunded` — never negative; the UI's upper bound
    /// on how much of this line can still be refunded.
    pub qty_refundable: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundableSale {
    pub sale_id: i64,
    /// What the customer's receipt shows (`C2-12`), not the local row id.
    pub receipt_no: String,
    pub order_no: Option<i64>,
    pub cashier_name: Option<String>,
    pub created_at: String,
    pub total_minor: i64,
    /// Sale-level discount (manual + offers) and the lines' sum, so the UI can
    /// prorate each line's refund by (subtotal - discount) / subtotal.
    pub discount_minor: i64,
    pub subtotal_minor: i64,
    pub payment_method: String,
    pub items: Vec<RefundableLine>,
}

#[derive(Debug, thiserror::Error)]
pub enum RefundError {
    #[error("Sale {0} not found")]
    SaleNotFound(i64),
    #[error("Select at least one item to refund")]
    EmptyRefund,
    #[error("Sale line {0} no longer exists")]
    SaleItemNotFound(i64),
    /// `sale_item_id` exists but belongs to a different sale than the one
    /// the refund claims to be against — never trust the client to have
    /// paired them correctly.
    #[error("Sale line {sale_item_id} does not belong to sale {expected_sale_id}")]
    SaleItemMismatch { sale_item_id: i64, expected_sale_id: i64 },
    #[error("Refund quantity must be at least 1")]
    InvalidQuantity,
    #[error("Only {refundable} left refundable on line {sale_item_id}, but {requested} requested")]
    OverRefund { sale_item_id: i64, refundable: f64, requested: f64 },
    #[error("Refund amount for line {sale_item_id} cannot exceed {max_allowed_minor} (requested {requested_minor})")]
    InvalidAmount { sale_item_id: i64, max_allowed_minor: i64, requested_minor: i64 },
    #[error("This refund would take the sale's refunds past what the customer paid ({total_minor})")]
    ExceedsSaleTotal { total_minor: i64 },
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// Sums already-refunded qty per `sale_item_id`, for the running "how much
/// is left" check both `get_sale_for_refund` (display) and `create_refund`
/// (validation) need.
fn already_refunded(conn: &Connection, sale_item_id: i64) -> Result<f64, rusqlite::Error> {
    conn.query_row(
        "SELECT COALESCE(SUM(qty_refunded), 0) FROM refund_items WHERE sale_item_id = ?1",
        params![sale_item_id],
        |row| row.get(0),
    )
}

/// The original sale plus, per line, how much of it is still refundable.
pub fn get_sale_for_refund(conn: &Connection, sale_id: i64) -> Result<RefundableSale, RefundError> {
    let (created_at, total_minor, payment_method, discount_minor): (String, i64, String, i64) = conn
        .query_row(
            "SELECT created_at, total_minor, payment_method, discount_minor FROM sales WHERE id = ?1",
            params![sale_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or(RefundError::SaleNotFound(sale_id))?;

    let mut stmt = conn.prepare(
        "SELECT si.id, si.item_id, i.name, si.qty, si.price_at_sale_minor
           FROM sale_items si
           JOIN items i ON i.id = si.item_id
          WHERE si.sale_id = ?1
          ORDER BY si.id",
    )?;
    let rows: Vec<(i64, i64, String, f64, i64)> = stmt
        .query_map(params![sale_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut items = Vec::with_capacity(rows.len());
    for (sale_item_id, item_id, item_name, qty, price_at_sale_minor) in rows {
        let qty_already_refunded = already_refunded(conn, sale_item_id)?;
        items.push(RefundableLine {
            sale_item_id,
            item_id,
            item_name,
            qty,
            price_at_sale_minor,
            qty_already_refunded,
            qty_refundable: (qty - qty_already_refunded).max(0.0),
        });
    }

    let subtotal_minor = items.iter().map(|l| super::sales::line_total_minor(l.price_at_sale_minor, l.qty)).sum();
    let sale_ref = sale_ref(conn, sale_id)?.ok_or(RefundError::SaleNotFound(sale_id))?;
    Ok(RefundableSale {
        sale_id,
        receipt_no: sale_ref.receipt_no,
        order_no: sale_ref.order_no,
        cashier_name: sale_ref.cashier_name,
        created_at,
        total_minor,
        discount_minor,
        subtotal_minor,
        payment_method,
        items,
    })
}

/// The original sale as a refund (and its receipt) names it: the number the
/// customer holds, the order number, when, who, how paid, how much.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleRef {
    pub sale_id: i64,
    pub receipt_no: String,
    pub order_no: Option<i64>,
    pub created_at: String,
    pub cashier_name: Option<String>,
    pub payment_method: String,
    pub total_minor: i64,
}

const SALE_REF_SQL: &str = "SELECT s.id, s.gid, s.order_no, s.created_at, u.name, s.payment_method, s.total_minor
       FROM sales s LEFT JOIN users u ON u.id = s.cashier_id";

fn sale_refs(conn: &Connection, tail: &str, args: Vec<rusqlite::types::Value>) -> rusqlite::Result<Vec<SaleRef>> {
    let mut stmt = conn.prepare(&format!("{SALE_REF_SQL} {tail}"))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args), |row| {
            Ok((
                SaleRef {
                    sale_id: row.get(0)?,
                    receipt_no: String::new(),
                    order_no: row.get(2)?,
                    created_at: row.get(3)?,
                    cashier_name: row.get(4)?,
                    payment_method: row.get(5)?,
                    total_minor: row.get(6)?,
                },
                row.get::<_, Option<String>>(1)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(mut sale, gid)| {
            let till = crate::workspace::local::till_of(conn, gid.as_deref())?;
            sale.receipt_no = crate::workspace::local::receipt_number(sale.sale_id, gid.as_deref(), till.as_ref());
            Ok(sale)
        })
        .collect()
}

pub fn sale_ref(conn: &Connection, sale_id: i64) -> rusqlite::Result<Option<SaleRef>> {
    Ok(sale_refs(conn, "WHERE s.id = ?1", vec![sale_id.into()])?.pop())
}

/// Finds sales by what the customer can tell us: a receipt number (`C2-12`),
/// a plain number (sale id or order number — order numbers repeat per shift
/// or day, so the caller must show the list), or a `YYYY-MM-DD` day. Empty =
/// the most recent. Newest first.
pub fn find_sales(conn: &Connection, query: &str, limit: i64) -> rusqlite::Result<Vec<SaleRef>> {
    let limit = limit.clamp(1, 200);
    let q = query.trim();
    let digits = |t: &str| !t.is_empty() && t.len() <= 18 && t.bytes().all(|b| b.is_ascii_digit());
    let tail = "ORDER BY s.created_at DESC, s.id DESC LIMIT";
    if q.is_empty() {
        return sale_refs(conn, &format!("{tail} ?1"), vec![limit.into()]);
    }
    if let Some((label, origin)) = q.split_once('-') {
        let seq = label.strip_prefix(['C', 'c']).filter(|n| digits(n));
        if let (Some(seq), true) = (seq, digits(origin)) {
            let install: Option<String> = conn
                .query_row("SELECT install_id FROM sync_terminals WHERE seq = ?1", params![seq.parse::<i64>().unwrap_or(0)], |r| r.get(0))
                .optional()?;
            let Some(install) = install else { return Ok(Vec::new()) };
            let gid = format!("{install}:{}", origin.parse::<i64>().unwrap_or(0));
            return sale_refs(conn, &format!("WHERE s.gid = ?1 {tail} ?2"), vec![gid.into(), limit.into()]);
        }
    }
    if digits(q) {
        let n: i64 = q.parse().unwrap_or(0);
        return sale_refs(conn, &format!("WHERE s.id = ?1 OR s.order_no = ?1 {tail} ?2"), vec![n.into(), limit.into()]);
    }
    if chrono::NaiveDate::parse_from_str(q, "%Y-%m-%d").is_ok() {
        return sale_refs(conn, &format!("WHERE substr(s.created_at, 1, 10) = ?1 {tail} ?2"), vec![q.to_string().into(), limit.into()]);
    }
    Ok(Vec::new())
}

// ---------------------------------------------------------------------------
// Creating a refund
// ---------------------------------------------------------------------------

/// One line the client wants refunded. `amount_refunded_minor` is trusted
/// only up to `qty_refunded * price_at_sale_minor` — the same "never let a
/// client-sent number exceed what the priced-at-checkout row actually
/// allows" rule `create_sale` applies to price, applied here to refund
/// amount. Trusted below that ceiling (rather than always recomputing the
/// full proportional amount) so a manual reduction — a restocking fee, a
/// partial goodwill refund — is representable without a separate field.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundLineInput {
    pub sale_item_id: i64,
    pub qty: f64,
    pub amount_minor: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRefundInput {
    pub sale_id: i64,
    pub items: Vec<RefundLineInput>,
    pub reason: Option<String>,
    pub refunded_by: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefundLine {
    pub sale_item_id: i64,
    pub item_id: i64,
    pub item_name: String,
    pub qty_refunded: f64,
    pub amount_refunded_minor: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refund {
    pub id: i64,
    /// The refund's own receipt-style number (`C2-5`), same on every counter.
    pub receipt_no: String,
    pub original_sale_id: i64,
    /// The sale this refund was for (receipt no, order no, date, cashier, payment, total).
    pub sale: SaleRef,
    pub refunded_by: Option<i64>,
    pub refunded_by_name: Option<String>,
    pub reason: Option<String>,
    pub total_refund_amount_minor: i64,
    pub created_at: String,
    pub items: Vec<RefundLine>,
}

/// Validates and writes a refund inside `tx`: re-checks every line against
/// the live `sale_items` + prior-refunds state, inserts `refunds` +
/// `refund_items`, and puts the refunded quantity back onto
/// `items.stock_qty`. Every step happens on the same transaction, so — same
/// guarantee as `create_sale` — any `?` bailing out here leaves nothing
/// behind once the caller's `tx` is dropped without a commit.
pub fn create_refund(tx: &Transaction, input: CreateRefundInput) -> Result<Refund, RefundError> {
    if input.items.is_empty() {
        return Err(RefundError::EmptyRefund);
    }

    let sale_total_minor: i64 = tx
        .query_row("SELECT total_minor FROM sales WHERE id = ?1", params![input.sale_id], |r| r.get(0))
        .optional()?
        .ok_or(RefundError::SaleNotFound(input.sale_id))?;

    // (sale_item_id, item_id, item_name, qty_refunded, amount_refunded_minor)
    let mut resolved: Vec<(i64, i64, String, f64, i64)> = Vec::with_capacity(input.items.len());
    let mut total_refund_amount_minor: i64 = 0;
    // Qty already claimed by earlier lines of *this* request, per sale line.
    // `already_refunded` only sees committed rows, so without this the same
    // `sale_item_id` sent twice would pass the refundable check twice.
    let mut requested_so_far: std::collections::HashMap<i64, f64> = std::collections::HashMap::new();

    for line in &input.items {
        if !line.qty.is_finite() || line.qty <= 0.0 {
            return Err(RefundError::InvalidQuantity);
        }

        let row: Option<(i64, i64, String, f64, i64)> = tx
            .query_row(
                "SELECT si.sale_id, si.item_id, i.name, si.qty, si.price_at_sale_minor
                   FROM sale_items si
                   JOIN items i ON i.id = si.item_id
                  WHERE si.id = ?1",
                params![line.sale_item_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        let (sale_id, item_id, item_name, qty, price_at_sale_minor) =
            row.ok_or(RefundError::SaleItemNotFound(line.sale_item_id))?;

        if sale_id != input.sale_id {
            return Err(RefundError::SaleItemMismatch {
                sale_item_id: line.sale_item_id,
                expected_sale_id: input.sale_id,
            });
        }

        let earlier_in_request = requested_so_far.entry(line.sale_item_id).or_insert(0.0);
        let already = already_refunded(tx, line.sale_item_id)? + *earlier_in_request;
        let refundable = qty - already;
        if line.qty > refundable {
            return Err(RefundError::OverRefund {
                sale_item_id: line.sale_item_id,
                refundable,
                requested: line.qty,
            });
        }

        // Same round-trip-to-whole-minor-units rounding `create_sale` uses
        // for a fractional qty × integer price.
        let max_allowed_minor = super::sales::line_total_minor(price_at_sale_minor, line.qty);
        if line.amount_minor < 0 || line.amount_minor > max_allowed_minor {
            return Err(RefundError::InvalidAmount {
                sale_item_id: line.sale_item_id,
                max_allowed_minor,
                requested_minor: line.amount_minor,
            });
        }

        *earlier_in_request += line.qty;
        total_refund_amount_minor += line.amount_minor;
        resolved.push((line.sale_item_id, item_id, item_name, line.qty, line.amount_minor));
    }

    let earlier_refunds: i64 = tx.query_row(
        "SELECT COALESCE(SUM(total_refund_amount_minor), 0) FROM refunds WHERE original_sale_id = ?1",
        params![input.sale_id],
        |r| r.get(0),
    )?;
    if earlier_refunds + total_refund_amount_minor > sale_total_minor {
        return Err(RefundError::ExceedsSaleTotal { total_minor: sale_total_minor });
    }

    let reason = input.reason.as_deref().map(str::trim).filter(|s| !s.is_empty());
    tx.execute(
        "INSERT INTO refunds (original_sale_id, refunded_by, reason, total_refund_amount_minor)
         VALUES (?1, ?2, ?3, ?4)",
        params![input.sale_id, input.refunded_by, reason, total_refund_amount_minor],
    )?;
    let refund_id = tx.last_insert_rowid();

    let mut items = Vec::with_capacity(resolved.len());
    for (sale_item_id, item_id, item_name, qty_refunded, amount_refunded_minor) in resolved {
        tx.execute(
            "INSERT INTO refund_items (refund_id, sale_item_id, qty_refunded, amount_refunded_minor)
             VALUES (?1, ?2, ?3, ?4)",
            params![refund_id, sale_item_id, qty_refunded, amount_refunded_minor],
        )?;

        // The mirror of create_sale's stock decrement.
        tx.execute(
            "UPDATE items SET stock_qty = stock_qty + ?1 WHERE id = ?2 AND is_service = 0",
            params![qty_refunded, item_id],
        )?;
        crate::db::deals::return_stock(tx, item_id, qty_refunded)?;

        items.push(RefundLine { sale_item_id, item_id, item_name, qty_refunded, amount_refunded_minor });
    }

    Ok(get_refund(tx, refund_id)?)
}

/// One refund's lines with each item's name, in the order they were
/// entered — shared by `get_refund` and the refunds report.
pub(crate) const REFUND_LINES_SQL: &str =
    "SELECT ri.sale_item_id, si.item_id, i.name, ri.qty_refunded, ri.amount_refunded_minor
       FROM refund_items ri
       JOIN sale_items si ON si.id = ri.sale_item_id
       JOIN items i ON i.id = si.item_id
      WHERE ri.refund_id = ?1
      ORDER BY ri.id";

pub(crate) fn refund_line_from_row(row: &rusqlite::Row) -> rusqlite::Result<RefundLine> {
    Ok(RefundLine {
        sale_item_id: row.get(0)?,
        item_id: row.get(1)?,
        item_name: row.get(2)?,
        qty_refunded: row.get(3)?,
        amount_refunded_minor: row.get(4)?,
    })
}

/// Re-fetches a previously created refund (by id) — used for reprinting a
/// refund receipt, the same "take an id, reload from the database" shape
/// `sales::get_sale` uses for the customer receipt.
pub fn get_refund(conn: &Connection, refund_id: i64) -> Result<Refund, RefundError> {
    type Header = (i64, Option<i64>, Option<String>, Option<String>, i64, String, Option<String>);
    let row: Option<Header> = conn
        .query_row(
            "SELECT r.original_sale_id, r.refunded_by, u.name, r.reason,
                    r.total_refund_amount_minor, r.created_at, r.gid
               FROM refunds r
               LEFT JOIN users u ON u.id = r.refunded_by
              WHERE r.id = ?1",
            params![refund_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
        )
        .optional()?;
    let (original_sale_id, refunded_by, refunded_by_name, reason, total_refund_amount_minor, created_at, gid) =
        row.ok_or(RefundError::SaleNotFound(refund_id))?;

    let mut stmt = conn.prepare(REFUND_LINES_SQL)?;
    let items = stmt
        .query_map(params![refund_id], refund_line_from_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let till = crate::workspace::local::till_of(conn, gid.as_deref())?;
    let receipt_no = crate::workspace::local::receipt_number(refund_id, gid.as_deref(), till.as_ref());
    let sale = sale_ref(conn, original_sale_id)?.ok_or(RefundError::SaleNotFound(original_sale_id))?;
    Ok(Refund {
        id: refund_id,
        receipt_no,
        original_sale_id,
        sale,
        refunded_by,
        refunded_by_name,
        reason,
        total_refund_amount_minor,
        created_at,
        items,
    })
}

/// Every refund of one sale, newest first — the "earlier refunds" list that
/// lets a receipt be printed again later.
pub fn list_for_sale(conn: &Connection, sale_id: i64) -> Result<Vec<Refund>, RefundError> {
    let ids = conn
        .prepare("SELECT id FROM refunds WHERE original_sale_id = ?1 ORDER BY created_at DESC, id DESC")?
        .query_map(params![sale_id], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.into_iter().map(|id| get_refund(conn, id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::{ring_up, ring_up_with_line, sale_item_id, stock};
    use crate::db::schema::test_conn;

    #[test]
    fn a_partial_refund_restores_exactly_the_refunded_stock() {
        let mut conn = test_conn();
        let cola_before_sale = stock(&conn, "Cola 500ml");
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        assert_eq!(stock(&conn, "Cola 500ml"), cola_before_sale - 4.0);

        let si = sale_item_id(&conn, sale_id);
        let tx = conn.transaction().unwrap();
        let refund = create_refund(
            &tx,
            CreateRefundInput {
                sale_id,
                items: vec![RefundLineInput { sale_item_id: si, qty: 2.0, amount_minor: 2 * 8000 }],
                reason: Some("Customer changed mind".into()),
                refunded_by: None,
            },
        )
        .unwrap();
        tx.commit().unwrap();

        assert_eq!(refund.total_refund_amount_minor, 16000);
        assert_eq!(stock(&conn, "Cola 500ml"), cola_before_sale - 4.0 + 2.0, "only the refunded qty comes back");
    }

    #[test]
    fn refunds_cannot_exceed_what_the_sale_took() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 2.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);
        // As if a discount had been given: the full line price (16000) is more than was paid.
        conn.execute("UPDATE sales SET total_minor = 15000 WHERE id = ?1", params![sale_id]).unwrap();
        let tx = conn.transaction().unwrap();
        let err = create_refund(
            &tx,
            CreateRefundInput {
                sale_id,
                items: vec![RefundLineInput { sale_item_id: si, qty: 2.0, amount_minor: 16000 }],
                reason: None,
                refunded_by: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::ExceedsSaleTotal { .. }), "{err:?}");
    }

    #[test]
    fn get_sale_for_refund_accounts_for_a_prior_partial_refund() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        {
            let tx = conn.transaction().unwrap();
            create_refund(
                &tx,
                CreateRefundInput {
                    sale_id,
                    items: vec![RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: 8000 }],
                    reason: None,
                    refunded_by: None,
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }

        let refundable = get_sale_for_refund(&conn, sale_id).unwrap();
        assert_eq!(refundable.items.len(), 1);
        assert_eq!(refundable.items[0].qty, 4.0);
        assert_eq!(refundable.items[0].qty_already_refunded, 1.0);
        assert_eq!(refundable.items[0].qty_refundable, 3.0, "3 of the original 4 remain refundable");
    }

    #[test]
    fn refunding_more_than_remains_is_rejected_and_rolls_back() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);
        let stock_before = stock(&conn, "Cola 500ml");

        let tx = conn.transaction().unwrap();
        let err = create_refund(
            &tx,
            CreateRefundInput {
                sale_id,
                items: vec![RefundLineInput { sale_item_id: si, qty: 5.0, amount_minor: 5 * 8000 }],
                reason: None,
                refunded_by: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::OverRefund { refundable, requested, .. } if refundable == 4.0 && requested == 5.0));
        drop(tx);

        assert_eq!(stock(&conn, "Cola 500ml"), stock_before, "a rejected refund must not touch stock");
    }

    #[test]
    fn two_partial_refunds_cannot_together_exceed_the_original_quantity() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        {
            let tx = conn.transaction().unwrap();
            create_refund(
                &tx,
                CreateRefundInput {
                    sale_id,
                    items: vec![RefundLineInput { sale_item_id: si, qty: 3.0, amount_minor: 3 * 8000 }],
                    reason: None,
                    refunded_by: None,
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }

        // Only 1 remains refundable; asking for 2 more must fail.
        let tx = conn.transaction().unwrap();
        let err = create_refund(
            &tx,
            CreateRefundInput {
                sale_id,
                items: vec![RefundLineInput { sale_item_id: si, qty: 2.0, amount_minor: 2 * 8000 }],
                reason: None,
                refunded_by: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::OverRefund { refundable, requested, .. } if refundable == 1.0 && requested == 2.0));
    }

    #[test]
    fn refund_amount_cannot_exceed_the_line_s_original_value() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        let tx = conn.transaction().unwrap();
        let err = create_refund(
            &tx,
            CreateRefundInput {
                sale_id,
                // 1 unit is worth 8000, not 999999 — a tampered/buggy client
                // value must be rejected, never trusted onto the ledger.
                items: vec![RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: 999_999 }],
                reason: None,
                refunded_by: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::InvalidAmount { max_allowed_minor: 8000, .. }));
    }

    #[test]
    fn a_sale_item_from_a_different_sale_is_rejected() {
        let mut conn = test_conn();
        let sale_a = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let sale_b = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si_from_b = sale_item_id(&conn, sale_b);

        let tx = conn.transaction().unwrap();
        let err = create_refund(
            &tx,
            CreateRefundInput {
                // Claims to be against sale_a, but the line actually
                // belongs to sale_b.
                sale_id: sale_a,
                items: vec![RefundLineInput { sale_item_id: si_from_b, qty: 1.0, amount_minor: 8000 }],
                reason: None,
                refunded_by: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::SaleItemMismatch { .. }));
    }

    #[test]
    fn rejects_an_empty_refund() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let tx = conn.transaction().unwrap();
        let err = create_refund(
            &tx,
            CreateRefundInput { sale_id, items: vec![], reason: None, refunded_by: None },
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::EmptyRefund));
    }

    #[test]
    fn rejects_an_unknown_sale() {
        let conn = test_conn();
        assert!(matches!(get_sale_for_refund(&conn, 999_999), Err(RefundError::SaleNotFound(999_999))));
    }

    #[test]
    fn a_created_refund_can_be_reloaded_by_id_for_reprint() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        let created = {
            let tx = conn.transaction().unwrap();
            let refund = create_refund(
                &tx,
                CreateRefundInput {
                    sale_id,
                    items: vec![RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: 8000 }],
                    reason: Some("Wrong item".into()),
                    refunded_by: None,
                },
            )
            .unwrap();
            tx.commit().unwrap();
            refund
        };

        let reloaded = get_refund(&conn, created.id).unwrap();
        assert_eq!(reloaded.original_sale_id, sale_id);
        assert_eq!(reloaded.total_refund_amount_minor, 8000);
        assert_eq!(reloaded.reason.as_deref(), Some("Wrong item"));
        assert_eq!(reloaded.items.len(), 1);
        assert_eq!(reloaded.items[0].item_name, "Cola 500ml");
    }

    fn refund_lines(conn: &mut Connection, sale_id: i64, lines: Vec<RefundLineInput>) -> Result<Refund, RefundError> {
        let tx = conn.transaction().unwrap();
        let result = create_refund(&tx, CreateRefundInput { sale_id, items: lines, reason: None, refunded_by: None });
        if result.is_ok() {
            tx.commit().unwrap();
        }
        result
    }

    #[test]
    fn the_same_sale_line_twice_in_one_request_cannot_over_refund() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);
        let stock_after_sale = stock(&conn, "Cola 500ml");

        let err = refund_lines(
            &mut conn,
            sale_id,
            vec![
                RefundLineInput { sale_item_id: si, qty: 4.0, amount_minor: 4 * 8000 },
                RefundLineInput { sale_item_id: si, qty: 4.0, amount_minor: 4 * 8000 },
            ],
        )
        .unwrap_err();
        assert!(matches!(err, RefundError::OverRefund { refundable, requested, .. } if refundable == 0.0 && requested == 4.0));
        assert_eq!(stock(&conn, "Cola 500ml"), stock_after_sale);
    }

    #[test]
    fn the_same_sale_line_split_across_lines_is_fine_within_the_original_qty() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        let refund = refund_lines(
            &mut conn,
            sale_id,
            vec![
                RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: 8000 },
                RefundLineInput { sale_item_id: si, qty: 3.0, amount_minor: 3 * 8000 },
            ],
        )
        .unwrap();
        assert_eq!(refund.total_refund_amount_minor, 4 * 8000);
    }

    #[test]
    fn rejects_zero_negative_and_non_finite_quantities() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        for qty in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let err = refund_lines(&mut conn, sale_id, vec![RefundLineInput { sale_item_id: si, qty, amount_minor: 0 }])
                .unwrap_err();
            assert!(matches!(err, RefundError::InvalidQuantity), "qty {qty} should be rejected");
        }
    }

    #[test]
    fn rejects_a_negative_refund_amount() {
        let mut conn = test_conn();
        let sale_id = ring_up(&mut conn, "Cola 500ml", 4.0, "cash", None);
        let si = sale_item_id(&conn, sale_id);

        let err = refund_lines(&mut conn, sale_id, vec![RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: -1 }])
            .unwrap_err();
        assert!(matches!(err, RefundError::InvalidAmount { requested_minor: -1, .. }));
    }

    /// A sale made on counter 2 (origin id 7, local id differs) with one refund.
    fn counter_two_sale_with_refund(conn: &mut Connection) -> (i64, i64) {
        let insert = "INSERT INTO sync_terminals (code, name, install_id, seq) VALUES (?1, ?2, ?3, ?4)";
        conn.execute(insert, params!["AAAA", "Front", "aaaa000000000001", 1]).unwrap();
        conn.execute(insert, params!["BBBB", "Takeaway", "bbbb000000000002", 2]).unwrap();
        let (sale_id, si) = ring_up_with_line(conn, "Cola 500ml", 2.0);
        conn.execute(
            "UPDATE sales SET gid = 'bbbb000000000002:7', order_no = 41 WHERE id = ?1",
            params![sale_id],
        )
        .unwrap();
        let refund = crate::db::test_support::in_tx(conn, |tx| {
            create_refund(
                tx,
                CreateRefundInput {
                    sale_id,
                    items: vec![RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: 8000 }],
                    reason: None,
                    refunded_by: None,
                },
            )
        })
        .unwrap();
        conn.execute("UPDATE refunds SET gid = 'bbbb000000000002:5' WHERE id = ?1", params![refund.id]).unwrap();
        (sale_id, refund.id)
    }

    #[test]
    fn a_refund_names_the_sale_by_the_origin_counters_receipt_number() {
        let mut conn = test_conn();
        let (sale_id, refund_id) = counter_two_sale_with_refund(&mut conn);
        assert_ne!(sale_id, 7, "the local id must differ from the origin id for this to prove anything");

        let refund = get_refund(&conn, refund_id).unwrap();
        assert_eq!(refund.receipt_no, "C2-5");
        assert_eq!(refund.sale.receipt_no, "C2-7");
        assert_eq!(refund.sale.order_no, Some(41));
        assert_eq!(refund.sale.total_minor, 16000);
        assert_eq!(refund.sale.payment_method, "cash");

        let refundable = get_sale_for_refund(&conn, sale_id).unwrap();
        assert_eq!(refundable.receipt_no, "C2-7");
        assert_eq!(refundable.order_no, Some(41));
    }

    #[test]
    fn find_sales_matches_receipt_number_id_order_no_and_day() {
        let mut conn = test_conn();
        let (sale_id, _) = counter_two_sale_with_refund(&mut conn);
        let ids = |q: &str| find_sales(&conn, q, 50).unwrap().into_iter().map(|s| s.sale_id).collect::<Vec<_>>();

        assert_eq!(ids("C2-7"), vec![sale_id]);
        assert_eq!(ids("c2-7"), vec![sale_id]);
        assert!(ids("C1-7").is_empty(), "same number on another counter is a different sale");
        assert!(ids("C9-7").is_empty(), "unknown counter");
        assert_eq!(ids(&sale_id.to_string()), vec![sale_id]);
        assert_eq!(ids("41"), vec![sale_id]);
        let day: String = conn.query_row("SELECT substr(created_at, 1, 10) FROM sales WHERE id = ?1", params![sale_id], |r| r.get(0)).unwrap();
        assert!(ids(&day).contains(&sale_id));
        assert!(ids("2001-01-01").is_empty());
        assert!(ids("nonsense").is_empty());
        let all = ids("");
        assert!(all.contains(&sale_id), "empty query lists recent sales");
        assert_eq!(find_sales(&conn, "C2-7", 1).unwrap()[0].receipt_no, "C2-7");
    }

    #[test]
    fn list_for_sale_returns_only_that_sales_refunds_newest_first() {
        let mut conn = test_conn();
        let (sale_id, first) = counter_two_sale_with_refund(&mut conn);
        let (other_sale, other_si) = ring_up_with_line(&mut conn, "Cola 500ml", 1.0);
        crate::db::test_support::in_tx(&mut conn, |tx| {
            create_refund(
                tx,
                CreateRefundInput {
                    sale_id: other_sale,
                    items: vec![RefundLineInput { sale_item_id: other_si, qty: 1.0, amount_minor: 8000 }],
                    reason: None,
                    refunded_by: None,
                },
            )
        })
        .unwrap();
        let si = sale_item_id(&conn, sale_id);
        let second = crate::db::test_support::in_tx(&mut conn, |tx| {
            create_refund(
                tx,
                CreateRefundInput {
                    sale_id,
                    items: vec![RefundLineInput { sale_item_id: si, qty: 1.0, amount_minor: 8000 }],
                    reason: None,
                    refunded_by: None,
                },
            )
        })
        .unwrap();

        let ids: Vec<i64> = list_for_sale(&conn, sale_id).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![second.id, first]);
        assert_eq!(list_for_sale(&conn, other_sale).unwrap().len(), 1);
    }
}
