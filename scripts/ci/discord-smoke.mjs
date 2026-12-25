import assert from "node:assert/strict";
import { existsSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { Client } from "discord.js";
import { runDiscordBot } from "./scripts/axis-discord-bot.mjs";
import { DiscordJobStore } from "./lib/discord-bot/state.mjs";
assert.equal(process.getuid(), 65534);
assert.equal(process.getgid(), 65534);
assert.match(process.version, /^v22[.]/);
assert.equal(typeof Client, "function");
assert.equal(typeof runDiscordBot, "function");
assert.throws(() => createRequire(import.meta.url).resolve("next"), {code: "MODULE_NOT_FOUND"});
for (const path of ["server.js", ".next", "node_modules/next", ".env", ".env.discord", ".smoke.mjs"]) {
  assert.equal(existsSync(path), false, path);
}
assert.deepEqual(readdirSync("/data"), []);
const store = new DiscordJobStore("/data/smoke.db");
try {
  store.enqueueReminder("100000000000000001", "200000000000000001", 42);
  assert.equal(store.claimReminderDue()?.match_number, 42);
} finally { store.close(); }
