import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { createArenaHistoryPayloadReader, storeArenaHistoryPayloadGroup } from "../lib/arena/history-payloads.ts";
import { encodeStorageJson } from "../lib/storage-json.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec=promisify(execFile);
const check=(file)=>exec(rustBackendBinary(),["verify-sqlite-backup",file],{
  env:{PATH:""},encoding:"utf8",timeout:10_000,
}).then(({stdout})=>JSON.parse(stdout));
const sha=(str)=>createHash("sha256").update(str).digest("hex");

test("read-only native backup verification matches SQLite and TS Arena representations",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-backup-verify-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),plain=join(dir,"bans.db");
  let source,other;
  try{
    source=new DatabaseSync(file);other=new DatabaseSync(plain);
    other.exec("CREATE TABLE names(aid INTEGER PRIMARY KEY);INSERT INTO names VALUES(8);");
    assert.deepEqual(await check(plain),{quickCheck:"ok",arenaHistoryRows:0});
    source.exec("CREATE TABLE arena_mode_stats_history(raw_json TEXT);");
    const insert=source.prepare("INSERT INTO arena_mode_stats_history VALUES (?)");
    const payload={pmcKills:20,nickname:"Player 5",notes:"fixture".repeat(1500)};
    const envelope=encodeStorageJson(JSON.stringify(payload));
    assert.ok(JSON.parse(envelope).__tarkovstats_storage);
    const input=[JSON.stringify(payload),"legacy opaque text","42",envelope];
    const group=storeArenaHistoryPayloadGroup(source,[JSON.stringify(payload),envelope]);
    assert.ok(group);
    for(const text of [...input,...group,...group])insert.run(text);
    const decode=createArenaHistoryPayloadReader(source);
    assert.deepEqual(source.prepare("SELECT raw_json FROM arena_mode_stats_history").all().map(row=>decode(row.raw_json)),
      [input[0],input[1],input[2],input[0],input[0],envelope,input[0],envelope]);
    const version=source.prepare("PRAGMA data_version").get().data_version;
    const valid=await check(file);
    assert.deepEqual(valid,{quickCheck:"ok",arenaHistoryRows:8});
    assert.equal(source.prepare("PRAGMA data_version").get().data_version,version);
    assert.equal(existsSync(file+"-journal"),false);
    const invalid=join(dir,"invalid.db");writeFileSync(invalid,"not SQLite");
    await assert.rejects(check(invalid),/backup verification failed/);
    const missing=join(dir,"absent.db");await assert.rejects(check(missing),/requires an existing SQLite/);
    assert.equal(existsSync(missing),false);
  }finally{try{source?.close();}finally{other?.close();}}
});

test("backup history corruption rejects exactly the suspect members instead of suppressing bad payloads",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-backup-corrupt-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"history.db");
  let db;
  try{
    db=new DatabaseSync(file);
    db.exec("CREATE TABLE arena_mode_stats_history(raw_json TEXT)");
    const add=db.prepare("INSERT INTO arena_mode_stats_history VALUES(?)");
    const nativeAndTsReject=async(payload,pattern)=>{
      db.exec("DELETE FROM arena_mode_stats_history");add.run(payload);
      assert.throws(()=>createArenaHistoryPayloadReader(db)(payload));
      await assert.rejects(check(file),pattern);
    };
    const envelope=encodeStorageJson(JSON.stringify({pmcKills:40,body:"test".repeat(2500)}));
    const broken=JSON.parse(envelope);broken.pmcKills=41;
    await nativeAndTsReject(JSON.stringify(broken),/storage envelope failed/);
    const refs=storeArenaHistoryPayloadGroup(db,[JSON.stringify({body:"fixture".repeat(3000)})]);
    assert.ok(refs);
    const rule=JSON.parse(refs[0]);
    const [format,digest,index]=rule.__tarkovstats_arena_history;
    await nativeAndTsReject(JSON.stringify({__tarkovstats_arena_history:[format,digest,index,"0".repeat(16)]}),
      /reference metadata or checksum/);
    await nativeAndTsReject(JSON.stringify({__tarkovstats_arena_history:[format,digest,1,sha(digest+":1").slice(0,16)]}),
      /index exceeds group/);
    const good=db.prepare("SELECT payload FROM arena_history_payload_chunks").get().payload;
    db.exec("UPDATE arena_history_payload_chunks SET payload=X'001122'");
    await nativeAndTsReject(refs[0],/gzip decode failed/);
    db.prepare("UPDATE arena_history_payload_chunks SET payload=?").run(good);
    assert.equal((await check(file)).arenaHistoryRows,1);
    db.exec("DELETE FROM arena_history_payload_chunks");
    await nativeAndTsReject(refs[0],/missing or has incompatible metadata/);
    await nativeAndTsReject(null,/absent or exceeds/);
  }finally{db?.close();}
});
