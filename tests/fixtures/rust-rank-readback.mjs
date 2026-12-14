import assert from "node:assert/strict";

const ARENA = ["blastGang", "checkpoint", "lastHero", "shootOutDuo", "teamFight"];
const name = /^[A-Za-z0-9._-]{1,128}$/;

// request(path) is a typed transport to a disposable Caddy peer. Do not pass
// production records, a live database or a public host to this smoke.
export async function assertRankReadback(request, receipt, { cycle, arpSeason }) {
  assert.match(cycle,name);
  assert.match(arpSeason,name);
  const scopes = [
    ["regular",{mode:"regular"}], ["pve",{mode:"pve"}],
    ["seasonal:"+cycle,{mode:"pvp-season",cycle}],
  ];
  for (const arenaMode of ARENA) {
    for (const arenaPeriod of ["before-pve","after-pve"]) {
      const prefix="arena:"+arenaMode+(arenaMode==="blastGang"?":"+arpSeason:"");
      scopes.push([prefix+(arenaPeriod==="after-pve"?":after-pve":""),
                   { mode:"arena",arenaMode,arenaPeriod }]);
    }
  }
  assert.equal(Array.isArray(receipt),true);
  assert.equal(receipt.length,scopes.length);
  const expectations = new Map(receipt.map(({scope,generation,generated_at}) => {
    assert.equal(typeof scope,"string");
    assert.ok(Number.isSafeInteger(generation) && generation>0);
    assert.ok(Number.isSafeInteger(generated_at) && generated_at>0);
    return [scope,{generation,generated_at}];
  }));
  assert.equal(expectations.size,scopes.length,"duplicate persisted scope");
  let ranked=0;
  for (const [scope,arg] of scopes) {
    const expected=expectations.get(scope);
    assert.ok(expected,"missing persisted scope: "+scope);
    const route="/api/leaderboard?"+new URLSearchParams({...arg,limit:"2"});
    const got=await request(route);
    assert.equal(got.status,200,scope);
    assert.equal(got.cacheControl,"private, no-store",scope);
    assert.equal(got.body?.meta?.generation,expected.generation,scope);
    assert.equal(got.body?.meta?.generatedAt,expected.generated_at,scope);
    assert.equal(got.body?.meta?.mode,arg.mode,scope);
    assert.equal(got.body?.meta?.arenaMode,arg.arenaMode ?? null,scope);
    if(arg.arenaPeriod)assert.equal(got.body.meta.arenaPeriod,arg.arenaPeriod,scope);
    assert.equal(got.body?.meta?.cycleId,arg.cycle ?? null,scope);
    assert.ok(Array.isArray(got.body.top) && got.body.top.length<=2,scope);
    if(got.body.top.some(row=>row.status==="ranked" && Number.isSafeInteger(row.primaryRank) && row.primaryRank>0))ranked++;
  }
  assert.ok(ranked>0,"supply a real eligible synthetic ranked member; generation-only coverage is insufficient");
  return scopes.length;
}

export async function assertRankPolicyFailsClosed(request) {
  const got=await request("/api/leaderboard?mode=regular&limit=2");
  assert.equal(got.status,503);
  assert.equal(got.cacheControl,"private, no-store");
  assert.equal(got.body?.code,"leaderboard_unavailable");
  assert.equal(got.body?.top,undefined);
}
