import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { copyFileSync, existsSync, linkSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { SignJWT } from "jose";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { rustBackendBinary, startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("unknown worker commands do not start the native HTTP listener", () => {
  for (const args of [["not-a-worker-command"], ["--not-a-server-flag"]]) {
    const run = spawnSync(rustBackendBinary(), args, {
      env: { PATH: "", RUST_API_BIND: "127.0.0.1:0" },
      encoding: "utf8",
      timeout: 5000,
    });
    assert.ifError(run.error);
    assert.equal(run.status, 2);
    assert.equal(run.stdout, "");
    assert.match(run.stderr, /Unknown tarkov-backend command/);
    assert.ok(!run.stderr.includes(args[0]), "invalid arguments are not echoed");
  }
});

const legacy = `CREATE TABLE favorites (
  user_sub TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT, note TEXT,
  is_main INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
  PRIMARY KEY (user_sub, aid));
  CREATE INDEX idx_favorites_user ON favorites(user_sub);
  INSERT INTO favorites VALUES ('owner',42,'Saved','keep',1,100);`;
const favoritesUnix = { skip: process.platform === "win32" && "favorites migration requires Unix link-count checks" };

function playersFixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "rust-favorites-"));
  t.after(() => removeClosedFixture(t, dir));
  return join(dir, "players.db");
}

function initialize(file, status = 0, cwd) {
  const run = spawnSync(rustBackendBinary(), ["init-favorites-schema", file],
    { cwd, env: { PATH: "" }, encoding: "utf8", timeout: 10000 });
  assert.ifError(run.error);
  assert.equal(run.status, status, run.stderr);
  return run.stderr;
}

for (const old of [false, true]) {
  test("native favorites CLI and authenticated HTTP: " + (old ? "legacy" : "empty"), favoritesUnix, async t => {
    const file = playersFixture(t);
    const db = new DatabaseSync(file);
    const secret = randomBytes(32).toString("base64url");
    const token = await new SignJWT({ sub: "owner" }).setProtectedHeader({ alg: "HS256" })
      .setExpirationTime("10m").sign(new TextEncoder().encode(secret));
    const headers = { cookie: "session=" + token, "content-type": "application/json" };
    const start = () => startRustBackend({ SQLITE_PATH: file, AUTH_SECRET: secret, PATH: "" });
    try {
      if (old) db.exec(legacy + "INSERT INTO favorites VALUES ('owner',99,'Delete me',NULL,0,99);");
      const before = await start();
      try {
        assert.equal((await fetch(before.base + "/api/favorites", { headers })).status, 503);
        if (old) {
          // Old mutations need only the six-column table. Neither may run DDL.
          const url = before.base + "/api/favorites";
          assert.equal((await fetch(url, { method: "PATCH", headers,
            body: JSON.stringify({ aid: 42, note: "updated" }) })).status, 200);
          assert.equal((await fetch(url + "?aid=99", { method: "DELETE", headers })).status, 200);
        }
        assert.equal(db.prepare("PRAGMA table_info(favorites)").all().length, old ? 6 : 0);
      } finally { await before.stop(); }
      // Reopen for inspection: SQLite can retain a cached empty schema on
      // a handle opened before the new file received its first header.
      db.close();
      try { initialize(file); } finally { db.open(); }
      const version = () => db.prepare("PRAGMA schema_version").get().schema_version;
      const migrated = version();
      db.close();
      try { initialize(file); } finally { db.open(); }
      assert.equal(version(), migrated);
      const indexes = db.prepare("PRAGMA index_list(favorites)").all().map(row => row.name);
      assert.ok(indexes.includes("idx_favorites_user_identity"));
      if (old) assert.ok(indexes.includes("idx_favorites_user"));
      const server = await start();
      try {
        const url = server.base + "/api/favorites";
        const add = aid => fetch(url, { method: "POST", headers, body: JSON.stringify({ aid }) });
        assert.equal((await add(43)).status, 201);
        assert.deepEqual(await (await add(43)).json(), { ok: true, already: true });
        const { favorites } = await (await fetch(url + "?all=1", { headers })).json();
        assert.deepEqual(favorites.map(row => row.aid), old ? [42, 43] : [43]);
        if (old) assert.deepEqual(favorites[0], { mode: "regular", cycleId: "persistent",
          aid: 42, nickname: "Saved", note: "updated", isMain: true, createdAt: 100 });
      } finally { await server.stop(); }
    } finally { db.close(); }
  });
}

test("native favorites CLI refuses unrecognized or dependent schemas without changing the database", favoritesUnix, t => {
  const absent = playersFixture(t);
  initialize(absent, 1);
  assert.ok(!existsSync(absent));
  const foreignKey = `CREATE TABLE favorite_details (owner TEXT, aid INTEGER, payload TEXT,
      FOREIGN KEY (owner, aid) REFERENCES FaVoRiTes(user_sub, aid) ON DELETE CASCADE);
    INSERT INTO favorite_details VALUES ('owner',42,'saved reference');`;
  for (const [sql, error] of [
    [legacy.replace("user_sub TEXT", "user_sub TEXT COLLATE NOCASE"), /unsupported favorites schema/],
    [legacy.replace("user_sub, aid", "aid, user_sub"), /unsupported favorites schema/],
    [legacy + "CREATE INDEX idx_favorites_user_identity ON favorites(aid);", /incompatible favorites identity index/],
    ["CREATE TABLE players(aid INTEGER PRIMARY KEY); CREATE TABLE unrelated(a INTEGER);"
      + "CREATE INDEX IdX_Favorites_User_Identity ON unrelated(a);", /incompatible favorites identity index/],
    [legacy + "CREATE TRIGGER mixed_case AFTER UPDATE ON FaVoRiTes BEGIN SELECT 1; END;", /favorites trigger/],
    [legacy + `CREATE TABLE inbox (owner TEXT);
       CREATE TRIGGER external AFTER INSERT ON inbox BEGIN
         INSERT INTO "FaVoRiTes" VALUES (NEW.owner,99,NULL,NULL,0,9);
       END;`, /favorites trigger, view/],
    [legacy + "CREATE VIEW consumer AS SELECT * FROM [FaVoRiTes];", /favorites trigger, view/],
    [legacy + foreignKey, /incoming foreign key/],
    ["CREATE TABLE players(aid INTEGER PRIMARY KEY);" + foreignKey, /incoming foreign key/],
    [legacy + 'CREATE INDEX future_mode ON favorites("mode");', /non-column index/],
    [legacy + "CREATE INDEX partial ON favorites(user_sub) WHERE aid>0;", /non-column index/],
    [legacy + "CREATE UNIQUE INDEX unique_note ON favorites(note);", /unexpected favorites constraint/],
    ["CREATE TABLE players(aid TEXT PRIMARY KEY);", /unrecognized players database/],
    ["CREATE TABLE players(aid INTEGER, mode TEXT, PRIMARY KEY(aid, mode));", /unrecognized players database/],
    ["CREATE TABLE players(aid INTEGER PRIMARY KEY DESC);", /unrecognized players database/],
    ["CREATE TABLE players(aid INTEGER PRIMARY KEY); CREATE TABLE favorites_global(note TEXT);"
      + "INSERT INTO favorites_global VALUES('saved from interrupted migration');", /unfinished favorites rebuild/],
    [legacy + "CREATE TABLE favorites_global(note TEXT);"
      + "INSERT INTO favorites_global VALUES('saved from interrupted migration');", /unfinished favorites rebuild/],
    [legacy + "INSERT INTO favorites VALUES ('owner',99,'Also main',NULL,1,99);", /multiple main favorites/],
    [legacy + "UPDATE favorites SET aid=2.5;", /favorites row storage type/],
    [legacy + "UPDATE favorites SET note=X'00';", /favorites row storage type/],
    [legacy + "UPDATE favorites SET nickname=CAST(X'FF' AS TEXT);", /favorites row storage type or encoding/],
    [legacy + "ALTER TABLE favorites ADD COLUMN mode TEXT NOT NULL DEFAULT 'regular';"
      + "ALTER TABLE favorites ADD COLUMN cycle_id TEXT NOT NULL DEFAULT 'persistent';"
      + "UPDATE favorites SET mode=X'00';", /favorites row storage type/],
  ]) {
    const file = playersFixture(t);
    const db = new DatabaseSync(file, { enableDoubleQuotedStringLiterals: true, enableForeignKeyConstraints: false });
    try {
      db.exec("PRAGMA user_version=9;" + sql);
      const versions = () => ["schema_version", "user_version", "data_version"].map(
        kind => db.prepare("PRAGMA " + kind).get()[kind]);
      const before = versions();
      const bytes = readFileSync(file);
      assert.match(initialize(file, 1), error);
      assert.deepEqual(versions(), before);
      assert.ok(readFileSync(file).equals(bytes), "schema and rows must be unchanged");
    } finally { db.close(); }
  }
});

test("the native favorites CLI does not open a staged copy with an outstanding SQLite WAL", favoritesUnix, t => {
  const file = playersFixture(t);
  const db = new DatabaseSync(file);
  try {
    db.exec("PRAGMA journal_mode=WAL;" + legacy);
    const paths = [file, file + "-wal", file + "-shm"];
    const before = paths.map(path => readFileSync(path));
    assert.ok(before[1].length > 32);
    assert.match(initialize(file, 1), /standalone checkpointed copy/);
    const after = paths.map(path => readFileSync(path));
    // Check before issuing any new query on the fixture connection.
    assert.deepEqual(after, before);
    assert.equal(db.prepare("PRAGMA table_info(favorites)").all().length, 6);
  } finally { db.close(); }
  // The fixture owner's clean close checkpointed its own WAL.
  initialize(file);
});

test("the native favorites CLI refuses an explicit SQLite sidecar target", t => {
  const file = playersFixture(t);
  for (const suffix of ["-wal", "-SHM", "-journal"]) {
    const sidecar = file + suffix;
    assert.match(initialize(sidecar, 1), /main SQLite file, not a sidecar/);
    assert.ok(!existsSync(sidecar));
    const marker = Buffer.from("keep this scratch file");
    writeFileSync(sidecar, marker);
    assert.match(initialize(sidecar, 1), /main SQLite file, not a sidecar/);
    assert.deepEqual(readFileSync(sidecar), marker);
  }
});

test("the native favorites CLI refuses both names of a hard-linked fixture and accepts a real copy", favoritesUnix, t => {
  const original = playersFixture(t);
  const alias = join(dirname(original), "alias.db");
  const copy = join(dirname(original), "copy.db");
  const db = new DatabaseSync(original);
  try { db.exec(legacy); } finally { db.close(); }
  const bytes = readFileSync(original);
  linkSync(original, alias);
  for (const path of [alias, original]) {
    assert.match(initialize(path, 1), /must not open a hard link/);
  }
  assert.deepEqual(readFileSync(original), bytes);
  assert.deepEqual(readFileSync(alias), bytes);
  for (const path of [original, alias]) {
    for (const suffix of ["-wal", "-shm", "-journal"]) assert.equal(existsSync(path + suffix), false);
  }
  copyFileSync(original, copy);
  initialize(copy);
  const migrated = new DatabaseSync(copy, { readOnly: true });
  try {
    assert.deepEqual({ ...migrated.prepare("SELECT mode,cycle_id,note FROM favorites").get() },
      { mode: "regular", cycle_id: "persistent", note: "keep" });
  } finally { migrated.close(); }
  for (const path of [original, alias]) {
    assert.deepEqual(readFileSync(path), bytes);
    for (const suffix of ["-wal", "-shm", "-journal"]) assert.equal(existsSync(path + suffix), false);
  }
});

test("the native favorites CLI fails closed without Unix link-count checks", { skip: process.platform !== "win32" }, t => {
  const file = playersFixture(t);
  const db = new DatabaseSync(file);
  try { db.exec(legacy); } finally { db.close(); }
  const bytes = readFileSync(file);
  assert.match(initialize(file, 1), /requires Unix to verify a single-link staged copy/);
  assert.deepEqual(readFileSync(file), bytes);
});

test("the native favorites CLI opens the literal relative filesystem name", favoritesUnix, t => {
  const file = playersFixture(t);
  const root = dirname(file);
  const sibling = new DatabaseSync(file);
  try { sibling.exec("CREATE TABLE unrelated(marker TEXT);"); } finally { sibling.close(); }
  const before = readFileSync(file);
  const path = join(root, "file:players.db");
  const fixture = new DatabaseSync(path);
  try { fixture.exec(legacy); } finally { fixture.close(); }
  initialize("file:players.db", 0, root);
  fixture.open();
  try {
    assert.equal(fixture.prepare("PRAGMA table_info(favorites)").all().length, 8);
    assert.deepEqual(readFileSync(file), before);
  } finally { fixture.close(); }
});

test("native favorites CLI accepts a players rowid key and leaves unrelated views and rows alone", favoritesUnix, t => {
  const file = playersFixture(t);
  const db = new DatabaseSync(file);
  try {
    db.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY); INSERT INTO players VALUES(42);"
      + "CREATE VIEW roster AS SELECT aid FROM players;");
  } finally { db.close(); }
  initialize(file);
  db.open();
  try {
    assert.equal(db.prepare("SELECT aid FROM roster").get().aid, 42);
    assert.equal(db.prepare("SELECT COUNT(*) AS found FROM favorites").get().found, 0);
  } finally { db.close(); }
});
