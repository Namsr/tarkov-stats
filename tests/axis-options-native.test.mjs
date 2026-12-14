import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("the AXIS preflight advertises the actual methods without touching data",{
  skip:process.env.RUST_AXIS_HTTP_FEATURES!=="1" && "explicit native AXIS feature pair required",
},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"tarkov-axis-allow-"));
  const app=await startRustBackend({
    PATH:"",ADMIN_ANALYTICS_SQLITE_PATH:join(dir,"axis.db"),SQLITE_PATH:join(dir,"players.db"),
    PROGRESSION_SQLITE_PATH:join(dir,"progression.db"),
    RUST_AXIS_SUBMISSION_API_ENABLED:"true",RUST_AXIS_DISCORD_SUBMISSION_API_ENABLED:"true",
    RUST_AXIS_MATCH_STATS_API_ENABLED:"true",
  });
  t.after(async()=>{try { await app.stop(); } finally { removeClosedFixture(t,dir); }});
  for(const [path,allow] of [
    ["/api/admin/axis-league/editors","GET, HEAD, OPTIONS, POST"],
    ["/api/admin/axis-league/match-stats","OPTIONS, POST"],
    ["/api/admin/axis-league","GET, HEAD, OPTIONS, POST"],
    ["/api/axis-league/match-submission","OPTIONS, POST"],
    ["/api/axis-league/profiles","OPTIONS, POST"],
    ["/api/integrations/discord/axis-submission","OPTIONS, POST"],
    ["/api/admin/axis-league/match-review","GET, HEAD, OPTIONS"],
  ]){
    const reply=await fetch(app.base+path,{method:"OPTIONS",signal:AbortSignal.timeout(6000)});
    assert.equal(reply.status,204,path);
    assert.equal(reply.headers.get("allow"),allow,path);
    assert.equal(await reply.text(),"");
  }
});
