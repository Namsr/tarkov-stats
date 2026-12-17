import { buildPageClient } from "./build-rust-page-client.mjs";
if (process.argv.length > 3) throw new Error("Usage: node scripts/build-rust-admin-client.mjs [output-dir]");
console.log(JSON.stringify(await buildPageClient("admin", process.argv[2])));
