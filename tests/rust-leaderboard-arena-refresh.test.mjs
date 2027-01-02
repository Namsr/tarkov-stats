import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { materializeCandidate } from "../lib/leaderboard/materialize.ts";
import { leaderboardSourceRows, arenaTabCounts } from "../lib/leaderboard/source.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec=promisify(execFile);
const cli=(file,dest,season="initial",confirmed="false")=>exec(rustBackendBinary(),[
  "publish-leaderboard-arena",file,dest,"9000","6","20",season,confirmed,
],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const CUTOFF=1_796_904_000_000;
const MODE_KEYS=["blastGang","teamFight","lastHero","checkpoint","shootOutDuo"];

function check(source,out,scope){
  const cur=out.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope=?").get(scope);
  const gen=out.prepare("SELECT * FROM leaderboard_generations WHERE scope=? AND generation=?").get(scope,cur.generation);
  const cfg=JSON.parse(gen.params_json);
  const meta=JSON.parse(gen.meta_json);
  const members=out.prepare("SELECT aid,status,source_revision,source_fingerprint FROM leaderboard_members WHERE scope=? AND generation=? ORDER BY aid")
    .all(scope,cur.generation);
  const all=Array.from(leaderboardSourceRows(source,cfg)).map(row=>materializeCandidate(row,{config:cfg,formula:cfg.formula}));
  assert.deepEqual(meta.arenaTabs,arenaTabCounts(source,cfg));
  assert.deepEqual(members.map(r=>[r.aid,r.status,r.source_revision,r.source_fingerprint]),
    all.map(({member})=>[member.aid,member.status,member.sourceRevision,member.sourceFingerprint]));
  const orders=all.flatMap(row=>row.orders);
  for(const sort of ["primary","score","kd","killsPerMatch","kills","hours"]){
    const comparator=(a,b)=>{for(let i=0;i<6;i++)if(a.key[i]!==b.key[i])return b.key[i]-a.key[i];return 0;};
    const expected=orders.filter(row=>row.sort===sort).sort(comparator).map((row,idx)=>[row.aid,idx+1]);
    const current=out.prepare("SELECT aid,ordinal FROM leaderboard_order WHERE scope=? AND generation=? AND sort=? ORDER BY ordinal")
      .all(scope,cur.generation,sort).map(row=>[row.aid,row.ordinal]);
    assert.deepEqual(current,expected,scope+":"+sort);
  }
  return {cfg,members,cur};
}

test("all Arena mode/era leaderboards are recalibrated and published atomically in one native run", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-arena-leaderboard-publish-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),dest=join(dir,"publication.db");
  let source,out;
  try{
    source=new DatabaseSync(file);out=new DatabaseSync(dest);
    source.exec(`
      CREATE TABLE arena_mode_stats(aid INTEGER NOT NULL,arena_mode TEXT NOT NULL,upstream_version INTEGER,
        parser_version INTEGER,fetched_at INTEGER,gameplay_activity_at INTEGER,games_count INTEGER,kills INTEGER,
        deaths INTEGER,hours REAL,best_arp REAL,current_arp REAL,raw_json TEXT,PRIMARY KEY(aid,arena_mode));
      CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats WHERE 0;
      CREATE TABLE mode_players(mode TEXT,aid INTEGER,nickname TEXT,PRIMARY KEY(mode,aid));
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE leaderboard_profile_changes(change_id INTEGER PRIMARY KEY,mode TEXT,aid INTEGER,revision INTEGER,UNIQUE(mode,aid));
      INSERT INTO excluded_players VALUES (5);
    `);
    const insert=source.prepare("INSERT INTO arena_mode_stats VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const archive=source.prepare("INSERT INTO arena_mode_stats_history VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
    for(let i=1;i<=180;i++){
      source.prepare("INSERT INTO mode_players VALUES('arena',?,?)").run(i,"Arena "+i);
      source.prepare("INSERT INTO leaderboard_profile_changes VALUES(?,'arena',?,?)").run(i,i,i*3);
      for(const [index,mode] of ["overall",...MODE_KEYS].entries()){
        if(i%11===0&&mode==="overall")continue;
        insert.run(i,mode,4,6,CUTOFF+100,index%3===0?null:12000,i*3,i*2+index,i%10,i*2.5,1600+i,1400+i,"{}");
        if(i%14!==0)archive.run(i,mode,2,5,CUTOFF-100,12000,i*2,i*3+index,i%8,i*2,1200+i,null,"{}");
      }
    }
    const result=await cli(file,dest);
    assert.equal(result.kind,"full");assert.equal(result.scopes.length,10);
    for(const {scope} of result.scopes){
      const checked=check(source,out,scope);
      assert.equal(checked.cfg.arpSourceConfirmed,scope.includes("blastGang"));
      assert.ok(checked.members.every(row=>row.aid!==5));
      if(scope.includes("lastHero"))assert.equal(checked.cfg.minimumSample,20);
    }
    const before=out.prepare("SELECT * FROM leaderboard_current ORDER BY scope").all();
    const prev=out.prepare("SELECT * FROM leaderboard_source_cursor").all();
    assert.equal(prev[0].change_id,180);
    source.exec("UPDATE arena_mode_stats_history SET kills=145 WHERE aid=3 AND arena_mode='checkpoint';"+
      "INSERT INTO leaderboard_profile_changes VALUES (181,'regular',1,5);"+
      "UPDATE mode_players SET nickname='New arena name' WHERE aid=3 AND mode='arena';");
    out.exec("CREATE TRIGGER stop_late BEFORE INSERT ON leaderboard_order WHEN NEW.scope='arena:teamFight:after-pve'"+
      " BEGIN SELECT RAISE(ABORT,'late scope failed'); END;");
    await assert.rejects(cli(file,dest),/late scope failed/);
    assert.deepEqual(out.prepare("SELECT * FROM leaderboard_current ORDER BY scope").all(),before);
    assert.deepEqual(out.prepare("SELECT * FROM leaderboard_source_cursor").all(),prev);
    out.exec("DROP TRIGGER stop_late;");
    const fresh=await cli(file,dest,"future","false");
    assert.equal(out.prepare("SELECT change_id FROM leaderboard_source_cursor").get().change_id,181);
    for(const {scope} of fresh.scopes){
      const d=check(source,out,scope);
      if(scope.includes("blastGang"))assert.ok(d.members.every(row=>row.status==="season_unverified"));
    }
    source.exec("DELETE FROM leaderboard_profile_changes;");
    await assert.rejects(cli(file,dest),/precedes the published cursor/);
  }finally{try{out?.close();}finally{source?.close();}}
});

test("Arena incremental consumes one atomic change window across all scopes and reuses calibration", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-arena-leaderboard-delta-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),dest=join(dir,"publication.db");
  let source,out;
  const native=(...args)=>exec(rustBackendBinary(),args,{env:{PATH:""},encoding:"utf8",timeout:20_000})
    .then(({stdout})=>JSON.parse(stdout));
  const refresh=(season="initial",confirmed="false")=>native("refresh-leaderboard-arena",file,dest,"9000","6","20",season,confirmed);
  const readAll=()=>({
    generations:out.prepare("SELECT * FROM leaderboard_generations ORDER BY scope,generation").all(),
    current:out.prepare("SELECT * FROM leaderboard_current ORDER BY scope").all(),
    cursor:out.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode='arena'").get().change_id,
  });
  try{
    source=new DatabaseSync(file);out=new DatabaseSync(dest);
    const fields="aid INTEGER,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,pmc_killed_pmc INTEGER,"+
      "pmc_raids INTEGER,pmc_deaths INTEGER,hours REAL,last_played_at INTEGER,pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER";
    source.exec(`
      CREATE TABLE players(${fields},PRIMARY KEY(aid));
      CREATE TABLE mode_players(mode TEXT,${fields},stats_json TEXT,PRIMARY KEY(mode,aid));
      CREATE TABLE arena_mode_stats(aid INTEGER NOT NULL,arena_mode TEXT NOT NULL,upstream_version INTEGER,
        parser_version INTEGER,fetched_at INTEGER,gameplay_activity_at INTEGER,games_count INTEGER,kills INTEGER,
        deaths INTEGER,hours REAL,best_arp REAL,current_arp REAL,raw_json TEXT,PRIMARY KEY(aid,arena_mode));
      CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats WHERE 0;
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
    `);
    await assert.rejects(refresh(),/install-leaderboard-profile-journal/);
    await native("install-leaderboard-profile-journal",file);
    const insert=source.prepare("INSERT INTO arena_mode_stats VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const archive=source.prepare("INSERT INTO arena_mode_stats_history VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
    for(let i=1;i<=38;i++){
      source.prepare("INSERT INTO mode_players(mode,aid,nickname,profile_updated_at,fetched_at) VALUES('arena',?,?,?,?)")
        .run(i,"Arena "+i,13000+i,CUTOFF+100);
      for(const [index,mode] of ["overall",...MODE_KEYS].entries()){
        insert.run(i,mode,4,6,CUTOFF+100,12000,i*3,i*2+index,i%10,i*2.5,1600+i,1400+i,"{}");
        archive.run(i,mode,2,5,CUTOFF-100,12000,i*2,i*3+index,i%8,i*2,1200+i,null,"{}");
      }
    }
    const first=await refresh();
    assert.ok(first.scopes.every(s=>Number.isSafeInteger(s.scopeElapsedMs)&&s.scopeElapsedMs>=0));
    assert.equal(first.kind,"refresh");
    assert.ok(first.scopes.every(s=>s.kind==="full"&&s.fullReason==="initial"));
    const old=readAll();
    const config=(scope)=>JSON.parse(out.prepare("SELECT g.params_json FROM leaderboard_generations g JOIN leaderboard_current c"+
      " ON c.scope=g.scope AND c.generation=g.generation WHERE c.scope=?").get(scope).params_json);
    const formula=config("arena:checkpoint:after-pve").formula;
    source.exec("UPDATE arena_mode_stats SET kills=810 WHERE aid=2 AND arena_mode='checkpoint';"+
      "UPDATE mode_players SET fetched_at=fetched_at+1,nickname='Name changed' WHERE aid=2 AND mode='arena';"+
      "DELETE FROM arena_mode_stats WHERE aid=3; DELETE FROM mode_players WHERE aid=3 AND mode='arena';"+
      "INSERT INTO mode_players(mode,aid,nickname,fetched_at) VALUES('pve',41,'irrelevant',20000);");
    out.exec("CREATE TRIGGER stop_late_delta BEFORE UPDATE ON leaderboard_generations WHEN NEW.scope='arena:teamFight:after-pve'"+
      " BEGIN SELECT RAISE(ABORT,'late delta failure'); END;");
    await assert.rejects(refresh(),/late delta failure/);
    assert.deepEqual(readAll(),old);
    out.exec("DROP TRIGGER stop_late_delta;");
    const pending=await refresh();
    assert.ok(pending.scopes.every(s=>Number.isSafeInteger(s.scopeElapsedMs)&&s.scopeElapsedMs>=0));
    assert.ok(pending.scopes.every(s=>s.kind==="incremental"&&s.changedMembers===2));
    const after=readAll();
    assert.ok(after.cursor>old.cursor);
    assert.deepEqual(after.current.map(r=>r.generation),old.current.map(r=>r.generation));
    assert.deepEqual(config("arena:checkpoint:after-pve").formula,formula);
    for(const {scope} of pending.scopes)check(source,out,scope);
    const noops=await Promise.all([refresh(),refresh()]);
    assert.ok(noops.every(r=>r.scopes.every(s=>s.kind==="incremental"&&s.changedMembers===0)));
    source.exec("INSERT INTO excluded_players VALUES (11);");
    assert.ok((await refresh()).scopes.every(s=>s.kind==="full"&&s.fullReason==="exclusions"));
    source.exec("DROP TRIGGER trg_mode_players_leaderboard_change_update;"+
      "UPDATE mode_players SET nickname='After broken trigger' WHERE aid=4 AND mode='arena';");
    await assert.rejects(refresh(),/repair stale triggers/);
    assert.equal((await native("install-leaderboard-profile-journal",file)).journalRevision,2);
    const repaired=await refresh();
    assert.ok(repaired.scopes.every(s=>s.kind==="full"&&s.fullReason==="journal_revision"));
    for(const {scope} of repaired.scopes)check(source,out,scope);

    await t.test("Arena A→B→A reactivation catches the two stale BlastGang scopes up to the shared cursor",async()=>{
      const initial=["arena:blastGang:initial","arena:blastGang:initial:after-pve"];
      const later=["arena:blastGang:later","arena:blastGang:later:after-pve"];
      const cursor=()=>out.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode='arena'").get().change_id;
      const member=scope=>out.prepare("SELECT c.generation,m.nickname,json_extract(g.params_json,'$.nativeArenaSourceCursor') AS observed FROM leaderboard_current c"+
        " JOIN leaderboard_generations g USING(scope,generation) JOIN leaderboard_members m USING(scope,generation) WHERE scope=? AND m.aid=2").get(scope);
      const parked=initial.map(member);
      const before=cursor();
      assert.ok(parked.every(row=>row.nickname==="Name changed"));
      const switchToLater=await refresh("later","true");
      assert.equal(switchToLater.scopes.length,10);
      assert.deepEqual(switchToLater.scopes.filter(row=>row.kind==="full").map(row=>row.scope),later);
      source.exec("UPDATE mode_players SET fetched_at=fetched_at+1,nickname='Name after Arena season switch' WHERE mode='arena' AND aid=2");
      const laterDelta=await refresh("later","true");
      assert.deepEqual(laterDelta.scopes.filter(row=>later.includes(row.scope)&&row.changedMembers===1).map(row=>row.scope),later);
      const consumed=cursor();
      assert.ok(consumed>before,"the alternate season consumes the shared source change");
      assert.deepEqual(initial.map(member),parked,"inactive persisted seasons must not silently change");

      const activated=await refresh();
      assert.equal(activated.scopes.length,10);
      assert.deepEqual(activated.scopes.filter(row=>row.kind==="full").map(row=>[row.scope,row.fullReason]),
        initial.map(scope=>[scope,"scope_cursor_drift"]));
      assert.equal(activated.scopes.filter(row=>row.kind==="incremental"&&row.changedMembers===0).length,8);
      for(const [index,scope] of initial.entries()){
        const row=member(scope);
        assert.equal(row.nickname,"Name after Arena season switch",scope);
        assert.equal(row.observed,consumed,scope);
        assert.ok(row.generation>parked[index].generation,scope);
      }
      assert.equal(cursor(),consumed,"reactivation repairs each stale scope without rewinding the shared cursor");
      const repeated=await refresh();
      assert.equal(repeated.scopes.length,10);
      assert.ok(repeated.scopes.every(row=>row.kind==="incremental"&&row.changedMembers===0));
    });
  }finally{try{out?.close();}finally{source?.close();}}
});
