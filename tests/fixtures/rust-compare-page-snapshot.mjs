import { existsSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { createCohortFixture, rustCohortBinary, seedRouteOwners } from "./rust-cohort-data.mjs";
import { removeClosedFixture } from "./remove-closed-fixture.mjs";

export async function seedComparePageFixture(t = { diagnostic: message => process.emitWarning(message) }) {
  const keys = ["SQLITE_PATH","BANS_SQLITE_PATH","PROGRESSION_SQLITE_PATH","ADMIN_ANALYTICS_SQLITE_PATH",
    "REPORTS_SQLITE_PATH","AVERAGE_PUBLICATION_SQLITE_PATH"];
  const before = Object.fromEntries(keys.map(key => [key,process.env[key]]));
  const f = await createCohortFixture("rust-compare-ssr-");
  // Any debug capture, should the seeded snapshot stop satisfying the stored
  // contract, must fail locally rather than contacting a real upstream.
  const source = createServer((_req,res)=>res.writeHead(503).end());
  const ids = [2100,2101];
  async function close() {
    try {
      if (source.listening) {
        source.closeAllConnections();
        await new Promise((resolve,reject)=>source.close(error=>error ? reject(error) : resolve()));
      }
    } finally {
      try { f.db.close(); }
      finally {
        for (const [key,value] of Object.entries(before)) {
          if (value === undefined) delete process.env[key];
          else process.env[key]=value;
        }
      }
    }
    removeClosedFixture(t,f.directory);
  }
  try {
    await new Promise((resolve,reject)=>{
      source.once("error",reject);
      source.listen(0,"127.0.0.1",resolve);
    });
    const now=Date.now();
    // A real, fresh, tiny publication keeps fixture requests fully offline.
    writeFileSync(join(f.directory,"achievements-regular.json"),JSON.stringify({
      version:2,mode:"regular",savedAt:now,entries:[{
        id:"fixture-achievement",name:"Fixture Achievement",nameEn:"Fixture Achievement",nameRu:null,
        descriptionEn:null,descriptionRu:null,imageUrl:null,side:"all",rarity:"common",
        playersCompletedPercent:null,adjustedPlayersCompletedPercent:null,
      }],
    }));
    const progress = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
    try {
      for (const mode of ["regular","pve"]) {
        await seedRouteOwners(2100,32,mode);
        f.seed(Array.from({length:30},(_,index)=>({aid:2102+index,
          hours:1000,pmc_raids:500,total_raids:500,last_played_at:now-86400000})),now,mode);
        progress.prepare("UPDATE progression_snapshots SET captured_at=?, stats_json=json_set(stats_json,'$.pvpStatsParserVersion',2,'$.nickname','Fixture ' || mode || ' ' || aid) WHERE mode=? AND aid BETWEEN 2100 AND 2101").run(now,mode);
        for (const aid of ids) {
          const saved=progress.prepare("SELECT stats_json,upstream_updated_at FROM progression_snapshots WHERE mode=? AND aid=?").get(mode,aid);
          f.seed([{aid,nickname:`Fixture ${mode} ${aid}`,hours:1000,pmc_raids:500,total_raids:500,
            profile_updated_at:saved.upstream_updated_at,stats_json:saved.stats_json}],now,mode);
        }
      }
    } finally { progress.close(); }
    let restricted="";
    if (process.platform !== "win32") {
      const nice=["/usr/bin/nice","/bin/nice"].find(existsSync);
      if (!nice) throw new Error("this fixture requires system nice");
      restricted=join(f.directory,"only-nice");
      mkdirSync(restricted);
      symlinkSync(nice,join(restricted,"nice"));
    }
    const env = {
      ...Object.fromEntries(keys.map(key=>[key,process.env[key]])),
      PATH:restricted,
      NODE_ENV:"test",
      RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+source.address().port,
      RUST_COHORT_BIN:rustCohortBinary(),
      ARENA_UI_UPSTREAM:"web:3000",
      RUST_ABOUT_SSR_ENABLED:"false",
      RUST_COMMUNITY_SSR_ENABLED:"false",
      RUST_LEADERBOARD_SSR_ENABLED:"false",
      RUST_COMPARE_SSR_ENABLED:"true",
      RUST_REGULAR_PROFILE_API_ENABLED:"true",
      RUST_PVE_PROFILE_API_ENABLED:"true",
      RUST_ARENA_PROFILE_API_ENABLED:"true",
      RUST_SEASONAL_PROFILE_API_ENABLED:"true",
      RUST_PERSISTENT_COHORT_API_ENABLED:"true",
      ARENA_COHORT_API_UPSTREAM:"web:3001",
      PLAYER_RISK_API_UPSTREAM:"web:3001",
      RUST_PROGRESSION_TIMELINE_ENABLED:"true",
      AVERAGE_PUBLICATIONS_ENABLED:"false",
      ACHIEVEMENTS_CACHE_DIR:f.directory,
      SEASONAL_ENABLED:"false",
    };
    return { env, ids, directory:f.directory, close };
  } catch (error) {
    await close();
    throw error;
  }
}
