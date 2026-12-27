import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { networkInterfaces } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import { createSeasonalPopulationFixture } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const exec = promisify(execFile);
const cycle = "untar-control-s2", archive = "kord-breach-s1", scope = "seasonal:" + cycle;
const start = 1798232400000, day = 86400000, catalog = "6ae4930d8814ccf1cd045e5b";
const finders = "6b1575494ee02bd85f35cd92", carried = "654321001234567800000001";
const worker = rustCohortBinary();
const binary = process.env.RUST_BACKEND_TEST_BINARY || resolve("rust/backend/target/debug", "tarkov-backend" + (process.platform === "win32" ? ".exe" : ""));
const ref = (id, name) => ({ id, name, nameEn: name, nameRu: name, descriptionEn: name, descriptionRu: name,
  imageUrl: null, rarity: "common", side: "pmc", playersCompletedPercent: null, adjustedPlayersCompletedPercent: null });
const read = async (server, path) => {
  const r = await fetch(server.base + path, { signal: AbortSignal.timeout(10000) });
  return { status: r.status, body: await r.json(), headers: r.headers };
};

test("live Seasonal web sees separate native publications without archive leakage or fake small-sample series", {
  timeout: 50000,
  skip: process.env.TARKOVSTATS_UNTAR_ISOLATED_E2E !== "1" && "requires dedicated Linux loopback-only CI step",
}, async t => {
  // The regular npm gate registers this suite, but the dedicated CI invocation
  // is the only one with a physically isolated network namespace. A requested
  // run fails loudly rather than skipping if that isolation or artifact is absent.
  assert.equal(process.platform, "linux");
  const addresses = Object.values(networkInterfaces()).flat();
  assert.ok(addresses.length > 0 && addresses.every(address => address.internal),
    "isolated UNTAR fixture may only run with loopback networking");
  assert.ok(existsSync(binary), "isolated UNTAR fixture requires the debug native backend");
  assert.ok(existsSync(worker), "isolated UNTAR fixture requires the native cohort worker");
  const f = await createSeasonalPopulationFixture("untar-active-integration-"), db = f.seasonalDb;
  const now = Date.now(), end = Math.max(now, start) + 10 * day, latest = now - 1000;
  const { PROGRESSION_SQLITE_PATH: file, AVERAGE_PUBLICATION_SQLITE_PATH: averages } = process.env;
  const adb = new DatabaseSync(averages), requests = [];
  let server, app, failUpstream = false;
  t.after(async () => {
    await app?.stop();
    if (server?.listening) await new Promise(resolve => {server.close(resolve); server.closeAllConnections();});
    adb.close(); await f.cleanup(t);
  });
  const image = "https://assets.tarkov.dev/fixture-available.webp";
  const docs = {
    season: { data: { id: catalog, start: start - day, end } },
    tasks: { data: { achievements: {
      [finders]: { id: finders, name: "find", description: "detail", normalizedRarity: "rare", side: "pmc" },
      [carried]: { id: carried, name: "carried", description: "detail", normalizedRarity: "common", side: "pmc", playersCompletedPercent: 0, imageLink: image }
    } } },
    tasks_en: { data: { find: "Finders Keepers", carried: "Carried", detail: "Synthetic description" } },
    tasks_ru: { data: { find: "Что упало", carried: "Перенесено", detail: "Тестовое описание" } },
  };
  server = createServer((req, res) => {
    requests.push(req.url); const key = req.url.match(/^\/pvp-season\/(season|tasks|tasks_ru|tasks_en)$/)?.[1];
    if (!key || failUpstream) return res.writeHead(503).end();
    const b = Buffer.from(JSON.stringify(docs[key]));
    const range = req.headers.range?.match(/^bytes=(\d+)-(\d+)$/);
    if (range) {
      const first=Number(range[1]), last=Math.min(Number(range[2]),b.length-1);
      if (first>b.length-1) return res.writeHead(416,{"Content-Range":"bytes */"+b.length}).end();
      return res.writeHead(206,{"Content-Range":`bytes ${first}-${last}/${b.length}`, "Content-Length":last-first+1, ETag:'"fixture"'}).end(b.subarray(first,last+1));
    }
    res.writeHead(200, { "Content-Type":"application/json", "Content-Length": b.length, ETag: '"fixture"' }).end(b);
  });
  await new Promise(resolve => server.listen(0,"127.0.0.1",resolve));
  const env = {
    ...process.env, NODE_ENV: "test", SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: cycle,
    SEASONAL_STARTS_AT: String(start), SEASONAL_ENDS_AT: String(end), SEASONAL_CATALOG_ID: catalog,
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_COLLECTION_SOURCE: "json_feed",
    SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "true", SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL: "https://players.tarkov.dev/pvp-season/updated.json",
    SEASONAL_PROFILE_INDEX_URL: "https://players.tarkov.dev/pvp-season/index.json",
    RUST_SEASONAL_PROFILE_API_ENABLED:"true", AVERAGE_PUBLICATIONS_ENABLED:"true", RUST_COHORT_BIN:worker,
    ACHIEVEMENTS_CACHE_DIR: f.directory, RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
    HTTP_PROXY:"http://127.0.0.1:1",HTTPS_PROXY:"http://127.0.0.1:1",ALL_PROXY:"http://127.0.0.1:1",
    http_proxy:"http://127.0.0.1:1",https_proxy:"http://127.0.0.1:1",all_proxy:"http://127.0.0.1:1",
    NO_PROXY:"127.0.0.1,localhost", no_proxy:"127.0.0.1,localhost"
  };
  const cli = async (...args) => JSON.parse((await exec(binary, args, { env, timeout: 14000 })).stdout);
  const known = x => JSON.stringify(x);
  const unlocked = [{id:finders,unlockedAt:latest},{id:finders,unlockedAt:latest},{id:carried,unlockedAt:start-day}];
  const add = (aid,id,items,kills) => f.seed([{ aid, cycle_id:id, nickname:"Fixture"+aid, profile_updated_at:latest, last_access_at:latest,
    snapshot:{ profile_updated_at:latest, upstream_updated_at:latest, captured_at:now, level:5, total_kills:kills, achievements:items } }], now);
  add(101,archive,known([finders]),999);
  add(101,cycle,known(unlocked),0); add(102,cycle,known([]),10); add(103,cycle,null,20);
  db.prepare("UPDATE season_cycles SET starts_at=?,ends_at=? WHERE cycle_id=?").run(start-40*day,start,archive);
  db.prepare("UPDATE season_cycles SET starts_at=?,ends_at=? WHERE cycle_id=?").run(start,end,cycle);
  db.prepare("UPDATE player_profiles SET pvp_stats_parser_version=1,snapshot_count=1").run();
  db.exec(readFileSync("rust/backend/src/seasonal_perks.sql","utf8"));
  db.prepare("INSERT INTO seasonal_modifier_catalogs VALUES(?,?,?,?,?)").run(cycle,catalog,start-day,end,"{}");
  // Separate generation already known to the active web, due for refresh.
  db.exec("CREATE TABLE seasonal_achievement_catalogs(cycle_id TEXT PRIMARY KEY, source_id TEXT NOT NULL, generated_at INTEGER NOT NULL, entries_json TEXT NOT NULL)");
  db.prepare("INSERT INTO seasonal_achievement_catalogs VALUES(?,?,?,?)").run(cycle,catalog,now-day,known([[finders,ref(finders,"Active old")]]));
  const legacy=join(f.directory,"achievements-seasonal.json");
  writeFileSync(legacy,known({version:2,mode:"seasonal",savedAt:now,entries:[ref(finders,"Legacy only")]}));
  const legacyBytes=readFileSync(legacy,"utf8");
  const archiveRows = () => ["player_profiles","progression_snapshots","season_cycles","progression_population_current","progression_population_generations"]
    .map(table=>db.prepare("SELECT * FROM "+table+" WHERE mode='seasonal' AND cycle_id=? ORDER BY 1").all(archive));
  const { beginAveragePublication, resetAveragePublicationForTests }=await import("../lib/average-publication.ts");
  await beginAveragePublication("seasonal:"+archive,start-day); resetAveragePublicationForTests();
  const before=archiveRows(), query = "mode=seasonal&cycle="+cycle;
  const av="/api/seasonal/average?cycle="+cycle, prog="/api/progression/average?"+query, ach="/api/average/achievements?"+query;
  const player=id=>"/api/player/profile?mode=seasonal&aid=101&cycle="+id;
  app=await startRustBackend(env,binary);
  for(const path of [av,prog,ach]) {
    const cold=await read(app,path); assert.equal(cold.status,503,path); assert.equal(typeof cold.body.error,"string");
  }
  // The host supports Linux only. Other platforms still exercise both real native writers.
  const linux = process.platform==="linux";
  const host=async () => {
    const {stdout}=await exec("python3",["-I","-B","tests/fixtures/untar-publication-host.py",f.directory],{env,timeout:25000});
    return stdout.trim().split("\n").map(line=>JSON.parse(line));
  };
  if(linux) {
    const bin=join(f.directory,"bin");mkdirSync(bin);
    symlinkSync(binary,join(bin,"tarkov-backend"));symlinkSync(worker,join(bin,"tarkov-cohort-worker"));
    failUpstream=true;
    const events=await host();
    assert.deepEqual(events.filter(x=>x.state==="published").map(x=>x.phase),["seasonal-progress","seasonal-average"]);
    assert.deepEqual(events.find(x=>x.phase==="partial").failed,["achievements"]);
    assert.equal(events.at(-1).ok,false);
    failUpstream=false;
  }
  const pa=await cli("refresh-average-publication",scope,file,averages,worker);
  const pp=await cli("materialize-progression-population",file,"seasonal",cycle,String(Date.now()),"--active-season");
  assert.equal(pp.achievementEligibleN,2);
  const pavg=adb.prepare("SELECT generation,generated_at FROM average_publication_current WHERE scope=?").get(scope);
  const pprog=db.prepare("SELECT generation,generated_at FROM progression_population_current WHERE mode='seasonal' AND cycle_id=?").get(cycle);
  assert.deepEqual([pavg.generation,pavg.generated_at],[pa.generation,pa.generatedAt]);
  assert.deepEqual([pprog.generation,pprog.generated_at],[pp.generation,pp.generatedAt]);
  const checkActive = async () => {
    for(const period of ["all","90d"]) for(const statistic of ["median","trimmed_mean"]) {
      const {status,body,headers}=await read(app,av+"&period="+period+"&statistic="+statistic);
      assert.equal(status,200); assert.equal(body.cycleId,cycle); assert.equal(body.statistic,statistic); assert.equal(body.period,period);
      assert.equal(body.total,3); assert.equal(body.averages.total_kills,10); assert.equal(body.metricCounts.total_kills,3);
      assert.equal(headers.get("x-average-generation"),String(pavg.generation)); assert.equal(headers.get("x-average-generated-at"),String(pavg.generated_at));
    }
    const progress=await read(app,prog); assert.equal(progress.status,200); assert.equal(progress.body.cycleId,cycle);
    assert.equal(progress.body.population.n,3); assert.equal(progress.headers.get("x-statistics-generated-at"),String(pprog.generated_at));
    for(const key of ["cumulative","tempo","form"]) assert.deepEqual(progress.body.series[key].overall,[]);
    const stats=await read(app,ach); assert.equal(stats.status,200); assert.equal(stats.body.total,2);
    for(const id of [finders,carried]) {
      const row=stats.body.achievements.find(x=>x.id===id);assert.ok(row,id);assert.equal(row.owners,1);assert.equal(row.samplePct,50);
    }
    return stats;
  };
  await checkActive();
  const activeBefore=await read(app,player(cycle)), archived=await read(app,player(archive));
  const item=(resp,id=finders)=>resp.body.viewModel.achievements.items.find(x=>x.id===id);
  assert.equal(archived.status,200);assert.equal(item(archived).name,"Legacy only");
  assert.equal(activeBefore.status,200);assert.equal(item(activeBefore).name,"Active old");
  await cli("refresh-seasonal-achievements",file,cycle);
  let live, recent;
  const limit=Date.now()+6000;
  do {
    [live,recent]=await Promise.all([read(app,player(cycle)),read(app,ach)]);
    if(item(live)?.name==="Finders Keepers" && recent.body.achievements?.find(x=>x.id===finders)?.name==="Finders Keepers") break;
    await delay(150);
  } while(Date.now()<limit);
  assert.equal(item(live).name,"Finders Keepers"); assert.equal(item(live).nameRu,"Что упало");
  assert.equal(item(live).imageUrl,null);
  const newly=recent.body.achievements.find(x=>x.id===finders),old=recent.body.achievements.find(x=>x.id===carried);
  assert.equal(newly.name,"Finders Keepers");assert.equal(newly.descriptionRu,"Тестовое описание");
  assert.equal(newly.officialPct,null);assert.equal(old.officialPct,0);assert.equal(old.imageUrl,image);
  assert.equal(item(await read(app,player(archive))).name,"Legacy only");
  assert.deepEqual(archiveRows(),before); assert.equal(readFileSync(legacy,"utf8"),legacyBytes);
  if(linux) {
    const calls=requests.length, events=await host();
    assert.equal(events.at(-1).ok,true);
    assert.deepEqual(events.filter(x=>x.state==="retained").map(x=>x.phase),["seasonal-progress","seasonal-average","seasonal-achievements"]);
    assert.deepEqual(events.filter(x=>x.state==="start").map(x=>x.phase),
      ["seasonal-verify-progress","seasonal-verify-average","seasonal-verify-achievements"]);
    assert.equal(requests.length,calls);
    assert.deepEqual(db.prepare("SELECT generation,generated_at FROM progression_population_current WHERE mode='seasonal' AND cycle_id=?").get(cycle),pprog);
    assert.deepEqual(adb.prepare("SELECT generation,generated_at FROM average_publication_current WHERE scope=?").get(scope),pavg);
  }
  // A structurally valid but partial locale must not erase already known localized text.
  delete docs.tasks_ru.data.find;
  docs.tasks_en.data.find="Finders Keepers revision";
  db.prepare("UPDATE seasonal_achievement_catalogs SET generated_at=? WHERE cycle_id=?").run(now-day,cycle);
  await cli("refresh-seasonal-achievements",file,cycle);
  const saved=db.prepare("SELECT entries_json FROM seasonal_achievement_catalogs WHERE cycle_id=?").get(cycle);
  const entries=new Map(JSON.parse(saved.entries_json));
  assert.equal(entries.get(finders).name,"Finders Keepers revision");assert.equal(entries.get(finders).nameRu,"Что упало");
  const parallel=await Promise.all(Array.from({length:3},()=>read(app,prog)));
  assert.ok(parallel.every(x=>x.status===200));assert.deepEqual(parallel[0].body,parallel[1].body);assert.deepEqual(parallel[1].body,parallel[2].body);

  // Losing source snapshots cannot promote a fabricated population over the last good publication.
  db.prepare("DELETE FROM progression_snapshots WHERE mode='seasonal' AND cycle_id=?").run(cycle);
  await assert.rejects(cli("materialize-progression-population",file,"seasonal",cycle,String(Date.now()),"--active-season"),/no eligible Seasonal progression snapshots/);
  assert.deepEqual(db.prepare("SELECT generation,generated_at FROM progression_population_current WHERE mode='seasonal' AND cycle_id=?").get(cycle),pprog);
  assert.deepEqual((await read(app,prog)).body,parallel[0].body);
  assert.deepEqual(archiveRows(),before);assert.equal(readFileSync(legacy,"utf8"),legacyBytes);
  assert.ok(requests.some(p=>p.endsWith("/tasks"))); assert.ok(requests.every(p=>p.startsWith("/pvp-season/")));
});
