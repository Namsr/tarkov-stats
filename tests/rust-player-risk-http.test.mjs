import assert from "node:assert/strict";
import { rmSync, existsSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { createArenaSeasonalFixture, ARENA_TEST_MODES } from "./fixtures/rust-arena-seasonal-data.mjs";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

test("native player risk polls preserve public views, rollout and freshness without Node or writes", async t => {
  const fixture = await createArenaSeasonalFixture("native-player-risk-");
  const cycleId = "test-cycle";
  const env = {
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: cycleId, SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
    SEASONAL_UPSTREAM_CONTRACT: "game_mode", SEASONAL_COLLECTION_SOURCE: "operator",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/{mode}/{aid}.json",
    PLAYER_RISK_API_UPSTREAM: "web:3001", TRUSTED_IP_HEADER: "x-real-ip",
  };
  Object.assign(process.env, env);
  const admin = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH);
  const { createSqliteModerationStore } = await import("../lib/admin/moderation-db.ts");
  const { riskScoreVersion } = await import("../lib/admin/risk-version.ts");
  const { encodeStorageJson } = await import("../lib/storage-json.ts");
  const store = createSqliteModerationStore(admin, { attachExternal: false });
  const { GET } = await import("../app/api/player/risk/route.ts");
  const { NextRequest } = await import("next/server");
  const { getArenaProfileRisk } = await import("../lib/arena/service.ts");
  const servers = [];
  t.after(async () => {
    for (const server of servers) await server.stop();
    admin.close();
    fixture.close();
    assert.equal(dirname(resolve(fixture.directory)), resolve(tmpdir()));
    assert.ok(basename(fixture.directory).startsWith("native-player-risk-"));
    try { rmSync(fixture.directory, { recursive: true, force: true }); } catch { /* Windows TS handles */ }
  });
  async function start(extra = {}) {
    const server = await startRustBackend({ ...env, ...extra });
    servers.push(server);
    return server;
  }
  const legacy = await startTsGetAdapter(GET, NextRequest);
  servers.push(legacy);
  const native = await start();
  const off = await start({ PLAYER_RISK_API_UPSTREAM: "web:3000" });
  const route = "/api/player/risk";
  assert.equal((await fetch(off.base + route)).status, 404);
  assert.equal((await fetch(native.base + route, { method: "POST" })).status, 405);
  let ip = 0;
  async function read(server, query, headers = { "x-real-ip": String(++ip) }) {
    const response = await fetch(server.base + route + "?" + query, { headers });
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.match(response.headers.get("server-timing") ?? "", /total;dur=[0-9.]+$/);
    const body = await response.json();
    return { status: response.status, code: response.headers.get("x-risk-status"), body };
  }
  async function parity(query, expected, status = 200) {
    const actual = await read(native, query);
    assert.deepEqual(actual, await read(legacy, query), query);
    assert.equal(actual.code, expected, query);
    assert.equal(actual.status, status);
    return actual.body;
  }
  for (const q of ["", "aid=0", "aid=1&mode=bogus", "aid=1&cycle=other", "aid=1&mode=seasonal",
    "aid=1&mode=seasonal&cycle=other", "aid=1&mode=seasonal&cycle=persistent"]) await parity(q, null, 400);
  const seasonal = "aid=1&mode=seasonal&cycle=" + cycleId;
  assert.equal((await read(await start({ SEASONAL_ENABLED: "false" }), seasonal)).status, 404);
  await parity("aid=1", "missing");
  const now = Date.now();
  function save(aid, mode, extra = {}) {
    const cycle = mode === "seasonal" ? cycleId : "persistent";
    store.saveRisk({ aid, mode, cycleId: cycle, score: 19, tier: "low", sampleN: 31, confidence: 0.9,
      profileUpdatedAt: 100, profileParserVersion: 3, scoreVersion: riskScoreVersion(mode, cycle),
      factors: [{ key: "survival", points: 2, value: 7, z: 31, moderatorOnly: "private" }],
      evaluatedAt: now, ...extra });
  }
  save(1, "regular");
  save(1, "pve", { availability: "unavailable", evaluatedAt: 1 });
  save(1, "seasonal", { availability: "partial" });
  save(2, "regular", { evaluatedAt: now - 18_000_000 });
  save(3, "regular", { scoreVersion: 1 });
  save(4, "regular");
  admin.exec("UPDATE risk_evaluations SET factors_json='{}' WHERE aid=4");
  const ready = await parity("aid=1", "ready");
  assert.deepEqual(ready.risk.factors, [{ key: "survival", points: 2, value: 7 }]);
  assert.equal((await parity("aid=1&mode=pve", "ready")).risk.score, null);
  await parity(seasonal, "ready");
  await parity("aid=2", "expired");
  await parity("aid=3", "version_stale");
  await parity("aid=4", "read_error");
  const insert = fixture.seasonalDb.prepare("INSERT INTO progression_snapshots(aid,profile_updated_at,upstream_updated_at,captured_at,local_date,achievements,stats_json) VALUES(1,?,1,1,'2026-01-01','[]',?)");
  insert.run(100, encodeStorageJson({ profileUpdatedAt: 100, pvpStatsParserVersion: 4, padding: "z".repeat(9000) }));
  await parity("aid=1", "parser_stale");
  insert.run(101, JSON.stringify({ profileUpdatedAt: 101, pvpStatsParserVersion: 4 }));
  insert.run(102, "broken");
  await parity("aid=1", "profile_stale");
  fixture.seedArena(ARENA_TEST_MODES.map(arena_mode => ({ aid: 1, arena_mode })));
  assert.ok(await getArenaProfileRisk(1));
  const arena = "aid=1&mode=arena";
  const arenaView = await parity(arena, "ready");
  const replies = await Promise.all(Array.from({ length: 32 }, () => read(native, arena)));
  assert.ok(replies.every(r => r.code === "ready"), "ordinary concurrent polls must not lose available results");
  const update = fixture.playersDb.prepare("UPDATE arena_risk_evaluations SET risk_json=? WHERE aid=1");
  const clean = arenaView.risk;
  for (const payload of [
    { ...clean, aid: 2 },
    { ...clean, version: { ...clean.version, calculation: -1 } },
    { ...clean, version: { ...clean.version, parser: -1 } },
    { ...clean, freshness: { ...clean.freshness, evaluatedAt: 1 } },
  ]) {
    update.run(JSON.stringify(payload));
    await parity(arena, "missing");
  }
  const polluted = structuredClone(clean);
  polluted.moderatorOnly = "private";
  polluted.overall.metrics.kd_ratio.internal = "private";
  polluted.freshness.internal = "private";
  update.run(JSON.stringify(polluted));
  assert.deepEqual((await read(native, arena)).body.risk, clean);
  update.run(JSON.stringify(clean));
  fixture.playersDb.exec("UPDATE arena_mode_stats SET upstream_version=20 WHERE aid=1 AND arena_mode='overall'");
  await parity(arena, "missing");
  fixture.playersDb.exec("UPDATE arena_mode_stats SET upstream_version=1; INSERT INTO excluded_players(aid,reason,created_at) VALUES(1,'fixture',1)");
  await parity(arena, "missing");
  fixture.playersDb.exec("DELETE FROM excluded_players; DELETE FROM arena_mode_stats WHERE aid=1 AND arena_mode='lastHero'");
  await parity(arena, "missing");
  // A streak of bad snapshots must be bounded and must not expose older data.
  for (let i=103; i<=119; i++) insert.run(i, "{bad");
  assert.equal((await read(native, "aid=1")).code, "snapshot_read_error");
  const absent = join(fixture.directory, "absent.db");
  const unavailable = await start({ PROGRESSION_SQLITE_PATH: absent });
  assert.equal((await read(unavailable, "aid=1")).code, "snapshot_read_error");
  assert.equal(existsSync(absent), false);
  for (let i = 0; i <= 30; i++) {
    const response = await read(native, "aid=2", { "x-forwarded-for": String(i), "cf-connecting-ip": String(i) });
    assert.equal(response.status, i === 30 ? 429 : 200);
  }
  assert.doesNotMatch(native.logs(), /moderatorOnly|private|"aid":/);
});
