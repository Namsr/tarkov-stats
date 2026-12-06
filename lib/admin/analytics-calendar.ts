import type { AdminDomain } from "./types.ts";

export const CALENDAR_PERIODS = ["this-week", "last-week", "this-month", "last-month"] as const;
export type CalendarPeriod = (typeof CALENDAR_PERIODS)[number];
const DAY = 86_400_000;
// TarkovStats reports use Moscow civil time. All retained telemetry is after
// Moscow's last offset change in 2014.
const MOSCOW_OFFSET = 3 * 3_600_000;

export function parseCalendarPeriod(value: string | null): CalendarPeriod | null {
  return CALENDAR_PERIODS.find((period) => period === value) ?? null;
}

export function moscowDayStart(at: number): number {
  return Math.floor((at + MOSCOW_OFFSET) / DAY) * DAY - MOSCOW_OFFSET;
}

export function calendarRange(period: CalendarPeriod, now: number): { from: number; to: number } {
  const local = new Date(now + MOSCOW_OFFSET);
  if (period === "this-week" || period === "last-week") {
    const monday = moscowDayStart(now) - ((local.getUTCDay() + 6) % 7) * DAY;
    return period === "this-week" ? { from: monday, to: now } : { from: monday - 7 * DAY, to: monday };
  }
  const month = (offset: number) => Date.UTC(local.getUTCFullYear(), local.getUTCMonth() + offset, 1) - MOSCOW_OFFSET;
  return period === "this-month" ? { from: month(0), to: now } : { from: month(-1), to: month(0) };
}

export type CalendarDay = { day: string; requests: number; errors: number; pageviews: number };
export type CalendarReport = {
  domain: AdminDomain;
  period: CalendarPeriod;
  from: number;
  to: number;
  generatedAt: number;
  days: CalendarDay[];
  visitors: number;
};
