import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import test from "node:test";
import sharp from "sharp";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function run(input,args=[]){
  return new Promise((resolve,reject)=>{
    const child=spawn(rustBackendBinary(),["test-support-payment-qr",...args],
      {env:{PATH:""},stdio:["pipe","pipe","pipe"],timeout:12_000});
    let stdout="",stderr="";
    child.stdout.on("data",chunk=>{stdout+=chunk;});
    child.stderr.on("data",chunk=>{stderr+=chunk;});
    child.on("error",reject);
    child.on("close",code=>{
      if(code===0){try{resolve(JSON.parse(stdout));}catch(error){reject(error);}}
      else reject(new Error(stderr));
    });
    child.stdin.end(input);
  });
}
const raw=(width,height)=>({raw:{width,height,channels:3}});
test("portable native QR normalization preserves orientation, QR contrast and immutable hashes",{
  skip:process.env.RUST_NATIVE_PAYMENT_FIXTURE!=="1" && "debug-only fixture command",
},async()=>{
  const svg=Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="1000"><rect width="1600" height="1000" fill="#fff"/><path d="M240 240h120v120H240zM400 240h80v80h-80zM560 400h120v120H560z" fill="#000"/></svg>');
  const png=await sharp(svg).png().toBuffer();
  const tiny=await sharp(svg).resize({width:200}).webp().toBuffer();
  const jpeg=await sharp(svg).resize({width:200}).jpeg({quality:95}).withMetadata({orientation:6}).toBuffer();
  for(const [input,width,height] of [[png,1024,640],[tiny,200,125],[jpeg,125,200]]){
    const normalized=await run(input.toString("base64"));
    const bytes=Buffer.from(normalized.data,"base64");
    assert.equal(normalized.mime,"image/webp");
    assert.equal(normalized.revision,createHash("sha256").update(bytes).digest("hex"));
    const image=sharp(bytes);
    const meta=await image.metadata();
    assert.deepEqual([meta.format,meta.width,meta.height],["webp",width,height]);
    assert.ok(!meta.exif);
    assert.deepEqual(await run(input,["--bytes"]),normalized);
    const { data: pixels }=await image.removeAlpha().toColourspace("b-w").raw().toBuffer({resolveWithObject:true});
    assert.ok(pixels.some(v=>v<10));
    assert.ok(pixels.some(v=>v>245));
  }
  const frames=Buffer.alloc(24*48*3);
  frames.fill(255,24*24*3);
  const animated=await sharp(frames,{raw:{...raw(24,48).raw,pageHeight:24}})
    .webp({delay:[120,120],loop:0}).toBuffer();
  assert.equal((await sharp(animated,{animated:true}).metadata()).pages,2);
  const large=await sharp({create:{width:7200,height:3400,channels:3,background:"white"}}).png().toBuffer();
  for(const partial of [
    jpeg.subarray(0,jpeg.length-12), png.subarray(0,35), animated, svg, large,
  ])await assert.rejects(run(partial.toString("base64")),/invalid_qr/);
  await assert.rejects(run("A".repeat(4*Math.ceil(4*1024*1024/3)+1)),/qr_too_large/);
  await assert.rejects(run(Buffer.alloc(4*1024*1024+1),["--bytes"]),/qr_too_large/);
  await assert.rejects(run("Z g=="),/invalid_qr/);
});
