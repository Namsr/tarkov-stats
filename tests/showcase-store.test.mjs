import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createShowcaseStore, SHOWCASE_MAX_GROUPS, SHOWCASE_MAX_ITEMS } from "../lib/admin/showcase-db.ts";

function runInitializationProbe(source) {
  const directory = mkdtempSync(join(tmpdir(), "showcase-init-"));
  try {
    const result = spawnSync(process.execPath, ["--experimental-strip-types", "--input-type=module", "-e", `
      import assert from "node:assert/strict";
      import { DatabaseSync } from "node:sqlite";
      import { mkdirSync, writeFileSync, unlinkSync } from "node:fs";
      import { dirname } from "node:path";
      import { getShowcaseStore } from ${JSON.stringify(new URL("../lib/admin/showcase-db.ts", import.meta.url).href)};
      const errors = [];
      console.warn = (message) => errors.push(message);
      let now = Date.now();
      Date.now = () => now;
      ${source}
    `], {
      encoding: "utf8",
      timeout: 20_000,
      env: { ...process.env, ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "nested", "showcase.db") },
    });
    assert.equal(result.status, 0, result.error?.message ?? result.stderr);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test("showcase retries a failed database open after cooldown and shares the recovered store", () => {
  runInitializationProbe(`
    const directory = dirname(process.env.ADMIN_ANALYTICS_SQLITE_PATH);
    writeFileSync(directory, "blocks mkdir");
    assert.equal(await getShowcaseStore(), null);
    unlinkSync(directory);
    mkdirSync(directory);
    assert.equal(await getShowcaseStore(), null);
    assert.equal(errors.length, 1, "requests during cooldown must not retry or repeat warnings");
    now += 30_000;
    const [first, second] = await Promise.all([getShowcaseStore(), getShowcaseStore()]);
    assert.ok(first, "opening must recover without restarting the process");
    assert.equal(first, second);
    const group = first.createGroup("Recovered");
    assert.equal((await getShowcaseStore()).listGroups()[0].id, group.id);
  `);
});

test("showcase closes a connection after SQLITE_FULL and recreates the schema on retry", () => {
  runInitializationProbe(`
    const exec = DatabaseSync.prototype.exec;
    let failedDb;
    DatabaseSync.prototype.exec = function(sql) {
      if (sql.includes("CREATE TABLE") && !failedDb) {
        failedDb = this;
        exec.call(this, "PRAGMA max_page_count = 1");
      }
      return exec.call(this, sql);
    };
    assert.equal(await getShowcaseStore(), null);
    DatabaseSync.prototype.exec = exec;
    assert.match(errors[0], /database or disk is full/);
    assert.throws(() => failedDb.prepare("SELECT 1"), /not open|closed/i);
    now += 30_000;
    const store = await getShowcaseStore();
    assert.ok(store, "schema initialization must recover after SQLITE_FULL");
    const group = store.createGroup("After full disk");
    store.addItem(group.id, 101, "Player");
    assert.deepEqual(store.getActive().aids, [101]);
    const reader = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH, { readOnly: true });
    assert.equal(reader.prepare("SELECT name FROM home_showcase_groups WHERE id = ?").get(group.id).name, group.name);
    reader.close();
    assert.equal(errors.length, 1);
  `);
});
test("showcase groups default to the regular mode and keep a chosen mode", (t) => {
  const { store, first } = setup(t);
  assert.equal(first.mode, "regular");
  assert.equal(store.getActive().mode, "regular");
  const pve = store.createGroup("PvE showcase", "pve");
  assert.equal(pve.mode, "pve");
  assert.equal(store.listGroups().find((group) => group.id === pve.id).mode, "pve");
});

test("setGroupMode switches the mode without touching other groups or items", (t) => {
  const { store, first, second } = setup(t);
  const before = store.listGroups();
  const updated = store.setGroupMode(first.id, "arena");
  assert.equal(updated.mode, "arena");
  const groups = store.listGroups();
  assert.equal(groups.find((group) => group.id === first.id).mode, "arena");
  assert.equal(groups.find((group) => group.id === second.id).mode, "regular");
  assert.deepEqual(groups.map((group) => group.items), before.map((group) => group.items));
  assert.ok(groups.find((group) => group.id === first.id).updatedAt > 0);
});

test("invalid modes throw and leave the showcase configuration intact", (t) => {
  const { store, first } = setup(t);
  const before = store.listGroups();
  for (const invalid of [() => store.createGroup("Bad", "battle-royale"), () => store.setGroupMode(first.id, "ffa"), () => store.setGroupMode(9999, "pve")]) {
    assert.throws(invalid);
    assert.deepEqual(store.listGroups(), before);
  }
  assert.equal(store.getActive().mode, "regular");
});

test("legacy showcase databases gain the mode column without losing data", (t) => {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  db.exec(`
    CREATE TABLE home_showcase_groups (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      name TEXT NOT NULL,
      is_active INTEGER NOT NULL DEFAULT 0,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE TABLE home_showcase_items (
      group_id INTEGER NOT NULL REFERENCES home_showcase_groups(id) ON DELETE CASCADE,
      aid INTEGER NOT NULL,
      sort INTEGER NOT NULL DEFAULT 0,
      enabled INTEGER NOT NULL DEFAULT 1,
      nickname TEXT,
      added_at INTEGER NOT NULL,
      PRIMARY KEY (group_id, aid)
    );
    INSERT INTO home_showcase_groups (name, is_active, created_at, updated_at) VALUES ('Legacy', 1, 1000, 2000);
    INSERT INTO home_showcase_items (group_id, aid, sort, enabled, nickname, added_at) VALUES (1, 101, 0, 1, 'Old player', 1500);
  `);
  const store = createShowcaseStore(db);
  assert.equal(store.getActive().mode, "regular");
  assert.deepEqual(store.getActive().aids, [101]);
  const pve = store.createGroup("Seasonal showcase", "seasonal");
  assert.equal(pve.mode, "seasonal");
  assert.equal(store.listGroups().find((group) => group.name === "Legacy").mode, "regular");
  store.setGroupMode(1, "pve");
  assert.equal(store.getActive().mode, "pve");
  assert.deepEqual(store.getActive().aids, [101]);
});


function setup(t) {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  const store = createShowcaseStore(db);
  const first = store.createGroup("First");
  const second = store.createGroup("Second");
  store.addItem(first.id, 101, "One");
  store.addItem(first.id, 202, "Two");
  return { db, store, first, second };
}

test("showcase CRUD preserves active selection, enabled items, order and deletion fallback", (t) => {
  const { store, first, second } = setup(t);
  store.renameGroup(second.id, "  Draft  ");
  assert.equal(store.listGroups()[1].name, "Draft");
  store.reorder(first.id, [202, 101]);
  assert.deepEqual(store.getActive().aids, [202, 101]);
  store.updateItem(first.id, 202, { enabled: false, nickname: "  Updated  " });
  assert.deepEqual(store.getActive().aids, [101]);
  assert.equal(store.listGroups()[0].items[0].nickname, "Updated");
  store.setActive(second.id);
  assert.equal(store.getActive().groupId, second.id);
  store.deleteGroup(second.id);
  assert.equal(store.getActive().groupId, first.id);
  store.removeItem(first.id, 101);
  assert.deepEqual(store.getActive().aids, []);
  store.deleteGroup(first.id);
  assert.deepEqual(store.listGroups(), []);
  assert.equal(store.getActive().groupId, null);
});

test("validation and group/item limits leave existing configuration intact", (t) => {
  const { store, first } = setup(t);
  const before = store.listGroups();
  for (const invalid of [() => store.setActive(999), () => store.addItem(first.id, -1),
    () => store.addItem(first.id, 101), () => store.renameGroup(first.id, " "),
    () => store.reorder(first.id, [101, 101]), () => store.reorder(first.id, [101]),
    () => store.updateItem(first.id, 101, { nickname: "x".repeat(65) })]) {
    assert.throws(invalid);
    assert.deepEqual(store.listGroups(), before);
  }
  for (let i = 2; i < SHOWCASE_MAX_GROUPS; i++) store.createGroup(`Group ${i}`);
  assert.throws(() => store.createGroup("Overflow"), /too many groups/);
  for (let i = 2; i < SHOWCASE_MAX_ITEMS; i++) store.addItem(first.id, 1000 + i);
  assert.throws(() => store.addItem(first.id, 9999), /group is full/);
});

test("failed activation rolls back the previous active group and allows retry", (t) => {
  const { db, store, second } = setup(t);
  const before = store.listGroups();
  db.exec(`CREATE TRIGGER fail_activation BEFORE UPDATE OF is_active ON home_showcase_groups
    WHEN NEW.id = ${second.id} AND NEW.is_active = 1
    BEGIN SELECT RAISE(ABORT, 'injected activation failure'); END;`);
  assert.throws(() => store.setActive(second.id), /injected activation failure/);
  assert.deepEqual(store.listGroups(), before);
  db.exec("DROP TRIGGER fail_activation");
  store.setActive(second.id);
  assert.equal(store.getActive().groupId, second.id);
});

test("failed group deletion restores the group, its items and the active selection", (t) => {
  const { db, store, first } = setup(t);
  const before = store.listGroups();
  db.exec(`CREATE TRIGGER fail_delete BEFORE DELETE ON home_showcase_groups
    BEGIN SELECT RAISE(ABORT, 'injected deletion failure'); END;`);
  assert.throws(() => store.deleteGroup(first.id), /injected deletion failure/);
  assert.deepEqual(store.listGroups(), before);
});

test("failed reorder rolls back earlier positions", (t) => {
  const { db, store, first } = setup(t);
  const before = store.listGroups();
  db.exec(`CREATE TRIGGER fail_order BEFORE UPDATE OF sort ON home_showcase_items
    WHEN NEW.aid = 101 BEGIN SELECT RAISE(ABORT, 'injected order failure'); END;`);
  assert.throws(() => store.reorder(first.id, [202, 101]), /injected order failure/);
  assert.deepEqual(store.listGroups(), before);
});

for (const action of ["add", "remove", "update"]) {
  test(`failed ${action} timestamp write rolls back item changes`, (t) => {
    const { db, store, first } = setup(t);
    const before = store.listGroups();
    db.exec(`CREATE TRIGGER fail_touch BEFORE UPDATE OF updated_at ON home_showcase_groups
      BEGIN SELECT RAISE(ABORT, 'injected timestamp failure'); END;`);
    const mutate = action === "add" ? () => store.addItem(first.id, 303)
      : action === "remove" ? () => store.removeItem(first.id, 101)
      : () => store.updateItem(first.id, 101, { nickname: "Changed", enabled: false });
    assert.throws(mutate, /injected timestamp failure/);
    assert.deepEqual(store.listGroups(), before);
  });
}

test("native admin showcase applies every action atomically and updates the public Rust view", async () => {
  const { existsSync } = await import("node:fs");
  const { SignJWT } = await import("jose");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const dir = mkdtempSync(join(tmpdir(),"rust-admin-showcase-"));
  const file = join(dir,"showcase.db"), missing = join(dir,"absent.db");
  const key = "test-admin-showcase-auth-secret-over-32-bytes";
  const origin = "https://tarkovstats.online";
  const env = {
    ADMIN_ANALYTICS_SQLITE_PATH:file, NODE_ENV:"production", ADMIN_GOOGLE_SUB:"admin-fixture",
    AUTH_SECRET:key, PUBLIC_BASE_URL:origin,
  };
  const db = new DatabaseSync(file);
  // A pre-mode database must be readable without doing setup work from a GET.
  db.exec("CREATE TABLE home_showcase_groups(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL,is_active INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL); INSERT INTO home_showcase_groups VALUES(1,'Legacy',1,10,20)");
  db.exec("CREATE TABLE home_showcase_items(group_id INTEGER NOT NULL REFERENCES home_showcase_groups(id) ON DELETE CASCADE,aid INTEGER NOT NULL,sort INTEGER NOT NULL DEFAULT 0,enabled INTEGER NOT NULL DEFAULT 1,nickname TEXT,added_at INTEGER NOT NULL,PRIMARY KEY(group_id,aid))");
  let runtime;
  try {
    const sign = (sub) => new SignJWT({name:"Same",email:"same@example.test"}).setProtectedHeader({alg:"HS256"})
      .setSubject(sub).setExpirationTime("1 hour").sign(new TextEncoder().encode(key));
    const [admin, viewer] = await Promise.all(["admin-fixture","same-name-editor"].map(sign));
    runtime = await startRustBackend(env);
    const send = (payload, jwt = admin, headers = {}, path = "/api/admin/showcase") =>
      fetch(runtime.base + path, { method:payload === undefined ? "GET" : "POST", redirect:"manual",
        headers:{ cookie:jwt ? "session=" + jwt : "", origin,"content-type":"application/json",...headers },
        ...(payload === undefined ? {} : {body:JSON.stringify(payload)}) });
    const check = async (res, code) => {
      assert.equal(res.status,code);
      assert.equal(res.headers.get("cache-control"),"no-store");
      assert.equal(res.headers.get("referrer-policy"),"no-referrer");
      assert.equal(res.headers.get("x-robots-tag"),"noindex");
      return res.json();
    };
    assert.deepEqual(await check(await send(undefined,null),401),{error:"admin_access_denied"});
    assert.deepEqual(await check(await send(undefined,viewer),403),{error:"admin_access_denied"});
    assert.deepEqual(await check(await send({action:"create_group",name:"No"},viewer),403),{error:"Forbidden"});
    assert.deepEqual(await check(await send({action:"create_group",name:"No"},admin,{origin:"https://other.invalid",
      "x-forwarded-host":"other.invalid","x-forwarded-proto":"https"}),403),{error:"Invalid origin"});
    assert.deepEqual(await check(await send({action:"create_group",name:"No"},admin,{"content-type":"text/plain"}),415),
      {error:"Content-Type must be application/json"});
    const old = await check(await send(),200);
    assert.deepEqual(old,{available:true,groups:[{ id:1,name:"Legacy",isActive:true,mode:"regular",createdAt:10,updatedAt:20,items:[] }]});
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM pragma_table_info('home_showcase_groups') WHERE name='mode'").get().n,0);
    const apply = async (data, code = 200) => check(await send(data),code);
    const create = await apply({action:"create_group",name:" Второй ",mode:"pve"});
    const added = create.group.id;
    assert.equal(create.group.name,"Второй");
    assert.equal(create.group.isActive,false);
    assert.equal((await apply({action:"rename_group",id:added,name:"Renamed"})).group.name,"Renamed");
    assert.equal((await apply({action:"set_group_mode",id:added,mode:"arena"})).group.mode,"arena");
    assert.deepEqual(await apply({action:"set_group_mode",id:added,mode:"invalid"},400),{error:"invalid mode"});
    assert.deepEqual(await apply({action:"rename_group",id:added,name:" ".repeat(4)},400),{error:"name is required"});
    await apply({action:"add_item",groupId:added,aid:10001,nickname:" Alpha "});
    await apply({action:"add_item",groupId:added,aid:10002,nickname:"Бета"});
    assert.deepEqual(await apply({action:"add_item",groupId:added,aid:10002},400),{error:"already in group"});
    assert.deepEqual(await apply({action:"reorder",groupId:added,aids:[10001,10001]},400),{error:"invalid order"});
    const reordered = await apply({action:"reorder",groupId:added,aids:[10002,10001]});
    assert.deepEqual(reordered.group.items.map(item => [item.aid,item.sort]),[[10002,0],[10001,1]]);
    const state = await apply({action:"update_item",groupId:added,aid:10001,enabled:false,nickname:null});
    assert.deepEqual(state.group.items[1],{aid:10001,nickname:null,enabled:false,sort:1});
    const activated = await apply({action:"set_active",id:added});
    assert.deepEqual(activated.groups.map(group => group.isActive),[false,true]);
    db.exec("CREATE TRIGGER reject_native_switch BEFORE UPDATE OF is_active ON home_showcase_groups WHEN NEW.id=1 AND NEW.is_active=1 BEGIN SELECT RAISE(ABORT,'fixture failure'); END");
    assert.deepEqual(await apply({action:"set_active",id:1},503),{error:"Showcase failed"});
    assert.equal(db.prepare("SELECT id FROM home_showcase_groups WHERE is_active=1").get().id,added);
    db.exec("DROP TRIGGER reject_native_switch");

    const publicResponse = await (await fetch(runtime.base + "/api/home/showcase")).json();
    assert.equal(publicResponse.mode,"arena");
    assert.deepEqual(publicResponse.aids,[10002]);
    assert.deepEqual(await apply({action:"remove_item",groupId:999,aid:10002},400),{error:"group not found"});
    const shared = createShowcaseStore(db);
    assert.deepEqual(shared.listGroups(),(await check(await send(),200)).groups);
    const removed = await apply({action:"remove_item",groupId:added,aid:10002});
    assert.deepEqual(removed.group.items.map(item => item.aid),[10001]);
    const deleted = await apply({action:"delete_group",id:added});
    assert.equal(deleted.groups.length,1);
    assert.equal(deleted.groups[0].isActive,true);
    assert.equal(db.prepare("SELECT count(*) n FROM home_showcase_items WHERE group_id=?").get(added).n,0);
    const traffic = await send(undefined,admin,{},"/api/admin/showcase/");
    assert.equal(traffic.status,308);
    // A cold private read does not create schema/database, while the first
    // valid admin operation can initialize and write only the showcase tables.
    await runtime.stop();
    runtime = await startRustBackend({ ...env,ADMIN_ANALYTICS_SQLITE_PATH:missing });
    assert.deepEqual(await check(await send(),200),{groups:[],available:false});
    assert.equal(existsSync(missing),false);
    const boot = await apply({action:"create_group",name:"First"});
    assert.equal(boot.group.isActive,true);
    const newDb = new DatabaseSync(missing,{readOnly:true});
    try {
      assert.deepEqual(newDb.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .all().map(row=>row.name),["home_showcase_groups","home_showcase_items"]);
    } finally { newDb.close(); }
  } finally { await runtime?.stop(); db.close(); rmSync(dir,{recursive:true,force:true}); }
});
