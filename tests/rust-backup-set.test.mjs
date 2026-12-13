import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdirSync, mkdtempSync, lstatSync, readFileSync, readdirSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { gunzipSync, gzipSync } from "node:zlib";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const names = ["players", "bans", "progression", "community-reports", "admin-analytics"];
const exec = promisify(execFile);
const run = (binary, source, output, reserve="0") =>
  exec(binary, ["archive-sqlite-backup-set", source, output, reserve], {
    env: { PATH: "" }, encoding: "utf8", timeout: 15_000,
  }).then(({ stdout }) => JSON.parse(stdout));

test("Rust atomically publishes five verified WAL backups without Node or clobbering older sets", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async () => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-set-"));
  const source = join(root, "data"), output = join(root, "backups"), restore = join(root, "restore");
  for (const dir of [source, output, restore]) mkdirSync(dir);
  const files = [];
  try {
    for (const name of names) {
      const db = new DatabaseSync(join(source, name + ".db"));
      files.push(db);
      db.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE fixture (value TEXT NOT NULL)");
      db.prepare("INSERT INTO fixture VALUES (?)").run(name);
      db.exec("BEGIN; INSERT INTO fixture VALUES ('uncommitted')");
    }
    const previous = join(output, "backup-previous");
    const result = await run(binary, source, previous);
    assert.deepEqual(Object.keys(result.archives).sort(), [...names].sort());
    assert.equal(result.complete, true);
    assert.deepEqual(readdirSync(previous).sort(), [".complete", ...names.map(name => name + ".db.gz")].sort());
    assert.equal(lstatSync(previous).mode & 0o777, 0o700);
    for (const name of names) {
      const archive = join(previous, name + ".db.gz");
      assert.equal(lstatSync(archive).mode & 0o777, 0o600);
      const restored = join(restore, name + ".db");
      writeFileSync(restored, gunzipSync(readFileSync(archive)));
      const db = new DatabaseSync(restored, { readOnly: true });
      try {
        assert.equal(db.prepare("PRAGMA quick_check").get().quick_check, "ok");
        assert.deepEqual(db.prepare("SELECT value FROM fixture").all().map(row => row.value), [name]);
      } finally { db.close(); }
    }
    for (const db of files) db.exec("ROLLBACK");
    const old = readFileSync(join(previous, "players.db.gz"));
    await assert.rejects(run(binary, source, previous), /destination already exists/);
    const bad = join(output, "backup-bad");
    await assert.rejects(run(binary, source, bad, "18446744073709551615"), /insufficient free space/);
    for (const db of files.splice(0)) db.close();
    const last = join(source, "admin-analytics.db"), saved = join(source, "saved");
    renameSync(last, saved);
    symlinkSync(saved, last);
    await assert.rejects(run(binary, source, bad), /regular SQLite file/);
    rmSync(last);
    writeFileSync(last, "not a sqlite database");
    await assert.rejects(run(binary, source, bad), /file is not a database/);
    assert.deepEqual(readdirSync(output), ["backup-previous"], "a failed late database leaves no published or staging set");
    assert.deepEqual(readFileSync(join(previous, "players.db.gz")), old);
    rmSync(last); renameSync(saved, last);
    const concurrent = join(output, "backup-race");
    const attempts = await Promise.allSettled([run(binary, source, concurrent), run(binary, source, concurrent)]);
    assert.equal(attempts.filter(result => result.status === "fulfilled").length, 1);
    assert.deepEqual(readdirSync(output).sort(), ["backup-previous", "backup-race"]);
    assert.ok(lstatSync(join(concurrent, ".complete")).isFile());
  } finally {
    for (const db of files) db.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test("native restore verifies the full set before any scratch directory is visible", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async () => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-restore-"));
  const source = join(root, "backup-fixture"), output = join(root, "scratch"), bad = join(root, "broken");
  const restore = (target, reserve="0") => exec(binary, ["restore-sqlite-backup-set", source, target, reserve],
    { env: { PATH: "" }, encoding: "utf8", timeout: 15_000 }).then(({ stdout }) => JSON.parse(stdout));
  mkdirSync(source);
  try {
    const marker = join(source, ".complete");
    for (const [i, name] of names.entries()) {
      const file = join(root, name + ".fixture");
      const db = new DatabaseSync(file);
      db.exec("CREATE TABLE fixture (value INTEGER NOT NULL)");
      db.prepare("INSERT INTO fixture VALUES (?)").run(i + 1);
      db.close();
      writeFileSync(join(source, name + ".db.gz"), gzipSync(readFileSync(file)));
      rmSync(file);
    }
    await assert.rejects(restore(output), /completion marker/);
    writeFileSync(marker, "");
    const result = await restore(output);
    assert.deepEqual(Object.keys(result.databases).sort(), [...names].sort());
    assert.equal(result.verified, true);
    for (const [i, name] of names.entries()) {
      const db = new DatabaseSync(join(output, name + ".db"), { readOnly: true });
      try {
        assert.equal(db.prepare("SELECT value FROM fixture").get().value, i + 1);
        assert.equal(result.databases[name].verification.quickCheck, "ok");
      } finally { db.close(); }
    }
    assert.equal(lstatSync(output).mode & 0o777, 0o700);
    await assert.rejects(restore(output), /destination already exists/);
    await assert.rejects(restore(bad, "18446744073709551615"), /insufficient free space/);
    const late = join(source, "admin-analytics.db.gz"), original = readFileSync(late);
    writeFileSync(late, original.subarray(0, original.length - 6));
    await assert.rejects(restore(bad), /unexpected end of file|corrupt gzip stream/);
    writeFileSync(late, gzipSync(Buffer.alloc(0)));
    await assert.rejects(restore(bad), /no complete SQLite header/);
    writeFileSync(late, gzipSync(Buffer.alloc(4096, 9)));
    await assert.rejects(restore(bad), /file is not a database/);
    writeFileSync(late, original);
    assert.deepEqual(readdirSync(root).sort(), ["backup-fixture", "scratch"],
      "the source archives and verified scratch remain; no failed output or staging directory survives");
    assert.deepEqual(readFileSync(late), original);
    const concurrent = join(root, "scratch-race");
    const attempts = await Promise.allSettled([restore(concurrent), restore(concurrent)]);
    assert.equal(attempts.filter(result => result.status === "fulfilled").length, 1);
    assert.deepEqual(readdirSync(root).sort(), ["backup-fixture", "scratch", "scratch-race"]);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test("the opt-in v2 set restores all eight databases while incomplete or ambiguous sets stay unpublished", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async () => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-publications-"));
  const source = join(root, "data"), output = join(root, "backup-v2"), scratch = join(root, "scratch");
  const marker = ".complete-v2";
  const all = [...names, "leaderboards", "average-publications", "achievement-tempo"];
  const files = [];
  const call = (bin, ...args) => exec(bin, args, {
    env: { PATH: "" }, encoding: "utf8", timeout: 15_000,
  }).then(({ stdout }) => JSON.parse(stdout));
  const archive = () => call(binary, "archive-sqlite-backup-set", "--with-publications", source, output, "0");
  const restore = target => call(binary, "restore-sqlite-backup-set", output, target, "0");
  mkdirSync(source);
  const seed = name => {
    const db = new DatabaseSync(join(source, name + ".db"));
    files.push(db);
    db.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE fixture (value TEXT NOT NULL)");
    db.prepare("INSERT INTO fixture VALUES (?)").run(name);
  };
  try {
    for (const name of all.slice(0, -1)) seed(name);
    await assert.rejects(archive(), /backup source achievement-tempo/);
    assert.deepEqual(readdirSync(root), ["data"]);
    seed("achievement-tempo");
    files.at(-1).exec("BEGIN; INSERT INTO fixture VALUES ('uncommitted')");
    const archiveReply = await archive();
    assert.deepEqual(Object.keys(archiveReply.archives).sort(), [...all].sort());
    assert.deepEqual(readdirSync(output).sort(), [marker, ...all.map(name => name + ".db.gz")].sort());
    assert.equal(readFileSync(join(output, marker), "utf8"), "tarkovstats-sqlite-backup-v2\n");

    const old = process.env.RUST_OLD_BACKUP_TEST_BIN;
    if (old) await assert.rejects(call(old, "restore-sqlite-backup-set", output, join(root, "old"), "0"));
    const checked = await restore(scratch);
    assert.deepEqual(Object.keys(checked.databases).sort(), [...all].sort());
    for (const name of all) {
      const db = new DatabaseSync(join(scratch, name + ".db"), { readOnly: true });
      try {
        assert.equal(checked.databases[name].verification.quickCheck, "ok");
        assert.deepEqual(db.prepare("SELECT value FROM fixture").all().map(row => row.value), [name]);
      } finally { db.close(); }
    }
    await assert.rejects(restore(scratch), /destination already exists/);
    const invalid = join(root, "bad");
    writeFileSync(join(output, ".complete"), "");
    await assert.rejects(restore(invalid), /ambiguous.*completion markers/);
    rmSync(join(output, ".complete"));
    writeFileSync(join(output, marker), "unrecognized format\n");
    await assert.rejects(restore(invalid), /invalid SQLite backup format/);
    writeFileSync(join(output, marker), "tarkovstats-sqlite-backup-v2\n");
    const last = join(output, "achievement-tempo.db.gz");
    const original = readFileSync(last);
    writeFileSync(last, original.subarray(0, original.length - 6));
    await assert.rejects(restore(invalid), /unexpected end of file|corrupt gzip stream/);
    assert.deepEqual(readdirSync(root).sort(), ["backup-v2", "data", "scratch"]);
    assert.equal(lstatSync(scratch).mode & 0o777, 0o700);
  } finally {
    for (const db of files) db.close();
    try { rmSync(root, { recursive: true, force: true }); } catch { }
  }
});
