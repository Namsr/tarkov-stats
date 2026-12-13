import { buildPageClient } from "./build-rust-page-client.mjs";
if (process.argv.length > 3) throw new Error("Usage: node scripts/build-rust-support-client.mjs [output-dir]");
console.log(JSON.stringify(await buildPageClient("support", process.argv[2])));
