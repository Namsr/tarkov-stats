import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { Agent, get } from "node:http";
import { brotliDecompress, gunzip, inflate } from "node:zlib";
import { promisify } from "node:util";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as pause } from "node:timers/promises";
import { diagnosticStream, stopOwnedChild, validateIsolation } from "./benchmark-rust-persistent-http.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";

const route = "/api/progression/timeline";
const backends = ["typescript", "rust"];
const rounds = [1, 2];
const policy = ["no-store", "0", "application/json"];
const fixtureSha256 = "fee3243e13bbd84510b1430ce895642c11d52a7e72f23af8160aee0cada2a3e6";
const modes = [["regular","persistent"],["pve","persistent"],["seasonal","s1"]];
const groups = modes.flatMap(([mode,cycle])=>["full","home"].map((view,index)=>({mode,cycle,view,prime:50+index,
  misses:Array.from({length:20},(_,i)=>(index ? 24 : 3)+i)})));

async function fixture() {
  const directory=mkdtempSync(join(tmpdir(),"timeline-benchmark-"));
  const paths=Object.fromEntries(["PROGRESSION_SQLITE_PATH","SQLITE_PATH","AVERAGE_PUBLICATION_SQLITE_PATH","ADMIN_ANALYTICS_SQLITE_PATH"]
    .map(name=>[name,join(directory,name+".db")]));
  Object.assign(process.env,paths);
  const db=new DatabaseSync(paths.PROGRESSION_SQLITE_PATH);
  const {seedTimelineFixture}=await import("./timeline-benchmark-fixture.mjs");
  try { seedTimelineFixture(db); } finally { db.close(); }
  const {writeStatisticsResponse}=await import("../lib/average-publication.ts");
  await writeStatisticsResponse("benchmark-initialize",{},Date.now());
  return paths;
}

function key(mode,cycle,aid){ return "statistics-v1:"+JSON.stringify(["progression-timeline-v2",mode,cycle,aid]); }
function validateSample(sample, group, aid) {
  assert.equal(sample.status,200);
  assert.deepEqual(sample.policy,policy);
  assert.match(sample.generation,/^[1-9]\d*$/);
  assert.equal(sample.aid,aid);
  assert.equal(sample.body.identity.mode,group.mode);
  assert.equal(sample.body.identity.cycleId,group.cycle);
  assert.equal(sample.body.identity.aid,aid);
  assert.ok(sample.body.metrics.xp.player.length >= 3);
  assert.equal("longTerm" in sample.body,group.view==="full");
  assert.ok(sample.encoding===null || sample.encoding.split(",").every(coding=>["br","gzip","deflate"].includes(coding.trim().toLowerCase())));
  assert.ok(Number.isSafeInteger(sample.wireBytes) && sample.wireBytes > 0);
  assert.ok(Number.isFinite(sample.totalMs)&&sample.totalMs>=0);
}

function throttleCounters() {
  const values = Object.fromEntries(readFileSync("/sys/fs/cgroup/cpu.stat", "utf8").trim().split("\n")
    .map(line => line.split(/\s+/)).map(([key, value]) => [key, Number(value)]));
  return {periods: values.nr_throttled, timeUs: values.throttled_usec};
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
        if(size>4*1024**2) response.destroy(new Error("timeline response exceeds the fixture size limit"));
        else chunks.push(chunk);
      });
      response.on("end",()=>resolve({status:response.statusCode,headers:response.headers,bytes:Buffer.concat(chunks)}));
    });
    request.on("error",reject);
  });
}

async function decodeTimeline(response) {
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
    console.error(JSON.stringify({event:"timeline_wire_decode_failed",status:response.status,encoding,
      contentType:headers["content-type"]??null,rawBytes:bytes.length,rawPrefix:bytes.subarray(0,8).toString("hex"),
      decodedBytes:body.length,decodedPrefix:body.subarray(0,8).toString("hex"),problem:String(error)}));
    throw error;
  }
}

async function measure(backend, periodUs) {
  assert.ok(backends.includes(backend));
  assert.equal(process.platform, "linux");
  assert.equal(process.env.BENCHMARK_RUST_TIMELINE_ISOLATED, "1");
  assert.equal(process.env.NODE_ENV, "production");
  assert.ok(existsSync("/.dockerenv") && existsSync("server.js"));
  const startingResources = snapshotContainerResources();
  validateIsolation(startingResources);
  assert.equal(startingResources.cpu.periodUs, periodUs);
  const revision = process.env.BENCHMARK_SOURCE_REVISION;
  const imageId = process.env.BENCHMARK_IMAGE_ID;
  assert.match(revision, /^[a-f0-9]{40}$/);
  assert.match(imageId, /^sha256:[a-f0-9]{64}$/);

  const native = backend === "rust";
  const paths=await fixture();
  const env = {
    ...process.env, ...paths, WEB_BACKGROUND_WORKERS:"false", PORT:"3000", HOSTNAME:"127.0.0.1",
    SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:"s1", SEASONAL_STARTS_AT:"2020-01-01T00:00:00Z",
    SEASONAL_COLLECTION_SOURCE:"operator", SEASONAL_UPSTREAM_CONTRACT:"direct_profile", SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json",
    RUST_API_BIND:"127.0.0.1:3001", PROGRESSION_TIMELINE_API_UPSTREAM:native ? "web:3001" : "web:3000",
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
  const results=[];
  const agent=new Agent({keepAlive:true,maxSockets:1});
  const cacheDb=new DatabaseSync(paths.AVERAGE_PUBLICATION_SQLITE_PATH,{readOnly:true,timeout:1000});
  const lookup=cacheDb.prepare("SELECT payload_json FROM statistics_response_cache WHERE cache_key=?");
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
    let previousStart;
    async function sample(group, aid, hit) {
      const identity=key(group.mode,group.cycle,aid);
      assert.equal(Boolean(lookup.get(identity)),hit,"unexpected durable cache state before request");
      const params=new URLSearchParams({mode:group.mode,cycle:group.cycle,aid:String(aid)});
      if (group.view==="home") params.set("view","home");
      const signal=AbortSignal.any([cancellation.signal,AbortSignal.timeout(30_000)]);
      const throttledBefore=throttleCounters().periods;
      const started=performance.now();
      const requestGapMs=previousStart === undefined ? null : started-previousStart;
      previousStart=started;
      const response=await readHttp(url+"?"+params,signal,agent);
      const body=await decodeTimeline(response);
      const totalMs=performance.now()-started;
      assert.equal(response.status,200,JSON.stringify(body).slice(0,512));
      const sample={aid,totalMs,requestGapMs,throttledPeriods:throttleCounters().periods-throttledBefore,wireBytes:response.bytes.length,status:response.status,body,encoding:response.headers["content-encoding"]??null,
        policy:["cache-control","x-statistics-stale","content-type"].map(name=>response.headers[name]??null),
        generation:response.headers["x-statistics-generated-at"]??null};
      validateSample(sample,group,aid);
      const durable=lookup.get(identity);
      assert.ok(durable,"missing durable timeline cache result");
      const saved=JSON.parse(durable.payload_json);
      assert.equal(String(saved.generatedAt),sample.generation);
      assert.equal(saved.value.status,"ready");
      assert.deepEqual(saved.value.timeline.identity,sample.body.identity);
      if(group.view==="full") assert.deepEqual(saved.value.timeline,body);
      return sample;
    }
    for(const group of groups){
      const before=throttleCounters();
      const prime=await sample(group,group.prime,false);
      const hits=[], misses=[];
      for(let i=0;i<20;i++) hits.push(await sample(group,group.prime,true));
      for(const aid of group.misses) misses.push(await sample(group,aid,false));
      for(const hit of hits){ assert.equal(hit.generation,prime.generation); assert.deepEqual(hit.body,prime.body); }
      const after=throttleCounters();
      results.push({mode:group.mode,view:group.view,prime,hits,misses,
        throttling:{periods:after.periods-before.periods,timeUs:after.timeUs-before.timeUs}});
    }
  } finally {
    try { await stopOwnedChild(record); }
    finally { agent.destroy(); cacheDb.close(); process.off("SIGTERM",cancel); process.off("SIGINT",cancel); }
  }
  const resources=snapshotContainerResources();
  validateIsolation(resources);
  return {backend,revision,imageId,fixtureSha256,route,periodUs,results,resources};
}

function summarize(output, periodUs) {
  const read=file=>JSON.parse(readFileSync(join(output,file),"utf8"));
  let identity;
  return rounds.map(round=>{
    const pair=backends.map(backend=>{
      const stem="timeline-round"+round+"-"+backend;
      const run=read(stem+".json"), container=read(stem+".inspect.json");
      identity??=[run.revision,run.imageId];
      assert.match(run.revision,/^[a-f0-9]{40}$/);
      assert.match(run.imageId,/^sha256:[a-f0-9]{64}$/);
      assert.deepEqual([run.revision,run.imageId],identity);
      assert.equal(run.backend,backend);
      assert.equal(run.route,route);
      assert.equal(run.periodUs,periodUs);
      assert.equal(run.fixtureSha256,fixtureSha256);
      assert.deepEqual([container.sourceRevision,container.imageId],identity);
      assert.deepEqual([container.exitCode,container.oomKilled,container.network,container.readOnly],[0,false,"none",true]);
      validateIsolation(run.resources);
      assert.deepEqual([run.resources.cpu.periodUs, container.cpuPeriodUs, container.cpuQuotaUs], [periodUs, periodUs, periodUs/2]);
      assert.equal(run.results.length,groups.length);
      return run;
    });
    const results=groups.map((group,index)=>{
      const [ts,rust]=pair.map(run=>run.results[index]);
      for(const result of [ts,rust]){
        assert.deepEqual([result.mode,result.view],[group.mode,group.view]);
        validateSample(result.prime,group,group.prime);
        assert.ok(Object.values(result.throttling).every(count => Number.isSafeInteger(count) && count >= 0));
        assert.equal(result.hits.length,20);
        assert.equal(result.misses.length,20);
        for(const [sampleIndex,sample] of [result.prime,...result.hits,...result.misses].entries()) {
          if (index === 0 && sampleIndex === 0) assert.equal(sample.requestGapMs,null);
          else assert.ok(Number.isFinite(sample.requestGapMs) && sample.requestGapMs >= 0);
          assert.ok(Number.isSafeInteger(sample.throttledPeriods) && sample.throttledPeriods >= 0);
        }
        for(const [i,sample] of result.misses.entries()) validateSample(sample,group,group.misses[i]);
        for(const sample of result.hits){
          validateSample(sample,group,group.prime);
          assert.equal(sample.generation,result.prime.generation);
          assert.deepEqual(sample.body,result.prime.body);
        }
      }
      const quantiles=samples=>{
        const sorted=samples.map(sample=>sample.totalMs).sort((a,b)=>a-b);
        const wireBytes=samples.map(sample=>sample.wireBytes).sort((a,b)=>a-b);
        return {n:sorted.length,p50Ms:sorted[9],p95Ms:sorted[18],medianWireBytes:wireBytes[9],throttledSamples:samples.filter(sample=>sample.throttledPeriods>0).length};
      };
      const compare=(actual,expected)=>{
        // Compare decoded JSON. Next owns gzip and Rust negotiates Brotli.
        assert.ok((group.view === "full" ? ["gzip"] : [null, "gzip"]).includes(expected.encoding));
        assert.ok((group.view === "full" ? ["br"] : [null, "br"]).includes(actual.encoding));
        assert.deepEqual(actual.body,expected.body);
      };
      compare(rust.prime,ts.prime);
      return {mode:group.mode,view:group.view,throttling:{typescript:ts.throttling,rust:rust.throttling},cache:Object.fromEntries(["hits","misses"].map(state=>{
        for(const [i,sample] of rust[state].entries()) compare(sample,ts[state][i]);
        return [state,{typescript:quantiles(ts[state]),rust:quantiles(rust[state])}];
      }))};
    });
    return {round,periodUs,revision:identity[0],imageId:identity[1],fixtureSha256,results};
  });
}

const [mode, output, argumentPeriod] = process.argv.slice(2);
const periodUs = Number(mode === "--summarize" ? argumentPeriod : process.env.BENCHMARK_CPU_PERIOD);
assert.ok([100000, 20000].includes(periodUs));
console.log(JSON.stringify(mode === "--summarize" ? summarize(output, periodUs) : await measure(mode, periodUs),null,2));
