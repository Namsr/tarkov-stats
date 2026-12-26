import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { SignJWT } from "jose";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const route = "/api/admin/data-freshness";
const secret = "private synthetic fixture for admin freshness tests";
async function cookie(sub) {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.invalid" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}

test("native health shows real publication freshness without entering the night cycle", { timeout: 25_000 }, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "rust-admin-data-freshness-"));
  const file = (name) => join(dir, name + ".db");
  const env = {
    AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: "fixture-admin", ADMIN_ANALYTICS_SQLITE_PATH: file("analytics"),
    SQLITE_PATH: file("players"), PROGRESSION_SQLITE_PATH: file("progression"),
    LEADERBOARD_SQLITE_PATH: file("leaderboards"), NODE_ENV: "production",
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "active-cycle", SEASONAL_STARTS_AT: "2020-01-01",
    SEASONAL_COLLECTION_SOURCE: "operator", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    LEADERBOARD_ARP_SEASON_ID: " current-arp ", LEADERBOARD_ARP_SEASON_CONFIRMED: "true",
  };
  const clients = [];
  t.after(async () => {
    try { for (const app of clients) await app.stop(); }
    finally { removeClosedFixture(t, dir); }
  });
  const now = Date.now();
  const recent = now - 20_000;
  const old = now - 80 * 60 * 60_000;
  for (const name of ["players", "progression", "leaderboards"]) {
    const db = new DatabaseSync(file(name));
    try {
      if (name === "players") {
        for (const table of ["player_index_meta", "pve_player_index_meta", "arena_player_index_meta"]) {
          const base = table.replace(/_meta$/, "");
          if (base === "player_index") db.exec("CREATE TABLE player_index (aid INTEGER PRIMARY KEY); INSERT INTO player_index VALUES(1)");
          else {
            db.exec(`CREATE TABLE ${base} (mode TEXT,aid INTEGER,PRIMARY KEY(mode,aid))`);
            db.prepare(`INSERT INTO ${base} VALUES(?,1)`).run(base.split("_")[0]);
          }
          db.exec(`CREATE TABLE ${table}(key TEXT PRIMARY KEY,value TEXT NOT NULL)`);
          db.prepare(`INSERT INTO ${table} VALUES('synced_at',?),('last_poll_at',?),('last_status',?)`)
            .run(String(table === "player_index_meta" ? old : recent),
              String(table === "arena_player_index_meta" ? now + 60_000 : recent), table === "player_index_meta" ? "unchanged" : "updated");
        }
      } else if (name === "progression") {
        db.exec("CREATE TABLE seasonal_player_index(cycle_id TEXT,aid INTEGER, PRIMARY KEY(cycle_id,aid)); INSERT INTO seasonal_player_index VALUES('retired-cycle',2),('active-cycle',1)");
        db.exec("CREATE TABLE seasonal_player_index_meta(cycle_id TEXT,key TEXT,value TEXT,PRIMARY KEY(cycle_id,key));");
        db.prepare("INSERT INTO seasonal_player_index_meta VALUES('active-cycle','synced_at',?),('retired-cycle','synced_at',?)")
          .run(String(old), String(recent));
        db.exec(`CREATE TABLE progression_population_current(mode TEXT,cycle_id TEXT,generation INTEGER,generated_at INTEGER,PRIMARY KEY(mode,cycle_id));
          CREATE TABLE progression_population_generations(mode TEXT,cycle_id TEXT,generation INTEGER,generated_at INTEGER,
            payload TEXT,PRIMARY KEY(mode,cycle_id,generation));`);
        for (const [mode, cycle, stamp] of [["regular", "persistent", recent], ["pve", "persistent", recent], ["seasonal", "retired-cycle", recent]]) {
          db.prepare("INSERT INTO progression_population_current VALUES(?,?,1,?)").run(mode, cycle, stamp);
          if (mode !== "pve") db.prepare("INSERT INTO progression_population_generations VALUES(?,?,1,?,'synthetic-private-population')").run(mode, cycle, stamp);
        }
      } else {
        db.exec(readFileSync(new URL("../rust/backend/src/leaderboard/snapshot_schema.sql", import.meta.url), "utf8"));
        for (const [scope, stamp] of [["regular", recent], ["pve", old], ["arena:blastGang:old-arp:after-pve", recent],
          ["arena:blastGang:current-arp", recent], ["arena:shootOutDuo", now + 60_000],
          ["arena:lastHero", recent], ["arena:checkpoint", recent], ["arena:teamFight:after-pve", old], ["arena:checkpoint:after-pve", old],
          ["seasonal:retired-cycle", recent], ["seasonal:active-cycle", old]]) {
          db.prepare("INSERT INTO leaderboard_current VALUES(?,1,?)").run(scope, stamp);
          db.prepare("INSERT INTO leaderboard_generations VALUES(?,1,?,2,'{}',19,0,'synthetic-private-rank')").run(scope, stamp);
        }
        db.exec("UPDATE leaderboard_current SET generated_at=generated_at-1 WHERE scope='arena:lastHero'; UPDATE leaderboard_current SET generation=0 WHERE scope='arena:checkpoint'; UPDATE leaderboard_generations SET generation=0 WHERE scope='arena:checkpoint'");
        // Recent attempt status must not conceal old published data.
        db.prepare("INSERT INTO leaderboard_state VALUES(?,?,?,10,NULL)").run("pve", recent - 10, recent);
        db.prepare("INSERT INTO leaderboard_state VALUES(?,?,?,10,?)")
          .run("arena:teamFight:after-pve", recent, old, "private-fixture-failure");
        db.prepare("INSERT INTO leaderboard_state VALUES(?,?,?,NULL,NULL)").run("arena:checkpoint:after-pve", recent, old);
      }
    } finally { db.close(); }
  }
  const watched = ["players", "progression", "leaderboards"];
  const before = watched.map((name) => readFileSync(file(name)));
  const app = await startRustBackend(env); clients.push(app);
  const admin = await cookie("fixture-admin");
  const ordinary = await cookie("other");
  const get = (server, token) => fetch(server.base + route, {
    ...(token ? { headers: { cookie: token } } : {}), signal: AbortSignal.timeout(6000),
  });
  for (const [token, code] of [[null, 401], [ordinary, 403], ["session=bogus", 401]]) {
    const denied = await get(app, token);
    assert.equal(denied.status, code);
    assert.equal(denied.headers.get("cache-control"), "no-store");
    assert.equal(denied.headers.get("x-robots-tag"), "noindex");
    assert.deepEqual(await denied.json(), { error: "admin_access_denied" });
  }
  const result = await get(app, admin);
  assert.equal(result.status, 200);
  assert.equal(result.headers.get("cache-control"), "no-store");
  assert.equal(result.headers.get("x-robots-tag"), "noindex");
  const raw = await result.text();
  assert.doesNotMatch(raw, /synthetic-private|private-fixture|retired-cycle|old-arp/);
  const { rows } = JSON.parse(raw);
  assert.equal(rows.length, 20);
  const select = (kind, mode, scope = null, period = null) => rows.find((row) =>
    row.dataset === kind && row.mode === mode && row.scope === scope && row.period === period);
  const index = select("index", "regular");
  assert.deepEqual(index, { dataset: "index", mode: "regular", scope: null, period: null, cycleId: null,
    state: "stale", publishedAt: old, lastCheckedAt: recent, attempt: "unchanged" });
  assert.equal(select("index", "pve").attempt, "updated");
  assert.equal(select("index", "arena").publishedAt, recent);
  assert.equal(select("index", "arena").lastCheckedAt, null);
  assert.equal(select("index", "arena").attempt, null);
  assert.equal(select("index", "seasonal").cycleId, "active-cycle");
  assert.equal(select("index", "seasonal").state, "stale");
  assert.equal(select("index", "seasonal").lastCheckedAt, null);
  assert.equal(select("leaderboard", "pve").state, "stale");
  assert.equal(select("leaderboard", "pve").attempt, "completed");
  const arenas = rows.filter((row) => row.mode === "arena" && row.dataset === "leaderboard");
  assert.equal(arenas.length, 10);
  for (const mode of ["blastGang", "teamFight", "lastHero", "checkpoint", "shootOutDuo"]) {
    for (const period of ["before-pve", "after-pve"]) {
      const row = select("leaderboard", "arena", mode, period);
      assert.ok(row);
      assert.equal(row.cycleId, mode === "blastGang" ? "current-arp" : null);
    }
  }
  const arena = (scope, period = "after-pve") => select("leaderboard", "arena", scope, period);
  assert.equal(arena("blastGang").state, "missing");
  assert.equal(arena("blastGang","before-pve").publishedAt, recent);
  assert.equal(arena("teamFight").attempt, "errorRecorded");
  assert.equal(arena("checkpoint").attempt, "incomplete");
  assert.equal(arena("checkpoint").lastCheckedAt, recent);
  assert.equal(arena("checkpoint").state, "stale");
  for (const mode of ["shootOutDuo", "lastHero","checkpoint"]) {
    assert.equal(arena(mode, "before-pve").state, "unknown");
    assert.equal(arena(mode, "before-pve").publishedAt, null);
  }
  assert.equal(select("leaderboard", "seasonal").publishedAt, old);
  assert.equal(select("progression", "regular").state, "current");
  assert.equal(select("progression", "regular").lastCheckedAt, null);
  assert.equal(select("progression", "pve").state, "unknown");
  assert.equal(select("progression", "seasonal").state, "missing");
  assert.ok(rows.filter(row => row.mode === "seasonal").every(row => row.cycleId === "active-cycle"));
  assert.deepEqual(watched.map((name) => readFileSync(file(name))), before);
  for (const overrides of [{ SEASONAL_ENDS_AT: "2020-02-01" }, { SEASONAL_STARTS_AT: "2099-01-01" }]) {
    const off = await startRustBackend({ ...env, ...overrides }); clients.push(off);
    const { rows } = await (await get(off, admin)).json();
    assert.equal(rows.length, 17);
    assert.ok(!rows.some(r => r.mode === "seasonal"));
  }
  // An old cycle's index cannot substantiate the active cycle's timestamp.
  const progression = new DatabaseSync(file("progression"));
  try {
    progression.exec("DELETE FROM seasonal_player_index WHERE cycle_id='active-cycle'; UPDATE progression_population_generations SET generated_at=generated_at+1 WHERE mode='regular'");
  } finally { progression.close(); }
  const players = new DatabaseSync(file("players"));
  try {
    players.exec("UPDATE pve_player_index SET mode='arena'; UPDATE player_index_meta SET value='synthetic-private-poll' WHERE key='last_status'");
  } finally { players.close(); }
  const modified = await (await get(app, admin)).json();
  assert.ok(!JSON.stringify(modified).includes("synthetic-private"));
  for (const [dataset, mode] of [["index","pve"], ["index","seasonal"], ["progression","regular"]]) {
    const row = modified.rows.find(row => row.dataset === dataset && row.mode === mode);
    assert.equal(row.state, "unknown"); assert.equal(row.publishedAt, null);
  }
  assert.equal(modified.rows.find(row => row.dataset === "index" && row.mode === "regular").attempt, null);
  const locked = new DatabaseSync(file("leaderboards"));
  try {
    locked.exec("BEGIN EXCLUSIVE");
    const report = await (await get(app, admin)).json();
    assert.ok(report.rows.filter(r => r.dataset === "leaderboard").every(r => r.state === "unknown"));
    assert.equal(report.rows.find(r => r.dataset === "index" && r.mode === "regular").publishedAt, old);
  } finally { locked.close(); }
  const absentPlayers = file("absent-players");
  const absentProgression = file("absent-progression");
  const absentRank = file("absent-leaderboard");
  const absent = await startRustBackend({ ...env, SQLITE_PATH: absentPlayers,
    PROGRESSION_SQLITE_PATH: absentProgression, LEADERBOARD_SQLITE_PATH: absentRank, SEASONAL_ENABLED: "false",
  }); clients.push(absent);
  const unknown = await (await get(absent, admin)).json();
  assert.ok(unknown.rows.every((row) => row.mode !== "seasonal" && row.state === "unknown"));
  assert.equal(unknown.rows.length, 17);
  for (const path of [absentPlayers, absentProgression, absentRank]) assert.equal(existsSync(path), false);
});
