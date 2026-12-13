import { build } from "esbuild";
import { createHash } from "node:crypto";
import { mkdir, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const output = resolve(process.argv[2] ?? join(root, "public/_rust/client/leaderboard"));
if (process.argv.length > 3) throw new Error("Usage: node scripts/build-rust-leaderboard-client.mjs [output-dir]");
const bundle = await build({
  absWorkingDir: root,
  entryPoints: ["browser-client/leaderboard.tsx"],
  outfile: "leaderboard.js",
  platform: "browser",
  target: "es2022",
  jsx: "automatic",
  format: "esm",
  bundle: true,
  minify: true,
  metafile: true,
  write: false,
  define: { "process.env.NODE_ENV": JSON.stringify("production") },
  alias: {
    "next/link": "./browser-client/plain-link.tsx",
    "next/image": "./browser-client/plain-image.tsx",
  },
});
if (Object.keys(bundle.metafile.inputs).some(path =>
  /(?:^|\/)node_modules\/next\/|(?:^|\/)lib\/(?:support[.]ts|i18n\/messages[.]json)$/.test(path),
)) throw new Error("Leaderboard client accidentally imported Next or the full legacy dictionary");
if (bundle.outputFiles.length !== 1 || Object.values(bundle.metafile.outputs).some(file => file.imports.length !== 0)) {
  throw new Error("Leaderboard client must be one independently deployable browser module");
}
const bytes = bundle.outputFiles[0].contents;
const hash = createHash("sha256").update(bytes).digest("hex");
const directory = join(output, hash);
await mkdir(directory, { recursive: true });
await writeFile(join(directory, "leaderboard.js"), bytes);
await writeFile(join(output, "manifest.json"), JSON.stringify({ version: 1, hash, bytes: bytes.length }) + "\n");
console.log(JSON.stringify({ leaderboardClient: hash, bytes: bytes.length }));
