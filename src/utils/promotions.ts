/**
 * "Buy X get Y free" offers — exact mirror of `db/promotions.rs`
 * (`promo_discount_minor`); both test files share the same fixture cases.
 */
export interface PromoRule {
  buy: number;
  free: number;
  /** `null` = the same item. */
  freeItemId: number | null;
}

export interface PromoLine {
  itemId: number;
  qty: number;
  /** Unit price as actually charged on this line, minor units. */
  unitMinor: number;
  byAmount: boolean;
  rule: PromoRule | null;
}

const EPS = 1e-9;

/** The rule an item carries (`Item`/`CartEntry` fields), or null when it has no offer. */
export function ruleOf(x: {
  promoBuyQty: number | null;
  promoFreeQty: number | null;
  promoFreeItemId: number | null;
}): PromoRule | null {
  return x.promoBuyQty != null && x.promoFreeQty != null
    ? { buy: x.promoBuyQty, free: x.promoFreeQty, freeItemId: x.promoFreeItemId }
    : null;
}

/** Total offer discount in whole minor units, clamped to the lines' subtotal. */
export function promoDiscountMinor(lines: PromoLine[]): number {
  const order: number[] = [];
  const qty = new Map<number, number>();
  const price = new Map<number, number>();
  const byAmount = new Map<number, boolean>();
  const rule = new Map<number, PromoRule>();
  let subtotal = 0;
  for (const l of lines) {
    subtotal += Math.round(l.unitMinor * l.qty);
    if (!qty.has(l.itemId)) {
      order.push(l.itemId);
      price.set(l.itemId, l.unitMinor);
      byAmount.set(l.itemId, l.byAmount);
    }
    qty.set(l.itemId, (qty.get(l.itemId) ?? 0) + l.qty);
    if (l.rule && !rule.has(l.itemId)) rule.set(l.itemId, l.rule);
  }
  const usable = (id: number, r: PromoRule) =>
    !byAmount.get(id) && r.buy > 0 && r.free > 0 && Number.isFinite(r.buy) && Number.isFinite(r.free);
  const freeUnits = new Map<number, number>();
  // Same-item rules first, so an other-item rule only gets what is left.
  for (const id of order) {
    const r = rule.get(id);
    if (!r || (r.freeItemId !== null && r.freeItemId !== id) || !usable(id, r)) continue;
    const sets = Math.floor(qty.get(id)! / (r.buy + r.free) + EPS);
    if (sets > 0) freeUnits.set(id, (freeUnits.get(id) ?? 0) + sets * r.free);
  }
  for (const id of order) {
    const r = rule.get(id);
    if (!r || r.freeItemId === null || r.freeItemId === id) continue;
    const y = r.freeItemId;
    if (!usable(id, r) || !qty.has(y) || byAmount.get(y)) continue;
    const sets = Math.floor(qty.get(id)! / r.buy + EPS);
    const left = Math.max(0, qty.get(y)! - (freeUnits.get(y) ?? 0));
    const n = Math.min(sets * r.free, left);
    if (n > 0) freeUnits.set(y, (freeUnits.get(y) ?? 0) + n);
  }
  let total = 0;
  for (const id of order) {
    const n = freeUnits.get(id);
    if (n) total += Math.round(n * price.get(id)!);
  }
  return Math.min(Math.max(total, 0), Math.max(subtotal, 0));
}
