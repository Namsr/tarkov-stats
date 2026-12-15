import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { gunzipSync } from "node:zlib";
import { storeArenaHistoryPayloadGroup } from "../lib/arena/history-payloads.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec=promisify(execFile);
const command=(...args)=>exec(rustBackendBinary(),args,{env:{PATH:""},encoding:"utf8",timeout:25_000})
  .then(({stdout})=>JSON.parse(stdout));
const archive=(source,dest,reserve)=>command("archive-sqlite-backup",source,dest,...(reserve===undefined?[]:[String(reserve)]));
const staged=(dir)=>readdirSync(dir).filter(name=>name.startsWith(".tarkovstats-snapshot-"));

test("native backup archive restores live WAL data and Arena content without touching source",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-backup-archive-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),packed=join(dir,"saved.db.gz");
  let source;
  try{
    source=new DatabaseSync(file);
    source.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE markers(aid INTEGER PRIMARY KEY,name TEXT);"+
      "INSERT INTO markers VALUES(4,'record in WAL'); CREATE TABLE arena_mode_stats_history(raw_json TEXT);");
    const payload={history:"old history".repeat(900)};
    const refs=storeArenaHistoryPayloadGroup(source,[JSON.stringify(payload)]);
    assert.ok(refs);
    source.prepare("INSERT INTO arena_mode_stats_history VALUES (?)").run(refs[0]);
    const wal=file+"-wal";
    assert.ok(statSync(wal).size>0);
    const original=readFileSync(file),live=readFileSync(wal);
    const result=await archive(file,packed,0);
    assert.deepEqual(result.verification,{quickCheck:"ok",arenaHistoryRows:1});
    assert.equal(statSync(packed).size,result.archiveBytes);
    assert.equal(statSync(packed).mode&0o777,0o600);
    const restored=join(dir,"restored.db");
    const plain=gunzipSync(readFileSync(packed));
    assert.equal(plain.length,result.snapshotBytes);
    writeFileSync(restored,plain);
    assert.deepEqual(await command("verify-sqlite-backup",restored),result.verification);
    const copy=new DatabaseSync(restored,{readOnly:true});
    try{
      assert.equal(copy.prepare("SELECT name FROM markers WHERE aid=4").get().name,"record in WAL");
      assert.equal(copy.prepare("SELECT raw_json FROM arena_mode_stats_history").get().raw_json,refs[0]);
    }finally{copy.close();}
    assert.deepEqual(readFileSync(file),original);
    assert.deepEqual(readFileSync(wal),live);
    assert.deepEqual(staged(dir),[]);
    assert.equal(existsSync(restored+"-wal"),false);
  }finally{source?.close();}
});

test("native backup preserves existing archives and does not expose a failed or partial output",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-backup-archive-rollback-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),packed=join(dir,"existing.db.gz");
  let source;
  try{
    source=new DatabaseSync(file);
    source.exec("CREATE TABLE notes(id INTEGER PRIMARY KEY);INSERT INTO notes VALUES(9);");
    await archive(file,packed,0);
    const previous=readFileSync(packed);
    await assert.rejects(archive(file,packed,0),/destination already exists/);
    const unstored=join(dir,"space.db.gz");
    await assert.rejects(archive(file,unstored,"18446744073709551615"),/insufficient free space before/);
    assert.equal(existsSync(unstored),false);
    assert.deepEqual(readFileSync(packed),previous);
    // Dangling symlinks are existing destination entries too.
    const linked=join(dir,"link.db.gz");
    symlinkSync(unstored,linked);
    await assert.rejects(archive(file,linked,0),/destination already exists/);
    const competing=join(dir,"competing.db.gz");
    const outcome=await Promise.allSettled([archive(file,competing,0),archive(file,competing,0)]);
    assert.equal(outcome.filter(row=>row.status==="fulfilled").length,1);
    assert.equal(outcome.filter(row=>row.status==="rejected").length,1);
    assert.ok(gunzipSync(readFileSync(competing)).length>0);
    source.exec("CREATE TABLE arena_mode_stats_history(raw_json TEXT);INSERT INTO arena_mode_stats_history VALUES (NULL);");
    const failed=join(dir,"bad.db.gz");
    await assert.rejects(archive(file,failed,0),/Arena history backup value is absent/);
    assert.equal(existsSync(failed),false);
    assert.deepEqual(readFileSync(packed),previous);
    assert.deepEqual(staged(dir),[]);
  }finally{source?.close();}
});
