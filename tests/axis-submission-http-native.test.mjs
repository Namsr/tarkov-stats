import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { request as httpRequest } from "node:http";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { setTimeout as delay } from "node:timers/promises";
import { SignJWT } from "jose";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { axisScoreboardFrame } from "./fixtures/axis-ocr-scoreboard.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const vips = process.env.RUST_AXIS_TEST_VIPS_LIBRARY, onnx = process.env.RUST_AXIS_TEST_ONNX_LIBRARY;
const external = { skip: vips && onnx ? false : "requires explicit libvips and ONNX Runtime and both native features" };
const origin = "https://tarkovstats.online";
const secret = "local signed session test for AXIS browser upload";
async function cookie(sub, expiration = "1h") {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime(expiration).sign(new TextEncoder().encode(secret));
}
async function fixture(t, { enabled = true, config = true } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-browser-submit-")), path = join(dir, "axis.db");
  let db, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), NODE_ENV: "production",
    AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: "site-admin", PUBLIC_BASE_URL: origin,
    RUST_AXIS_SUBMISSION_API_ENABLED: enabled ? "true" : "false",
    AXIS_NATIVE_VIPS_LIBRARY: config ? resolve(vips) : "",
    AXIS_NATIVE_ONNX_LIBRARY: config ? resolve(onnx) : "",
    AXIS_NATIVE_OCR_ASSETS: config ? resolve("assets", "axis-ocr") : "",
  });
  const url = server.base + "/api/axis-league/match-submission";
  return { db: () => (db ??= new DatabaseSync(path)),
    send: (body, auth, override = {}) => fetch(url, { method: "POST", body: JSON.stringify(body),
      headers: { origin, "content-type": "application/json", ...(auth ? { cookie: auth } : {}), ...override },
      signal: AbortSignal.timeout(15000) }),
    delayed: (body, auth, interval, during = () => {}) => fetch(url, { method: "POST", duplex: "half",
      headers: { origin, "content-type": "application/json", cookie: auth },
      body: new ReadableStream({ async start(c) {
        const payload = JSON.stringify(body);
        c.enqueue(new TextEncoder().encode(payload.slice(0, 1)));
        await delay(interval);
        during();
        c.enqueue(new TextEncoder().encode(payload.slice(1)));
        c.close();
      } }), signal: AbortSignal.timeout(15000) }),
    chunked: (auth) => new Promise((resolve, reject) => {
      // The server intentionally replies before draining the rejected stream.
      // Keep reading the response even when the last upload chunk is not consumed.
      const request = httpRequest(url, { method: "POST", timeout: 15000,
        headers: { origin, "content-type": "application/json", cookie: auth, "transfer-encoding": "chunked" },
      }, response => {
        let data = "";
        response.on("data", chunk => { data += chunk; });
        response.on("end", () => resolve(new Response(data, { status: response.statusCode, headers: response.headers })));
      });
      request.once("error", reject);
      request.once("timeout", () => request.destroy(new Error("AXIS oversize fixture timed out")));
      request.write(Buffer.alloc(8 * 1024 * 1024));
      request.end(Buffer.alloc(8 * 1024 * 1024));
    }),
  };
}
function prepare(db) {
  const store = createAxisLeagueStore(db);
  const players = (team, start) => Array.from({ length: 5 }, (_, i) => ({
    id: String(100 + (team === "PLAYER" ? i : 5 + i)), name: team + "_" + (start + i), profile: null,
    mmr: 1000, change: 5, avatarUrl: null,
  }));
  const record = { number: 1, queueId: AXIS_CHANNEL_ID, queue: "AXIS", maps: ["Bowl"],
    time: AXIS_CURRENT_SEASON_START + 1000, winner: 0,
    teams: [{ name: null, players: players("PLAYER", 7) }, { name: null, players: players("TEST", 12) }] };
  store.publishArchive({ total: 1, page: 1, pages: 1, matches: [record] });
  store.setAxisRole("ax-browser-player", "player");
  return store;
}
function privateResponse(answer) {
  assert.equal(answer.headers.get("cache-control"), "no-store");
  assert.equal(answer.headers.get("x-robots-tag"), "noindex");
  assert.equal(answer.headers.get("referrer-policy"), "no-referrer");
}
test("browser AXIS native endpoint requires authorization and returns only trusted stored stats", external, async t => {
  const f = await fixture(t), db = f.db(), store = prepare(db);
  const player = await cookie("ax-browser-player"), member = await cookie("not-a-league-member");
  const frame = await axisScoreboardFrame({ width: 1400, height: 495, offset: 7 });
  const body = { matchNumber: 1, photo: { expected: null, data: frame.data.toString("base64") },
    players: [{ discordId: "100", kda: { kills: 998, deaths: 888, assists: 777 } }] };
  for (const [auth, status] of [[undefined, 401], [await cookie("ax-browser-player", "0s"), 401], [member, 403]]) {
    const answer = await f.send(body, auth);
    assert.equal(answer.status, status);
    privateResponse(answer);
  }
  assert.equal((await f.send(body, player, { origin: "https://invalid.test" })).status, 403);
  assert.equal((await f.send(body, player, { "content-type": "application/octet-stream" })).status, 415);
  assert.equal((await f.send({ ...body, matchNumber: 911 }, player)).status, 404);
  assert.equal((await f.send({ ...body, photo: { data: "invalid" } }, player)).status, 400);
  const chunked = await f.chunked(player);
  assert.equal(chunked.status, 413);
  assert.equal(store.readMatchKda(1).size, 0);
  const success = await f.send(body, player, { origin: "https://www.tarkovstats.online" });
  assert.equal(success.status, 200);
  privateResponse(success);
  const response = await success.json();
  assert.deepEqual(Object.keys(response).sort(), ["matchNumber", "ok", "photo", "players", "rounds"]);
  assert.deepEqual(response.rounds, { a: 3, b: 1 });
  assert.equal(response.players.length, 10);
  assert.deepEqual(response.players[0], { discordId: "100", kda: { kills: 7, deaths: 9, assists: 11 } });
  assert.doesNotMatch(JSON.stringify(response), /ax-browser-player|fixture@example|nicknameMismatches/);
  const duplicate = await f.send(body, player);
  assert.equal(duplicate.status, 200);
  assert.deepEqual(await duplicate.json(), response);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_match_submissions").get().n, 1);
  store.setAxisRole("ax-browser-player", null);
  assert.equal((await f.send(body, player)).status, 403);
});
test("native browser submission is opt-in and fails closed when configured runtime is absent", external, async t => {
  const body = { matchNumber: 1, photo: { data: "AA==" } };
  const noRoute = await fixture(t, { enabled: false });
  assert.equal((await noRoute.send(body, await cookie("site-admin"))).status, 404);
  const noRuntime = await fixture(t, { config: false });
  const old = prepare(noRuntime.db());
  const failure = await noRuntime.send(body, await cookie("ax-browser-player"));
  assert.equal(failure.status, 503);
  assert.deepEqual(await failure.json(), { error: "ocr_unavailable" });
  assert.equal(old.readMatchKda(1).size, 0);
});


test("in-flight browser requests recheck expiration and uploader permission before any write", external, async t => {
  const f = await fixture(t), db = f.db(), store = prepare(db);
  const frame = await axisScoreboardFrame({ width: 1400, height: 495, offset: 7 });
  const image = { matchNumber: 1, photo: { data: frame.data.toString("base64") } };
  const expiring = await cookie("ax-browser-player", Math.floor(Date.now() / 1000) + 2);
  assert.equal((await f.delayed(image, expiring, 2400)).status, 401);
  assert.equal(store.readMatchKda(1).size, 0);
  const player = await cookie("ax-browser-player");
  const revoked = await f.delayed(image, player, 160, () => store.setAxisRole("ax-browser-player", null));
  assert.equal(revoked.status, 403);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_match_submissions").get().n, 0);
});
