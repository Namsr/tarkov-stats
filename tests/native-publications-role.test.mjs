import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";

const image = "sha256:" + "a".repeat(64), revision = "b".repeat(40), id = "c".repeat(64);
const fakeDocker = `#!${process.execPath}
const fs=require("node:fs");
const args=process.argv.slice(2);
if(args.shift()!=="--host"||args.shift()!=="unix:///var/run/docker.sock")process.exit(62);
fs.appendFileSync(process.env.TEST_LOG,JSON.stringify(args)+"\\n");
const mode=process.env.TEST_MODE;
switch(args[0]+":"+args[1]){
 case "image:inspect": console.log(process.env.TEST_IMAGE+" "+(mode==="mismatch"?"wrong":process.env.TEST_REV)+" [\\"/app/tarkov-backend\\"]"); break;
 case "volume:inspect":
  console.log("scratch-fixture|local|/scratch-fixture|"+(mode==="replaced"&&fs.existsSync(process.env.TEST_OWNER)?"new":"original")); break;
 case "create:--name":
  if(mode==="foreign"){process.exitCode=125;break}
  fs.writeFileSync(process.env.TEST_OWNER,args[args.indexOf("--label")+1].split("=")[1]);
  console.log(process.env.TEST_ID); break;
 case "container:inspect":
  if(args[3].includes(".State"))console.log(mode==="running"?"true 0":"false 0");
  else if(args[3].includes(".Mounts"))console.log(mode==="mismount"?"volume wrong-volume true":"volume scratch-fixture true");
  else console.log(process.env.TEST_ID+" foreign-owner");
  break;
 case "start:--attach":
  if(mode==="timeout"||mode==="signal")setTimeout(()=>{},30000);
  else if(mode==="child-error")process.exitCode=75;
  break;
 case "stop:-t": break;
 case "rm:-f": if(mode==="rm-fail")process.exitCode=1;break;
 default:process.exitCode=63;
}
`;

function fixture(t) {
  const root=mkdtempSync(join(tmpdir(),"native-publications-launcher-"));
  const bin=join(root,"bin"), file=join(root,"launcher"), log=join(root,"calls"), owner=join(root,"owner");
  mkdirSync(bin);
  t.after(()=>rmSync(root,{recursive:true,force:true}));
  writeFileSync(join(bin,"docker"),fakeDocker,{mode:0o700});
  writeFileSync(join(bin,"systemctl"),`#!/bin/sh
case "$*" in
  'is-active --quiet tarkovstats-background.slice') exit 0;;
  'show --property=MemoryMax --value tarkovstats-background.slice') echo 536870912;;
  'show --property=MemorySwapMax --value tarkovstats-background.slice') echo 268435456;;
  *) exit 61;;
esac
`,{mode:0o700});
  const original=readFileSync("ops/run-native-publications-role.sh","utf8");
  const pair=[["/run/tarkovstats-data-sync.lock",join(root,"data-sync.lock")],
    ["/run/tarkovstats-background-job.lock",join(root,"background.lock")]];
  let source=original;
  for(const [prod,local] of pair){
    assert.ok(source.includes(prod));
    source=source.replaceAll(prod,local);
    assert.ok(!source.includes(prod));
  }
  assert.equal((source.match(/flock -w 7200/g) ?? []).length,1);
  source=source.replace("flock -w 7200","flock -w 0");
  writeFileSync(file,source);
  const env={PATH:bin+":"+process.env.PATH,TMPDIR:root,TEST_LOG:log,TEST_OWNER:owner,
    TEST_IMAGE:image,TEST_REV:revision,TEST_ID:id,
    TARKOVSTATS_NATIVE_JOB_ROLE:"averages-progression",TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME:"scratch-fixture",
    TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID:image,TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION:revision,
    TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"2",};
  return {file,env,log,locks:pair.map(([,local])=>local),
    calls:()=>existsSync(log)?readFileSync(log,"utf8").trim().split("\n").map(line=>JSON.parse(line)):[],
    run:(extra={})=>spawnSync("/bin/sh",[file],{env:{...env,...extra},encoding:"utf8",timeout:12000})};
}

test("native publications launcher requires explicit verified pin and role", {skip:process.platform!=="linux"}, t=>{
  const f=fixture(t);
  for(const extra of [
    {TARKOVSTATS_NATIVE_JOB_ROLE:"production"},
    {TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID:"tarkovstats-web:latest"},
    {TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME:"scratch-fixture\n,type=bind"},
    {TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"10801"},
  ])assert.equal(f.run(extra).status,64);
  assert.deepEqual(f.calls(),[]);
  assert.equal(f.run({TEST_MODE:"mismatch"}).status,64);
  assert.deepEqual(f.calls().map(args=>args[0]),["image"]);
});

test("native publication command retains container and cgroup bounds and exact native-only role", {skip:process.platform!=="linux"}, t=>{
  const f=fixture(t), result=f.run();
  assert.equal(result.status,0,result.stderr);
  const calls=f.calls(), command=calls.find(args=>args[0]==="create");
  assert.deepEqual(command.slice(-7),[image,"run-native-publications","--without-tempo",
    "/data/players.db","/data/progression.db","/data/average-publications.db","/app/tarkov-cohort-worker"]);
  for(const flags of [["--pull","never"],["--network","none"],["--restart","no"],["--user","1001:1001"],
    ["--cap-drop","ALL"],["--cgroup-parent","tarkovstats-background.slice"],["--memory","512m"],["--memory-swap","768m"],
    ["--entrypoint","/app/tarkov-backend"]])assert.ok(command.some((value, i) => value === flags[0] && command[i+1] === flags[1]), flags.join(" "));
  assert.ok(command.includes("--read-only"));
  assert.ok(command.includes("type=volume,source=scratch-fixture,target=/data,volume-nocopy"));
  assert.ok(!command.some(arg=>/achievement-tempo\.db|\bnode\b|web:3000/.test(arg)));
  assert.deepEqual(calls.slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
});

test("existing data and background lock owners prevent a second native container", {skip:process.platform!=="linux"}, t=>{
  const f=fixture(t);
  for(const lock of f.locks){
    const wrapped=execFileSync("flock",["-x",lock,process.execPath,"-e",
      `let r=require("child_process").spawnSync("/bin/sh",${JSON.stringify([f.file])});process.stdout.write(String(r.status));`],
    {env:f.env,encoding:"utf8",timeout:7000});
    assert.equal(wrapped,"75");
  }
  assert.deepEqual(f.calls(),[],"resource inspection must occur under both locks");
});

test("error, timeout, cancellation and ownership cleanup are bounded", {skip:process.platform!=="linux",timeout:30_000}, async t=>{
  for(const [mode,status] of [["child-error",75],["timeout",124],["running",1],["rm-fail",1],["foreign",125],["replaced",64],["mismount",64]]){
    const f=fixture(t), result=f.run({TEST_MODE:mode,TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"1"});
    assert.equal(result.status,status,mode+": "+result.stderr);
    if(mode==="replaced"||mode==="mismount"){
      assert.ok(!f.calls().some(args=>args[0]==="start"),"never start on a changed data volume");
    }
    if(mode==="foreign"){
      assert.ok(!f.calls().some(args=>["stop","rm"].includes(args[0])));
    }else{
      assert.deepEqual(f.calls().slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
    }
  }
  const f=fixture(t);
  const child=spawn("/bin/sh",[f.file],{env:{...f.env,TEST_MODE:"signal",TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"10"},stdio:"ignore"});
  const exit=once(child,"exit");
  t.after(()=>child.kill());
  for(let n=0;n<100&&!f.calls().some(args=>args[0]==="start");n++)await delay(20);
  assert.ok(f.calls().some(args=>args[0]==="start"),"attach must have started before cancellation");
  child.kill("SIGTERM");
  assert.deepEqual(await exit,[143,null]);
  assert.deepEqual(f.calls().slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
});
