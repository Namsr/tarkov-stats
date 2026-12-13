import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { materializeCandidate } from "../lib/leaderboard/materialize.ts";
import { leaderboardSourceRows, arenaTabCounts } from "../lib/leaderboard/source.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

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

test("all Arena mode/era leaderboards are recalibrated and published atomically in one native run", {timeout:45_000},async()=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-arena-leaderboard-publish-"));
  const file=join(dir,"profiles.db"),dest=join(dir,"publication.db");
  const source=new DatabaseSync(file),out=new DatabaseSync(dest);
  try{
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
  }finally{out.close();source.close();rmSync(dir,{recursive:true,force:true});}
});
