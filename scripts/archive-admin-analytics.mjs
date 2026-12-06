import { setTimeout as pause } from "node:timers/promises";
import { DatabaseSync } from "node:sqlite";
import { ANALYTICS_ROLLUP_SCHEMA, archiveAnalyticsBatch } from "../lib/admin/analytics-rollup.ts";

const path = process.env.ADMIN_ANALYTICS_SQLITE_PATH || "/data/admin-analytics.db";
const db = new DatabaseSync(path);
try {
  db.exec("PRAGMA busy_timeout = 250");
  db.exec(ANALYTICS_ROLLUP_SCHEMA);
  const now = Date.now();
  const deadline = now + 20_000;
  let requests = 0;
  let pageviews = 0;
  while (Date.now() < deadline) {
    let batch;
    try {
      batch = archiveAnalyticsBatch(db, now, 500);
    } catch (error) {
      if (error.errcode === 5 || error.errcode === 6) break;
      throw error;
    }
    requests += batch.requests;
    pageviews += batch.pageviews;
    if (batch.requests === 0 && batch.pageviews === 0) break;
    await pause(40);
  }
  // Only compact databases created with incremental auto-vacuum. Existing
  // databases remain valid and continue reusing pages until a compact copy is installed.
  if (Number(db.prepare("PRAGMA auto_vacuum").get().auto_vacuum) === 2) {
    db.exec("PRAGMA incremental_vacuum(512)");
  }
  console.log(JSON.stringify({ requests, pageviews }));
} finally {
  db.close();
}
