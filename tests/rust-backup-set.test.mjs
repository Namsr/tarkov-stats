import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, lstatSync, readFileSync, readdirSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { gunzipSync, gzipSync } from "node:zlib";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const names = ["players", "bans", "progression", "community-reports", "admin-analytics"];
const exec = promisify(execFile);
const run = (binary, source, output, reserve="0") =>
  exec(binary, ["archive-sqlite-backup-set", source, output, reserve], {
    env: { PATH: "" }, encoding: "utf8", timeout: 15_000,
  }).then(({ stdout }) => JSON.parse(stdout));

test("Rust atomically publishes five verified WAL backups without Node or clobbering older sets", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async t => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-set-"));
  t.after(() => removeClosedFixture(t, root));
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
  }
});

test("native restore verifies the full set before any scratch directory is visible", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async t => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-restore-"));
  t.after(() => removeClosedFixture(t, root));
  const source = join(root, "backup-fixture"), output = join(root, "scratch"), bad = join(root, "broken");
  const restore = (target, reserve="0") => exec(binary, ["restore-sqlite-backup-set", source, target, reserve],
    { env: { PATH: "" }, encoding: "utf8", timeout: 15_000 }).then(({ stdout }) => JSON.parse(stdout));
  mkdirSync(source);
  {
    const marker = join(source, ".complete");
    for (const [i, name] of names.entries()) {
      const file = join(root, name + ".fixture");
      const db = new DatabaseSync(file);
      try {
        db.exec("CREATE TABLE fixture (value INTEGER NOT NULL)");
        db.prepare("INSERT INTO fixture VALUES (?)").run(i + 1);
      } finally { db.close(); }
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
    for (const [invalid, diagnostic] of [
      [original.subarray(0, original.length - 6), /unexpected end of file|corrupt gzip stream/],
      [gzipSync(Buffer.alloc(0)), /no complete SQLite header/],
      [gzipSync(Buffer.alloc(4096, 9)), /file is not a database/],
    ]) {
      writeFileSync(late, invalid);
      await assert.rejects(restore(bad), diagnostic);
      assert.deepEqual(readFileSync(late), invalid, "a failed restore must preserve the input bytes");
      assert.deepEqual(readdirSync(root).sort(), ["backup-fixture", "scratch"],
        "the source archives and verified scratch remain; no failed output or staging directory survives");
    }
    writeFileSync(late, original);
    const concurrent = join(root, "scratch-race");
    const attempts = await Promise.allSettled([restore(concurrent), restore(concurrent)]);
    assert.equal(attempts.filter(result => result.status === "fulfilled").length, 1);
    assert.deepEqual(readdirSync(root).sort(), ["backup-fixture", "scratch", "scratch-race"]);
  }
});

test("the opt-in v2 set restores all eight databases while incomplete or ambiguous sets stay unpublished", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async t => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-publications-"));
  t.after(() => removeClosedFixture(t, root));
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
  }
});

test("the v3 cutover inventory preserves system metrics and explicitly present or absent tempo", {
  skip: process.platform !== "linux", timeout: 30_000,
}, async t => {
  const binary = rustBackendBinary();
  const root = mkdtempSync(join(tmpdir(), "rust-backup-cutover-"));
  t.after(() => removeClosedFixture(t, root));
  const source = join(root, "data");
  const core = [...names, "leaderboards", "average-publications"];
  const required = [...core, "system-metrics"];
  const all = [...required, "achievement-tempo"];
  const tempo = join(source, "achievement-tempo.db");
  const marker = ".complete-v3";
  const call = (bin, ...args) => exec(bin, args, {
    env: { PATH: "" }, encoding: "utf8", timeout: 15_000,
  }).then(({ stdout }) => JSON.parse(stdout));
  const archive = name => call(binary, "archive-sqlite-backup-set", "--cutover-inventory", source, join(root, name), "0");
  const restore = (backup, scratch, executable = binary) => call(executable, "restore-sqlite-backup-set", join(root, backup), join(root, scratch), "0");
  const files = [];
  function seed(name) {
    const db = new DatabaseSync(join(source, name + ".db"));
    files.push(db);
    db.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE fixture (value TEXT NOT NULL)");
    db.prepare("INSERT INTO fixture VALUES (?)").run(name);
    return db;
  }
  function verify(scratch, expected) {
    const target = join(root, scratch);
    assert.deepEqual(readdirSync(target).sort(), expected.map(name => name + ".db").sort());
    for (const name of expected) {
      const db = new DatabaseSync(join(target, name + ".db"), { readOnly: true });
      try {
        assert.deepEqual(db.prepare("SELECT value FROM fixture").all().map(row => row.value), [name]);
      } finally { db.close(); }
    }
  }
  mkdirSync(source);
  try {
    for (const name of core) seed(name);
    await assert.rejects(archive("backup-missing-metrics"), /backup source system-metrics/);
    assert.deepEqual(readdirSync(root), ["data"]);
    const metrics = join(source, "system-metrics.db");
    writeFileSync(metrics, "");
    await assert.rejects(archive("backup-empty-metrics"), /system-metrics does not have a complete SQLite header/);
    assert.deepEqual(readdirSync(root), ["data"]);
    rmSync(metrics);
    seed("system-metrics");
    for (const suffix of ["-wal", "-shm", "-journal"]) {
      const sidecar = tempo + suffix;
      writeFileSync(sidecar, "orphan");
      await assert.rejects(archive("backup-orphan"), /orphaned SQLite sidecar/);
      assert.throws(() => lstatSync(join(root, "backup-orphan")), { code: "ENOENT" });
      rmSync(sidecar);
    }
    writeFileSync(tempo, "");
    await assert.rejects(archive("backup-empty-tempo"), /achievement-tempo does not have a complete SQLite header/);
    assert.throws(() => lstatSync(join(root, "backup-empty-tempo")), { code: "ENOENT" });
    writeFileSync(tempo, Buffer.alloc(512, 0x78));
    await assert.rejects(archive("backup-corrupt-tempo"), /SQLite backup set failed/);
    assert.throws(() => lstatSync(join(root, "backup-corrupt-tempo")), { code: "ENOENT" });
    rmSync(tempo);
    symlinkSync(join(source, "players.db"), tempo);
    await assert.rejects(archive("backup-symlink-tempo"), /must be a regular SQLite file/);
    rmSync(tempo);

    const absent = await archive("backup-absent");
    assert.equal(absent.inventoryVersion, 3);
    assert.deepEqual(absent.absent, ["achievement-tempo"]);
    assert.deepEqual(Object.keys(absent.archives).sort(), [...required].sort());
    const dir = join(root, "backup-absent");
    assert.deepEqual(readdirSync(dir).sort(), [marker, ...required.map(x => x + ".db.gz")].sort());
    assert.equal(readFileSync(join(dir, marker), "utf8"), "tarkovstats-sqlite-backup-v3\nachievement-tempo=absent\n");

    const mismatch = join(dir, "achievement-tempo.db.gz");
    copyFileSync(join(dir, "players.db.gz"), mismatch);
    await assert.rejects(restore("backup-absent", "scratch-mismatch"), /contradicts declared absence/);
    assert.throws(() => lstatSync(join(root, "scratch-mismatch")), { code: "ENOENT" });
    rmSync(mismatch);
    writeFileSync(join(dir, ".complete"), "");
    await assert.rejects(restore("backup-absent", "scratch-ambiguous"), /ambiguous SQLite backup completion markers/);
    rmSync(join(dir, ".complete"));

    if (process.env.RUST_BACKUP_V2_TEST_BIN) {
      await assert.rejects(restore("backup-absent", "scratch-old", process.env.RUST_BACKUP_V2_TEST_BIN), /completion marker/);
      assert.throws(() => lstatSync(join(root, "scratch-old")), { code: "ENOENT" });
    }
    const restored = await restore("backup-absent", "scratch-absent");
    assert.deepEqual(restored.absent, ["achievement-tempo"]);
    assert.equal(restored.databases["system-metrics"].verification.quickCheck, "ok");
    verify("scratch-absent", required);

    const actual = seed("achievement-tempo");
    if (process.getuid?.() !== 0) {
      chmodSync(tempo, 0o000);
      try {
        await assert.rejects(archive("backup-unreadable-tempo"), /SQLite backup set failed/);
        assert.throws(() => lstatSync(join(root, "backup-unreadable-tempo")), { code: "ENOENT" });
      } finally { chmodSync(tempo, 0o600); }
    }
    actual.exec("BEGIN; INSERT INTO fixture VALUES ('uncommitted')");
    const present = await archive("backup-present");
    assert.deepEqual(present.absent, []);
    assert.deepEqual(Object.keys(present.archives).sort(), [...all].sort());
    assert.equal(readFileSync(join(root, "backup-present", marker), "utf8"), "tarkovstats-sqlite-backup-v3\nachievement-tempo=present\n");
    for (const name of ["system-metrics", "achievement-tempo"]) {
      const file = join(root, "backup-present", name + ".db.gz");
      const original = readFileSync(file);
      const target = "scratch-empty-" + name;
      // The gzip container has bytes but decodes to an empty would-be DB.
      writeFileSync(file, gzipSync(Buffer.alloc(0)));
      await assert.rejects(restore("backup-present", target), /no complete SQLite header/);
      assert.throws(() => lstatSync(join(root, target)), { code: "ENOENT" });
      writeFileSync(file, original);
    }
    assert.deepEqual((await restore("backup-present", "scratch-present")).absent, []);
    verify("scratch-present", all);
    assert.equal(actual.prepare("SELECT COUNT(*) AS n FROM fixture").get().n, 2, "backup must not change source transactions");
  } finally {
    for (const db of files) db.close();
  }
});

test("native backup host wrapper verifies its fence and preserves prior sets", {
  skip: process.platform !== "linux", timeout: 45_000,
}, async () => {
  const script = fileURLToPath(new URL("./native-backup-job.test.py", import.meta.url));
  const { stdout } = await exec("python3", [script, rustBackendBinary()], {
    encoding: "utf8", timeout: 40_000,
  });
  assert.match(stdout, /native v3 backup wrapper smoke passed/);
});
