import { writeFileSync } from "node:fs";
import "./rust-cohort-data.mjs";

const { evaluateAndStoreRisk } = await import("../../lib/admin/risk-service.ts");
const { getModerationStore } = await import("../../lib/admin/moderation-db.ts");
const input = JSON.parse(process.argv[2]);
const risk = await evaluateAndStoreRisk(input);
const moderation = await getModerationStore();
moderation.saveRisk({
  aid: input.aid, mode: "regular", cycleId: "persistent", score: 11, tier: "low",
  factors: [], scoreVersion: 4, profileUpdatedAt: input.stats.profileUpdatedAt, evaluatedAt: input.evaluatedAt,
});
writeFileSync(process.argv[3], JSON.stringify(risk));
