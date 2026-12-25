/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- node:sqlite types are not present in the project's Node 20 type package.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHmac, randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";

import { createSqliteModerationStore, getRiskEvaluation, ModerationConflictError } from "../lib/admin/moderation-db.ts";
import { isValidMutationOrigin } from "../lib/admin/origin.ts";
import { createSqliteBanStore } from "../lib/ban-db.ts";
import { createSqliteSeasonalStore } from "../lib/seasonal/storage.ts";
import { materializeRegularProgression } from "../lib/regular-progression.ts";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("cold moderation storage reports contention without blocking HTTP for thirty seconds", () => {
  const directory = mkdtempSync(join(tmpdir(), "moderation-busy-"));
  const file = join(directory, "admin.db");
  const setup = new DatabaseSync(file);
  createSqliteModerationStore(setup, { attachExternal: false }); setup.close();
  const locker = new DatabaseSync(file);
  locker.exec("BEGIN EXCLUSIVE");
  try {
    const output = execFileSync(process.execPath, [
      "--experimental-strip-types", "--experimental-sqlite", "--input-type=module", "-e",
      `const { getModerationStore } = await import('./lib/admin/moderation-db.ts');
       const started = performance.now();
       try { await getModerationStore(); console.log(JSON.stringify({ busy: false })); }
       catch (error) { console.log(JSON.stringify({ busy: /database (?:is )?(?:locked|busy)/i.test(error.message), elapsedMs: performance.now() - started })); }`,
    ], { cwd: process.cwd(), encoding: "utf8", timeout: 8_000,
      env: { ...process.env, NODE_NO_WARNINGS: "1", ADMIN_ANALYTICS_SQLITE_PATH: file } });
    const report = JSON.parse(output.trim());
    assert.equal(report.busy, true);
    assert.ok(report.elapsedMs < 1_500, `moderation blocked for ${report.elapsedMs}ms`);
  } finally {
    locker.exec("ROLLBACK"); locker.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

test("moderation forAids batches every IN query and preserves order, deduplication and results", () => {
  const f = fixture();
  try {
    f.store.saveRisk({ aid: 42, mode: "regular", cycleId: "persistent", score: 75, tier: "high",
      factors: [], scoreVersion: 1, profileUpdatedAt: 1, evaluatedAt: 2 });
    f.store.setReview({ aid: 42, status: "reviewed", note: "fixture" });
    const ids = [...Array.from({ length: 901 }, (_, i) => 1000 + i), 42];
    const nativePrepare = f.db.prepare.bind(f.db);
    let largest = 0;
    f.db.prepare = sql => {
      if (/aid IN \(/.test(sql)) {
        const parameters = (sql.match(/\?/g) ?? []).length;
        largest = Math.max(largest, parameters);
        assert.ok(parameters <= 900, "queries are bounded independently of SQLite build limits");
      }
      return nativePrepare(sql);
    };
    try {
      const rows = f.store.forAids([...ids, -1, 42]);
      assert.deepEqual(rows.map(row => row.aid), ids);
      assert.equal(rows.at(-1).risk.score, 75);
      assert.equal(rows.at(-1).review.note, "fixture");
      assert.equal(rows.at(-1).sources.communityReports, 1);
      assert.equal(largest, 900);
    } finally { f.db.prepare = nativePrepare; }
  } finally { f.db.close(); try { rmSync(f.directory, { recursive: true, force: true }); } catch {} }
});

test("cold public risk read does not wait for moderation migration writes", () => {
  const directory = mkdtempSync(join(tmpdir(), "risk-read-"));
  const file = join(directory, "admin.db");
  const setup = new DatabaseSync(file);
  createSqliteModerationStore(setup, { attachExternal: false }).saveRisk({
    aid: 42, mode: "seasonal", cycleId: "s1", score: 45, tier: "high", factors: [],
    scoreVersion: 1, profileUpdatedAt: 10, evaluatedAt: 20, sampleN: 30,
    confidence: 1, freshnessAt: 19,
  });
  setup.close();
  const locker = new DatabaseSync(file);
  locker.exec("BEGIN IMMEDIATE");
  try {
    const output = execFileSync(process.execPath, [
      "--experimental-strip-types",
      "--experimental-sqlite",
      "--input-type=module",
      "-e",
      `const { getRiskEvaluation } = await import('./lib/admin/moderation-db.ts');
       const risk = await getRiskEvaluation({ aid: 42, mode: 'seasonal', cycleId: 's1' });
       console.log(JSON.stringify({ score: risk?.score, profileUpdatedAt: risk?.profileUpdatedAt,
         evaluatedAt: risk?.evaluatedAt, sampleN: risk?.sampleN, confidence: risk?.confidence,
         freshnessAt: risk?.freshnessAt }));`,
    ], {
      cwd: process.cwd(),
      encoding: "utf8",
      env: { ...process.env, NODE_NO_WARNINGS: "1", ADMIN_ANALYTICS_SQLITE_PATH: file },
      timeout: 2_000,
    });
    assert.deepEqual(JSON.parse(output), {
      score: 45, profileUpdatedAt: 10, evaluatedAt: 20, sampleN: 30, confidence: 1, freshnessAt: 19,
    });
  } finally {
    locker.exec("ROLLBACK");
    locker.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

test("public risk read fails soft for missing and legacy storage", () => {
  const directory = mkdtempSync(join(tmpdir(), "risk-read-legacy-"));
  const missing = join(directory, "missing.db");
  const legacy = join(directory, "legacy.db");
  const legacyDb = new DatabaseSync(legacy);
  legacyDb.exec(`CREATE TABLE risk_evaluations (
    aid INTEGER NOT NULL, mode TEXT NOT NULL, cycle_id TEXT NOT NULL, score INTEGER NOT NULL,
    tier TEXT NOT NULL, factors_json TEXT NOT NULL, score_version INTEGER NOT NULL,
    profile_updated_at INTEGER NOT NULL, evaluated_at INTEGER NOT NULL,
    PRIMARY KEY (aid, mode, cycle_id));
    INSERT INTO risk_evaluations VALUES (42, 'seasonal', 's1', 25, 'medium', '[]', 1, 10, 20);`);
  legacyDb.close();
  try {
    const output = execFileSync(process.execPath, [
      "--experimental-strip-types", "--experimental-sqlite", "--input-type=module", "-e",
      `const { getRiskEvaluation } = await import('./lib/admin/moderation-db.ts');
       process.env.ADMIN_ANALYTICS_SQLITE_PATH = ${JSON.stringify(missing)};
       const missingRisk = await getRiskEvaluation({ aid: 42, mode: 'seasonal', cycleId: 's1' });
       process.env.ADMIN_ANALYTICS_SQLITE_PATH = ${JSON.stringify(legacy)};
       const legacyRisk = await getRiskEvaluation({ aid: 42, mode: 'seasonal', cycleId: 's1' });
       console.log(JSON.stringify({ missingRisk, score: legacyRisk?.score,
         sampleN: legacyRisk?.sampleN, freshnessAt: legacyRisk?.freshnessAt }));`,
    ], { cwd: process.cwd(), encoding: "utf8", env: { ...process.env, NODE_NO_WARNINGS: "1" }, timeout: 2_000 });
    assert.deepEqual(JSON.parse(output), { missingRisk: null, score: 25, sampleN: null, freshnessAt: null });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("public risk read still rejects an invalid account id", async () => {
  await assert.rejects(
    getRiskEvaluation({ aid: 0, mode: "seasonal", cycleId: "s1" }),
    /invalid aid/,
  );
});

function fixture(options: { walExclusions?: boolean } = {}) {
  const directory = mkdtempSync(join(tmpdir(), "admin-moderation-"));
  process.env.BANS_SQLITE_PATH = join(directory, "bans.db");
  process.env.SQLITE_PATH = join(directory, "players.db");
  process.env.PROGRESSION_SQLITE_PATH = join(directory, "progression.db");
  process.env.REPORTS_SQLITE_PATH = join(directory, "reports.db");
  const players = new DatabaseSync(process.env.SQLITE_PATH);
  if (options.walExclusions) players.exec("PRAGMA journal_mode = WAL");
  players.exec("CREATE TABLE players (aid INTEGER PRIMARY KEY, nickname TEXT); INSERT INTO players VALUES (42, 'Kept');");
  players.close();
  const progression = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  if (options.walExclusions) progression.exec("PRAGMA journal_mode = WAL");
  progression.exec(`CREATE TABLE player_profiles (
    mode TEXT, cycle_id TEXT, aid INTEGER, confirmed_banned INTEGER DEFAULT 0,
    PRIMARY KEY (mode, cycle_id, aid));
    INSERT INTO player_profiles VALUES ('seasonal', 's1', 42, 0);`);
  progression.close();
  const reports = new DatabaseSync(process.env.REPORTS_SQLITE_PATH);
  reports.exec(`CREATE TABLE suspect_reports (
    user_sub TEXT, aid INTEGER, mode TEXT, cycle_id TEXT, created_at INTEGER,
    PRIMARY KEY (user_sub, aid));
    INSERT INTO suspect_reports VALUES ('private-user', 42, 'regular', 'persistent', 1);`);
  reports.close();
  const db = new DatabaseSync(join(directory, "admin.db"));
  return { directory, db, store: createSqliteModerationStore(db) };
}

test("risk, reports, reviews, and bans stay distinct and manual restore retains data", () => {
  const { directory, db, store } = fixture();
  try {
    store.saveRisk({ aid: 42, mode: "regular", cycleId: "persistent", score: 45,
      tier: "high", factors: [], scoreVersion: 1, profileUpdatedAt: 10, evaluatedAt: 20 });
    store.saveRisk({ aid: 42, mode: "regular", cycleId: "persistent", score: 0,
      tier: "low", factors: [], scoreVersion: 1, profileUpdatedAt: 9, evaluatedAt: 21 });
    store.setReview({ aid: 42, status: "false_positive", note: "Checked", now: 30 });
    let row = store.forAids([42])[0];
    assert.deepEqual(store.suspiciousAids(), [42]);
    assert.deepEqual([row.sources.automaticRisk, row.sources.communityReports, row.sources.confirmedBan], [true, 1, false]);
    assert.deepEqual(row.review, { status: "false_positive", note: "Checked", updatedAt: 30 });
    store.confirmManualBan({ aid: 42, reason: "Manual evidence", now: 40 });
    row = store.forAids([42])[0];
    assert.equal(row.sources.confirmedBan, true);
    assert.equal(row.canRestoreManualBan, true);
    assert.equal(row.review.status, "confirmed");
    assert.ok(db.prepare("SELECT 1 FROM players_db.players WHERE aid = 42").get(), "source row is retained");
    assert.ok(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get());
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 1);
    createSqliteModerationStore(db);
    assert.equal(db.prepare("SELECT 1 FROM progression_db.upstream_ban_confirmations WHERE aid = 42").get(), undefined);
    store.restoreManualBan({ aid: 42, now: 50 });
    row = store.forAids([42])[0];
    assert.equal(row.sources.confirmedBan, false);
    assert.equal(row.review.status, "reviewed");
    assert.equal(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 0);
    assert.deepEqual(db.prepare("SELECT action FROM admin_audit_log ORDER BY id").all().map((item) => item.action), ["review", "ban", "restore"]);
    assert.deepEqual(db.prepare("SELECT detail FROM admin_audit_log ORDER BY id").all()
      .map((item) => item.detail), [null, null, null]);
    assert.equal(db.prepare("PRAGMA main.journal_mode").get().journal_mode, "delete");
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("moderation store returns progression snapshot totals with mode filtering", () => {
  const { directory, db, store } = fixture();
  try {
    db.exec(`
      ALTER TABLE progression_db.player_profiles ADD COLUMN snapshot_count INTEGER NOT NULL DEFAULT 0;
      UPDATE progression_db.player_profiles SET snapshot_count = 3 WHERE aid = 42;
      CREATE TABLE progression_db.progression_snapshots (mode TEXT NOT NULL, aid INTEGER NOT NULL);
      INSERT INTO progression_db.progression_snapshots VALUES ('regular', 42), ('regular', 42);
    `);
    assert.deepEqual([...store.snapshotCounts([42])], [[42, 3]]);
    assert.deepEqual([...store.snapshotCounts([42], "regular")], [[42, 2]]);
    assert.deepEqual([...store.snapshotCounts([42], "seasonal")], [[42, 3]]);
  } finally {
    db.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

test("automatic suspicious accounts can be separated from user-marked accounts", () => {
  const { directory, db, store } = fixture();
  try {
    store.saveRisk({ aid: 42, mode: "regular", cycleId: "persistent", score: 45,
      tier: "high", factors: [], scoreVersion: 1, profileUpdatedAt: 10, evaluatedAt: 20 });
    db.prepare(`INSERT INTO reports_db.suspect_reports
      (user_sub, aid, mode, cycle_id, created_at)
      VALUES ('another-user', 43, 'regular', 'persistent', 2)`).run();
    assert.deepEqual(store.automaticSuspiciousAids(), [42]);
    assert.deepEqual(new Set(store.suspiciousAids()), new Set([42, 43]));
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("admin mutations accept the public origin behind a reverse proxy", () => {
  const previous = process.env.PUBLIC_BASE_URL;
  process.env.PUBLIC_BASE_URL = "https://tarkovstats.ru";
  try {
    assert.equal(isValidMutationOrigin(new Request("http://web:3000/api/admin/bans", {
      headers: {
        origin: "https://tarkovstats.ru",
        host: "web:3000",
        "x-forwarded-host": "tarkovstats.ru",
        "x-forwarded-proto": "https",
      },
    })), true);
    assert.equal(isValidMutationOrigin(new Request("http://web:3000/api/admin/bans", {
      headers: { origin: "https://evil.example", "x-forwarded-host": "tarkovstats.ru", "x-forwarded-proto": "https" },
    })), false);
  } finally {
    if (previous === undefined) delete process.env.PUBLIC_BASE_URL;
    else process.env.PUBLIC_BASE_URL = previous;
  }
});

test("upstream confirmation prevents administrator ban override and restore", () => {
  const { directory, db, store } = fixture();
  try {
    db.prepare("INSERT INTO bans_db.banned_accounts VALUES (42, 10, 10, 'upstream', 'banned', NULL, 1)").run();
    db.prepare("INSERT INTO bans_db.ban_confirmations (aid, confirmed_at, source, raw_status) VALUES (42, 10, 'upstream', 'banned')").run();
    assert.throws(() => store.restoreManualBan({ aid: 42 }), ModerationConflictError);
    assert.throws(() => store.confirmManualBan({ aid: 42, reason: "No override" }), ModerationConflictError);
    assert.ok(db.prepare("SELECT 1 FROM bans_db.banned_accounts WHERE aid = 42").get());
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("Seasonal-only upstream provenance prevents administrator override and restore", () => {
  const { directory, db, store } = fixture();
  try {
    db.prepare(`INSERT INTO progression_db.upstream_ban_confirmations
      (aid, mode, cycle_id, source, confirmed_at)
      VALUES (42, 'seasonal', 's1', 'seasonal_upstream', 10)`).run();
    db.prepare("UPDATE progression_db.player_profiles SET confirmed_banned = 1 WHERE aid = 42").run();
    const row = store.forAids([42])[0];
    assert.equal(row.sources.confirmedBan, true);
    assert.equal(row.banSource, "seasonal_upstream");
    assert.equal(row.canRestoreManualBan, false);
    assert.throws(() => store.restoreManualBan({ aid: 42 }), ModerationConflictError);
    assert.throws(() => store.confirmManualBan({ aid: 42, reason: "No override" }), ModerationConflictError);
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 1);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("legacy Seasonal confirmed flag is backfilled as unknown upstream provenance", () => {
  const { directory, db } = fixture();
  try {
    db.prepare("UPDATE progression_db.player_profiles SET confirmed_banned = 1 WHERE aid = 42").run();
    const store = createSqliteModerationStore(db);
    assert.equal(db.prepare(`SELECT source FROM progression_db.upstream_ban_confirmations
      WHERE aid = 42`).get().source, "legacy_unknown");
    assert.throws(() => store.restoreManualBan({ aid: 42 }), ModerationConflictError);
    assert.throws(() => store.confirmManualBan({ aid: 42, reason: "No override" }), ModerationConflictError);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("legacy NULL ban source fails closed", () => {
  const { directory, db, store } = fixture();
  try {
    db.prepare("INSERT INTO bans_db.banned_accounts VALUES (42, 10, 10, NULL, 'banned', NULL, 1)").run();
    db.prepare("INSERT INTO bans_db.ban_confirmations (aid, confirmed_at, source, raw_status) VALUES (42, 10, NULL, 'banned')").run();
    const row = store.forAids([42])[0];
    assert.equal(row.banSource, "legacy_unknown");
    assert.equal(row.canRestoreManualBan, false);
    assert.throws(() => store.restoreManualBan({ aid: 42 }), ModerationConflictError);
    assert.throws(() => store.confirmManualBan({ aid: 42, reason: "No override" }), ModerationConflictError);
    assert.ok(db.prepare("SELECT 1 FROM bans_db.banned_accounts WHERE aid = 42").get());
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("ban store exposes legacy NULL provenance as unknown", async () => {
  const db = new DatabaseSync(":memory:");
  try {
    const store = createSqliteBanStore(db);
    db.prepare("INSERT INTO banned_accounts VALUES (42, 10, 10, NULL, 'banned', NULL, 1)").run();
    db.prepare(`INSERT INTO ban_confirmations
      (aid, confirmed_at, source, raw_status) VALUES (42, 10, NULL, 'banned')`).run();
    assert.deepEqual(await store.sources(42), ["legacy_unknown"]);
  } finally { db.close(); }
});

test("legacy audit details are redacted during initialization", () => {
  const { directory, db } = fixture();
  try {
    db.prepare(`INSERT INTO admin_audit_log
      (aid, action, previous_status, next_status, detail, created_at)
      VALUES (42, 'review', 'new', 'reviewed', 'legacy private note', 1)`).run();
    createSqliteModerationStore(db);
    assert.equal(db.prepare("SELECT detail FROM admin_audit_log WHERE aid = 42").get().detail, null);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("manual ban rolls all attached databases back when audit fails", () => {
  const { directory, db, store } = fixture();
  try {
    db.exec(`CREATE TRIGGER fail_ban_audit BEFORE INSERT ON admin_audit_log
      WHEN NEW.action = 'ban' BEGIN SELECT RAISE(ABORT, 'audit failed'); END`);
    assert.throws(() => store.confirmManualBan({ aid: 42, reason: "Evidence" }), /audit failed/);
    assert.equal(db.prepare("SELECT 1 FROM bans_db.banned_accounts WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 0);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("manual ban and restore work with the exclusion databases left in WAL", () => {
  // The sync and publication scripts put players.db and progression.db into WAL
  // on every run, and the mode persists in the file header. WAL participants are
  // not covered by SQLite's super-journal, so the ban cannot be one transaction
  // across them — but the mode must be left exactly as the writers set it.
  const { directory, db, store } = fixture({ walExclusions: true });
  try {
    assert.equal(db.prepare("PRAGMA players_db.journal_mode").get().journal_mode, "wal");
    assert.equal(db.prepare("PRAGMA progression_db.journal_mode").get().journal_mode, "wal");
    assert.equal(db.prepare("PRAGMA bans_db.journal_mode").get().journal_mode, "delete");

    store.confirmManualBan({ aid: 42, reason: "Manual evidence", now: 40 });
    assert.ok(db.prepare("SELECT 1 FROM bans_db.banned_accounts WHERE aid = 42").get());
    assert.ok(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get());
    assert.ok(db.prepare("SELECT 1 FROM progression_db.excluded_players WHERE aid = 42").get());
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 1);
    assert.equal(store.forAids([42])[0].canRestoreManualBan, true);

    store.restoreManualBan({ aid: 42, now: 50 });
    assert.equal(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT 1 FROM progression_db.excluded_players WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 0);
    assert.equal(db.prepare("PRAGMA players_db.journal_mode").get().journal_mode, "wal");
    assert.equal(db.prepare("PRAGMA progression_db.journal_mode").get().journal_mode, "wal");
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("a ban killed between its record commit and its exclusions is completed on the next init", () => {
  // confirmManualBan commits the ban record, the review and the audit entry
  // first, then the tombstones the public queries read. The second commit is not
  // atomic with the first, so a hard kill in between leaves exactly the state
  // reproduced here: the ban is on record with an audit trail, the exclusions
  // are not applied yet.
  const { directory, db, store } = fixture({ walExclusions: true });
  try {
    store.confirmManualBan({ aid: 42, reason: "Manual evidence", now: 40 });
    db.prepare("DELETE FROM players_db.excluded_players WHERE aid = 42").run();
    db.prepare("DELETE FROM progression_db.excluded_players WHERE aid = 42").run();
    db.prepare("UPDATE progression_db.player_profiles SET confirmed_banned = 0 WHERE aid = 42").run();

    assert.ok(db.prepare("SELECT 1 FROM bans_db.banned_accounts WHERE aid = 42").get(), "the record survived");
    assert.deepEqual(db.prepare("SELECT action FROM admin_audit_log ORDER BY id").all().map((row) => row.action), ["ban"]);
    assert.equal(store.forAids([42])[0].canRestoreManualBan, true);
    assert.equal(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get(), undefined);

    createSqliteModerationStore(db);
    assert.ok(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get(), "the exclusion is applied");
    assert.ok(db.prepare("SELECT 1 FROM progression_db.excluded_players WHERE aid = 42").get());
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 1);
    // Derived state only: the repair adds no second ban, review or audit entry.
    assert.equal(db.prepare("SELECT COUNT(*) n FROM bans_db.ban_confirmations").get().n, 1);
    assert.deepEqual(db.prepare("SELECT action, previous_status, next_status FROM admin_audit_log ORDER BY id").all()
      .map((row) => ({ ...row })), [{ action: "ban", previous_status: "new", next_status: "confirmed" }]);
    // A banned account must never be backfilled as unknown upstream provenance,
    // which would make it unrestorable.
    assert.equal(db.prepare("SELECT 1 FROM progression_db.upstream_ban_confirmations WHERE aid = 42").get(), undefined);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("a restore killed after the record is deleted drops the leftover exclusion", () => {
  // restoreManualBan drops the ban record first, so a hard kill in between leaves
  // the reverse tear: an admin_manual tombstone with no ban. That state used to
  // hide the account from every statistic with nothing left to restore.
  const { directory, db, store } = fixture({ walExclusions: true });
  try {
    store.confirmManualBan({ aid: 42, reason: "Manual evidence", now: 40 });
    db.prepare("DELETE FROM bans_db.banned_accounts WHERE aid = 42").run();
    db.prepare("DELETE FROM bans_db.ban_confirmations WHERE aid = 42").run();

    createSqliteModerationStore(db);
    assert.equal(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT 1 FROM progression_db.excluded_players WHERE aid = 42").get(), undefined);
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 0);
    assert.equal(store.forAids([42])[0].sources.confirmedBan, false);
    assert.equal(store.forAids([42])[0].canRestoreManualBan, false);
    // The admin_manual tombstone is the only thing removed, and only with no ban
    // record left anywhere to justify it.
    store.confirmManualBan({ aid: 42, reason: "Manual evidence", now: 60 });
    db.prepare("UPDATE progression_db.player_profiles SET confirmed_banned = 0 WHERE aid = 42").run();
    createSqliteModerationStore(db);
    assert.ok(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get());
    assert.equal(db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid = 42").get().confirmed_banned, 1);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("an upstream ban keeps the exclusion the reconciliation would otherwise call orphaned", () => {
  // The tombstone is derived from the ban record, so a ban whose provenance lives
  // only in progression_db still has to keep the account out of the leaderboards.
  const { directory, db, store } = fixture({ walExclusions: true });
  try {
    db.prepare(`INSERT INTO progression_db.upstream_ban_confirmations
      (aid, mode, cycle_id, source, confirmed_at) VALUES (42, 'seasonal', 's1', 'seasonal_upstream', 10)`).run();
    db.prepare("INSERT INTO progression_db.excluded_players VALUES (42, 'admin_manual', 10)").run();
    db.prepare("INSERT INTO players_db.excluded_players VALUES (42, 'admin_manual', 10)").run();
    createSqliteModerationStore(db);
    assert.ok(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 42").get());
    assert.ok(db.prepare("SELECT 1 FROM progression_db.excluded_players WHERE aid = 42").get());
    assert.equal(store.forAids([42])[0].banSource, "seasonal_upstream");
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("a bans database left in WAL is refused instead of silently losing the audit trail", () => {
  const { directory, db } = fixture();
  try {
    db.exec("DETACH DATABASE bans_db");
    const bans = new DatabaseSync(process.env.BANS_SQLITE_PATH);
    bans.exec("PRAGMA journal_mode = WAL");
    bans.close();
    assert.throws(() => createSqliteModerationStore(db), /bans_db database must use a rollback journal/);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("Seasonal banned profiles retain personal snapshots and their exclusion flag", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createSqliteSeasonalStore(db);
  db.prepare("INSERT INTO excluded_players VALUES (42, 'admin_manual', 1)").run();
  const profile = {
    mode: "seasonal", cycleId: "s1", aid: 42, nickname: "Retained",
    profileUpdatedAt: 100, lastAccessAt: 100, lifetimePvpHours: 500,
    counters: { experience: 1, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1,
      pmcDeaths: 0, pmcKills: 1, killedPmc: 1 },
  };
  const stored = await store.upsertProfile(profile);
  assert.equal(stored.confirmedBanned, true);
  assert.equal((await store.captureSnapshot(profile)).status, "baseline");
  assert.equal((await store.captureSnapshot(profile)).status, "duplicate");
  assert.equal(db.prepare("SELECT nickname FROM player_profiles WHERE aid = 42").get().nickname, "Retained");
  assert.equal(db.prepare("SELECT COUNT(*) n FROM progression_snapshots").get().n, 1);
  assert.equal(db.prepare("SELECT confirmed_banned FROM player_profiles WHERE aid = 42").get().confirmed_banned, 1);
  db.close();
});

test("regular progression materializes personal history while preserving the exclusion flag", () => {
  const db = new DatabaseSync(":memory:");
  createSqliteSeasonalStore(db);
  db.prepare("INSERT INTO excluded_players VALUES (42, 'admin_manual', 1)").run();
  db.prepare(`INSERT INTO progression_snapshots
    (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date,
      nickname, achievements, stats_json)
    VALUES ('regular', 'persistent', 42, 100, 100, 100, '2026-01-01', 'Kept', '[]', ?)`)
    .run(JSON.stringify({ nickname: "Kept", hoursPlayed: 100, experience: 1, pmcRaids: 1,
      scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 1 }));
  materializeRegularProgression(db);
  assert.equal(db.prepare("SELECT confirmed_banned FROM player_profiles WHERE aid = 42").get().confirmed_banned, 1);
  assert.equal(db.prepare("SELECT 1 FROM progression_snapshots WHERE aid = 42").get() != null, true);
  db.close();
});

// confirmBanned spans three attached databases in one transaction, so these
// tests need three real files rather than :memory:.
function banArchiveFixture() {
  const directory = mkdtempSync(join(tmpdir(), "ban-archive-"));
  const bansPath = join(directory, "bans.db");
  const previous = {
    BANS_SQLITE_PATH: process.env.BANS_SQLITE_PATH,
    SQLITE_PATH: process.env.SQLITE_PATH,
    PROGRESSION_SQLITE_PATH: process.env.PROGRESSION_SQLITE_PATH,
  };
  process.env.BANS_SQLITE_PATH = bansPath;
  process.env.SQLITE_PATH = join(directory, "players.db");
  process.env.PROGRESSION_SQLITE_PATH = join(directory, "progression.db");
  const progression = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  // Called for its schema side effect only: createSqliteSeasonalStore takes the
  // database and nothing else, and the returned store is not used here.
  createSqliteSeasonalStore(progression);
  return {
    progression,
    openBans: () => new DatabaseSync(bansPath),
    cleanup() {
      try {
        progression.close();
        rmSync(directory, { recursive: true, force: true });
      } finally {
        for (const [key, value] of Object.entries(previous)) {
          if (value === undefined) delete process.env[key];
          else process.env[key] = value;
        }
      }
    },
  };
}

test("ban archive fixture restores the actual database environment keys", () => {
  const keys = ["BANS_SQLITE_PATH", "SQLITE_PATH", "PROGRESSION_SQLITE_PATH"];
  const before = keys.map(key => process.env[key]);
  const fixture = banArchiveFixture();
  try {
    assert.ok(keys.every((key, index) => process.env[key] !== before[index]));
  } finally { fixture.cleanup(); }
  assert.deepEqual(keys.map(key => process.env[key]), before);
});

// Every column the upstream payload omits stays NULL, exactly as the store
// writes the rows.
function insertProgressionRow(db, { mode, cycleId, aid, at, nickname }) {
  db.prepare(`INSERT INTO progression_snapshots
    (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, series_id, nickname, side)
    VALUES (?, ?, ?, ?, ?, ?, '2026-01-01', 1, ?, 'Usec')`)
    .run(mode, cycleId, aid, at, at, at, nickname);
}

function insertProgressionProfile(db, mode, cycleId, aid, at) {
  db.prepare(`INSERT INTO player_profiles
    (mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, lifetime_pvp_hours,
      experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
      first_seen_at, last_seen_at)
    VALUES (?, ?, ?, 'Player', ?, ?, 100, 100, 5, 0, 3, 2, 2, 1, ?, ?)`).run(mode, cycleId, aid, at, at, at, at);
}

// A complete confirmation. Every value the archive binds is present, so a
// rejected ban can only come from the archive step or from a field a test
// deliberately drops.
function confirmationInput(aid, at, nickname) {
  return { aid, upstreamUpdatedAt: at, capturedAt: at,
    stats: { nickname, side: "Usec", prestige: null, level: null, experience: 100,
      hoursPlayed: null, totalRaids: null, pmcRaids: 5, scavRaids: 0, survivedRaids: null,
      deaths: null, pmcDeaths: 0, totalKills: null, killedPmc: 0, runThrough: null,
      longestWinStreak: null, achievementsCount: null },
    achievementIds: [] };
}

test("ban confirmation archives and retains the full progression history", async () => {
  // progression_snapshots keeps prestige/level/hours/total_raids/... nullable
  // while banned_snapshots declares them NOT NULL. With INSERT OR IGNORE the
  // violation was swallowed, so the archive stayed empty and the source rows
  // were deleted anyway.
  const { progression, openBans, cleanup } = banArchiveFixture();
  insertProgressionRow(progression, { mode: "seasonal", cycleId: "s1", aid: 42, at: 1_000, nickname: "Old" });
  insertProgressionRow(progression, { mode: "seasonal", cycleId: "s1", aid: 42, at: 1_500, nickname: "Old" });
  assert.equal(
    progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 42").get().n, 2);

  try {
    const db = openBans();
    try {
      const store = createSqliteBanStore(db);
      await store.confirmBanned(confirmationInput(42, 2_000, "New"), { source: "upstream", confirmedAt: 5_000 });

      // Both historical rows plus the confirmation are preserved.
      const archived = db.prepare(
        "SELECT upstream_updated_at, nickname FROM banned_snapshots WHERE aid = 42 ORDER BY upstream_updated_at",
      ).all().map((row) => ({ ...row }));
      assert.deepEqual(archived, [
        { upstream_updated_at: 1_000, nickname: "Old" },
        { upstream_updated_at: 1_500, nickname: "Old" },
        { upstream_updated_at: 2_000, nickname: "New" },
      ]);
      // The NULL source columns were normalised, not dropped.
      assert.deepEqual({ ...db.prepare(
        "SELECT total_raids, prestige, achievements FROM banned_snapshots WHERE aid = 42 AND upstream_updated_at = 1000",
      ).get() }, { total_raids: 0, prestige: 0, achievements: "[]" });
    } finally { db.close(); }

    // Personal history remains available independently of the archive.
    assert.equal(
      progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 42").get().n, 2);
  } finally { cleanup(); }
});

test("ban confirmation rolls back when a stat the payload never reported is missing", async () => {
  // Normalising NULL must not extend to a missing field. `undefined` fails the
  // bind, and the ban has to roll back rather than commit a snapshot padded
  // with zeroes the upstream payload never reported. History is present here so
  // the rollback has to undo the archive insert and leave the source alone.
  const { progression, openBans, cleanup } = banArchiveFixture();
  insertProgressionRow(progression, { mode: "seasonal", cycleId: "s1", aid: 43, at: 2_500, nickname: "Old" });
  const db = openBans();
  try {
    const store = createSqliteBanStore(db);
    await assert.rejects(store.confirmBanned({ aid: 43, upstreamUpdatedAt: 3_000, capturedAt: 3_000,
      stats: { nickname: "Partial", side: "Usec", experience: 1 },
      achievementIds: [] }, { source: "upstream", confirmedAt: 6_000 }));
    // The archive insert ran before the failing bind, so the rollback has to
    // undo it, and the source delete below it never survives either.
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM banned_snapshots WHERE aid = 43").get().n, 0);
    assert.equal(db.prepare("SELECT 1 FROM banned_accounts WHERE aid = 43").get(), undefined);
    assert.equal(
      progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 43").get().n, 1);
  } finally { db.close(); cleanup(); }
});

test("ban confirmation refuses to delete history the archive key cannot hold", async () => {
  // The source is UNIQUE(mode, cycle_id, aid, profile_updated_at) and the
  // archive is UNIQUE(aid, upstream_updated_at), so the regular and pve reads of
  // one profile.updated collide on the copy and INSERT OR IGNORE keeps only the
  // first. Deleting the source then loses the pve row for good.
  const { progression, openBans, cleanup } = banArchiveFixture();
  insertProgressionRow(progression, { mode: "regular", cycleId: "persistent", aid: 44, at: 1_000, nickname: "Old" });
  insertProgressionRow(progression, { mode: "pve", cycleId: "persistent", aid: 44, at: 1_000, nickname: "Old" });
  insertProgressionRow(progression, { mode: "seasonal", cycleId: "s1", aid: 44, at: 2_000, nickname: "Old" });
  const db = openBans();
  try {
    const store = createSqliteBanStore(db);
    await assert.rejects(
      store.confirmBanned(confirmationInput(44, 3_000, "New"), { source: "upstream", confirmedAt: 7_000 }),
      /archive incomplete for aid 44: 2 of 3 rows archived/);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM banned_snapshots WHERE aid = 44").get().n, 0);
    assert.equal(db.prepare("SELECT 1 FROM banned_accounts WHERE aid = 44").get(), undefined);
    assert.equal(
      progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 44").get().n, 3);
  } finally { db.close(); cleanup(); }
});

test("ban confirmation keeps the archive when the WAL exclusion phase fails", async () => {
  // confirmBanned commits the confirmation and the whole archive in bans.db
  // first, then the exclusions and row deletions in the two WAL databases. A
  // kill or a failure between them must leave the archive and the ban record
  // standing and the source rows untouched, never the reverse.
  const { progression, openBans, cleanup } = banArchiveFixture();
  insertProgressionRow(progression, { mode: "seasonal", cycleId: "s1", aid: 46, at: 1_000, nickname: "Old" });
  progression.exec("PRAGMA journal_mode = WAL");
  insertProgressionProfile(progression, "seasonal", "s1", 46, 1000);
  progression.exec(`CREATE TRIGGER fail_exclusions BEFORE UPDATE ON player_profiles
    BEGIN SELECT RAISE(ABORT, 'exclusion phase failed'); END`);
  const db = openBans();
  try {
    const store = createSqliteBanStore(db);
    await assert.rejects(
      store.confirmBanned(confirmationInput(46, 2_000, "New"), { source: "upstream", confirmedAt: 9_000 }),
      /exclusion phase failed/);
    assert.ok(db.prepare("SELECT 1 FROM banned_accounts WHERE aid = 46").get());
    assert.ok(db.prepare("SELECT 1 FROM banned_snapshots WHERE aid = 46 AND upstream_updated_at = 1000").get());
    assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 46").get().n, 1);
    assert.equal(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 46").get(), undefined);

    // The next upstream confirmation of the same banned profile finishes the exclusions.
    progression.exec("DROP TRIGGER fail_exclusions");
    await store.confirmBanned(confirmationInput(46, 2_000, "New"), { source: "upstream", confirmedAt: 10_000 });
    assert.ok(db.prepare("SELECT 1 FROM players_db.excluded_players WHERE aid = 46").get());
    assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 46").get().n, 1);
  } finally { db.close(); cleanup(); }
});

test("ban confirmation rolls back instead of archiving an empty achievement list", async () => {
  // An archived "[]" is indistinguishable from a player with no achievements,
  // so a missing list has to fail the bind like every other missing value.
  const { progression, openBans, cleanup } = banArchiveFixture();
  insertProgressionRow(progression, { mode: "seasonal", cycleId: "s1", aid: 45, at: 1_000, nickname: "Old" });
  const input = confirmationInput(45, 2_000, "New");
  delete input.achievementIds;
  const db = openBans();
  try {
    const store = createSqliteBanStore(db);
    await assert.rejects(
      store.confirmBanned(input, { source: "upstream", confirmedAt: 8_000 }));
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM banned_snapshots WHERE aid = 45").get().n, 0);
    assert.equal(db.prepare("SELECT 1 FROM banned_accounts WHERE aid = 45").get(), undefined);
    assert.equal(
      progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 45").get().n, 1);
  } finally { db.close(); cleanup(); }
});
for (const action of ['restore', 'confirm']) {
  test(`manual ${action} checks upstream authority after acquiring the transaction lock`, () => {
    const { directory, db, store } = fixture({ walExclusions: true });
    const writer = new DatabaseSync(process.env.BANS_SQLITE_PATH);
    try {
      store.confirmManualBan({ aid: 42, reason: 'Evidence', now: 40 });
      const exec = db.exec.bind(db);
      let injected = false;
      let begins = 0;
      db.exec = sql => {
        if (sql === 'BEGIN IMMEDIATE' && ++begins === 2) {
          injected = true;
          writer.exec("BEGIN IMMEDIATE; UPDATE banned_accounts SET source='upstream' WHERE aid=42; INSERT INTO ban_confirmations(aid,confirmed_at,source) VALUES(42,45,'upstream'); COMMIT");
        }
        return exec(sql);
      };
      assert.throws(() => action === 'restore'
        ? store.restoreManualBan({ aid: 42, now: 50 })
        : store.confirmManualBan({ aid: 42, reason: 'Again', now: 50 }), ModerationConflictError);
      assert.ok(injected);
      assert.equal(writer.prepare('SELECT source FROM banned_accounts WHERE aid=42').get().source, 'upstream');
      assert.ok(db.prepare('SELECT 1 FROM players_db.excluded_players WHERE aid=42').get());
      assert.deepEqual(db.prepare('SELECT action FROM admin_audit_log ORDER BY id').all().map(row => row.action), ['ban']);
    } finally { writer.close(); db.close(); rmSync(directory, { recursive: true, force: true }); }
  });
}

test('restore preserves an upstream ban added between authority and exclusion commits', () => {
  const { directory, db, store } = fixture({ walExclusions: true });
  const writer = new DatabaseSync(process.env.BANS_SQLITE_PATH);
  try {
    store.confirmManualBan({ aid: 42, reason: 'Evidence', now: 40 });
    const exec = db.exec.bind(db);
    let authorityCommitted = false;
    let injected = false;
    db.exec = sql => {
      if (sql === 'BEGIN IMMEDIATE' && authorityCommitted && !injected) {
        injected = true;
        writer.exec("INSERT INTO banned_accounts VALUES(42,45,45,'upstream',NULL,NULL,0); INSERT INTO ban_confirmations(aid,confirmed_at,source) VALUES(42,45,'upstream')");
      }
      const result = exec(sql);
      if (sql === 'COMMIT' && db.prepare("SELECT 1 FROM admin_audit_log WHERE action='restore'").get()) authorityCommitted = true;
      return result;
    };
    store.restoreManualBan({ aid: 42, now: 50 });
    assert.ok(injected);
    assert.ok(db.prepare('SELECT 1 FROM players_db.excluded_players WHERE aid=42').get());
    assert.ok(db.prepare('SELECT 1 FROM progression_db.excluded_players WHERE aid=42').get());
    assert.equal(db.prepare('SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid=42').get().confirmed_banned, 1);
    assert.equal(store.forAids([42])[0].canRestoreManualBan, false);
  } finally { writer.close(); db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test('ban confirmation retains a concurrent capture from a second WAL writer', async () => {
  const { progression, openBans, cleanup } = banArchiveFixture();
  progression.exec('PRAGMA journal_mode=WAL');
  insertProgressionRow(progression, { mode: 'regular', cycleId: 'persistent', aid: 42, at: 1000, nickname: 'Old' });
  const writer = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  const db = openBans();
  try {
    const store = createSqliteBanStore(db);
    const exec = db.exec.bind(db);
    let begins = 0;
    db.exec = sql => {
      if (sql === 'BEGIN IMMEDIATE' && ++begins === 2) {
        insertProgressionRow(writer, { mode: 'pve', cycleId: 'persistent', aid: 42, at: 2500, nickname: 'Concurrent' });
      }
      return exec(sql);
    };
    await store.confirmBanned(confirmationInput(42, 2000, 'Banned'), { source: 'upstream', confirmedAt: 3000 });
    assert.equal(begins, 2);
    assert.equal(writer.prepare('SELECT nickname FROM progression_snapshots WHERE aid=42 AND upstream_updated_at=2500').get()?.nickname, 'Concurrent');
    assert.equal(writer.prepare('SELECT COUNT(*) n FROM progression_snapshots WHERE aid=42').get().n, 2);
    assert.ok(db.prepare('SELECT 1 FROM banned_snapshots WHERE aid=42 AND upstream_updated_at=1000').get());
    assert.ok(db.prepare('SELECT 1 FROM players_db.excluded_players WHERE aid=42').get());
  } finally { writer.close(); db.close(); cleanup(); }
});
import { refreshSqliteProgressionAggregates } from '../lib/seasonal/daily-aggregates.ts';

test('retained banned history stays out of public progression populations in every mode', async () => {
  const { progression, openBans, cleanup } = banArchiveFixture();
  const db = openBans();
  try {
    const modes = [['regular', 'persistent'], ['pve', 'persistent'], ['seasonal', 's1']];
    let at = 1000;
    for (const [mode, cycleId] of modes) {
      for (const aid of [42, 43]) {
        insertProgressionProfile(progression, mode, cycleId, aid, at);
        insertProgressionRow(progression, { mode, cycleId, aid, at, nickname: 'Player' });
        progression.prepare('UPDATE progression_snapshots SET experience=100, pmc_raids=5 WHERE mode=? AND cycle_id=? AND aid=?').run(mode, cycleId, aid);
        at += 1000;
      }
      refreshSqliteProgressionAggregates(progression, mode, cycleId);
      assert.equal(progression.prepare("SELECT n FROM daily_aggregates WHERE mode=? AND cycle_id=? AND kind='cumulative' LIMIT 1").get(mode, cycleId)?.n, 2);
    }
    const before = progression.prepare('SELECT COUNT(*) n FROM progression_snapshots WHERE aid=42').get().n;
    await createSqliteBanStore(db).confirmBanned(confirmationInput(42, at, 'Banned'), { source: 'upstream' });
    assert.equal(progression.prepare('SELECT COUNT(*) n FROM progression_snapshots WHERE aid=42').get().n, before);
    assert.ok(progression.prepare('SELECT 1 FROM excluded_players WHERE aid=42').get());
    for (const [mode, cycleId] of modes) {
      assert.equal(progression.prepare('SELECT confirmed_banned FROM player_profiles WHERE mode=? AND cycle_id=? AND aid=42').get(mode, cycleId).confirmed_banned, 1);
      refreshSqliteProgressionAggregates(progression, mode, cycleId);
      assert.equal(progression.prepare("SELECT n FROM daily_aggregates WHERE mode=? AND cycle_id=? AND kind='cumulative' LIMIT 1").get(mode, cycleId)?.n, 1);
    }
  } finally { db.close(); cleanup(); }
});

test('startup reconciles known manual provenance before legacy backfill', () => {
  const { directory, db, store } = fixture({ walExclusions: true });
  try {
    store.confirmManualBan({ aid: 42, reason: 'Evidence', now: 40 });
    // Existing inconsistent derived state still has explicit manual authority.
    db.exec('DELETE FROM progression_db.excluded_players WHERE aid=42');
    createSqliteModerationStore(db);
    assert.ok(db.prepare('SELECT 1 FROM progression_db.excluded_players WHERE aid=42').get());
    assert.equal(db.prepare('SELECT 1 FROM progression_db.upstream_ban_confirmations WHERE aid=42').get(), undefined);
    assert.equal(store.forAids([42])[0].canRestoreManualBan, true);
    store.restoreManualBan({ aid: 42, now: 50 });
    assert.equal(db.prepare('SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid=42').get().confirmed_banned, 0);
  } finally { db.close(); rmSync(directory, { recursive: true, force: true }); }
});

test("Axum admin review preserves the existing moderation and audit contract without touching bans", async (t) => {
  const { SignJWT } = await import("jose");
  const { existsSync } = await import("node:fs");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const f=fixture({walExclusions:true});
  const auth="synthetic test-only review session secret";
  const common={ADMIN_ANALYTICS_SQLITE_PATH:join(f.directory,"admin.db"),
    AUTH_SECRET:auth,NODE_ENV:"production",ADMIN_GOOGLE_SUB:"review-admin",
    PUBLIC_BASE_URL:"https://tarkovstats.online",PATH:""};
  const apps=[];
  t.after(async()=>{
    for(const app of apps) await app.stop();
    f.db.close();
    try {rmSync(f.directory,{recursive:true,force:true});} catch { /* SQLite can keep handles in Windows. */ }
  });
  const sign=(sub:string,expires:string="1h")=>new SignJWT({name:"Same Display Name",email:"same@example.test"})
    .setProtectedHeader({alg:"HS256"}).setSubject(sub).setExpirationTime(expires)
    .sign(new TextEncoder().encode(auth));
  const [admin,viewer,expired]=await Promise.all([sign("review-admin"),sign("axis-editor"),sign("review-admin","1 second ago")]);
  async function start(extra={}) {
    const app=await startRustBackend({...common,...extra});
    apps.push(app);
    return app;
  }
  const live=await start();
  async function patch(body:unknown,token=admin,headers={},app=live) {
    const result=await fetch(app.base+"/api/admin/reviews",{method:"PATCH",headers:{
      "content-type":"application/json","origin":"https://tarkovstats.online",cookie:token?"session="+token:"",...headers},
      body:typeof body==="string"?body:JSON.stringify(body),signal:AbortSignal.timeout(4000)});
    for (const [header,value] of [["cache-control","no-store"],["x-robots-tag","noindex"],["referrer-policy","no-referrer"]]) {
      assert.equal(result.headers.get(header),value);
    }
    return [result.status,await result.json()];
  }
  const seed={aid:42,mode:"regular",cycleId:"persistent",score:69,tier:"high",factors:[{type:"synthetic"}],
    evaluatedAt:100,profileUpdatedAt:50,scoreVersion:4,sampleN:59,confidence:0.91,availability:"partial",profileParserVersion:2};
  f.store.saveRisk(seed);
  f.store.saveRisk({...seed,mode:"arena",score:99,tier:"severe",evaluatedAt:102});
  f.store.saveRisk({...seed,mode:"seasonal",cycleId:"s1",evaluatedAt:101});
  f.store.confirmManualBan({aid:42,reason:"fixture only",now:10});
  const body={aid:"0x2a",status:"false_positive",note:" \u00a0 Игрок проверен \ufeff "};
  assert.deepEqual(await patch(body,""),[401,{error:"Unauthorized"}]);
  assert.deepEqual(await patch(body,expired),[401,{error:"Unauthorized"}]);
  assert.deepEqual(await patch(body,viewer),[403,{error:"Forbidden"}]);
  assert.deepEqual(await patch(body,admin,{"content-type":"text/plain"}),[415,{error:"Content-Type must be application/json"}]);
  assert.deepEqual(await patch(body,admin,{origin:"https://outside.invalid","x-forwarded-host":"outside.invalid","x-forwarded-proto":"https"}),[403,{error:"Invalid origin"}]);
  for(const payload of ["{",null,{...body,aid:-1},{...body,aid:Number.MAX_SAFE_INTEGER+1},{...body,status:"confirmed"},{...body,note:3}]) {
    assert.deepEqual(await patch(payload),[400,{error:"Invalid review"}]);
  }
  assert.deepEqual(await patch({...body,note:"💙".repeat(1001)}),[400,{error:"text is too long"}]);
  function external() {
    return ["bans_db.banned_accounts","bans_db.ban_confirmations","progression_db.player_profiles",
      "progression_db.excluded_players","players_db.excluded_players","reports_db.suspect_reports"].map(table=>
      f.db.prepare("SELECT * FROM "+table+" ORDER BY rowid").all());
  }
  let before=external();
  const [status,data]=await patch(body);
  assert.equal(status,200,JSON.stringify(data));
  assert.deepEqual(data,{ok:true,moderation:f.store.forAids([42])[0]});
  assert.equal(data.moderation.risk.mode,"seasonal");
  assert.equal(data.moderation.review.note,"Игрок проверен");
  assert.equal(data.moderation.canRestoreManualBan,true);
  assert.equal(data.moderation.sources.communityReports,1);
  assert.deepEqual(external(),before);
  f.db.exec("INSERT INTO progression_db.upstream_ban_confirmations VALUES(42,'seasonal','s1','source_fixture',15)");
  before=external();
  const [second,revised]=await patch({aid:42,status:"reviewed",note:" \t "});
  assert.equal(second,200,JSON.stringify(revised));
  assert.deepEqual(revised,{ok:true,moderation:f.store.forAids([42])[0]});
  assert.equal(revised.moderation.canRestoreManualBan,false);
  assert.equal(revised.moderation.review.note,null);
  assert.deepEqual(external(),before);
  assert.deepEqual(f.db.prepare("SELECT previous_status,next_status,detail FROM admin_audit_log WHERE action='review' ORDER BY id")
    .all().map(row=>({...row})),[
      {previous_status:"confirmed",next_status:"false_positive",detail:null},
      {previous_status:"false_positive",next_status:"reviewed",detail:null},
    ]);
  f.db.exec("CREATE TRIGGER broken_review BEFORE INSERT ON admin_audit_log WHEN new.action='review' "+
    "BEGIN SELECT RAISE(ABORT,'fixture interrupted audit'); END");
  assert.deepEqual(await patch(body),[503,{error:"Review failed"}]);
  assert.deepEqual(f.store.forAids([42])[0],revised.moderation);
  f.db.exec("DROP TRIGGER broken_review");
  const parallel=await Promise.all([patch(body),patch({...body,status:"reviewed",note:"second"})]);
  assert.deepEqual(parallel.map(item=>item[0]),[200,200]);
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM admin_audit_log WHERE action='review'").get().n,4);
  const empty=join(f.directory,"never-opened.db");
  const missing={BANS_SQLITE_PATH:join(f.directory,"absent-ban"),PROGRESSION_SQLITE_PATH:join(f.directory,"absent-progression"),
    REPORTS_SQLITE_PATH:join(f.directory,"absent-reports"),ADMIN_ANALYTICS_SQLITE_PATH:empty};
  const cold=await start(missing);
  assert.deepEqual(await patch({aid:42,status:"reviewed"},viewer,{},cold),[403,{error:"Forbidden"}]);
  assert.equal(existsSync(empty),false);
  const [native,newReview]=await patch({aid:42,status:"reviewed"},admin,{},cold);
  assert.equal(native,200,JSON.stringify(newReview));
  assert.equal(newReview.moderation.risk,null);
  assert.deepEqual(newReview.moderation.sources,{automaticRisk:false,communityReports:0,confirmedBan:false});
  assert.equal(Object.values(missing).slice(0,3).some(existsSync),false);
});

test("Rust native manual ban and restore keep the authority audit atomic and WAL projections separate", async(t)=>{
  const { SignJWT }=await import("jose");
  const { startRustBackend,waitForCondition }=await import("./fixtures/rust-seasonal-http.mjs");
  const f=fixture({walExclusions:true});
  const secret="synthetic test-only manual ban signer";
  const env={AUTH_SECRET:secret,NODE_ENV:"production",ADMIN_GOOGLE_SUB:"ban-admin",PATH:"",
    PUBLIC_BASE_URL:"https://tarkovstats.online",ADMIN_ANALYTICS_SQLITE_PATH:join(f.directory,"admin.db"),
    RUST_ADMIN_BANS_API_ENABLED:"true"};
  const apps=[];
  t.after(async()=>{
    for(const app of apps) await app.stop();
    f.db.close();
    try {rmSync(f.directory,{force:true,recursive:true});}catch{/* Keep Windows SQLite fixtures isolated. */}
  });
  const sign=(sub)=>new SignJWT({name:"Same",email:"same@example.test"}).setSubject(sub).setProtectedHeader({alg:"HS256"})
    .setExpirationTime("1h").sign(new TextEncoder().encode(secret));
  const [admin,viewer]=await Promise.all([sign("ban-admin"),sign("viewer")]);
  async function start(extra={}){const app=await startRustBackend({...env,...extra});apps.push(app);return app;}
  const live=await start();
  async function post(app,mode,body,token=admin,headers={}){
    const res=await fetch(app.base+"/api/admin/bans"+mode,{method:"POST",
      headers:{cookie:token?"session="+token:"","content-type":"application/json",origin:"https://tarkovstats.online",...headers},
      body:typeof body==="string"?body:JSON.stringify(body),signal:AbortSignal.timeout(4000)});
    for(const [key,value] of [["cache-control","no-store"],["x-robots-tag","noindex"],["referrer-policy","no-referrer"]]){
      assert.equal(res.headers.get(key),value);
    }
    return [res.status,await res.json()];
  }
  const ban={aid:42,confirmAid:42,reason:"  Fixture rule \u00a0 "};
  assert.deepEqual(await post(live,"",ban,""),[401,{error:"Unauthorized"}]);
  assert.deepEqual(await post(live,"",ban,viewer),[403,{error:"Forbidden"}]);
  assert.deepEqual(await post(live,"",ban,admin,{origin:"https://wrong.invalid","x-forwarded-host":"wrong.invalid"}),[403,{error:"Invalid origin"}]);
  for(const payload of ["{",{...ban,confirmAid:43},{...ban,aid:"42"},{...ban,reason:" "}]){
    assert.deepEqual(await post(live,"",payload),[400,{error:"Invalid ban confirmation"}]);
  }
  assert.deepEqual(await post(live,"",{...ban,reason:"🙂".repeat(251)}),[400,{error:"text is too long"}]);
  const restore={aid:42,confirmAid:42};
  assert.deepEqual(await post(live,"/restore",restore),[404,{error:"ban not found"}]);
  f.store.setReview({aid:42,status:"reviewed",note:"retain private note",now:10});
  const mirrors=()=>[
    f.db.prepare("SELECT reason FROM players_db.excluded_players WHERE aid=42").get()?.reason??null,
    f.db.prepare("SELECT reason FROM progression_db.excluded_players WHERE aid=42").get()?.reason??null,
    f.db.prepare("SELECT confirmed_banned FROM progression_db.player_profiles WHERE aid=42").get().confirmed_banned,
  ];
  const authority=()=>f.db.prepare("SELECT source,reason FROM bans_db.banned_accounts WHERE aid=42").get();
  f.db.exec("CREATE TRIGGER broken_authority BEFORE INSERT ON admin_audit_log WHEN new.action='ban' "+
    "BEGIN SELECT RAISE(ABORT,'fixture interrupted authority audit'); END");
  assert.deepEqual(await post(live,"",ban),[503,{error:"Ban failed"}]);
  assert.equal(authority(),undefined);
  assert.deepEqual(mirrors(),[null,null,0]);
  assert.equal(f.store.forAids([42])[0].review.note,"retain private note");
  f.db.exec("DROP TRIGGER broken_authority");
  // Exercise the harder failure: authority commits but a separate WAL
  // projection cannot finish. No foreground attempt can tear the audit.
  f.db.exec("CREATE TRIGGER progression_db.block_project BEFORE INSERT ON excluded_players "+
    "BEGIN SELECT RAISE(ABORT,'fixture disrupted derived write'); END");
  assert.deepEqual(await post(live,"",ban),[503,{error:"Ban failed"}]);
  assert.deepEqual({...authority()},{source:"admin_manual",reason:"Fixture rule"});
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM admin_audit_log WHERE action='ban'").get().n,1);
  assert.deepEqual(mirrors(),[null,null,0]);
  f.db.exec("DROP TRIGGER progression_db.block_project");
  await live.stop();
  // A visible WAL projection doesn't mean startup repair has released all its
  // locks on the rollback-journal authority. Match the production reader's wait.
  f.db.exec("PRAGMA busy_timeout = 250");
  const recovered=await start();
  await waitForCondition(()=>mirrors()[2]===1,"startup repaired an interrupted derived projection");
  assert.deepEqual(mirrors(),["admin_manual","admin_manual",1]);
  assert.equal(f.store.forAids([42])[0].review.note,"retain private note");
  f.db.exec("INSERT INTO progression_db.upstream_ban_confirmations VALUES(42,'seasonal','s1','verified elsewhere',2)");
  assert.deepEqual(await post(recovered,"/restore",restore),[409,{error:"upstream bans cannot be restored by an administrator"}]);
  assert.deepEqual(await post(recovered,"",ban),[409,{error:"account has an upstream ban confirmation"}]);
  assert.deepEqual(mirrors(),["admin_manual","admin_manual",1]);
  f.db.exec("DELETE FROM progression_db.upstream_ban_confirmations WHERE aid=42");
  const [restored,dto]=await post(recovered,"/restore",restore);
  assert.equal(restored,200,JSON.stringify(dto));
  assert.deepEqual(dto,{ok:true,moderation:f.store.forAids([42])[0]});
  assert.equal(authority(),undefined);
  assert.deepEqual(mirrors(),[null,null,0]);
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM bans_db.ban_confirmations WHERE aid=42").get().n,0);
  assert.equal(f.db.prepare("PRAGMA players_db.journal_mode").get().journal_mode,"wal");
  assert.equal(f.db.prepare("PRAGMA progression_db.journal_mode").get().journal_mode,"wal");
  assert.equal(f.db.prepare("PRAGMA main.journal_mode").get().journal_mode,"delete");
  assert.equal(f.db.prepare("PRAGMA bans_db.journal_mode").get().journal_mode,"delete");
  assert.equal(f.db.prepare("SELECT nickname FROM players_db.players WHERE aid=42").get().nickname,"Kept");
  const disabled=await start({RUST_ADMIN_BANS_API_ENABLED:"false"});
  assert.equal((await fetch(disabled.base+"/api/admin/bans",{method:"POST"})).status,404);
  assert.equal((await fetch(recovered.base+"/api/admin/bans",{method:"OPTIONS"})).headers.get("allow"),"OPTIONS, POST");
  f.db.exec("PRAGMA bans_db.journal_mode=WAL");
  assert.deepEqual(await post(recovered,"",ban),[503,{error:"Ban failed"}]);
  assert.equal(f.db.prepare("PRAGMA bans_db.journal_mode").get().journal_mode,"wal");
  assert.equal(authority(),undefined);
});

test("native review authorization and audit rollback are independent of the optional manual ban routes", async t => {
  const root = mkdtempSync(join(tmpdir(), "native-admin-review-"));
  const adminDb = join(root, "admin.db");
  const secret = randomBytes(32).toString("base64url");
  const origin = "https://example.invalid";
  const actor = "fixture-owner";
  const backends = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(backends.map(backend => backend.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { removeClosedFixture(t, root); }
  });
  const env = {
    NODE_ENV: "test", PUBLIC_BASE_URL: origin, AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: actor,
    ADMIN_ANALYTICS_SQLITE_PATH: adminDb, SQLITE_PATH: join(root, "players.db"),
    BANS_SQLITE_PATH: join(root, "bans.db"), PROGRESSION_SQLITE_PATH: join(root, "progression.db"),
    REPORTS_SQLITE_PATH: join(root, "reports.db"), AVERAGE_PUBLICATION_SQLITE_PATH: join(root, "averages.db"),
    LEADERBOARD_SQLITE_PATH: join(root, "ranks.db"), SYSTEM_METRICS_SQLITE_PATH: join(root, "metrics.db"),
    ACHIEVEMENT_TEMPO_SQLITE_PATH: join(root, "tempo.db"), SEASONAL_ENABLED: "false", ARENA_UI_UPSTREAM: "web:3000",
  };
  function session(subject) {
    const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");
    const signed = encode({ alg: "HS256" }) + "." +
      encode({ sub: subject, name: "Synthetic fixture", exp: Math.floor(Date.now() / 1000) + 3600 });
    return "session=" + signed + "." + createHmac("sha256", secret).update(signed).digest("base64url");
  }
  const review = "/api/admin/reviews", manual = "/api/admin/bans", aid = 2100;
  const attempt = (base, route, method, subject, requestOrigin = origin, status = "reviewed") =>
    fetch(base + route, {
      method, redirect: "error", signal: AbortSignal.timeout(4000),
      headers: { "content-type": "application/json", origin: requestOrigin,
        ...(subject ? { cookie: session(subject) } : {}) },
      body: JSON.stringify({ aid, status, note: "Synthetic review only" }),
    });
  const backend = await startRustBackend({ ...env, RUST_ADMIN_BANS_API_ENABLED: "false" });
  backends.push(backend);
  for (const [subject, requestOrigin, status] of [[null, origin, 401],
    ["fixture-viewer", origin, 403], [actor, "https://unrelated.invalid", 403]]) {
    const denied = await attempt(backend.base, review, "PATCH", subject, requestOrigin);
    assert.equal(denied.status, status);
    assert.match(denied.headers.get("cache-control"), /no-store/);
    await denied.text();
  }
  assert.equal(existsSync(adminDb), false, "denied writes must not open storage");
  const accepted = await attempt(backend.base, review, "PATCH", actor);
  assert.equal(accepted.status, 200);
  assert.match(accepted.headers.get("cache-control"), /no-store/);
  const initial = await accepted.json();
  assert.equal(initial.moderation.aid, aid);
  assert.equal(initial.moderation.review.note, "Synthetic review only");
  const db = new DatabaseSync(adminDb);
  try {
    const count = db.prepare("SELECT count(*) AS n FROM admin_audit_log WHERE action='review' AND aid=?");
    assert.equal(count.get(aid).n, 1);
    db.exec("CREATE TRIGGER reject_second_audit BEFORE INSERT ON admin_audit_log BEGIN SELECT RAISE(ABORT,'synthetic fixture'); END");
    const failed = await attempt(backend.base, review, "PATCH", actor, origin, "false_positive");
    assert.equal(failed.status, 503);
    await failed.text();
    assert.equal(db.prepare("SELECT status FROM admin_reviews WHERE aid=?").get(aid).status, "reviewed");
    assert.equal(count.get(aid).n, 1);
  } finally { db.close(); }
  const off = await attempt(backend.base, manual, "POST", actor);
  assert.equal(off.status, 404);
  await off.text();
  const withBans = await startRustBackend({ ...env, RUST_ADMIN_BANS_API_ENABLED: "true",
    ADMIN_ANALYTICS_SQLITE_PATH: join(root, "enabled-admin.db") });
  backends.push(withBans);
  const on = await attempt(withBans.base, manual, "POST", null);
  assert.equal(on.status, 401);
  await on.text();
});
