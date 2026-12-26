/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- Node's direct TypeScript runner requires explicit .ts imports.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { createSystemMetricsStore, parseSystemMetricSample } from "../lib/admin/system-metrics.ts";

const MINUTE = 60_000;
const DAY = 86_400_000;

function sample(overrides = {}) {
  return {
    uptimeSeconds: 100,
    load1: 0.5,
    load5: 0.4,
    load15: 0.3,
    cpuUser: 25,
    cpuNice: 0,
    cpuSystem: 25,
    cpuIdle: 50,
    cpuIowait: 0,
    cpuIrq: 0,
    cpuSoftirq: 0,
    cpuSteal: 0,
    memoryTotalBytes: 1_000,
    memoryAvailableBytes: 400,
    swapTotalBytes: 200,
    swapFreeBytes: 150,
    diskTotalBytes: 10_000,
    diskUsedBytes: 6_000,
    diskAvailableBytes: 3_500,
    diskReadSectors: 1_000,
    diskWriteSectors: 2_000,
    networkRxBytes: 10_000,
    networkTxBytes: 20_000,
    ...overrides,
  };
}

test("system metrics validate numeric host samples", () => {
  assert.deepEqual(parseSystemMetricSample(sample()), sample());
  assert.equal(parseSystemMetricSample({ ...sample(), memoryAvailableBytes: 2_000 }), null);
  assert.equal(parseSystemMetricSample({ ...sample(), cpuIdle: Number.NaN }), null);
  assert.equal(parseSystemMetricSample({ ...sample(), diskTotalBytes: 0 }), null);
});

test("system metrics derive CPU, disk, network, and memory values from counters", () => {
  const db = new DatabaseSync(":memory:");
  const store = createSystemMetricsStore(db);
  const now = 100 * DAY;
  const first = store.record(sample(), now);
  assert.equal(first.cpuPercent, null);
  assert.equal(first.memoryUsedBytes, 600);
  assert.equal(first.memoryPercent, 60);
  assert.equal(first.swapPercent, 25);
  assert.equal(first.diskPercent, 60);

  const second = store.record(sample({
    uptimeSeconds: 160,
    cpuUser: 45,
    cpuSystem: 45,
    cpuIdle: 110,
    diskReadSectors: 1_120,
    diskWriteSectors: 2_240,
    networkRxBytes: 16_000,
    networkTxBytes: 32_000,
  }), now + MINUTE);
  assert.equal(second.cpuPercent, 40);
  assert.equal(second.diskReadBytesPerSecond, 1_024);
  assert.equal(second.diskWriteBytesPerSecond, 2_048);
  assert.equal(second.networkRxBytesPerSecond, 100);
  assert.equal(second.networkTxBytesPerSecond, 200);
});

test("system metrics aggregate ranges and discard rates after a reboot or long gap", () => {
  const db = new DatabaseSync(":memory:");
  const store = createSystemMetricsStore(db);
  const now = 200 * DAY;
  store.record(sample(), now - 20 * MINUTE);
  const restarted = store.record(sample({ uptimeSeconds: 10, cpuUser: 1, cpuSystem: 1, cpuIdle: 2 }), now);
  assert.equal(restarted.cpuPercent, null);
  assert.equal(restarted.networkRxBytesPerSecond, null);

  const range = store.range("24h", now);
  assert.equal(range.sampleCount, 2);
  assert.equal(range.points.length, 2);
  assert.equal(range.latest?.at, now);
  assert.equal(range.from, now - DAY);
});

test("system metrics retain 90 days and API keeps reads admin-only", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createSystemMetricsStore(db);
  const now = 300 * DAY;
  store.record(sample(), now - 91 * DAY);
  store.record(sample({ uptimeSeconds: 200 }), now - DAY);
  assert.equal(store.cleanup(now), 1);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM system_metric_samples").get().n, 1);

  const route = await readFile("app/api/admin/system-metrics/route.ts", "utf8");
  assert.match(route, /export async function GET[\s\S]*?requireAdmin\(\)/);
  assert.match(route, /timingSafeEqual/);
  assert.match(route, /authorization\.startsWith\("Bearer "\)/);
  assert.match(route, /export async function POST/);
  assert.match(route, /status: 204/);
});

// The POST already refused a token under 32 characters, but the GET answered
// `configured: true` for that same value, so the dashboard's "collector is not
// configured" notice stayed hidden exactly when the collector started failing.
// One helper now owns the floor. Each claim below is bounded to the declaration
// it is about, the way tests/profile-ui.test.mjs slices a source file, because an
// unbounded gap only proves two tokens co-occur somewhere in the file.
test("a short ingest token reads as unconfigured and the POST refusal shares that verdict", async () => {
  const route = await readFile("app/api/admin/system-metrics/route.ts", "utf8");
  const helper = route.indexOf("function collectorConfigured(): boolean {");
  const get = route.indexOf("export async function GET(");
  const post = route.indexOf("export async function POST(");
  assert.ok(helper >= 0, "the 32-character floor must live in one shared collectorConfigured() helper");
  assert.ok(get > helper && post > get, "GET and POST must both read the helper");

  // The helper only reads the env var, so its own return expression runs here
  // against a driven env rather than being pattern-matched. Same slice-then-run
  // shape tests/stored-profile-risk.test.mjs uses on a route block.
  const expression = route.slice(helper, get).match(/return ([^;]+);/);
  assert.ok(expression, "collectorConfigured() must return a single expression");
  const collectorConfigured = new Function("process", `return ${expression[1]}`);

  const previous = process.env.SYSTEM_METRICS_INGEST_TOKEN;
  try {
    // Same 32-character floor as lib/operator-auth.ts, measured after the trim
    // the POST compares the bearer token against.
    for (const token of [undefined, "", "1", "c".repeat(31), `  ${"c".repeat(31)}  `]) {
      if (token === undefined) delete process.env.SYSTEM_METRICS_INGEST_TOKEN;
      else process.env.SYSTEM_METRICS_INGEST_TOKEN = token;
      assert.equal(collectorConfigured(process), false, `${token === undefined ? "an unset" : `a ${token.trim().length}-character`} token must read as unconfigured`);
    }
    process.env.SYSTEM_METRICS_INGEST_TOKEN = "c".repeat(32);
    assert.equal(collectorConfigured(process), true, "a 32-character token must read as configured");
  } finally {
    if (previous === undefined) delete process.env.SYSTEM_METRICS_INGEST_TOKEN;
    else process.env.SYSTEM_METRICS_INGEST_TOKEN = previous;
  }

  // Both GET response shapes and the POST guard take that verdict rather than
  // re-deriving one from the env var, which is the divergence this test exists for.
  const getBody = route.slice(get, post);
  assert.equal((getBody.match(/configured: collectorConfigured\(\)/g) ?? []).length, 2, "both GET response shapes must report the verdict the POST gates on");
  assert.match(route.slice(post), /if \(!collectorConfigured\(\)\) return NextResponse\.json\(\{ error: "collector_not_configured" \}, \{ status: 503/, "the POST refusal must come from the same helper");
  assert.doesNotMatch(route, /Boolean\(process\.env\.SYSTEM_METRICS_INGEST_TOKEN\)|expected\.length < 32/, "neither handler may re-derive the floor from the env var");
});

// A failed initialization caches its `null` for the life of the process unless the
// promise is cleared, so the probe runs in a child process with a controlled clock.
function runInitializationProbe(source: string) {
  const directory = mkdtempSync(join(tmpdir(), "system-metrics-init-"));
  try {
    const result = spawnSync(process.execPath, ["--experimental-strip-types", "--input-type=module", "-e", `
      import assert from "node:assert/strict";
      import { DatabaseSync } from "node:sqlite";
      import { getSystemMetricsStore } from ${JSON.stringify(new URL("../lib/admin/system-metrics.ts", import.meta.url).href)};
      const errors = [];
      console.warn = (message) => errors.push(message);
      let now = Date.now();
      Date.now = () => now;
      ${source}
    `], {
      encoding: "utf8",
      timeout: 20_000,
      env: { ...process.env, SYSTEM_METRICS_SQLITE_PATH: join(directory, "system-metrics.db") },
    });
    assert.equal(result.status, 0, result.error?.message ?? result.stderr);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test("a failed system metrics open is retried after the cooldown instead of staying unavailable", () => {
  runInitializationProbe(`
    const exec = DatabaseSync.prototype.exec;
    let attempts = 0;
    let failedDb;
    DatabaseSync.prototype.exec = function(sql) {
      attempts += 1;
      if (attempts === 1) {
        failedDb = this;
        throw new Error("probe: schema initialization failed");
      }
      return exec.call(this, sql);
    };
    assert.equal(await getSystemMetricsStore(), null);
    assert.match(errors[0], /system metrics unavailable/);
    assert.equal(await getSystemMetricsStore(), null, "requests during the cooldown must not retry");
    assert.equal(attempts, 1, "the cooldown must not reopen the database");
    assert.equal(errors.length, 1, "the failure is reported once per process");
    DatabaseSync.prototype.exec = exec;
    now += 30_000;
    const [first, second] = await Promise.all([getSystemMetricsStore(), getSystemMetricsStore()]);
    assert.ok(first, "system metrics must recover without restarting the process");
    assert.equal(first, second, "the recovered store is shared");
    first.record({
      uptimeSeconds: 100, load1: 0.5, load5: 0.4, load15: 0.3,
      cpuUser: 25, cpuNice: 0, cpuSystem: 25, cpuIdle: 50, cpuIowait: 0, cpuIrq: 0, cpuSoftirq: 0, cpuSteal: 0,
      memoryTotalBytes: 1_000, memoryAvailableBytes: 400, swapTotalBytes: 200, swapFreeBytes: 150,
      diskTotalBytes: 10_000, diskUsedBytes: 6_000, diskAvailableBytes: 3_500,
      diskReadSectors: 1_000, diskWriteSectors: 2_000, networkRxBytes: 10_000, networkTxBytes: 20_000,
    }, now);
    assert.equal(first.range("24h", now).sampleCount, 1);
    assert.throws(() => failedDb.prepare("SELECT 1"), /not open|closed/i, "the failed handle must be closed");
  `);
});

test("Linux collector reads aggregate counters and posts only with its bearer token", async () => {
  const collector = await readFile("scripts/system-metrics-collect.sh", "utf8");
  assert.match(collector, /^#!\/usr\/bin\/env bash/);
  assert.match(collector, /< \/proc\/stat/);
  assert.match(collector, /\/proc\/meminfo/);
  assert.match(collector, /\/proc\/net\/dev/);
  assert.match(collector, /printf 'Authorization: Bearer %s\\n' "\$SYSTEM_METRICS_INGEST_TOKEN" \| curl/);
  assert.match(collector, /--header @-/);
  assert.match(collector, /SYSTEM_METRICS_ENDPOINT/);
  assert.doesNotMatch(collector, /docker\.sock|ps aux|journalctl/);
});

test("Rust system metrics ingests collector samples and matches the current admin dashboard data", async () => {
  const { existsSync } = await import("node:fs");
  const { SignJWT } = await import("jose");
  const { setTimeout: delay } = await import("node:timers/promises");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const dir=mkdtempSync(join(tmpdir(),"rust-system-metrics-"));
  const path=join(dir,"metrics.db");
  const key="system-metrics-session-0123456789-abcdefghijk";
  const ingest="synthetic-ingest-token-0123456789-abcdefghijk";
  const config={NODE_ENV:"production",AUTH_SECRET:key,ADMIN_GOOGLE_SUB:"site-operator",
    SYSTEM_METRICS_SQLITE_PATH:path,SYSTEM_METRICS_INGEST_TOKEN:"  "+ingest+"  "};
  const principal=(sub)=>new SignJWT({sub}).setProtectedHeader({alg:"HS256"}).setExpirationTime("10m")
    .sign(new TextEncoder().encode(key));
  const owner=await principal("site-operator");
  const reader=await principal("site-reader");
  const oldDb=new DatabaseSync(":memory:");
  const old=createSystemMetricsStore(oldDb);
  let runtime, shortened, db;
  try {
    runtime=await startRustBackend(config);
    const endpoint=(r=runtime)=>r.base+"/api/admin/system-metrics";
    const get=(token,query="?period=15m",r=runtime)=>fetch(endpoint(r)+query,
      {headers:token?{cookie:"session="+token}:{},redirect:"manual"});
    const post=(data,token,r=runtime)=>fetch(endpoint(r),{method:"POST",
      headers:{authorization:"Bearer "+token,"content-type":"application/json"},
      body:typeof data==="string"?data:JSON.stringify(data)});
    const assertError=async(response,status,error)=>{
      assert.equal(response.status,status);
      assert.equal(response.headers.get("cache-control"),"no-store");
      assert.deepEqual(await response.json(),{error});
    };
    await assertError(await get(null),401,"admin_access_denied");
    await assertError(await get(reader),403,"admin_access_denied");
    await assertError(await get(owner,"?period=bogus"),400,"invalid_query");
    await assertError(await post(sample(),"not-a-collector"),401,"collector_access_denied");
    await assertError(await post("{malformed",ingest),400,"invalid_json");
    await assertError(await post(sample({memoryAvailableBytes:2000}),ingest),400,"invalid_sample");
    assert.deepEqual(await (await get(owner)).json(),{available:false,configured:true,
      reason:"storage_unavailable",latest:null,points:[]});
    assert.equal(existsSync(path),false,"mere reads and rejected samples must not create storage");

    const inputs=[sample(),sample({uptimeSeconds:160,cpuUser:45,cpuSystem:45,cpuIdle:110,
      diskReadSectors:1120,diskWriteSectors:2240,networkRxBytes:16000,networkTxBytes:32000}),
      sample({uptimeSeconds:10,cpuUser:1,cpuSystem:1,cpuIdle:2})];
    for(const input of inputs){
      await delay(20);
      const accepted=await post(input,ingest);
      assert.equal(accepted.status,204);
      assert.equal(accepted.headers.get("x-robots-tag"),"noindex");
      db??=new DatabaseSync(path);
      const at=db.prepare("SELECT MAX(occurred_at) AS at FROM system_metric_samples").get().at;
      old.record(input,at);
      const latest=await(await get(owner)).json();
      assert.deepEqual(latest,{available:true,configured:true,...old.range("15m",latest.to)});
    }
    const last=await(await get(owner)).json();
    assert.equal(last.latest.cpuPercent,null,"a reboot leaves no rate across that boundary");
    const columns=db.prepare("SELECT name FROM pragma_table_info('system_metric_samples')").all()
      .map(row=>row.name).filter(name=>name!=="occurred_at").join(",");
    db.prepare("INSERT INTO system_metric_samples(occurred_at,"+columns+") SELECT ?,"+columns+
      " FROM system_metric_samples ORDER BY occurred_at DESC LIMIT 1").run(Date.now()-91*DAY);
    db.exec("UPDATE system_metrics_meta SET value='0' WHERE key='last_cleanup_at'");
    assert.equal((await post(sample({uptimeSeconds:200}),ingest)).status,204);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM system_metric_samples WHERE occurred_at<?").get(Date.now()-90*DAY).n,0);
    db.exec("BEGIN IMMEDIATE");
    try { await assertError(await post(sample(),ingest),503,"storage_unavailable"); }
    finally { db.exec("ROLLBACK"); }
    assert.equal((await post(sample(),ingest)).status,204);
    const methods=await fetch(endpoint(),{method:"OPTIONS"});
    assert.equal(methods.headers.get("allow"),"GET, HEAD, OPTIONS, POST");

    shortened=await startRustBackend({...config,SYSTEM_METRICS_INGEST_TOKEN:"tiny"});
    await assertError(await post(sample(),"tiny",shortened),503,"collector_not_configured");
    const ready=await(await get(owner,"?period=7d",shortened)).json();
    assert.equal(ready.available,true);
    assert.equal(ready.configured,false);
  } finally {
    await shortened?.stop();
    await runtime?.stop();
    db?.close();
    oldDb.close();
    rmSync(dir,{recursive:true,force:true});
  }
});
