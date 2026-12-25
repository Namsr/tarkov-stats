import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { ARENA_TEST_MODES, syntheticArenaRows } from "./fixtures/rust-arena-seasonal-data.mjs";
import { syntheticCohortRows } from "./fixtures/rust-cohort-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("the native rank batch writes 13 generations, preserves failed-scope last-good, and rejects policy drift",
  { timeout: 45_000 }, async t => {
  const fixture = await createSeasonalPopulationFixture("rank-night-fixture-");
  t.after(() => fixture.cleanup());
  const source = fixture.directory;
  const runnerImage = process.env.TARKOVSTATS_TEST_NATIVE_OCI;
  const dockerHost = ["--host", "unix:///var/run/docker.sock"];
  let imageId;
  if (runnerImage) {
    assert.equal(runnerImage,"tarkovstats-native-site-preview:ci");
    assert.equal(process.env.GITHUB_ACTIONS,"true");
    assert.equal(process.env.RUNNER_ENVIRONMENT,"github-hosted");
    assert.equal(process.env.GITHUB_REPOSITORY,"Namsr/tarkov-stats");
    assert.equal(process.env.GITHUB_EVENT_NAME,"push");
    assert.equal(process.env.GITHUB_REF,"refs/heads/dot/rust-site-image-preview");
    assert.equal(process.getuid(),1001,"actual synthetic bind owner must match the service UID");
    assert.match(process.env.GITHUB_SHA ?? "",/^[a-f0-9]{40}$/);
    const format='{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{json .Config.Entrypoint}} {{.Config.User}}';
    const inspected=spawnSync("docker",[...dockerHost,"image","inspect","--format",format,runnerImage],
      {encoding:"utf8",timeout:10_000});
    assert.equal(inspected.status,0,inspected.stderr);
    imageId=inspected.stdout.split(" ")[0];
    assert.match(imageId,/^sha256:[a-f0-9]{64}$/);
    assert.equal(inspected.stdout.trim(),`${imageId} ${process.env.GITHUB_SHA} ["/app/tarkov-backend"] 1001:1001`);
  }
  const now = Date.now();
  fixture.seed(seasonalPopulationRows(61, now), now);
  for (const mode of ["regular", "pve"]) fixture.seedPlayers(syntheticCohortRows(61), now, mode);
  for (const mode of ARENA_TEST_MODES) fixture.seedArena(syntheticArenaRows(61, {arenaMode:mode}));
  const output = join(source, "rank-published.db");
  const env = {
    PATH:"", SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,
    SEASONAL_STARTS_AT:"2020-01-01", SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS:"0", TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS:"0",
    TARKOVSTATS_NATIVE_REGULAR_RANK_MIN_SAMPLE:"6", TARKOVSTATS_NATIVE_PVE_RANK_MIN_SAMPLE:"6",
    TARKOVSTATS_NATIVE_ARENA_RANK_MIN_SAMPLE:"6", TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE:"6",
    TARKOVSTATS_NATIVE_ARENA_ARP_SEASON:"initial", TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED:"true",
    TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"enabled", TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE:"6",
  };
  function native(args, extra = {}) {
    if (!imageId) return spawnSync(rustBackendBinary(),args,
      {env:{...env,...extra},encoding:"utf8",timeout:20_000});
    assert.ok(!source.includes(","),"invalid synthetic fixture mount");
    const mounted=args.map(arg=>arg.startsWith(source+"/")?"/data/"+arg.slice(source.length+1):arg);
    return spawnSync("docker",[...dockerHost,"run","--rm","--pull","never",
      "--network","none","--read-only","--cap-drop","ALL","--security-opt","no-new-privileges",
      "--memory","512m","--memory-swap","768m","--cpus","0.5","--pids-limit","128",
      "--user","1001:1001","--tmpfs","/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777",
      "--mount",`type=bind,source=${source},target=/data`,"--entrypoint","/app/tarkov-backend",
      ...Object.entries({...env,...extra,PATH:"/usr/bin:/bin"}).flatMap(([key,value])=>["--env",`${key}=${value}`]),
      imageId,...mounted],{encoding:"utf8",timeout:20_000});
  }
  function run(progression, extra = {}) {
    return native(["run-native-ranks",join(source,"players.db"),join(source,progression),output],extra);
  }
  function storage() {
    const db = new DatabaseSync(output, {readOnly:true});
    try {
      return db.prepare("SELECT c.scope,c.generation,c.generated_at FROM leaderboard_current c"+
        " JOIN leaderboard_generations g ON g.scope=c.scope AND g.generation=c.generation"+
        " AND g.generated_at=c.generated_at ORDER BY c.scope").all().map(row=>({...row}));
    } finally { db.close(); }
  }
  const rejected = run("progression.db", {TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"disabled"});
  assert.equal(rejected.status,2,rejected.stderr);
  assert.equal(existsSync(output),false,"policy drift must fail before the first publication");
  // The cutover restores a pre-existing, distinct rankings database.
  const target = new DatabaseSync(output);
  target.exec("PRAGMA user_version=1");
  target.close();
  const timedOut=run("progression.db",{NATIVE_RANK_DEADLINE_MS:"1"});
  assert.equal(timedOut.status,75,timedOut.stderr);
  assert.deepEqual(JSON.parse(timedOut.stdout).scopes.map(item=>[item.scope,item.status]),[["regular","deadline"]]);
  const empty = new DatabaseSync(output,{readOnly:true});
  try { assert.equal(empty.prepare("SELECT count(*) AS n FROM sqlite_master WHERE name='leaderboard_current'").get().n,0); }
  finally { empty.close(); }
  const first = run("progression.db");
  assert.equal(first.status,0,first.stderr + "\n" + first.stdout);
  const proof = JSON.parse(first.stdout);
  assert.equal(proof.ok,true);
  assert.deepEqual(proof.scopes.map(item=>[item.scope,item.status]),
    [["regular","published"],["pve","published"],["arena","published"],["seasonal","published"]]);
  assert.equal(proof.scopes[2].report.scopes.length,10);
  function committedPointers(report) {
    return report.scopes.filter(job=>job.status==="published").flatMap(job=>{
      if(job.scope==="arena")return job.report.scopes;
      return [{...job.report,scope:job.scope==="seasonal"?"seasonal:"+SEASONAL_TEST_CYCLE:job.scope}];
    }).map(row=>({scope:row.scope,generation:row.generation,generated_at:row.generatedAt}))
      .sort((a,b)=>a.scope < b.scope ? -1 : a.scope > b.scope ? 1 : 0);
  }
  const previous = storage();
  assert.equal(previous.length,13);
  assert.ok(previous.every(row=>row.generation>0&&row.generated_at>0));
  assert.deepEqual(committedPointers(proof),previous);
  const history=()=>{
    const db=new DatabaseSync(output,{readOnly:true});
    try { return db.prepare("SELECT scope, generation, generated_at FROM leaderboard_generations ORDER BY scope,generation").all(); }
    finally { db.close(); }
  };
  const savedHistory=history();
  for(const invalid of [
    {TARKOVSTATS_NATIVE_ARENA_ARP_SEASON:"_invalid"},
    {TARKOVSTATS_NATIVE_ARENA_ARP_SEASON:"a".repeat(65)},
    {TARKOVSTATS_NATIVE_ARENA_ARP_SEASON:" initial "},
    {TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED:"yes"},
    {SEASONAL_CYCLE_ID:" "+SEASONAL_TEST_CYCLE},
    {SEASONAL_CYCLE_ID:"_invalid",TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"disabled"},
  ]) {
    const denied=run("progression.db",{
      TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS:"1",TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS:"1",...invalid,
    });
    assert.equal(denied.status,2,denied.stderr+"\n"+denied.stdout);
    assert.equal(denied.stdout,"");
    assert.deepEqual(storage(),previous);
    assert.deepEqual(history(),savedHistory);
  }
  // A changed cutoff requests a fresh generation in each available scope;
  // ordinary incremental publications correctly reuse their generation ID.
  const partial = run("missing-progression.db", {
    TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS:"1", TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS:"1",
  });
  assert.equal(partial.status,1,partial.stderr + "\n" + partial.stdout);
  assert.equal(existsSync(join(source,"missing-progression.db")),false);
  assert.deepEqual(JSON.parse(partial.stdout).scopes.map(item=>[item.scope,item.status]),
    [["regular","published"],["pve","published"],["arena","published"],["seasonal","failed"]]);
  const after = storage();
  assert.equal(after.length,13);
  const priorByScope = new Map(previous.map(row=>[row.scope,row.generation]));
  assert.equal(after.find(row=>row.scope==="seasonal:"+SEASONAL_TEST_CYCLE).generation,
    priorByScope.get("seasonal:"+SEASONAL_TEST_CYCLE));
  assert.ok(after.filter(row=>!row.scope.startsWith("seasonal:")).every(row=>row.generation>priorByScope.get(row.scope)));
  const seasonalScope="seasonal:"+SEASONAL_TEST_CYCLE;
  assert.deepEqual(after.find(row=>row.scope===seasonalScope),previous.find(row=>row.scope===seasonalScope));
  assert.deepEqual(committedPointers(JSON.parse(partial.stdout)),after.filter(row=>row.scope!==seasonalScope));
  await t.test("Arena reactivation catches the two stale BlastGang scopes up to the shared cursor",()=>{
    const file=join(source,"arp-synthetic.db"), target=join(source,"arp-publications.db");
    const players=new DatabaseSync(file), out=new DatabaseSync(target);
    try {
      const fields="aid INTEGER,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,pmc_killed_pmc INTEGER,"+
        "pmc_raids INTEGER,pmc_deaths INTEGER,hours REAL,last_played_at INTEGER,pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER";
      players.exec(`
        CREATE TABLE players(${fields},PRIMARY KEY(aid));
        CREATE TABLE mode_players(mode TEXT,${fields},stats_json TEXT,PRIMARY KEY(mode,aid));
        CREATE TABLE arena_mode_stats(aid INTEGER NOT NULL,arena_mode TEXT NOT NULL,upstream_version INTEGER,
          parser_version INTEGER,fetched_at INTEGER,gameplay_activity_at INTEGER,games_count INTEGER,kills INTEGER,
          deaths INTEGER,hours REAL,best_arp REAL,current_arp REAL,raw_json TEXT,PRIMARY KEY(aid,arena_mode));
        CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats WHERE 0;
        CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      `);
      const install=native(["install-leaderboard-profile-journal",file]);
      assert.equal(install.status,0,install.stderr);
      const putProfile=players.prepare("INSERT INTO mode_players(mode,aid,nickname,profile_updated_at,fetched_at) VALUES('arena',?,?,?,?)");
      const current=players.prepare("INSERT INTO arena_mode_stats VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
      const historical=players.prepare("INSERT INTO arena_mode_stats_history VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
      const cutoff=1_796_904_000_000;
      for(let aid=1;aid<=38;aid++) {
        putProfile.run(aid,"Synthetic Arena "+aid,13000+aid,cutoff+100);
        for(const [index,mode] of ARENA_TEST_MODES.entries()) {
          current.run(aid,mode,4,6,cutoff+100,12000,aid*3,aid*2+index,aid%10,aid*2.5,1600+aid,1400+aid,"{}");
          historical.run(aid,mode,2,5,cutoff-100,12000,aid*2,aid*3+index,aid%8,aid*2,1200+aid,null,"{}");
        }
      }
      const refresh=(season="initial",confirmed="false")=>{
        const reply=native(["refresh-leaderboard-arena",file,target,"9000","6","20",season,confirmed]);
        assert.equal(reply.status,0,reply.stderr);
        const result=JSON.parse(reply.stdout);
        assert.equal(result.scopes.length,10);
        return result.scopes;
      };
      const cursor=()=>out.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode='arena'").get().change_id;
      const read=scope=>out.prepare("SELECT c.generation,m.nickname,json_extract(g.params_json,'$.nativeArenaSourceCursor') AS observed FROM leaderboard_current c"+
        " JOIN leaderboard_generations g USING(scope,generation) JOIN leaderboard_members m USING(scope,generation) WHERE scope=? AND m.aid=2").get(scope);
      const scopes=["arena:blastGang:initial","arena:blastGang:initial:after-pve"];
      assert.ok(refresh().every(row=>row.kind==="full"));
      const previous=scopes.map(read);
      assert.ok(previous.every(row=>row.nickname==="Synthetic Arena 2"));
      const before=cursor();
      assert.equal(refresh("later","true").filter(row=>row.kind==="full").length,2);
      players.exec("UPDATE mode_players SET fetched_at=fetched_at+1,nickname='Synthetic Arena current' WHERE mode='arena' AND aid=2;");
      assert.equal(refresh("later","true").filter(row=>row.scope.startsWith("arena:blastGang:later")&&row.changedMembers===1).length,2);
      const consumed=cursor();
      assert.ok(consumed>before,"the alternate season must consume the newer shared source change");
      assert.deepEqual(scopes.map(read),previous,"inactive persisted seasons must not silently change");
      const activated=refresh();
      assert.deepEqual(activated.filter(row=>row.kind==="full").map(row=>[row.scope,row.fullReason]),
        scopes.map(scope=>[scope,"scope_cursor_drift"]));
      assert.equal(activated.filter(row=>row.kind==="incremental"&&row.changedMembers===0).length,8);
      for(const [index,scope] of scopes.entries()){
        const row=read(scope);
        assert.equal(row.nickname,"Synthetic Arena current",scope);
        assert.equal(row.observed,consumed,scope);
        assert.ok(row.generation>previous[index].generation,scope);
      }
      assert.equal(cursor(),consumed,"reactivation repairs each stale scope without rolling the shared cursor backward");
      assert.ok(refresh().every(row=>row.kind==="incremental"&&row.changedMembers===0));
    } finally { out.close(); players.close(); }
  });
  if (imageId) console.log(`Exact OCI ${imageId}: 13 persisted native rank scopes; policy/deadline/partial-failure and Arena switchback gates passed.`);
});
