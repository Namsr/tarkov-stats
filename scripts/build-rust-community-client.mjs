import { build } from "esbuild";
import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const output = resolve(process.argv[2] ?? join(root, "public/_rust/client/community"));
if (process.argv.length > 3) throw new Error("Usage: node scripts/build-rust-community-client.mjs [output-dir]");
const dictionaries = JSON.parse(await readFile(join(root, "lib/i18n/messages.json"), "utf8"));
const select = entries => Object.fromEntries(Object.entries(entries).filter(([key]) =>
  key === "common.loading" || key.startsWith("helper.") || key.startsWith("review.")
));
const en = select(dictionaries.en);
const ru = { ...en, ...select(dictionaries.ru) };
const bundle = await build({
  absWorkingDir: root,
  entryPoints: ["browser-client/community.tsx"],
  outfile: "community.js",
  platform: "browser",
  target: "es2022",
  jsx: "automatic",
  format: "esm",
  bundle: true,
  minify: true,
  metafile: true,
  write: false,
  define: { "process.env.NODE_ENV": JSON.stringify("production") },
  plugins: [{
    name: "community-messages",
    setup(builder) {
      builder.onResolve({ filter: /^@\/lib\/i18n\/dictionary$/ }, () =>
        ({ path: "community-only", namespace: "community-messages" }));
      builder.onLoad({ filter: /.*/, namespace: "community-messages" }, () => ({
        contents: `const en=${JSON.stringify(en)},ru=${JSON.stringify(ru)}; export const messagesFor=lang=>lang==="ru"?ru:en;`,
      }));
    },
  }],
});
if (Object.keys(bundle.metafile.inputs).some(path =>
  /(?:^|\/)node_modules\/next\/|(?:^|\/)lib\/(?:support[.]ts|i18n\/messages[.]json)$/.test(path),
)) throw new Error("Community client accidentally imported Next or the legacy payment module");
if (bundle.outputFiles.length !== 1 || Object.values(bundle.metafile.outputs).some(file => file.imports.length !== 0)) {
  throw new Error("Community client must be one independently deployable browser module");
}
const bytes = bundle.outputFiles[0].contents;
const hash = createHash("sha256").update(bytes).digest("hex");
const directory = join(output, hash);
await mkdir(directory, { recursive: true });
await writeFile(join(directory, "community.js"), bytes);
await writeFile(join(output, "manifest.json"), JSON.stringify({ version: 1, hash, bytes: bytes.length }) + "\n");
console.log(JSON.stringify({ communityClient: hash, bytes: bytes.length }));
