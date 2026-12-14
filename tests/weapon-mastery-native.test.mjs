
import assert from "node:assert/strict";
import {execFile} from "node:child_process";
import {mkdtemp,readFile,readdir,rm,stat} from "node:fs/promises";
import {createServer} from "node:http";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {promisify} from "node:util";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import {rustBackendBinary} from "./fixtures/rust-seasonal-http.mjs";

const data=entries=>JSON.stringify({data:{mastering:entries}});
const entries=[
  {id:" first ",weapons:[" hand ","",3],level2:"11",level3:"23"},
  {id:"Second",weapons:["smg"],level2:0,level3:27},
];
const expected=[{id:"first",weapons:["hand"],level2:11,level3:23},{id:"Second",weapons:["smg"],level2:0,level3:27}];

test("native mastery reference persists only complete accepted data and keeps stale entries on upstream errors",async(t)=>{
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary||process.env.PVE_SYNC_HTTP_FIXTURE!=="1")return t.skip("debug backend and controlled HTTP fixture required");
  const dir=await mkdtemp(join(tmpdir(),"native-mastering-cache-")),path=join(dir,"weapon-mastery.json");
  const requests=[];
  let mode="invalid";
  const source=createServer((req,res)=>{
    requests.push([req.url,req.headers.authorization??null,req.headers["cache-control"]]);
    if(mode==="failure"){res.writeHead(503).end();return;}
    if(mode==="partial"){res.setHeader("Connection","close");res.setHeader("Content-Length","90000");res.end("{");return;}
    if(mode==="oversized"){res.setHeader("Content-Length",String(17*1024*1024));res.end();return;}
    if(mode==="invalid"){res.end(data([entries[0],entries[0]]));return;}
    res.end(data(entries));
  });
  try{
    await new Promise(resolve=>source.listen(0,"127.0.0.1",resolve));
    const run=async(args=[],stdin="")=>{
      const proc=promisify(execFile)(binary,["sync-weapon-mastery",dir,...args],{timeout:8000,encoding:"utf8",
        env:{...process.env,PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+source.address().port}});
      proc.child.stdin.on("error",()=>{});
      proc.child.stdin.end(stdin);
      return JSON.parse((await proc).stdout);
    };
    await assert.rejects(run(),/invalid or duplicate mastery entries/);
    assert.deepEqual(await readdir(dir),[]);
    mode="valid";
    const update=await run();
    assert.equal(update.state,"updated");
    assert.equal(update.entries,2);
    const cache=await readFile(path,"utf8");
    assert.deepEqual(JSON.parse(cache),{version:1,savedAt:update.savedAt,entries:expected});
    const mtime=(await stat(path)).mtimeMs;
    const count=requests.length;
    assert.deepEqual(await run(),{state:"fresh",savedAt:update.savedAt,entries:2});
    assert.equal(requests.length,count);
    assert.equal((await stat(path)).mtimeMs,mtime);
    for(const response of ["invalid","oversized","failure","partial"]){
      mode=response;
      const stale=await run(["--force"]);
      assert.equal(stale.state,"stale");
      assert.equal(stale.entries,2);
      assert.equal(stale.savedAt,update.savedAt);
      assert.equal(await readFile(path,"utf8"),cache);
      assert.deepEqual(await readdir(dir),["weapon-mastery.json"]);
    }
    assert.ok(requests.every(([name,auth,cc])=>name==="/regular/items"&&auth===null&&cc.includes("no-store")));
    await assert.rejects(run(["--from-stdin"],"{"),/invalid mastery reference document/);
    const offline=await run(["--from-stdin"],data([{id:"reload",weapons:["w"],level2:12,level3:12}]));
    assert.equal(offline.state,"updated");
    assert.deepEqual(JSON.parse(await readFile(path,"utf8")).entries,[{id:"reload",weapons:["w"],level2:12,level3:12}]);
    assert.deepEqual(await readdir(dir),["weapon-mastery.json"]);
  }finally {
    source.closeAllConnections();source.close();
    removeClosedFixture(t, dir);
  }
});

// Scheduled CI uses an optimized backend without debug network overrides.
test("native mastery reference validates offline reload without network",async(t)=>{
  const dir=await mkdtemp(join(tmpdir(),"native-offline-mastery-"));
  try {
    const run=async(stdin)=>{
      const proc=promisify(execFile)(rustBackendBinary(),["sync-weapon-mastery",dir,"--from-stdin"],{
        timeout:8000,encoding:"utf8",env:{...process.env,PATH:"",NODE_ENV:"test"}});
      proc.child.stdin.on("error",()=>{});
      proc.child.stdin.end(stdin);
      return JSON.parse((await proc).stdout);
    };
    const good=await run(data(entries));
    assert.equal(good.state,"updated");
    const last=await readFile(join(dir,"weapon-mastery.json"),"utf8");
    assert.deepEqual(JSON.parse(last).entries,expected);
    await assert.rejects(run("{"),/invalid mastery reference document/);
    assert.equal(await readFile(join(dir,"weapon-mastery.json"),"utf8"),last);
  }finally {
    removeClosedFixture(t, dir);
  }
});
