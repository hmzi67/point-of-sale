import { describe, expect, it } from "vitest";
import { promoDiscountMinor, type PromoLine, type PromoRule } from "./promotions";

const rule = (buy: number, free: number, freeItemId: number | null): PromoRule => ({ buy, free, freeItemId });
const line = (itemId: number, qty: number, unitMinor: number, r: PromoRule | null = null): PromoLine => ({
  itemId,
  qty,
  unitMinor,
  byAmount: false,
  rule: r,
});

// Same fixtures as `db/promotions.rs`'s tests.
describe("promoDiscountMinor", () => {
  it("same item 2+1", () => {
    const pizza = (q: number) => [line(1, q, 1000, rule(2, 1, null))];
    expect([2, 3, 5, 6].map((q) => promoDiscountMinor(pizza(q)))).toEqual([0, 1000, 1000, 2000]);
  });

  it("other item", () => {
    const r = rule(2, 1, 2);
    expect(promoDiscountMinor([line(1, 4, 1000, r)])).toBe(0);
    expect(promoDiscountMinor([line(1, 4, 1000, r), line(2, 1, 300)])).toBe(300);
    expect(promoDiscountMinor([line(1, 4, 1000, r), line(2, 5, 300)])).toBe(600);
  });

  it("two rules share one target", () => {
    const r = rule(1, 1, 3);
    expect(promoDiscountMinor([line(1, 1, 1000, r), line(2, 1, 900, r), line(3, 1, 300)])).toBe(300);
  });

  it("sold-by-amount is ignored", () => {
    expect(promoDiscountMinor([{ ...line(1, 6, 1000, rule(2, 1, null)), byAmount: true }])).toBe(0);
    expect(
      promoDiscountMinor([line(1, 4, 1000, rule(2, 1, 2)), { ...line(2, 5, 300), byAmount: true }]),
    ).toBe(0);
  });
});
