import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { createAnalyticsStore } from "../lib/admin/analytics-db.ts";

test("Next analytics can extend native request-event schema without losing history", async () => {
  const source = await readFile("rust/backend/src/storage.rs", "utf8");
  const sql = source.match(/db\.execute_batch\("(CREATE TABLE IF NOT EXISTS request_events[^"\n]+)"\)/)?.[1];
  assert.ok(sql, "extract the actual native initializer SQL");
  const db = new DatabaseSync(":memory:");
  try {
    db.exec("CREATE TABLE unrelated(value TEXT); INSERT INTO unrelated VALUES('keep');");
    db.exec(sql);
    db.prepare("INSERT INTO request_events(occurred_at,operation,aid,nickname,outcome,status,latency_ms) VALUES(?,'player_search',42,'Exact','success',200,5)").run(Date.now());
    db.prepare("INSERT INTO request_events(occurred_at,operation,outcome,status,latency_ms) VALUES(1,'old','success',200,1)").run();
    const analytics = createAnalyticsStore(db);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM request_events WHERE operation='old'").get().n, 1, "TS initialization leaves old events until backfill completes");
    analytics.record({operation:"player_search",aid:43,nickname:"Other",outcome:"success",status:200,latencyMs:7});
    assert.deepEqual(db.prepare("SELECT aid,nickname FROM request_events ORDER BY aid").all().map(row => ({...row})), [{aid:42,nickname:"Exact"},{aid:43,nickname:"Other"}]);
    assert.equal(db.prepare("SELECT value FROM unrelated").get().value,"keep");
    assert.ok(db.prepare("PRAGMA table_info(request_events)").all().some(row => row.name === "request_id"));
  } finally { db.close(); }
});
