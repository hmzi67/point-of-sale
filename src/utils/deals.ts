import type { Deal, Item } from "../types";
import { formatQty } from "./format";

/** "1× Burger, 2× Fries" — what a deal contains, for its card and the cart. */
export function dealSummary(deal: Pick<Deal, "components">): string {
  return deal.components.map((c) => `${formatQty(c.qty, c.unit)}× ${c.name}`).join(", ");
}

export const WEEKDAY_LABELS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

const toMinutes = (hhmm: string) => Number(hhmm.slice(0, 2)) * 60 + Number(hhmm.slice(3, 5));

/** Short "Fri–Sun 18:00–21:00" hint for a deal with limits, or null when it is always on. */
export function dealHours(item: Pick<Item, "dealDays" | "dealTimeFrom" | "dealTimeTo">): string | null {
  const days = WEEKDAY_LABELS.filter((_, i) => ((item.dealDays ?? 0) & (1 << i)) !== 0).join(", ");
  const time = item.dealTimeFrom && item.dealTimeTo ? `${item.dealTimeFrom}–${item.dealTimeTo}` : "";
  return [days, time].filter(Boolean).join(" ") || null;
}

/** Whether `item` may be offered at `now`. Non-deals and unlimited deals always are.
 * The window's end is exclusive; one that crosses midnight (22:00–02:00) counts its
 * after-midnight part toward the PREVIOUS day's weekday. */
export function isDealAvailable(item: Pick<Item, "isDeal" | "dealDays" | "dealTimeFrom" | "dealTimeTo">, now: Date): boolean {
  if (!item.isDeal) return true;
  const mask = item.dealDays ?? 0;
  const dayBit = (date: Date) => 1 << ((date.getDay() + 6) % 7); // Mon=bit 0
  const dayOk = (bit: number) => mask === 0 || (mask & bit) !== 0;
  if (!item.dealTimeFrom || !item.dealTimeTo) return dayOk(dayBit(now));
  const from = toMinutes(item.dealTimeFrom);
  const to = toMinutes(item.dealTimeTo);
  const t = now.getHours() * 60 + now.getMinutes();
  if (from < to) return t >= from && t < to && dayOk(dayBit(now));
  if (from === to) return dayOk(dayBit(now)); // a zero-length window reads as all day
  if (t >= from) return dayOk(dayBit(now));
  return t < to && dayOk(dayBit(now) === 1 ? 64 : dayBit(now) >> 1);
}
