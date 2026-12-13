import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdirSync, mkdtempSync, lstatSync, readFileSync, readdirSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { gunzipSync } from "node:zlib";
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
