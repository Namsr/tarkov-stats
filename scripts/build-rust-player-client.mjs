import { buildPageClient } from "./build-rust-page-client.mjs";
if (process.argv.length > 3) throw new Error("Usage: node scripts/build-rust-player-client.mjs [output-dir]");
console.log(JSON.stringify(await buildPageClient("player", process.argv[2])));
