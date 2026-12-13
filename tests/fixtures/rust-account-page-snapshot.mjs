import { createHmac, randomBytes } from "node:crypto";
import { seedComparePageFixture } from "./rust-compare-page-snapshot.mjs";

export async function seedAccountPageFixture() {
  const snapshot = await seedComparePageFixture();
  try {
    const { getFavoritesStore } = await import("../../lib/db.ts");
    const store = await getFavoritesStore();
    const pairs = [
      { subject:"fixture-account-alpha", aid:2100, nickname:"Alpha fixture pinned player", isAdmin:true },
      { subject:"fixture-account-beta", aid:2101, nickname:"Beta fixture pinned player", isAdmin:false },
    ];
    for (const {subject,aid,nickname} of pairs) {
      await store.add(subject,aid,nickname,"fixture private note",{mode:"regular",cycleId:"persistent"});
    }
    const testOnlyKey = randomBytes(32).toString("base64url");
    function session(subject) {
      const encode = input=>Buffer.from(JSON.stringify(input)).toString("base64url");
      const payload = encode({alg:"HS256"})+"."+encode({sub:subject,name:"Fixture",exp:Math.floor(Date.now()/1000)+3600});
      return payload+"."+createHmac("sha256",testOnlyKey).update(payload).digest("base64url");
    }
    return {
      ...snapshot,pairs,session,
      env:{...snapshot.env,RUST_COMPARE_SSR_ENABLED:"false",RUST_ACCOUNT_SSR_ENABLED:"true",
        AUTH_SECRET:testOnlyKey,RUST_FAVORITE_STATS_API_ENABLED:"true",ADMIN_GOOGLE_SUB:pairs[0].subject},
    };
  } catch (error) {
    await snapshot.close();
    throw error;
  }
}
