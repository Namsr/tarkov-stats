import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";

const mock = source => ({ shortCircuit: true, url: "data:text/javascript," + encodeURIComponent(source) });
registerHooks({ resolve(specifier, context, nextResolve) {
  if (specifier === "next/server") return mock("export const NextResponse = Response; export function after(callback) { globalThis.axisAfter = callback; }");
  if (specifier === "@/lib/admin/request-events") return mock("export async function recordAuthActivity() {}");
  if (specifier === "server-only") return mock("");
  if (specifier === "@/lib/auth/session") return mock("export async function getSession() { return globalThis.axisUser; }");
  if (specifier === "@/lib/admin/axis-league-db") return mock("export async function getAxisLeagueStore() { if (globalThis.axisStoreFailure) throw Error('offline'); return globalThis.axisRoleStore; }");
  if (specifier.startsWith("@/")) return { shortCircuit: true, url: pathToFileURL(resolve(specifier.slice(2) + ".ts")).href };
  return nextResolve(specifier, context);
} });
const { canEditAxisKda, canSubmitAxisScreenshot, requireAxisKdaEditor, requireAxisModerator } = await import("../lib/axis-access.ts");
const { requireAdmin, getAdminSession } = await import("../lib/admin-auth.ts");
const { GET: photoGet } = await import("../app/api/axis-league/match-photo/route.ts");
const { POST: profilesPost } = await import("../app/api/axis-league/profiles/route.ts");

test("KDA editor role is scoped to the signed Google subject and revocation is immediate", async (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  process.env.ADMIN_GOOGLE_SUB = "full-admin";
  globalThis.axisRoleStore = createAxisLeagueStore(db);
  globalThis.axisStoreFailure = false;
  globalThis.axisUser = null;
  assert.deepEqual(await requireAxisKdaEditor(), { ok: false, status: 401 });
  const user = { sub: "editor", email: "same@example.test", name: "Admin", picture: "" };
  globalThis.axisUser = user;
  assert.deepEqual(await requireAxisKdaEditor(), { ok: false, status: 403 });
  globalThis.axisRoleStore.setAxisRole("player", "player");
  globalThis.axisUser = { ...user, sub: "player" };
  assert.equal(await canSubmitAxisScreenshot(globalThis.axisUser), true);
  assert.deepEqual(await requireAxisKdaEditor(), { ok: false, status: 403 });
  assert.deepEqual(await requireAxisModerator(), { ok: false, status: 403 });
  globalThis.axisRoleStore.setAxisRole("player", null);
  globalThis.axisUser = user;
  globalThis.axisRoleStore.setKdaEditor("editor", true);
  assert.equal((await requireAxisKdaEditor()).ok, true);
  assert.deepEqual(await requireAdmin(), { ok: false, status: 403 });
  assert.equal(await getAdminSession(), null);
  assert.equal(await canEditAxisKda({ ...user, sub: "someone-else" }), false);
  globalThis.axisRoleStore.setKdaEditor("editor", false);
  assert.equal(await canEditAxisKda(user), false);
  globalThis.axisStoreFailure = true;
  assert.equal(await canEditAxisKda(user), false);
  assert.equal(await canEditAxisKda({ ...user, sub: "full-admin" }), true);
});

test("profile linking uses the same signed editor role and stops immediately after revocation", async (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  process.env.ADMIN_GOOGLE_SUB = "full-admin";
  globalThis.axisRoleStore = createAxisLeagueStore(db);
  globalThis.axisRoleStore.publish([{ id: "123", name: "Player", profile: null }]);
  globalThis.axisStoreFailure = false;
  const request = () => new Request("https://tarkovstats.ru/api/axis-league/profiles", { method: "POST", headers: { origin: "https://tarkovstats.ru", "content-type": "application/json" }, body: JSON.stringify({ discordId: "123", profile: "12345" }) });
  globalThis.axisUser = null;
  assert.equal((await profilesPost(request())).status, 401);
  globalThis.axisRoleStore.setAxisRole("player", "player");
  globalThis.axisUser = { sub: "player", email: "player@example.test", name: "Player" };
  assert.equal((await profilesPost(request())).status, 403);
  globalThis.axisRoleStore.setAxisRole("player", null);
  globalThis.axisUser = { sub: "editor", email: "same@example.test", name: "Editor", picture: "" };
  assert.equal((await profilesPost(request())).status, 403);
  globalThis.axisRoleStore.setKdaEditor("editor", true);
  assert.equal((await profilesPost(request())).status, 200);
  assert.deepEqual(await requireAdmin(), { ok: false, status: 403 });
  globalThis.axisRoleStore.setKdaEditor("editor", false);
  assert.equal((await profilesPost(request())).status, 403);
  globalThis.axisUser = { ...globalThis.axisUser, sub: "someone-else" };
  assert.equal((await profilesPost(request())).status, 403);
  globalThis.axisUser = { ...globalThis.axisUser, sub: "full-admin" };
  assert.equal((await profilesPost(request())).status, 200);
});

test("the configured main administrator can edit AXIS without assigning themselves an editor role", async (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  process.env.ADMIN_GOOGLE_SUB = "configured-main-admin";
  globalThis.axisRoleStore = createAxisLeagueStore(db);
  globalThis.axisStoreFailure = false;
  globalThis.axisUser = { sub: "configured-main-admin", email: "admin@example.test", name: "Admin", picture: "" };
  assert.equal(globalThis.axisRoleStore.isKdaEditor(globalThis.axisUser.sub), false);
  assert.equal(await canEditAxisKda(globalThis.axisUser), true);
  assert.equal((await requireAxisKdaEditor()).ok, true);
  assert.equal((await requireAdmin()).ok, true);
});


test("photo metadata and files are readable by uploaders, while revocation still blocks them", async t => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  process.env.ADMIN_GOOGLE_SUB = "full-admin";
  globalThis.axisRoleStore = createAxisLeagueStore(db);
  globalThis.axisStoreFailure = false;
  globalThis.axisUser = null;
  db.prepare("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(?,?,?,?,?)")
    .run(5, "a".repeat(64), 1, 1, new Uint8Array([1]));
  const get = (query = "meta=1") => photoGet(new Request("https://tarkovstats.ru/api/axis-league/match-photo?match=5&" + query));
  assert.equal((await get()).status, 401);
  globalThis.axisUser = { sub: "editor", email: "same@example.test", name: "Editor", picture: "" };
  assert.equal((await get()).status, 403);
  globalThis.axisRoleStore.setKdaEditor("editor", true);
  const metadata = await get(); assert.equal(metadata.status, 200); assert.equal((await metadata.json()).photo.revision, "a".repeat(64));
  assert.equal((await get("v=" + "a".repeat(64))).status, 200);
  globalThis.axisRoleStore.setAxisRole("player", "player");
  globalThis.axisUser = { sub: "player", email: "player@example.test", name: "Player" };
  assert.equal((await get()).status, 200);
  assert.equal((await get("v=" + "a".repeat(64))).status, 200);
  globalThis.axisRoleStore.setAxisRole("player", null);
  globalThis.axisUser = { sub: "editor", email: "same@example.test", name: "Editor" };
  globalThis.axisRoleStore.setKdaEditor("editor", false);
  assert.equal((await get()).status, 403); assert.equal((await get("v=" + "a".repeat(64))).status, 403);
  globalThis.axisUser = { ...globalThis.axisUser, sub: "full-admin" }; assert.equal((await get()).status, 200);
});


test("existing signed sessions populate Google names without granting editor access and tolerate directory failures", async t => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  const { GET: me } = await import("../app/api/auth/me/route.ts");
  globalThis.axisRoleStore = createAxisLeagueStore(db);
  globalThis.axisStoreFailure = false;
  globalThis.axisUser = { sub: "returning-user", email: "private@example.test", name: "Имя Google", picture: "" };
  const response = await me();
  assert.equal(response.status, 200);
  assert.equal((await response.json()).canEditAxisKda, false);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_google_accounts").get().n, 0, "session response must not wait for identity persistence");
  await globalThis.axisAfter();
  globalThis.axisRoleStore.setKdaEditor(globalThis.axisUser.sub, true);
  assert.equal(globalThis.axisRoleStore.listKdaEditors()[0].name, "Имя Google");
  globalThis.axisUser = { ...globalThis.axisUser, name: "Новое имя" };
  assert.equal((await (await me()).json()).canEditAxisKda, true);
  await globalThis.axisAfter();
  assert.equal(globalThis.axisRoleStore.listKdaEditors()[0].name, "Новое имя");
  globalThis.axisStoreFailure = true;
  const offline = await me();
  assert.equal(offline.status, 200); assert.equal((await offline.json()).user.sub, "returning-user");
  await assert.doesNotReject(globalThis.axisAfter());
  globalThis.axisUser = null;
  assert.equal((await (await me()).json()).user, null);
});

// The session endpoint runs on ordinary pages, so each account needs one role lookup.
test("session flags share one role query for players and accounts without an AXIS role", async t => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  globalThis.axisRoleStore = createAxisLeagueStore(db);
  globalThis.axisStoreFailure = false;
  process.env.ADMIN_GOOGLE_SUB = "other-admin";
  globalThis.axisRoleStore.setAxisRole("player", "player");
  const prepare = db.prepare.bind(db);
  const queries = [];
  db.prepare = sql => { queries.push(sql); return prepare(sql); };
  const { GET: me } = await import("../app/api/auth/me/route.ts");
  for (const subject of ["player", "ordinary-account"]) {
    globalThis.axisUser = { sub: subject, name: "Name", email: "", picture: "" };
    queries.length = 0;
    const result = await (await me()).json();
    assert.equal(result.canEditAxisKda, false);
    assert.equal(result.canSubmitAxisScreenshot, subject === "player");
    assert.equal(queries.filter(sql => /axis_match_roles|axis_kda_editors/.test(sql)).length, 1);
  }
});

test("native AXIS photo reads only authorized exact revisions and observes revocation", async t => {
  const { existsSync, mkdtempSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { SignJWT } = await import("jose");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const dir = mkdtempSync(join(tmpdir(), "rust-axis-photo-"));
  const file = join(dir, "axis.db");
  const missing = join(dir, "absent.db");
  const key = "local-axis-photo-fixture-secret-at-least-32-bytes";
  const revision = "a".repeat(64), history = "b".repeat(64), absent = "c".repeat(64);
  const bytes = Buffer.from([137,80,78,71,13,10,26,10,0,1,2]);
  const historyBytes = Buffer.from([137,80,78,71,13,10,26,10,0,3,4]);
  const env = { AUTH_SECRET:key, NODE_ENV:"production", ADMIN_GOOGLE_SUB:"admin-photo", ADMIN_ANALYTICS_SQLITE_PATH:file };
  const db = new DatabaseSync(file);
  const reference = createAxisLeagueStore(db);
  globalThis.axisStoreFailure = false;
  globalThis.axisRoleStore = reference;
  reference.setAxisRole("player-photo","player");
  reference.setKdaEditor("editor-photo",true);
  db.prepare("INSERT INTO axis_match_photos (match_number,revision,width,height,data) VALUES (9,?,80,40,?)")
    .run(revision,bytes);
  db.prepare(`INSERT INTO axis_match_submissions
      (match_number,photo_revision,width,height,data,recognized_names,unmatched_names,missing_discord_ids,conflicts,google_sub,uploaded_at)
      VALUES (9,?,81,41,?,'[]','[]','[]','[]','synthetic',1)`).run(history,historyBytes);
  const token = (sub) => new SignJWT({ name:"Same display",email:"same@example.test" })
    .setProtectedHeader({ alg:"HS256" }).setSubject(sub).setExpirationTime("1 hour")
    .sign(new TextEncoder().encode(key));
  const [player, editor, stranger, admin] = await Promise.all(["player-photo","editor-photo","stranger-photo","admin-photo"].map(token));
  let runtime;
  try {
    runtime = await startRustBackend(env);
    const get = (query, jwt, method = "GET") => fetch(runtime.base + "/api/axis-league/match-photo" + query, {
      method, redirect:"manual", headers:jwt ? { cookie:"session=" + jwt } : {},
    });
    const check = (res, code) => {
      assert.equal(res.status,code);
      assert.equal(res.headers.get("cache-control"),"no-store");
      assert.equal(res.headers.get("referrer-policy"),"no-referrer");
      assert.equal(res.headers.get("x-robots-tag"),"noindex");
    };
    check(await get("?match=9&meta=1"),401);
    check(await get("?match=9&v=" + revision,stranger),403);
    check(await get("?match=bad&meta=1",stranger),403);
    check(await get("?match=9&v=" + revision,player.slice(0,-8)),401);
    const dataVersion = db.prepare("PRAGMA data_version").get().data_version;
    globalThis.axisUser = { sub:"player-photo", name:"Same display", email:"same@example.test" };
    for (const [q, who] of [
      ["?match=9&meta=1",player], ["?match=9&meta=1",editor], ["?match=0x9&meta=1",admin],
      ["?match=8&meta=1",player], ["?match=9&v=" + revision,player],
      ["?match=9&v=" + history,player], ["?match=9&v=" + absent,player],
      ["?match=8&v=" + revision,player], ["?match=0&meta=1",player],
      ["?match=9&v=" + revision.toUpperCase(),player], ["?match=9",player],
    ]) {
      const expected = await photoGet(new Request("https://tarkovstats.online/api/axis-league/match-photo" + q));
      const actual = await get(q,who);
      check(actual,expected.status);
      assert.equal(actual.headers.get("content-disposition"),expected.headers.get("content-disposition"));
      if (expected.headers.get("content-type")?.startsWith("application/json")) {
        assert.deepEqual(await actual.json(),await expected.json());
      } else {
        assert.equal(actual.headers.get("content-type"),expected.headers.get("content-type"));
        assert.deepEqual(Buffer.from(await actual.arrayBuffer()),Buffer.from(await expected.arrayBuffer()));
      }
    }
    const head = await get("?match=9&v=" + revision,player,"HEAD");
    check(head,200);
    assert.equal(head.headers.get("content-length"),String(bytes.length));
    assert.equal((await head.arrayBuffer()).byteLength,0);
    const trailing = await get("/?match=9&meta=1",player);
    assert.equal(trailing.status,308);
    assert.equal(trailing.headers.get("location"),"/api/axis-league/match-photo?match=9&meta=1");
    assert.equal(db.prepare("PRAGMA data_version").get().data_version,dataVersion);
    reference.setAxisRole("player-photo",null);
    check(await get("?match=9&v=" + history,player),403);
    check(await get("?match=9&v=" + history,admin),200);
    const oversized = "d".repeat(64);
    db.prepare("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(10,?,10,10,zeroblob(10485761))").run(oversized);
    check(await get("?match=10&v=" + oversized,admin),503);
    await runtime.stop();
    runtime = await startRustBackend({ ...env, ADMIN_ANALYTICS_SQLITE_PATH:missing });
    check(await get("?match=9&meta=1",admin),503);
    check(await get("?match=9&meta=1",player),403);
    assert.equal(existsSync(missing),false);
  } finally {
    try { await runtime?.stop(); } finally {
      try { db.close(); } finally { removeClosedFixture(t, dir); }
    }
  }
});
