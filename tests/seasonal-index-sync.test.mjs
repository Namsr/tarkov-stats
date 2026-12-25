import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const execFileAsync = promisify(execFile);
const cycleId = "index-test";
const seasonalEnv = {
  NODE_NO_WARNINGS: "1",
  SEASONAL_CYCLE_ID: cycleId,
  SEASONAL_STARTS_AT: "2026-01-01T00:00:00Z",
  SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
  SEASONAL_COLLECTION_SOURCE: "json_feed",
  SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "true",
  SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/profile/{aid}.json",
  SEASONAL_PROFILE_UPDATED_URL: "https://players.tarkov.dev/pvp-season/updated.json",
  SEASONAL_PROFILE_INDEX_URL: "https://players.tarkov.dev/pvp-season/index.json",
};

function launch(dbPath, url, ...args) {
  return execFileAsync(process.execPath, [
    "--experimental-strip-types", "--experimental-sqlite",
    "scripts/sync-seasonal-index.mjs", "--db", dbPath, "--url", url, ...args,
  ], {
    cwd: process.cwd(),
    env: { ...process.env, ...seasonalEnv },
  });
}

// The deadline is only a backstop: the script is expected to give up on its own
// well before it, so a hang is reported as a failed assertion instead of a
// killed process with an empty stderr.
function launchStalled(dbPath, url, deadlineMs = 60_000) {
  return execFileAsync(process.execPath, [
    "--experimental-strip-types", "--experimental-sqlite",
    "scripts/sync-seasonal-index.mjs", "--db", dbPath, "--url", url,
  ], {
    cwd: process.cwd(),
    env: { ...process.env, ...seasonalEnv },
    timeout: deadlineMs,
  });
}

test("a stalled Seasonal index download aborts instead of holding the data-sync lock", async () => {
  const directory = await mkdtemp(join(tmpdir(), "seasonal-index-timeout-"));
  // ops/systemd runs the sync under /run/tarkovstats-data-sync.lock and
  // ops/deploy.sh probes that same lock with -n, so an unbounded download
  // defers every deploy. The upstream stalls in two distinguishable ways and
  // one signal bounds both, because a signal handed to fetch is attached to
  // the response body stream too: a read loop with no check of its own still
  // rejects with TimeoutError. The per-chunk `signal?.aborted` throw is
  // defence-in-depth, matching the arena and PvE siblings.
  const server = createServer((request, response) => {
    if (request.url?.startsWith("/trickle")) {
      response.writeHead(200, { "content-type": "application/json" });
      const trickle = setInterval(() => response.write(" "), 200);
      response.on("close", () => clearInterval(trickle));
      return;
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const abortedItself = (error) => {
    assert.equal(error.killed, false, "the sync must abort on its own, not be killed by the harness");
    assert.equal(error.code, 1, "the sync must exit non-zero");
    // Wording-tolerant: a Node/undici message change should not break this,
    // the claim is that the script aborted on the timeout, not the phrasing.
    assert.match(error.stderr, /aborted|TimeoutError|timed out/i);
    return true;
  };

  try {
    // `killed: false` above already fails first if either child had to be torn
    // down at the harness deadline, so no separate wall-clock assert is needed.
    await Promise.all([
      assert.rejects(launchStalled(join(directory, "silent.db"), `http://127.0.0.1:${port}/silent`), abortedItself),
      assert.rejects(launchStalled(join(directory, "trickle.db"), `http://127.0.0.1:${port}/trickle`), abortedItself),
    ]);
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* the aborted sync can still hold the database open. */ }
  }
});

test("Seasonal index streams atomically, persists validators and preserves a non-truncated table", async () => {
  const directory = await mkdtemp(join(tmpdir(), "seasonal-index-sync-"));
  const dbPath = join(directory, "progression.db");
  let body = JSON.stringify({ "11": "Alpha", "12": "Beta", "13": "Gamma", "14": "Delta" });
  let etag = '"seasonal-v1"';
  const lastModified = "Mon, 24 Aug 2026 00:00:00 GMT";
  const requests = [];
  const server = createServer((request, response) => {
    requests.push({
      etag: request.headers["if-none-match"] ?? null,
      lastModified: request.headers["if-modified-since"] ?? null,
    });
    if (request.headers["if-none-match"] === etag) return response.writeHead(304).end();
    response.setHeader("etag", etag);
    response.setHeader("last-modified", lastModified);
    for (const character of body) response.write(character);
    response.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${server.address().port}/index.json`;

  try {
    await launch(dbPath, url);
    const db = new DatabaseSync(dbPath);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM seasonal_player_index WHERE cycle_id = ?")
      .get(cycleId).n, 4);
    const metadata = Object.fromEntries(db.prepare(
      "SELECT key, value FROM seasonal_player_index_meta WHERE cycle_id = ?",
    ).all(cycleId).map(({ key, value }) => [key, value]));
    assert.equal(metadata.row_count, "4");
    assert.equal(metadata.source_rows, "4");
    assert.equal(metadata.skipped, "0");
    assert.equal(metadata.etag, etag);
    assert.equal(metadata.last_modified, lastModified);
    assert.ok(Number(metadata.bytes) > 0);
    assert.ok(Number(metadata.duration_ms) >= 0);
    db.close();

    await launch(dbPath, url);
    assert.deepEqual(requests[1], { etag, lastModified });

    body = JSON.stringify({ "15": "Partial" });
    etag = '"seasonal-v2"';
    await assert.rejects(launch(dbPath, url, "--force"), /appears truncated/);
    const afterRejected = new DatabaseSync(dbPath);
    assert.equal(afterRejected.prepare("SELECT COUNT(*) AS n FROM seasonal_player_index WHERE cycle_id = ?")
      .get(cycleId).n, 4);
    afterRejected.prepare(`INSERT INTO player_profiles
      (mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, experience, pmc_raids,
        scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc, first_seen_at, last_seen_at)
      VALUES ('seasonal', ?, 11, 'Alpha', 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1)`).run(cycleId);
    afterRejected.close();

    body = JSON.stringify({ "15": "Replacement", "16": "Next" });
    etag = '"seasonal-v3"';
    await launch(dbPath, url, "--force");
    const replaced = new DatabaseSync(dbPath);
    assert.equal(replaced.prepare("SELECT COUNT(*) AS n FROM seasonal_player_index_previous WHERE cycle_id = ?").get(cycleId).n, 4);
    assert.equal(replaced.prepare("SELECT COUNT(*) AS n FROM seasonal_player_index WHERE cycle_id = ?").get(cycleId).n, 3);
    assert.equal(replaced.prepare("SELECT nickname FROM seasonal_player_index WHERE cycle_id = ? AND aid = 11").get(cycleId).nickname, "Alpha");
    replaced.close();
  } finally {
    await new Promise((resolve) => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* SQLite keeps the adapter open. */ }
  }
});

test("Rust Seasonal CLI matches the index writer and isolates cycles, errors and admission", async (t) => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const directory = await mkdtemp(join(tmpdir(), "rust-seasonal-index-"));
  const oldDb = join(directory, "node.db");
  const rustDb = join(directory, "rust.db");
  const absentDb = join(directory, "uninitialized.db");
  const queries = [];
  let body = '{"11":"Alpha","12":"Beta","13":"Gamma","14":"Delta","not-a-player":"Ignored"}';
  let etag = '"first"';
  const server = createServer((request, response) => {
    queries.push({ url: new URL(request.url, "http://localhost"), etag: request.headers["if-none-match"] });
    if (request.headers["if-none-match"] === etag) return response.writeHead(304).end();
    response.setHeader("etag", etag);
    response.setHeader("content-encoding", "gzip");
    response.end(gzipSync(body));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const url = "http://127.0.0.1:" + server.address().port + "/index.json?fixture=1";
  async function run(dbPath, flags = [], overrides = {}) {
    const { stdout } = await execFileAsync(rustBackendBinary(),
      ["sync-nickname-index", "seasonal", "--url", url, ...flags], { env: {
        ...process.env, ...seasonalEnv, PROGRESSION_SQLITE_PATH: dbPath,
        SEASONAL_ENABLED: "false", SEASONAL_ENDS_AT: "", ...overrides,
      } });
    return JSON.parse(stdout);
  }
  function snapshot(path, includeTimes = false) {
    const db = new DatabaseSync(path, { readOnly: true });
    try {
      return [
        ...["seasonal_player_index", "seasonal_player_index_previous", "seasonal_player_index_next"].map((table) =>
          db.prepare("SELECT " + (includeTimes ? "*" : "cycle_id,aid,nickname,nickname_lower") +
            " FROM " + table + " ORDER BY cycle_id,aid").all()),
        db.prepare("SELECT * FROM seasonal_player_index_meta " +
          (includeTimes ? "" : "WHERE key NOT IN ('synced_at', 'last_poll_at', 'duration_ms') ") +
          "ORDER BY cycle_id,key").all(),
      ];
    } finally { db.close(); }
  }
  try {
    await assert.rejects(run(absentDb), /must already be initialized/);
    const { stat } = await import("node:fs/promises");
    await assert.rejects(stat(absentDb), { code: "ENOENT" });
    for (const overrides of [
      { SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "false" },
      { SEASONAL_COLLECTION_SOURCE: "operator" },
      { SEASONAL_ENDS_AT: "2026-03-01T00:00:00Z" },
    ]) {
      await assert.rejects(run(absentDb, ["--dry-run"], overrides), /not collector-ready/);
    }
    assert.equal(queries.length, 0);
    const dry = await run(absentDb, ["--dry-run"]);
    assert.equal(dry.sourceRows, 5);
    assert.deepEqual([dry.mode,dry.cycleId,dry.lastPollAt,dry.publishedAt], ["seasonal",cycleId,null,null]);
    await assert.rejects(stat(absentDb), { code: "ENOENT" });
    const create = new DatabaseSync(rustDb);
    create.exec("CREATE TABLE player_profiles (mode TEXT, cycle_id TEXT, aid INTEGER)");
    create.close();

    await launch(oldDb, url);
    const first = await run(rustDb);
    assert.equal(first.inserted, 4);
    assert.equal(first.skipped, 1);
    const metadata = key => Number(snapshot(rustDb, true)[3].find(row => row.cycle_id === cycleId && row.key === key)?.value);
    assert.equal(first.mode, "seasonal");
    assert.equal(first.cycleId, cycleId);
    assert.equal(first.publishedAt, metadata("synced_at"));
    assert.equal(first.lastPollAt, metadata("last_poll_at"));
    assert.deepEqual(snapshot(rustDb), snapshot(oldDb));
    assert.ok(queries.every(({ url: target }) =>
      target.searchParams.get("fixture") === "1" && /^[0-9]+$/.test(target.searchParams.get("v"))));

    for (const path of [oldDb, rustDb]) {
      const db = new DatabaseSync(path);
      for (const table of ["seasonal_player_index", "seasonal_player_index_previous", "seasonal_player_index_next"]) {
        db.prepare("INSERT INTO " + table + " VALUES ('archive',11,'Archive','archive',123)").run();
      }
      db.prepare("INSERT INTO seasonal_player_index_meta VALUES ('archive','etag','old-validator')").run();
      db.prepare("INSERT INTO seasonal_player_index_previous VALUES (?,11,'Reserve','reserve',122)").run(cycleId);
      if (path === oldDb) {
        db.prepare("INSERT INTO player_profiles " +
          "(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,experience,pmc_raids," +
          "scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at) " +
          "VALUES ('seasonal',?,11,'Alpha',1,1,1,1,1,1,1,1,1,1,1)").run(cycleId);
      } else {
        db.prepare("INSERT INTO player_profiles VALUES ('seasonal',?,11)").run(cycleId);
      }
      db.close();
    }

    const dryPoll = await run(rustDb, ["--dry-run"]);
    assert.deepEqual([dryPoll.unchanged,dryPoll.lastPollAt,dryPoll.publishedAt], [true,null,null]);
    assert.equal(metadata("last_poll_at"), first.lastPollAt);
    const poll = await run(rustDb);
    assert.equal(poll.unchanged, true);
    assert.equal(poll.cycleId, cycleId);
    assert.equal(poll.lastPollAt, metadata("last_poll_at"));
    assert.equal(poll.publishedAt, null);
    assert.equal(first.publishedAt, metadata("synced_at"));
    assert.equal(queries.at(-1).etag, etag);
    await launch(oldDb, url);
    assert.deepEqual(snapshot(rustDb), snapshot(oldDb));
    const saved = snapshot(rustDb, true);
    etag = '"second"';
    body = '{"15":"Partial"}';
    await assert.rejects(run(rustDb, ["--force"]), /appears truncated/);
    body = '{"15":"Broken","16":';
    await assert.rejects(run(rustDb, ["--force"]));
    assert.deepEqual(snapshot(rustDb, true), saved);

    body = '{"15":"Replacement","16":"Next"}';
    await launch(oldDb, url, "--force");
    assert.equal((await run(rustDb, ["--force"])).inserted, 2);
    const after = snapshot(rustDb);
    assert.deepEqual(after, snapshot(oldDb));
    assert.deepEqual(after[0].filter((row) => row.cycle_id === cycleId).map((row) => row.aid), [11, 15, 16]);
    const afterWithTimes = snapshot(rustDb, true);
    for (let i = 0; i < 4; i++) {
      assert.deepEqual(afterWithTimes[i].filter((row) => row.cycle_id === "archive"),
        saved[i].filter((row) => row.cycle_id === "archive"));
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    removeClosedFixture(t, directory);
  }
});
