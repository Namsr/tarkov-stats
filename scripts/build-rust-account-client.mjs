import { buildPageClient } from "./build-rust-page-client.mjs";
if (process.argv.length > 3) throw new Error("Usage: node scripts/build-rust-account-client.mjs [output-dir]");
console.log(JSON.stringify(await buildPageClient("account", process.argv[2])));
