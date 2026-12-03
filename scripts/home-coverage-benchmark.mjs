import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as pause } from "node:timers/promises";
import { diagnosticStream, stopOwnedChild, validateIsolation } from "./benchmark-rust-persistent-http.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";

const route = "/api/home/coverage";
const backends = ["typescript", "rust"];
const rounds = [1, 2];
const cacheControl = "public, max-age=60, s-maxage=60";
const insertPlayers = "CREATE TABLE player_index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL); INSERT INTO player_index_meta VALUES('row_count','30000'),('synced_at','1796000000000');";
const insertProgression = "CREATE TABLE seasonal_player_index_meta(cycle_id TEXT,key TEXT,value TEXT,PRIMARY KEY(cycle_id,key)); INSERT INTO seasonal_player_index_meta VALUES('active','row_count','4200'),('active','synced_at','1796000005000'),('archive','row_count','10000'),('archive','synced_at','1796000004000');"
  + " CREATE TABLE home_coverage_counter_state(id INTEGER PRIMARY KEY,from_count INTEGER,to_count INTEGER,starts_at INTEGER,ends_at INTEGER); INSERT INTO home_coverage_counter_state VALUES(1,43000,44200,1796000000000,1796086400000);"
  + " CREATE TABLE upstream_ban_confirmations(aid INTEGER,cycle_id TEXT,PRIMARY KEY(aid,cycle_id));"
  + " WITH RECURSIVE seq(aid) AS (VALUES(15001) UNION ALL SELECT aid+1 FROM seq WHERE aid<45000) INSERT INTO upstream_ban_confirmations SELECT aid,'active' FROM seq; INSERT INTO upstream_ban_confirmations SELECT aid,'archive' FROM upstream_ban_confirmations WHERE aid<=15100;";
const insertBans = "CREATE TABLE banned_accounts(aid INTEGER PRIMARY KEY); WITH RECURSIVE seq(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM seq WHERE aid<30000) INSERT INTO banned_accounts SELECT aid FROM seq;";
const fixtureSha256 = createHash("sha256").update(JSON.stringify([insertPlayers,insertProgression,insertBans])).digest("hex");
const expected = { total:44200, syncedAt:1796000000000,
  counter:{from:43000,to:44200,startsAt:1796000000000,endsAt:1796086400000}, banned:45000 };

function fixture() {
  const directory = mkdtempSync(join(tmpdir(), "home-coverage-http-"));
  const values = { SQLITE_PATH: insertPlayers, PROGRESSION_SQLITE_PATH: insertProgression, BANS_SQLITE_PATH: insertBans };
  return Object.fromEntries(Object.entries(values).map(([name, sql]) => {
    const file = join(directory, name + ".db");
    const db = new DatabaseSync(file);
    try { db.exec(sql); } finally { db.close(); }
    return [name, file];
  }));
}

async function measure(backend) {
  assert.ok(backends.includes(backend));
  assert.equal(process.platform, "linux");
  assert.equal(process.env.BENCHMARK_RUST_HOME_COVERAGE_ISOLATED, "1");
  assert.equal(process.env.NODE_ENV, "production");
  assert.ok(existsSync("/.dockerenv") && existsSync("server.js"));
  validateIsolation(snapshotContainerResources());
  const revision = process.env.BENCHMARK_SOURCE_REVISION;
  const imageId = process.env.BENCHMARK_IMAGE_ID;
  assert.match(revision, /^[a-f0-9]{40}$/);
  assert.match(imageId, /^sha256:[a-f0-9]{64}$/);

  const native = backend === "rust";
  const env = {
    ...process.env, ...fixture(), WEB_BACKGROUND_WORKERS:"false", PORT:"3000", HOSTNAME:"127.0.0.1",
    RUST_API_BIND:"127.0.0.1:3001", HOME_COVERAGE_API_UPSTREAM:native ? "web:3001" : "web:3000",
    SEASONAL_API_UPSTREAM:"web:3000", HOME_SHOWCASE_API_UPSTREAM:"web:3000", ARENA_UI_UPSTREAM:"web:3000",
    PERSISTENT_POPULATION_API_UPSTREAM:"web:3000", AXIS_STATISTICS_API_UPSTREAM:"web:3000",
  };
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
  let cold, samples;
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
    async function sample() {
      const signal=AbortSignal.any([cancellation.signal,AbortSignal.timeout(10_000)]);
      const started=performance.now();
      const response=await fetch(url,{signal});
      const body=await response.json();
      const totalMs=performance.now()-started;
      const policy=response.headers.get("cache-control");
      assert.equal(response.status,200);
      assert.equal(policy,cacheControl);
      assert.deepEqual(body,expected);
      return {totalMs,status:response.status,body,policy};
    }
    cold=await sample();
    samples=[];
    for (let i=0;i<40;i++) samples.push(await sample());
  } finally {
    try { await stopOwnedChild(record); }
    finally { process.off("SIGTERM",cancel); process.off("SIGINT",cancel); }
  }
  const resources=snapshotContainerResources();
  validateIsolation(resources);
  return {backend,revision,imageId,fixtureSha256,route,cold,samples,resources};
}

function summarize(output) {
  const read=file=>JSON.parse(readFileSync(join(output,file),"utf8"));
  let identity;
  return rounds.map(round=>Object.fromEntries(backends.map(backend=>{
    const stem="coverage-round" + round + "-" + backend;
    const run=read(stem+".json"), container=read(stem+".inspect.json");
    identity??=[run.revision,run.imageId];
    assert.match(run.revision,/^[a-f0-9]{40}$/);
    assert.match(run.imageId,/^sha256:[a-f0-9]{64}$/);
    assert.deepEqual([run.revision,run.imageId],identity);
    assert.equal(run.backend,backend);
    assert.equal(run.route,route);
    assert.equal(run.fixtureSha256,fixtureSha256);
    assert.deepEqual([container.sourceRevision,container.imageId],identity);
    assert.deepEqual([container.exitCode,container.oomKilled,container.network,container.readOnly],[0,false,"none",true]);
    validateIsolation(run.resources);
    assert.equal(run.samples.length,40);
    for(const sample of [run.cold,...run.samples]) {
      assert.equal(sample.status,200);
      assert.equal(sample.policy,cacheControl);
      assert.deepEqual(sample.body,expected);
      assert.ok(Number.isFinite(sample.totalMs)&&sample.totalMs>=0);
    }
    const latencies=run.samples.map(sample=>sample.totalMs).sort((a,b)=>a-b);
    const quantile=q=>latencies[Math.ceil(latencies.length*q)-1];
    return [backend,{revision:run.revision,imageId:run.imageId,n:latencies.length,firstMs:run.cold.totalMs,
      p50Ms:quantile(.5),p95Ms:quantile(.95),peakBytes:run.resources.memory.peakBytes,cpuUs:run.resources.cpu.usageUs}];
  })));
}

const [mode, output] = process.argv.slice(2);
console.log(JSON.stringify(mode === "--summarize" ? summarize(output) : await measure(mode),null,2));
