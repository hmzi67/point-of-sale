import { describe, expect, it } from "vitest";
import { dealHours, isDealAvailable } from "./deals";

const deal = (dealDays: number | null, dealTimeFrom: string | null, dealTimeTo: string | null) => ({ isDeal: true, dealDays, dealTimeFrom, dealTimeTo });
// 2026-01-05 is a Monday.
const at = (day: number, h: number, m = 0) => new Date(2026, 0, 4 + day, h, m); // day 1=Mon … 7=Sun
const MON = 1, FRI = 16, SAT = 32, SUN = 64;

describe("isDealAvailable", () => {
  it("non-deals are always available", () => {
    expect(isDealAvailable({ isDeal: false, dealDays: SAT, dealTimeFrom: "01:00", dealTimeTo: "02:00" }, at(1, 12))).toBe(true);
  });
  it("every day, all day", () => {
    expect(isDealAvailable(deal(null, null, null), at(3, 3))).toBe(true);
    expect(isDealAvailable(deal(0, null, null), at(7, 23, 59))).toBe(true);
  });
  it("weekday mask", () => {
    const d = deal(SAT | SUN, null, null);
    expect(isDealAvailable(d, at(5, 12))).toBe(false);
    expect(isDealAvailable(d, at(6, 12))).toBe(true);
    expect(isDealAvailable(d, at(7, 12))).toBe(true);
    expect(isDealAvailable(deal(MON, null, null), at(1, 0))).toBe(true);
  });
  it("window inside one day, end exclusive", () => {
    const d = deal(null, "18:00", "21:00");
    expect(isDealAvailable(d, at(2, 17, 59))).toBe(false);
    expect(isDealAvailable(d, at(2, 18))).toBe(true);
    expect(isDealAvailable(d, at(2, 20, 59))).toBe(true);
    expect(isDealAvailable(d, at(2, 21))).toBe(false);
  });
  it("window crossing midnight belongs to the starting weekday", () => {
    const d = deal(null, "22:00", "02:00");
    expect(isDealAvailable(d, at(2, 23, 30))).toBe(true);
    expect(isDealAvailable(d, at(2, 1))).toBe(true);
    expect(isDealAvailable(d, at(2, 3))).toBe(false);
    const fri = deal(FRI, "22:00", "02:00");
    expect(isDealAvailable(fri, at(5, 23))).toBe(true);
    expect(isDealAvailable(fri, at(6, 1))).toBe(true); // Saturday 01:00
    expect(isDealAvailable(fri, at(5, 1))).toBe(false); // Friday 01:00
    expect(isDealAvailable(deal(MON, "22:00", "02:00"), at(2, 1))).toBe(true); // Tue 01:00 <- Mon
    expect(isDealAvailable(deal(SUN, "22:00", "02:00"), at(1, 1))).toBe(true); // Mon 01:00 <- Sun
  });
});

describe("dealHours", () => {
  it("summarises limits", () => {
    expect(dealHours(deal(null, null, null))).toBeNull();
    expect(dealHours(deal(FRI | SAT, "18:00", "21:00"))).toBe("Fri, Sat 18:00–21:00");
  });
});
