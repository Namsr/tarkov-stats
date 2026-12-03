import type { DatabaseSync } from "node:sqlite";
import { calendarRange, moscowDayStart, type CalendarDay, type CalendarPeriod, type CalendarReport } from "./analytics-calendar.ts";
import type { AdminDomain } from "./types.ts";

const DAY = 86_400_000;
export const MOSCOW_DAY_SQL = "CAST((occurred_at + 10800000) / 86400000 AS INTEGER) * 86400000 - 10800000";
const isError = "outcome IN ('error', 'unavailable', 'rate_limited')";
const isDiagnostic = "latency_ms >= 1000 OR status >= 500 OR outcome IN ('error', 'unavailable')";

export const ANALYTICS_ROLLUP_SCHEMA = `
  CREATE TABLE IF NOT EXISTS analytics_request_days (
    day INTEGER NOT NULL,
    host TEXT NOT NULL,
    requests INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    PRIMARY KEY (day, host)
  ) WITHOUT ROWID;
  CREATE TABLE IF NOT EXISTS analytics_visitor_days (
    day INTEGER NOT NULL,
    host TEXT NOT NULL,
    visitor_id TEXT NOT NULL,
    pageviews INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (day, host, visitor_id)
  ) WITHOUT ROWID;
  CREATE INDEX IF NOT EXISTS idx_analytics_visitor_days_visitor ON analytics_visitor_days(visitor_id, day);
`;

export function archiveAnalyticsBatch(db: DatabaseSync, now: number, limit = 2_000) {
  const recent = moscowDayStart(now - 3 * DAY);
  const diagnostics = moscowDayStart(now - 14 * DAY);
  db.exec("CREATE TEMP TABLE IF NOT EXISTS analytics_rollup_batch (id INTEGER PRIMARY KEY); BEGIN IMMEDIATE");
  try {
    db.prepare(`INSERT INTO analytics_rollup_batch
      SELECT id FROM request_events
      WHERE occurred_at < ? AND (occurred_at < ? OR NOT (${isDiagnostic}))
      ORDER BY occurred_at, id LIMIT ?`).run(recent, diagnostics, limit);
    db.exec(`INSERT INTO analytics_request_days (day, host, requests, errors)
      SELECT ${MOSCOW_DAY_SQL}, COALESCE(host, ''), COUNT(*), SUM(${isError})
      FROM analytics_rollup_batch CROSS JOIN request_events USING (id)
      WHERE operation <> 'risk_evaluation'
      GROUP BY 1, 2
      ON CONFLICT(day, host) DO UPDATE SET
        requests = requests + excluded.requests, errors = errors + excluded.errors;`);
    const requests = Number(db.prepare("DELETE FROM request_events WHERE id IN (SELECT id FROM analytics_rollup_batch)").run().changes);
    db.exec("DELETE FROM analytics_rollup_batch");

    db.prepare(`INSERT INTO analytics_rollup_batch
      SELECT id FROM page_views WHERE occurred_at < ? ORDER BY occurred_at, id LIMIT ?`).run(recent, limit);
    db.exec(`INSERT INTO analytics_visitor_days (day, host, visitor_id, pageviews, last_at)
      SELECT ${MOSCOW_DAY_SQL}, COALESCE(host, ''), visitor_id, COUNT(*), MAX(occurred_at)
      FROM analytics_rollup_batch CROSS JOIN page_views USING (id)
      GROUP BY 1, 2, 3
      ON CONFLICT(day, host, visitor_id) DO UPDATE SET
        pageviews = pageviews + excluded.pageviews, last_at = MAX(last_at, excluded.last_at);`);
    const pageviews = Number(db.prepare("DELETE FROM page_views WHERE id IN (SELECT id FROM analytics_rollup_batch)").run().changes);
    db.prepare("DELETE FROM analytics_request_days WHERE day < ?").run(moscowDayStart(now - 365 * DAY));
    // Both calendar periods and the return-visitor window fit in the
    // original 90-day audience retention window.
    const visitorExpiry = moscowDayStart(now - 90 * DAY);
    db.prepare(`DELETE FROM analytics_visitor_days WHERE (day, host, visitor_id) IN (
      SELECT day, host, visitor_id FROM analytics_visitor_days WHERE day < ? ORDER BY day LIMIT ?
    )`).run(visitorExpiry, limit);
    db.exec("DELETE FROM analytics_rollup_batch; COMMIT");
    return { requests, pageviews };
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

export async function computeCalendarReport(period: CalendarPeriod, domain: AdminDomain, now: number): Promise<CalendarReport> {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH || "/data/admin-analytics.db", { readOnly: true });
  try {
    db.exec("PRAGMA busy_timeout = 1000");
    return readCalendarReport(db, period, domain, now);
  } finally {
    db.close();
  }
}

export function readCalendarReport(db: DatabaseSync, period: CalendarPeriod, domain: AdminDomain, now: number): CalendarReport {
  const { from, to } = calendarRange(period, now);
  const hostClause = domain === "all" ? "" : "AND host = ?";
  const values = domain === "all" ? [from, to] : [from, to, domain];
  // Hold a single read snapshot so maintenance cannot move rows between the
  // two statements, and let UNION ALL combine disjoint raw and archived rows.
  db.exec("BEGIN");
  try {
    const requests = db.prepare(`WITH by_day AS (
        SELECT day, requests, errors FROM analytics_request_days WHERE day >= ? AND day < ? ${hostClause}
        UNION ALL
        SELECT ${MOSCOW_DAY_SQL} AS day, COUNT(*), SUM(${isError}) FROM request_events
        WHERE occurred_at >= ? AND occurred_at < ? ${hostClause} AND operation <> 'risk_evaluation'
        GROUP BY 1
      ) SELECT day, SUM(requests) AS requests, SUM(errors) AS errors FROM by_day GROUP BY day`).all(...values, ...values);
    const views = db.prepare(`WITH by_visitor AS (
        SELECT day, visitor_id, pageviews FROM analytics_visitor_days WHERE day >= ? AND day < ? ${hostClause}
        UNION ALL
        SELECT ${MOSCOW_DAY_SQL} AS day, visitor_id, 1 FROM page_views WHERE occurred_at >= ? AND occurred_at < ? ${hostClause}
      ) SELECT day, SUM(pageviews) AS pageviews, 0 AS visitors FROM by_visitor GROUP BY day
      UNION ALL SELECT NULL, 0, COUNT(DISTINCT visitor_id) FROM by_visitor`).all(...values, ...values);
    const byRequestDay = new Map(requests.map((row) => [Number(row.day), row]));
    const byViewDay = new Map(views.map((row) => [row.day, row]));
    const days: CalendarDay[] = [];
    for (let day = from; day < to; day += DAY) {
      days.push({
        day: new Date(day).toISOString(),
        requests: Number(byRequestDay.get(day)?.requests ?? 0),
        errors: Number(byRequestDay.get(day)?.errors ?? 0),
        pageviews: Number(byViewDay.get(day)?.pageviews ?? 0),
      });
    }
    db.exec("COMMIT");
    return { period, domain, from, to, generatedAt: now, days, visitors: Number(byViewDay.get(null)?.visitors ?? 0) };
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}
