import type { Deal } from "../types";
import { formatQty } from "./format";

/** "1× Burger, 2× Fries" — what a deal contains, for its card and the cart. */
export function dealSummary(deal: Pick<Deal, "components">): string {
  return deal.components.map((c) => `${formatQty(c.qty, c.unit)}× ${c.name}`).join(", ");
}
