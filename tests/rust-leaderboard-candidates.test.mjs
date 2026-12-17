import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import test from "node:test";
import { materializeCandidate } from "../lib/leaderboard/materialize.ts";
import { compareOrderKeys } from "../lib/leaderboard/ranking.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function run(context,rows,{finalNewline=true}={}){
  return new Promise((resolve,reject)=>{
    const program=spawn(rustBackendBinary(),["materialize-leaderboard-candidates"],
      {stdio:["pipe","pipe","pipe"],timeout:5_000,env:{PATH:""}});
    let stdout="",stderr="";
    program.stdout.on("data",chunk=>{stdout+=chunk;});
    program.stderr.on("data",chunk=>{stderr+=chunk;});
    program.on("error",reject);
    program.on("close",code=>{
      if(code!==0){reject(new Error(stderr));return;}
      try{resolve(stdout.split("\n").filter(Boolean).map(line=>JSON.parse(line)));}
      catch(error){reject(error);}
    });
    program.stdin.end([context,...rows].map(row=>JSON.stringify(row)).join("\n")+(finalNewline?"\n":""));
  });
}
function tolerant(value,canonical){
  if(typeof value==="number"&&typeof canonical==="number"&&Math.abs(value-canonical)<1e-10)return canonical;
  if(Array.isArray(value)&&Array.isArray(canonical))return value.map((child,index)=>tolerant(child,canonical[index]));
  if(value&&canonical&&typeof value==="object"&&typeof canonical==="object"){
    return Object.fromEntries(Object.entries(value).map(([field,child])=>[field,tolerant(child,canonical[field])]));
  }
  return value;
}
test("native candidate projection preserves mode rules, profile metadata and every sort order", async()=>{
  const formula={killsWeight:0.4,kdWeight:0.3,killsPerMatchWeight:0.3,smoothing:20,
    referenceTotalKills:500,referenceKillsPerMatch:2.6,referenceDeathsPerMatch:0.4};
  const cutoff=1_800_000_000_000;
  const rows=Array.from({length:220},(_,i)=>({
    aid:100+i,nickname:i%15?"Fixture "+i:"",sourceUpdatedAt:cutoff+i,sourceRevision:i%3===0?undefined:i,
    parserVersion:4,activityAt:i%11===0?null:i%9===0?cutoff-1:cutoff+i,
    activitySource:i%11===0?null:i%10===0?"profile_check":"counter_delta",matches:i%7===0?null:20+i%31,
    kills:i%17===0?null:(i%99)*3,deaths:i%13===0?null:i%20===0?0:1+i%40,
    hours:i%8===0?null:i%4===0?0:i%5===0?0.0000023:50+i%330,
    currentArp:i%5===0?null:i%37*5,bestArp:i%18===0?null:i%41*8,
    prestige:i%9===0?null:i%3===0?undefined:i%4,
  }));
  function context(mode,primaryMetric,arpSourceConfirmed,formulaOverride=formula){
    return {config:{scope:mode,mode,primaryMetric,arpSourceConfirmed,minimumSample:26,activityCutoffMs:cutoff},
      formula:formulaOverride};
  }
  for(const sample of [context("regular","performance",false),context("pve","performance",false),
    context("pvp-season","performance",false),context("arena","arp",true),context("arena","arp",false),
    context("arena","killsPerMatch",false),context("arena","performance",false),
    context("regular","performance",false,null),context("regular","performance",false,{...formula,smoothing:0})]){
    const native=await run(sample,rows);
    const old=rows.map(row=>materializeCandidate(row,sample));
    assert.deepEqual(tolerant(native,old),old,sample.config.mode+"/"+sample.config.primaryMetric);
    for(const sort of ["primary","score","kd","killsPerMatch","kills","hours"]){
      const ids=candidates=>candidates.flatMap(item=>item.orders.filter(item=>item.sort===sort))
        .sort((a,b)=>compareOrderKeys(a.key,b.key)).map(item=>item.aid);
      assert.deepEqual(ids(native),ids(old),sample.config.mode+"/"+sort);
    }
    assert.ok(native.some(entry=>entry.member.status==="inactive"));
  }
  await assert.rejects(run(context("regular","performance",false),[{...rows[0],aid:0}]),/invalid leaderboard source row/);
  await assert.rejects(run(context("regular","performance",false),rows.slice(0,1),{finalNewline:false}),/invalid leaderboard candidate frame/);
});
