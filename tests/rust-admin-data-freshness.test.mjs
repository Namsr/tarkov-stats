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
          db.exec(`CREATE TABLE ${table}(key TEXT PRIMARY KEY,value TEXT NOT NULL)`);
          db.prepare(`INSERT INTO ${table} VALUES('synced_at',?),('last_poll_at',?)`)
            .run(String(table === "player_index_meta" ? old : recent),
              String(table === "arena_player_index_meta" ? now + 60_000 : recent));
        }
      } else if (name === "progression") {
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
          ["arena:blastGang:current-arp", recent], ["arena:teamFight:after-pve", old], ["arena:checkpoint:after-pve", old],
          ["seasonal:retired-cycle", recent], ["seasonal:active-cycle", old]]) {
          db.prepare("INSERT INTO leaderboard_current VALUES(?,1,?)").run(scope, stamp);
          db.prepare("INSERT INTO leaderboard_generations VALUES(?,1,?,2,'{}',19,0,'synthetic-private-rank')").run(scope, stamp);
        }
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
  assert.equal(rows.length, 15);
  const select = (kind, mode, scope = null) => rows.find((row) =>
    row.dataset === kind && row.mode === mode && row.scope === scope);
  assert.deepEqual(select("index", "regular"), { dataset: "index", mode: "regular", scope: null, state: "current",
    publishedAt: old, lastCheckedAt: recent });
  assert.equal(select("index", "arena").lastCheckedAt, recent);
  assert.equal(select("index", "seasonal").state, "stale");
  assert.equal(select("leaderboard", "pve").state, "stale");
  assert.equal(select("leaderboard", "arena", "blastGang").state, "missing");
  assert.equal(select("leaderboard", "arena", "teamFight").state, "error");
  assert.equal(select("leaderboard", "arena", "checkpoint").state, "incomplete");
  assert.equal(select("leaderboard", "seasonal").publishedAt, old);
  assert.equal(select("progression", "regular").state, "current");
  assert.equal(select("progression", "pve").state, "missing");
  assert.equal(select("progression", "seasonal").state, "missing");
  assert.deepEqual(watched.map((name) => readFileSync(file(name))), before);
  const absentPlayers = file("absent-players");
  const absentProgression = file("absent-progression");
  const absentRank = file("absent-leaderboard");
  const absent = await startRustBackend({ ...env, SQLITE_PATH: absentPlayers,
    PROGRESSION_SQLITE_PATH: absentProgression, LEADERBOARD_SQLITE_PATH: absentRank, SEASONAL_ENABLED: "false",
  }); clients.push(absent);
  const unknown = await (await get(absent, admin)).json();
  assert.ok(unknown.rows.every((row) => row.mode !== "seasonal" && row.state === "unknown"));
  assert.equal(unknown.rows.length, 12);
  for (const path of [absentPlayers, absentProgression, absentRank]) assert.equal(existsSync(path), false);
});
