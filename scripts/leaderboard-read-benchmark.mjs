import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { Agent, get } from "node:http";
import { brotliDecompress, gunzip, inflate } from "node:zlib";
import { promisify } from "node:util";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as pause } from "node:timers/promises";
import { diagnosticStream, stopOwnedChild, validateIsolation } from "./benchmark-rust-persistent-http.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";

const route = "/api/leaderboard";
const revision = "9abbf2eef1cf7e4bbb069c34200327d772946aab";
const backends = ["typescript", "rust"];
const playersPerScope = 8000;
const modes = [["regular"], ["pve"], ["arena", "blastGang"], ["pvp-season"]];
const groups = modes.flatMap(([mode, arenaMode]) => [null, "25"].map(limit => {
  const query = new URLSearchParams({ mode });
  if (arenaMode) query.set("arenaMode", arenaMode);
  if (limit) { query.set("sort", "kd"); query.set("limit", limit); }
  return { mode, query: query.toString(), limit: Number(limit ?? 500) };
}));
const hash = body => createHash("sha256").update(JSON.stringify(body, (_key, value) =>
  value && typeof value === "object" && !Array.isArray(value)
    ? Object.fromEntries(Object.keys(value).sort().map(key => [key, value[key]]))
    : value)).digest("hex");

async function fixture(directory, epochMs, candidatesPerScope = playersPerScope) {
  const paths = { SQLITE_PATH: join(directory, "players.db"),
    PROGRESSION_SQLITE_PATH: join(directory, "progression.db"), LEADERBOARD_SQLITE_PATH: join(directory, "leaderboards.db") };
  const { leaderboardScopeConfigs } = await import("../lib/leaderboard/config.ts");
  const { initializeLeaderboardSchema, publishLeaderboardScope } = await import("../lib/leaderboard/publication.ts");
  const { materializeCandidate } = await import("../lib/leaderboard/materialize.ts");
  const players = new DatabaseSync(paths.SQLITE_PATH);
  try { players.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); INSERT INTO excluded_players VALUES(1)"); }
  finally { players.close(); }
  const progression = new DatabaseSync(paths.PROGRESSION_SQLITE_PATH);
  try { progression.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); INSERT INTO excluded_players VALUES(2); CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,confirmed_banned INTEGER); INSERT INTO player_profiles VALUES ('seasonal','cycle-1',3,1)"); }
  finally { progression.close(); }
  const publication = new DatabaseSync(paths.LEADERBOARD_SQLITE_PATH);
  try {
    initializeLeaderboardSchema(publication);
    const formula = { killsWeight: 0.4, kdWeight: 0.3, killsPerMatchWeight: 0.3, smoothing: 20,
      referenceTotalKills: 500, referenceKillsPerMatch: 1, referenceDeathsPerMatch: 0.5 };
    const configs = leaderboardScopeConfigs();
    const scopes = configs.filter(config => config.mode !== "arena" || config.arenaMode === "blastGang");
    assert.equal(scopes.length, modes.length);
    const arenaTabs = configs.filter(config => config.mode === "arena").map(config => ({
      mode: config.arenaMode, knownMatchProfiles: config.arenaMode === "blastGang" ? candidatesPerScope : 0,
    }));
    for (const config of scopes) {
      const candidates = Array.from({ length: candidatesPerScope }, (_value, index) => materializeCandidate({
        aid: index + 1, nickname: `Bench player ${index + 1}`, sourceUpdatedAt: epochMs, parserVersion: 0,
        activityAt: epochMs, activitySource: "skill", matches: 50 + index % 425,
        kills: 300 + index % 551, deaths: 21 + index % 191, hours: 500 + index % 1571,
        currentArp: 900 + index % 850, bestArp: 1250 + index % 1101, prestige: index % 5,
      }, { config, formula }));
      publishLeaderboardScope(publication, config.scope, { formulaVersion: 2, params: { ...config, formula },
        meta: { arenaTabs: config.mode === "arena" ? arenaTabs : null } },
        candidates.map(candidate => candidate.member), candidates.flatMap(candidate => candidate.orders), epochMs, epochMs);
    }
  } finally { publication.close(); }
  return paths;
}

function validateSample(sample, group) {
  assert.equal(sample.status, 200);
  assert.equal(sample.cacheControl, "private, no-store");
  assert.match(sample.contentType, /^application\/json(?:$|;)/);
  assert.equal(sample.rows, group.limit);
  assert.equal(sample.mode, group.mode);
  assert.ok(sample.rankedCount >= playersPerScope - 3 && sample.rankedCount <= playersPerScope);
  assert.match(sample.hash, /^[a-f0-9]{64}$/);
  assert.ok(Number.isFinite(sample.totalMs) && sample.totalMs >= 0);
  assert.ok(Number.isSafeInteger(sample.wireBytes) && sample.wireBytes > 0);
}

const contentDecoders = { br: promisify(brotliDecompress), gzip: promisify(gunzip), deflate: promisify(inflate) };

function readHttp(url, signal, agent) {
  return new Promise((resolve,reject)=>{
    const request=get(url,{signal,agent,headers:{"accept-encoding":"br,gzip"}},response=>{
      const chunks=[];
      let size=0;
      response.on("error",reject);
      response.on("data",chunk=>{
        size+=chunk.length;
        if(size>4*1024**2) response.destroy(new Error("leaderboard response exceeds the fixture size limit"));
        else chunks.push(chunk);
      });
      response.on("end",()=>resolve({status:response.statusCode,headers:response.headers,bytes:Buffer.concat(chunks)}));
    });
    request.on("error",reject);
  });
}

async function decodeLeaderboard(response) {
  const {headers,bytes}=response;
  const encoding=headers["content-encoding"]??null;
  const codings=encoding?.split(",").map(value=>value.trim().toLowerCase())??[];
  let body=bytes;
  try {
    for(const coding of codings.toReversed()){
      assert.ok(Object.hasOwn(contentDecoders,coding),"unexpected content coding: "+coding);
      body=await contentDecoders[coding](body,{maxOutputLength:4*1024**2});
    }
    return JSON.parse(body.toString("utf8"));
  } catch(error) {
    console.error(JSON.stringify({event:"leaderboard_wire_decode_failed",status:response.status,encoding,
      contentType:headers["content-type"]??null,rawBytes:bytes.length,rawPrefix:bytes.subarray(0,8).toString("hex"),
      decodedBytes:body.length,decodedPrefix:body.subarray(0,8).toString("hex"),problem:String(error)}));
    throw error;
  }
}

const leaderboardSettings = { LEADERBOARD_ENABLED: "true", LEADERBOARD_ACTIVITY_CUTOFF_MS: "100",
  LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100", SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "cycle-1",
  SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z", SEASONAL_COLLECTION_SOURCE: "operator",
  SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json" };

async function verifyFixture() {
  const directory = mkdtempSync(join(tmpdir(), "leaderboard-benchmark-check-"));
  Object.assign(process.env, leaderboardSettings);
  try {
    const paths = await fixture(directory, Date.now(), 32);
    const db = new DatabaseSync(paths.LEADERBOARD_SQLITE_PATH, { readOnly: true });
    try {
      const counts = db.prepare("SELECT COUNT(*) AS count FROM leaderboard_members GROUP BY scope ORDER BY scope").all();
      assert.deepEqual(counts.map(row => row.count), [32, 32, 32, 32]);
      return { scopes: counts.length, membersPerScope: counts[0].count };
    } finally { db.close(); }
  } finally { rmSync(directory, { recursive: true, force: true }); }
}

async function measure(backend) {
  assert.ok(backends.includes(backend));
  assert.equal(process.platform, "linux");
  assert.equal(process.env.BENCHMARK_LEADERBOARD_ISOLATED, "1");
  assert.equal(process.env.NODE_ENV, "production");
  assert.ok(existsSync("/.dockerenv") && existsSync("server.js"));
  validateIsolation(snapshotContainerResources());
  assert.equal(process.env.BENCHMARK_SOURCE_REVISION, revision);
  const imageId = process.env.BENCHMARK_IMAGE_ID;
  assert.match(imageId, /^sha256:[a-f0-9]{64}$/);
  const epochMs = Number(process.env.BENCHMARK_EPOCH_MS);
  assert.ok(Number.isSafeInteger(epochMs) && epochMs > 0);
  const native = backend === "rust";
  Object.assign(process.env, leaderboardSettings);
  const directory = mkdtempSync(join(tmpdir(), "leaderboard-benchmark-"));
  const paths = await fixture(directory, epochMs);
  const env = { ...process.env, ...paths, WEB_BACKGROUND_WORKERS: "false", PORT: "3000", HOSTNAME: "127.0.0.1",
    LEADERBOARD_API_UPSTREAM: native ? "web:3001" : "web:3000", AXIS_STATISTICS_API_UPSTREAM: "web:3000",
    RUST_API_BIND: "127.0.0.1:3001" };
  const child = spawn(process.execPath, ["scripts/start-web.mjs"], { env, stdio:["ignore","pipe","pipe"] });
  const record = { child, exited:false, error:null, startup:[], jobs:[] };
  record.closed = new Promise(done => {
    child.once("error", error => { record.error=error; });
    child.once("close", (code, signal) => { record.exited=true; done({code,signal}); });
  });
  for (const stream of [child.stdout,child.stderr]) {
    const collect = diagnosticStream(record);
    stream.on("data", chunk => { process.stderr.write(chunk); collect(chunk); });
  }
  const cancellation = new AbortController();
  const cancel = () => cancellation.abort();
  process.on("SIGTERM",cancel);
  process.on("SIGINT",cancel);
  const local = port => "http://127.0.0.1:" + port;
  const results = [];
  const agent = new Agent({ keepAlive: true, maxSockets: 1 });
  try {
    for (const port of native ? [3000,3001] : [3000]) {
      const deadline = performance.now() + 60_000;
      let ready = false;
      while (!ready && performance.now()<deadline) {
        cancellation.signal.throwIfAborted();
        assert.ifError(record.error);
        assert.equal(record.exited,false);
        try {
          const response=await fetch(local(port)+"/healthz",{signal:AbortSignal.timeout(1000)});
          await response.body?.cancel();
          ready=response.status===200;
        } catch { /* Wait for the owned listener only. */ }
        if (!ready) await pause(50);
      }
      assert.ok(ready, "health check failed for " + port);
    }
    const url = local(native ? 3001 : 3000) + route;
    let firstRequest = true;
    async function sample(group) {
      if (!firstRequest) await pause(125, undefined, { signal: cancellation.signal });
      firstRequest = false;
      const signal = AbortSignal.any([cancellation.signal, AbortSignal.timeout(10_000)]);
      const started = performance.now();
      const response = await readHttp(url + "?" + group.query, signal, agent);
      const body = await decodeLeaderboard(response);
      const totalMs = performance.now() - started;
      assert.equal(response.status, 200, JSON.stringify(body));
      assert.equal(body.subject, null);
      assert.equal(body.around, null);
      const result = { status: response.status, mode: body.meta.mode, rows: body.top.length,
        rankedCount: body.meta.rankedCount, hash: hash(body), totalMs, wireBytes: response.bytes.length,
        encoding: response.headers["content-encoding"] ?? null,
        cacheControl: response.headers["cache-control"], contentType: response.headers["content-type"] };
      validateSample(result, group);
      return result;
    }
    for (const group of groups) {
      const initial = await sample(group);
      const samples = [];
      for (let i = 0; i < 20; i++) samples.push(await sample(group));
      results.push({ ...group, initial, samples });
    }
  } finally {
    try { await stopOwnedChild(record); }
    finally { agent.destroy(); process.off("SIGTERM", cancel); process.off("SIGINT", cancel); }
  }
  const resources = snapshotContainerResources();
  validateIsolation(resources);
  return { backend, revision, imageId, epochMs, playersPerScope, results, resources };
}

function summarize(output) {
  const read = file => JSON.parse(readFileSync(join(output, file), "utf8"));
  let identity;
  return [1, 2].map(round => {
    const [typescript, rust] = backends.map(backend => {
      const stem = "leaderboard-round" + round + "-" + backend;
      const run = read(stem + ".json"), container = read(stem + ".inspect.json");
      const key = [run.revision, run.imageId, run.epochMs];
      identity ??= key;
      assert.deepEqual(key, identity);
      assert.equal(run.revision, revision);
      assert.match(run.imageId, /^sha256:[a-f0-9]{64}$/);
      assert.equal(run.backend, backend);
      assert.equal(run.playersPerScope, playersPerScope);
      assert.deepEqual([container.sourceRevision, container.imageId], key.slice(0, 2));
      assert.deepEqual([container.exitCode, container.oomKilled, container.network, container.readOnly], [0, false, "none", true]);
      validateIsolation(run.resources);
      assert.equal(run.results.length, groups.length);
      return run;
    });
    const quantiles = result => {
      const times = result.samples.map(sample => sample.totalMs).sort((a, b) => a - b);
      const wire = result.samples.map(sample => sample.wireBytes).sort((a, b) => a - b);
      return { initialMs: result.initial.totalMs, p50Ms: times[9], p95Ms: times[18], medianWireBytes: wire[9] };
    };
    const results = groups.map((group, index) => {
      const ts = typescript.results[index], rs = rust.results[index];
      for (const result of [ts, rs]) {
        assert.equal(result.query, group.query);
        assert.equal(result.samples.length, 20);
        for (const sample of [result.initial, ...result.samples]) {
          validateSample(sample, group);
          assert.equal(sample.hash, ts.initial.hash, group.query);
        }
      }
      return { ...group, typescript: quantiles(ts), rust: quantiles(rs) };
    });
    return { round, revision, imageId: identity[1], epochMs: identity[2], playersPerScope, results };
  });
}

const [mode, output] = process.argv.slice(2);
const result = mode === "--summarize" ? summarize(output) : mode === "--verify-fixture" ? await verifyFixture() : await measure(mode);
console.log(JSON.stringify(result, null, 2));
