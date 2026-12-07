//! "Buy X get Y free" offers. One pure function, mirrored exactly by
//! `src/utils/promotions.ts` (same fixtures in both test modules).

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PromoRule {
    pub buy: f64,
    pub free: f64,
    /// `None` = the same item.
    pub free_item_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PromoLine {
    pub item_id: i64,
    pub qty: f64,
    /// Unit price as actually charged on this line, minor units.
    pub unit_minor: i64,
    pub by_amount: bool,
    pub rule: Option<PromoRule>,
}

/// Offer discount over `(item id, qty, unit price)` lines, reading each item's
/// rule from the database. Used where only stored lines exist (held orders).
pub fn promo_for_stored_lines(conn: &rusqlite::Connection, lines: &[(i64, f64, i64)]) -> i64 {
    let built: Vec<PromoLine> = lines
        .iter()
        .map(|&(item_id, qty, unit_minor)| {
            let row = conn.query_row(
                "SELECT sold_by_amount, promo_buy_qty, promo_free_qty, promo_free_item_id FROM items WHERE id = ?1",
                [item_id],
                |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, Option<f64>>(1)?, r.get::<_, Option<f64>>(2)?, r.get::<_, Option<i64>>(3)?)),
            );
            let (by_amount, buy, free, target) = row.unwrap_or((false, None, None, None));
            let rule = match (buy, free) {
                (Some(buy), Some(free)) => Some(PromoRule { buy, free, free_item_id: target }),
                _ => None,
            };
            PromoLine { item_id, qty, unit_minor, by_amount, rule }
        })
        .collect();
    promo_discount_minor(&built)
}

const EPS: f64 = 1e-9;

/// Total offer discount in whole minor units, clamped to the lines' subtotal.
pub fn promo_discount_minor(lines: &[PromoLine]) -> i64 {
    // Per item: total qty, first unit price, flag, first rule (cart order kept).
    let mut order: Vec<i64> = Vec::new();
    let mut qty: HashMap<i64, f64> = HashMap::new();
    let mut price: HashMap<i64, i64> = HashMap::new();
    let mut by_amount: HashMap<i64, bool> = HashMap::new();
    let mut rule: HashMap<i64, PromoRule> = HashMap::new();
    let mut subtotal = 0i64;
    for l in lines {
        subtotal += (l.unit_minor as f64 * l.qty).round() as i64;
        if !qty.contains_key(&l.item_id) {
            order.push(l.item_id);
            price.insert(l.item_id, l.unit_minor);
            by_amount.insert(l.item_id, l.by_amount);
        }
        *qty.entry(l.item_id).or_insert(0.0) += l.qty;
        if let Some(r) = l.rule {
            rule.entry(l.item_id).or_insert(r);
        }
    }
    let usable = |id: i64, r: &PromoRule| {
        !by_amount[&id] && r.buy > 0.0 && r.free > 0.0 && r.buy.is_finite() && r.free.is_finite()
    };
    let mut free_units: HashMap<i64, f64> = HashMap::new();
    // Same-item rules first, so an other-item rule only gets what is left.
    for &id in &order {
        let Some(r) = rule.get(&id).filter(|r| r.free_item_id.is_none_or(|y| y == id)) else { continue };
        if !usable(id, r) {
            continue;
        }
        let sets = (qty[&id] / (r.buy + r.free) + EPS).floor();
        if sets > 0.0 {
            *free_units.entry(id).or_insert(0.0) += sets * r.free;
        }
    }
    for &id in &order {
        let Some(r) = rule.get(&id) else { continue };
        let Some(y) = r.free_item_id.filter(|&y| y != id) else { continue };
        if !usable(id, r) || !qty.contains_key(&y) || by_amount[&y] {
            continue;
        }
        let sets = (qty[&id] / r.buy + EPS).floor();
        let left = (qty[&y] - free_units.get(&y).copied().unwrap_or(0.0)).max(0.0);
        let n = (sets * r.free).min(left);
        if n > 0.0 {
            *free_units.entry(y).or_insert(0.0) += n;
        }
    }
    let total: i64 = order
        .iter()
        .filter_map(|id| free_units.get(id).map(|n| (n * price[id] as f64).round() as i64))
        .sum();
    total.clamp(0, subtotal.max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(buy: f64, free: f64, y: Option<i64>) -> Option<PromoRule> {
        Some(PromoRule { buy, free, free_item_id: y })
    }
    fn line(id: i64, qty: f64, unit: i64, r: Option<PromoRule>) -> PromoLine {
        PromoLine { item_id: id, qty, unit_minor: unit, by_amount: false, rule: r }
    }
    fn pizza(qty: f64) -> Vec<PromoLine> {
        vec![line(1, qty, 1000, rule(2.0, 1.0, None))]
    }

    #[test]
    fn same_item_two_plus_one() {
        let got: Vec<i64> = [2.0, 3.0, 5.0, 6.0].iter().map(|&q| promo_discount_minor(&pizza(q))).collect();
        assert_eq!(got, vec![0, 1000, 1000, 2000]);
    }

    #[test]
    fn other_item() {
        let r = rule(2.0, 1.0, Some(2));
        // Y missing
        assert_eq!(promo_discount_minor(&[line(1, 4.0, 1000, r)]), 0);
        // fewer Y than earned (2 sets, 1 cola)
        assert_eq!(promo_discount_minor(&[line(1, 4.0, 1000, r), line(2, 1.0, 300, None)]), 300);
        // more Y than earned
        assert_eq!(promo_discount_minor(&[line(1, 4.0, 1000, r), line(2, 5.0, 300, None)]), 600);
    }

    #[test]
    fn two_rules_share_one_target() {
        let r = rule(1.0, 1.0, Some(3));
        let lines = [line(1, 1.0, 1000, r), line(2, 1.0, 900, r), line(3, 1.0, 300, None)];
        assert_eq!(promo_discount_minor(&lines), 300);
    }

    #[test]
    fn sold_by_amount_is_ignored() {
        let mut l = pizza(6.0);
        l[0].by_amount = true;
        assert_eq!(promo_discount_minor(&l), 0);
        let mut cola = line(2, 5.0, 300, None);
        cola.by_amount = true;
        assert_eq!(promo_discount_minor(&[line(1, 4.0, 1000, rule(2.0, 1.0, Some(2))), cola]), 0);
    }
}
