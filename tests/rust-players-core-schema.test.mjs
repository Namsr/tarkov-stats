import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, linkSync, mkdtempSync, readFileSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function fixture(t) {
  const dir = mkdtempSync(join(realpathSync(tmpdir()), "players-core-"));
  t.after(() => removeClosedFixture(t, dir));
  return dir;
}

function run(binary, args, options = {}) {
  const result = spawnSync(binary, args, { env: { PATH: "" }, encoding: "utf8", timeout: 10000, ...options });
  assert.ifError(result.error);
  return result;
}

const init = file => run(rustBackendBinary(), ["init-players-core-schema", file]);

test("native-only players core serves a cold worker and real PvE publisher, respecting tombstones", t => {
  const file = join(fixture(t), "players.db");
  const initialized = init(file);
  assert.equal(initialized.status, 0, initialized.stderr);
  const worker = process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
    `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`);
  const peers = mode => {
    const request = { version: 1, id: 1, args: [{ kind: "persistent", mode, args: [100, 20, 1, "hours", "median", "all"] }] };
    const result = run(worker, [], { env: { PATH: "", SQLITE_PATH: file }, input: JSON.stringify(request) + "\n" });
    assert.equal(result.status, 0, result.stderr);
    const answer = JSON.parse(result.stdout);
    assert.equal(answer.error, undefined);
    assert.equal(answer.result.mode, mode);
    return answer.result.n;
  };
  assert.equal(peers("regular"), 0);
  assert.equal(peers("pve"), 0);
  const aid = 42, updated = 1_800_000_000_000;
  const profile = { aid, updated, info: { nickname: "Native core", side: "Usec", experience: 30400 },
    pmcStats: { eft: { totalInGameTime: 360000, overAllCounters: { Items: [
      { Key: ["Sessions","Pmc"], Value: 20 }, { Key: ["Deaths"], Value: 2 },
    ] } } }, skills: { Common: [{ Id: "fixture", Progress: 1, LastAccess: updated / 1000 }] }, achievements: {} };
  const publish = () => {
    const result = run(rustBackendBinary(), ["publish-public-profile", file, "pve", String(aid), String(updated)],
      { input: JSON.stringify({ profile, capturedAt: updated + 1 }) });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout).state;
  };
  assert.equal(publish(), "updated");
  const db = new DatabaseSync(file);
  try {
    assert.equal(db.prepare("SELECT nickname FROM pve_players WHERE aid=?").get(aid).nickname, "Native core");
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_players").get().n, 0);
    for (const name of ["player_index", "pve_player_index", "arena_player_index"]) {
      assert.equal(db.prepare(`SELECT COUNT(*) AS n FROM ${name}`).get().n, name === "pve_player_index" ? 1 : 0);
      assert.equal(db.prepare(`SELECT COUNT(*) AS n FROM ${name}_meta`).get().n, 0);
    }
    const indexed = db.prepare("SELECT aid, nickname FROM pve_player_index WHERE mode='pve'").get();
    assert.equal(indexed.aid, aid);
    assert.equal(indexed.nickname, "Native core");
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats").get().n, 0);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history").get().n, 0);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_risk_evaluations").get().n, 0);
    assert.throws(() => db.exec("INSERT INTO arena_player_index VALUES ('pve',42,'x','x',1)"), /CHECK constraint/);
    assert.throws(() => db.exec("INSERT INTO arena_mode_stats(aid,arena_mode,upstream_version,parser_version,raw_json,fetched_at) VALUES(42,'pve',1,1,'{}',1)"), /CHECK constraint/);
    assert.throws(() => db.exec("INSERT INTO mode_players(mode,aid,fetched_at,stats_json) VALUES('regular',42,1,'{}')"), /CHECK constraint/);
    assert.equal(peers("pve"), 1);
    db.prepare("INSERT INTO excluded_players(aid,reason,created_at) VALUES(?,'fixture',?)").run(aid, updated);
    assert.equal(publish(), "excluded");
    assert.equal(peers("pve"), 0);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM mode_players").get().n, 1);
  } finally { db.close(); }
});

test("players core refuses existing data, links and SQLite sidecars before writing", t => {
  const dir = fixture(t);
  const file = join(dir, "players.db");
  const reservation = join(dir, "zero-byte.db");
  writeFileSync(reservation, "");
  const retry = init(reservation);
  if (process.platform === "win32") {
    assert.equal(retry.status, 1, retry.stderr);
    assert.match(retry.stderr, /existing file link count is unverified/);
    assert.equal(readFileSync(reservation).length, 0);
  } else {
    assert.equal(retry.status, 0, retry.stderr);
  }
  const allowed = init(file);
  assert.equal(allowed.status, 0, allowed.stderr);
  const bytes = readFileSync(file);
  const unchanged = init(file);
  assert.equal(unchanged.status, 1, unchanged.stderr);
  assert.match(unchanged.stderr, /new or a zero-byte regular file/);
  assert.ok(readFileSync(file).equals(bytes));
  for (const suffix of ["-wal", "-shm", "-journal"]) {
    const neighbor = join(dir, "staged" + suffix + ".db");
    const sidecar = neighbor + suffix;
    writeFileSync(sidecar, "sentinel");
    const blocked = init(neighbor);
    assert.equal(blocked.status, 1, blocked.stderr);
    assert.match(blocked.stderr, /existing SQLite sidecar/);
    assert.equal(existsSync(neighbor), false);
    assert.equal(readFileSync(sidecar, "utf8"), "sentinel");

    const target = join(dir, "direct.db" + suffix.toUpperCase());
    const absent = init(target);
    assert.equal(absent.status, 1, absent.stderr);
    assert.match(absent.stderr, /filename must not be a SQLite sidecar/);
    assert.equal(existsSync(target), false);
    for (const data of ["", "sentinel"]) {
      writeFileSync(target, data);
      const existing = init(target);
      assert.equal(existing.status, 1, existing.stderr);
      assert.match(existing.stderr, /filename must not be a SQLite sidecar/);
      assert.equal(readFileSync(target, "utf8"), data);
    }
  }
  if (process.platform !== "win32") {
    const empty = join(dir, "empty.db");
    writeFileSync(empty, "");
    const link = join(dir, "file-link");
    symlinkSync(empty, link);
    assert.match(init(link).stderr, /new or a zero-byte regular file/);
    assert.equal(readFileSync(empty).length, 0);
    const hard = join(dir, "hard-link");
    linkSync(empty, hard);
    assert.match(init(hard).stderr, /must not be a hard link/);
    assert.equal(readFileSync(empty).length, 0);
    const parentLink = join(dir, "parent-link");
    symlinkSync(dir, parentLink);
    assert.match(init(join(parentLink, "unwritten.db")).stderr, /real staging directory/);
    assert.equal(existsSync(join(dir, "unwritten.db")), false);
  }
});

test("players core resolves relative SQLite URI-like names as literal files", { skip: process.platform === "win32" }, t => {
  const dir = fixture(t);
  for (const name of [":memory:", "file:fixture.db?mode=memory"]) {
    const result = run(rustBackendBinary(), ["init-players-core-schema", name], { cwd: dir });
    assert.equal(result.status, 0, result.stderr);
    const db = new DatabaseSync(join(dir, name), { readOnly: true });
    try { assert.equal(db.prepare("SELECT COUNT(*) AS n FROM players").get().n, 0); }
    finally { db.close(); }
  }
});

test("fresh native core DDL matches the exact legacy core initialized in a separate process", t => {
  const dir = fixture(t);
  const legacy = join(dir, "legacy.db"), native = join(dir, "native.db");
  const oracle = run(process.execPath, ["--experimental-strip-types", "--experimental-sqlite", "--input-type=module", "-e", `
    import { registerHooks } from "node:module";
    import { resolve } from "node:path";
    import { pathToFileURL } from "node:url";
    registerHooks({ resolve(specifier, context, next) {
      if (specifier.startsWith("@/")) return { shortCircuit: true,
        url: pathToFileURL(resolve(specifier.slice(2)+".ts")).href };
      return next(specifier, context);
    } });
    const { getStore } = await import("./lib/db.ts");
    if (!await getStore("regular")) process.exitCode = 1;
  `], { env: { PATH: "", SQLITE_PATH: legacy, BANS_SQLITE_PATH: join(dir, "bans.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), ADMIN_ANALYTICS_SQLITE_PATH: join(dir, "analytics.db") } });
  assert.equal(oracle.status, 0, oracle.stderr);
  const initialized = init(native);
  assert.equal(initialized.status, 0, initialized.stderr);
  const schema = file => {
    const db = new DatabaseSync(file, { readOnly: true });
    try {
      // The risk-owner publisher owns its auxiliary index, not core storage.
      return db.prepare(`SELECT type,name,tbl_name,sql FROM sqlite_schema
        WHERE type IN ('table','index','view') AND name != 'idx_players_risk_identity'
          AND tbl_name IN ('players','mode_players','excluded_players','pve_players','arena_players',
            'player_index','player_index_meta','pve_player_index','pve_player_index_meta',
            'arena_player_index','arena_player_index_meta','arena_mode_stats',
            'arena_mode_stats_history','arena_risk_evaluations')
        ORDER BY name`).all().map(row => ({ ...row,
        sql: row.sql?.replace(/\s*([(),])\s*/g, "$1").replace(/\s+/g, " ").trim() ?? null,
      }));
    } finally { db.close(); }
  };
  assert.deepEqual(schema(native), schema(legacy));
});
