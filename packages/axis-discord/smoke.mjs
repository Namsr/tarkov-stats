import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Client } from "discord.js";
import { runDiscordBot } from "./scripts/axis-discord-bot.mjs";
import { messageText } from "./lib/discord-bot/messages.mjs";

const dir = mkdtempSync(join(tmpdir(), "axis-discord-smoke-"));
const originalLogin = Client.prototype.login;
const originalFetch = globalThis.fetch;
let loginCalls = 0;
let bot;
try {
  // Build-only. Exercise the real entry point without Discord login or a ready event.
  Client.prototype.login = async () => { loginCalls++; };
  globalThis.fetch = () => { throw new Error("network is disabled in this smoke check"); };
  const env = {
    DISCORD_BOT_TOKEN: "synthetic-smoke-placeholder",
    AXIS_DISCORD_SECRET: "synthetic-smoke-placeholder-not-a-secret",
    AXIS_DISCORD_GUILD_ID: "100000000000000001",
    AXIS_DISCORD_CHANNEL_IDS: "200000000000000001",
    AXIS_DISCORD_MATCH_PREFIX: "smoke-",
    AXIS_DISCORD_API_BASE_URL: "https://native.invalid",
    AXIS_DISCORD_STATE_PATH: join(dir, "axis-discord.db"),
  };
  bot = await runDiscordBot({ env });
  assert.equal(loginCalls, 1);
  assert.equal(bot.client.isReady(), false);
  assert.equal(bot.worker.config.apiBaseUrl, env.AXIS_DISCORD_API_BASE_URL);
  const reminder = bot.store.claimReminderDue();
  assert.equal(reminder, null, "startup opens a clean temporary SQLite DB");
  assert.notEqual(messageText("ru", "accepted"), messageText("en", "accepted"));
  assert.notEqual(messageText("en", "accepted"), "axis.discord.accepted");
  console.log("AXIS Discord standalone smoke passed");
} finally {
  try { await bot?.stop(); } finally {
    Client.prototype.login = originalLogin;
    globalThis.fetch = originalFetch;
    rmSync(dir, { recursive: true, force: true });
  }
}
