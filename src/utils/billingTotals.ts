import type { CartEntry, DiscountMode } from "../store/billingStore";
import { decimalToMinor } from "./format";
import { promoDiscountMinor, ruleOf } from "./promotions";

/**
 * One line's money: price × qty rounded back to whole minor units, exactly as
 * the server does it (`(price_minor as f64 * qty).round()`). A fractional qty
 * (weighed / amount-entered items) makes the raw product non-integer, which
 * must never be shown, summed or sent as minor units.
 */
export function lineTotalMinor(priceMinor: number, qty: number): number {
  return Math.round(priceMinor * qty);
}

/** One unit's price after a per-product discount, as `items::sell_price_minor`
 * computes it. Only the item form's preview uses this; carts take the
 * server's own `Item.sellPriceMinor`. */
export function sellPriceMinor(priceMinor: number, discountPercent: number): number {
  if (!(discountPercent > 0)) return priceMinor;
  return priceMinor - Math.round((priceMinor * Math.min(discountPercent, 100)) / 100);
}

export interface CartTotals {
  subtotalMinor: number;
  /** Everything taken off the subtotal: `manualDiscountMinor` + `promoMinor`. */
  discountMinor: number;
  /** The typed discount alone — what a held order / parked table stores. */
  manualDiscountMinor: number;
  /** "Buy X get Y free" offers (`utils/promotions.ts`). */
  promoMinor: number;
  taxMinor: number;
  /** subtotal - discount, i.e. what tax and service charge are calculated on. */
  taxableMinor: number;
  serviceChargeMinor: number;
  deliveryChargeMinor: number;
  totalMinor: number;
}

/**
 * Pure total calculation shared by the cart panel, the sale submission and
 * the receipt — so the number shown at checkout is guaranteed to be the same
 * number sent to `billing_create_sale`.
 *
 * Mirrors the Rust seed data's tax formula (`round(taxable * percent / 100)`)
 * so a receipt's tax line always matches what the backend would compute for
 * the same inputs.
 */
export function computeCartTotals(
  cart: CartEntry[],
  discountMode: DiscountMode,
  discountValue: number,
  taxPercent: number,
  deliveryChargeMinor = 0,
  serviceChargePercent = 0,
): CartTotals {
  // Rounded per line, not once over the sum — this mirrors `db::sales::
  // create_sale`'s `(price_minor as f64 * line.qty).round()` exactly, so the
  // subtotal shown at checkout is the same integer the server derives rather
  // than one that can drift a paisa from it.
  //
  // The rounding also keeps money whole: an amount-entered line carries a
  // full-precision qty (see `billingStore.addItemByAmount`), so the raw
  // product is something like 9999.999999999998, and letting that flow on
  // would put a fractional value into fields that are integer minor units
  // everywhere else.
  const subtotalMinor = cart.reduce((sum, line) => sum + lineTotalMinor(line.priceMinor, line.qty), 0);

  const rawDiscountMinor =
    discountMode === "percent"
      ? Math.round((subtotalMinor * discountValue) / 100)
      : decimalToMinor(discountValue);
  const promoMinor = promoDiscountMinor(
    cart.map((l) => ({ itemId: l.itemId, qty: l.qty, unitMinor: l.priceMinor, byAmount: l.soldByAmount, rule: ruleOf(l) })),
  );
  const manualDiscountMinor = Math.max(0, Math.min(rawDiscountMinor, subtotalMinor - promoMinor));
  const discountMinor = manualDiscountMinor + promoMinor;

  const taxableMinor = subtotalMinor - discountMinor;
  const taxMinor = Math.round((taxableMinor * taxPercent) / 100);
  const serviceChargeMinor = Math.round((taxableMinor * serviceChargePercent) / 100);
  const totalMinor = taxableMinor + taxMinor + serviceChargeMinor + deliveryChargeMinor;

  return { subtotalMinor, discountMinor, manualDiscountMinor, promoMinor, taxMinor, taxableMinor, serviceChargeMinor, deliveryChargeMinor, totalMinor };
}
