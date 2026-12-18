import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { initializeSeasonalSchema } from "../lib/seasonal/storage.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec = promisify(execFile);
const cycle = "backfill-fixture";
const secret = "synthetic-only-operator-bearer-123456";
const base = {
  SEASONAL_CYCLE_ID: cycle,
  SEASONAL_STARTS_AT: "2020-01-01",
  SEASONAL_ENDS_AT: "",
  SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
  SEASONAL_COLLECTION_SOURCE: "operator",
  SEASONAL_BACKFILL_FETCH: "false",
  SEASONAL_BACKFILL_LIMIT: "3",
  SEASONAL_PROFILE_SYNC_BASE_URL: "",
  REGULAR_PROFILE_SYNC_BASE_URL: "",
  PROFILE_REFRESH_SECRET: "",
};

async function fixture(t, { reject = false } = {}) {
  const dir = await mkdtemp(join(tmpdir(), "seasonal-average-backfill-"));
  t.after(async () => {
    try { await rm(dir, { recursive: true, force: true }); } catch { /* Do not mask an assertion. */ }
  });
  const progression = join(dir, "progression.db");
  const players = join(dir, "players.db");
  const db = new DatabaseSync(progression);
  try {
    initializeSeasonalSchema(db);
    db.prepare("INSERT INTO season_cycles(mode,cycle_id,starts_at,enabled) VALUES('seasonal',?,1,1)").run(cycle);
    const add = db.prepare(`INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,
      experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at,
      confirmed_banned,lifetime_pvp_hours,linked_pvp_profile_updated_at,linked_pvp_achievements,linked_pvp_achievement_count)
      VALUES('seasonal',?,?,?, ?,1,0,0,0,0,0,0,0,1,1,?,?,?,?,?)`);
    for (const [id, banned, hours, version, ach] of [
      [1,0, null,null,"[]"], [2,0,null,null,"[]"], [3,0,333,9000,'["retained"]'],
      [4,1,null,null,"[]"], [5,0,null,null,"[]"],
    ]) add.run(cycle,id,`Test${id}`,2000+id,banned,hours,version,ach,version ? 1 : null);
    add.run("other",1,"Other",1000,0,null,null,"[]",null);
    const task = db.prepare(`INSERT INTO scan_tasks(mode,cycle_id,aid,kind,priority,state,previous_profile_updated_at,
      available_at,lease_owner,leased_until,consecutive_errors,attempts,created_at,updated_at)
      VALUES('seasonal',?,1,?,9,?,77,50,'original-owner',500,?,4,1,1)`);
    task.run(cycle,"profile","leased",3);
    task.run(cycle,"linked_pvp","done",9);
    if (reject) db.exec(`CREATE TRIGGER reject_late_fixture BEFORE INSERT ON scan_tasks
      WHEN NEW.aid=2 AND NEW.kind='linked_pvp' BEGIN SELECT RAISE(FAIL,'late injected failure'); END`);
  } finally { db.close(); }
  const regular = new DatabaseSync(players);
  try {
    regular.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,achievements TEXT,profile_updated_at INTEGER)");
    const p = regular.prepare("INSERT INTO players VALUES(?,?,?,?)");
    p.run(1,111,'["dupe","dupe",42,"keep"]',3001);
    p.run(2,222,"malformed",3002);
    p.run(3,222,'["stale"]',3003);
    p.run(4,444,'["banned"]',3004);
  } finally { regular.close(); }
  return { progression,players,env:{PROGRESSION_SQLITE_PATH:progression,SQLITE_PATH:players} };
}

function snapshot(f) {
  const db = new DatabaseSync(f.progression, { readOnly: true });
  try {
    return {
      profiles: db.prepare(`SELECT cycle_id,aid,lifetime_pvp_hours,linked_pvp_profile_updated_at,
        linked_pvp_achievements,linked_pvp_achievement_count FROM player_profiles ORDER BY cycle_id,aid`).all(),
      tasks: db.prepare(`SELECT aid,kind,priority,state,previous_profile_updated_at,lease_owner,leased_until,
        consecutive_errors,attempts,MIN(available_at,100) AS available_class,MIN(created_at,100) AS created_class
        FROM scan_tasks ORDER BY aid,kind`).all(),
      counts: db.prepare(`SELECT (SELECT count(*) FROM scan_candidates) AS candidates,
        (SELECT count(*) FROM scan_members) AS members,
        (SELECT count(*) FROM progression_snapshots) AS snapshots`).get(),
    };
  } finally { db.close(); }
}

function run(kind, f, extra={}) {
  const env = { ...process.env, ...base, ...f.env, ...extra };
  return kind === "legacy"
    ? exec(process.execPath, ["--experimental-strip-types","--experimental-sqlite","scripts/backfill-seasonal-average.mjs"], { env,timeout:15000 })
    : exec(rustBackendBinary(), ["backfill-seasonal-average"], { env:{...env, PATH:""},timeout:15000 });
}

test("native queue and enrichment preserve the real legacy result, active lease, CAS and repeat", async (t) => {
  const a=await fixture(t), b=await fixture(t);
  for (let runIndex=0;runIndex<2;runIndex++) {
    const legacy = JSON.parse((await run("legacy",a)).stdout);
    const native = JSON.parse((await run("native",b)).stdout);
    assert.deepEqual(native,legacy);
    assert.deepEqual(native,{cycleId:cycle,selected:3,profileTasks:3,linkedTasks:3,enriched:3,
      fetch:{attempted:0,completed:0,skipped:3},idempotent:true});
    const result=snapshot(b);
    assert.deepEqual(result,snapshot(a));
    const leased=result.tasks.find(r=>r.aid===1&&r.kind==="profile");
    assert.equal(leased.lease_owner,"original-owner");
    assert.equal(leased.leased_until,500);
    assert.equal(leased.consecutive_errors,3);
    const reset=result.tasks.find(r=>r.aid===1&&r.kind==="linked_pvp");
    assert.equal(reset.lease_owner,null);
    assert.equal(reset.consecutive_errors,0);
    assert.equal(reset.attempts,4);
    assert.equal(reset.previous_profile_updated_at,77);
    assert.equal(result.tasks.some(r=>r.aid===4||r.aid===5),false);
    assert.equal(result.profiles.find(r=>r.aid===3).linked_pvp_profile_updated_at,9000);
    assert.equal(result.profiles.find(r=>r.aid===1&&r.cycle_id===cycle).linked_pvp_achievements,'["dupe","dupe","keep"]');
    assert.equal(result.profiles.find(r=>r.aid===2).linked_pvp_achievements,"[]");
    assert.deepEqual({ ...result.counts },{candidates:0,members:0,snapshots:0});
  }
});

test("injected late queue failure rolls back both tasks and enrichment before any fetch", async (t) => {
  for (const kind of ["legacy","native"]) {
    const f=await fixture(t,{reject:true});
    const before=snapshot(f);
    await assert.rejects(run(kind,f,{SEASONAL_BACKFILL_FETCH:"true",
      SEASONAL_PROFILE_SYNC_BASE_URL:"http://127.0.0.1:1",PROFILE_REFRESH_SECRET:secret}),/late injected failure/);
    assert.deepEqual(snapshot(f),before);
  }
});

test("opt-in uses existing operator endpoint after commit; skips without a secret and counts 2xx/409", async (t) => {
  const a=await fixture(t), b=await fixture(t), noSecret=await fixture(t);
  let rows=[];
  let active=a;
  const server=createServer((req,res)=>{
    let body="";
    req.setEncoding("utf8");
    req.on("data",s=>{ body+=s });
    req.on("end",()=>{
      const payload=JSON.parse(body);
      const committed=snapshot(active);
      rows.push([req.method,req.url,req.headers.authorization,req.headers["content-type"],payload,
        committed.tasks.length,committed.profiles.find(r=>r.aid===1&&r.cycle_id===cycle).lifetime_pvp_hours]);
      res.writeHead([200,409,429][payload.aid-1]).end();
    });
  });
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  t.after(()=>new Promise((resolve,reject)=>server.close(err=>err?reject(err):resolve())));
  const url=`http://127.0.0.1:${server.address().port}/nested/base`;
  const options={SEASONAL_BACKFILL_FETCH:"true", REGULAR_PROFILE_SYNC_BASE_URL:url};
  const skipped=JSON.parse((await run("native",noSecret,options)).stdout);
  assert.deepEqual(skipped.fetch,{attempted:0,completed:0,skipped:3});
  assert.equal(rows.length,0);
  const legacy=JSON.parse((await run("legacy",a,{...options,PROFILE_REFRESH_SECRET:secret})).stdout);
  const expected=rows;
  rows=[];
  active=b;
  const native=JSON.parse((await run("native",b,{...options,PROFILE_REFRESH_SECRET:secret})).stdout);
  assert.deepEqual(native.fetch,legacy.fetch);
  assert.deepEqual(native.fetch,{attempted:3,completed:2,skipped:0});
  assert.deepEqual(rows,expected);
  for (const [method, endpoint, bearer, contentType, payload, tasks, hours] of rows) {
    assert.equal(tasks,6);
    assert.equal(hours,111);
    assert.equal(method,"POST");
    assert.equal(endpoint,"/api/operator/seasonal/profile-sync");
    assert.equal(bearer,`Bearer ${secret}`);
    assert.equal(contentType,"application/json");
    assert.deepEqual(payload,{aid:payload.aid,cycleId:cycle,expectedUpdatedAt:2000+payload.aid});
  }
});

test("an empty selected cycle does not consult the existing pre-schema Regular database", async (t) => {
  for (const kind of ["legacy", "native"]) {
    const f=await fixture(t);
    const regular=new DatabaseSync(f.players);
    try { regular.exec("DROP TABLE players"); } finally { regular.close(); }
    const before=snapshot(f);
    const out=JSON.parse((await run(kind,f,{SEASONAL_CYCLE_ID:"empty-fixture"})).stdout);
    assert.deepEqual(out,{cycleId:"empty-fixture",selected:0,profileTasks:0,linkedTasks:0,enriched:0,
      fetch:{attempted:0,completed:0,skipped:0},idempotent:true});
    assert.deepEqual(snapshot(f),before);
  }
});
