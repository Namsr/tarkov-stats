import { build } from "esbuild";
import { HOME_HERO_WIDTHS } from "../browser-client/home-hero.mjs";
import { createHash } from "node:crypto";
import { mkdir, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
export async function buildPageClient(name, location) {
  if (!["leaderboard", "compare", "home", "player", "population", "account", "support", "admin"].includes(name)) throw new Error("Unsupported Rust browser page");
  const moduleOnly = name === "leaderboard" || name === "account" || name === "support" || name === "admin";
  const documentNavigation = name === "player" || name === "population" || name === "admin";
  const output = resolve(location ?? join(root, "public/_rust/client", name));
  const bundle = await build({
    absWorkingDir: root,
    entryPoints: [`browser-client/${name}.tsx`],
    outfile: `${name}.js`,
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
      "next/link": documentNavigation ? "./browser-client/player-link.tsx" : "./browser-client/plain-link.tsx",
      "next/image": name === "home" ? "./browser-client/home-image.tsx" : "./browser-client/plain-image.tsx",
      "@/lib/use-tracked-router": "./browser-client/plain-tracked-router.ts",
      ...(documentNavigation ? { "next/navigation": "./browser-client/player-navigation.ts" } : {}),
    },
  });
  const inputs = Object.keys(bundle.metafile.inputs);
  if (inputs.some(path => /^(?:\.\/)?app\//u.test(path))) {
    throw new Error(`${name} imported a legacy Next route instead of a browser component`);
  }
  if (inputs.some(path =>
    /(?:^|\/)node_modules\/next\/|(?:^|\/)lib\/(?:support[.]ts|i18n\/messages[.]json)$/.test(path),
  )) throw new Error(`${name} imported Next or the full legacy dictionary`);
  if (name === "support" && inputs.some(path =>
    /(?:^|\/)support-payment-defaults[.]json$/.test(path),
  )) throw new Error("Support browser code must load payment details from the public endpoint");
  const files = new Map(bundle.outputFiles.map(file => [file.path.split(/[\\/]/u).at(-1), file.contents]));
  const names = moduleOnly ? [`${name}.js`] : [`${name}.js`, `${name}.css`];
  if (files.size !== names.length || names.some(file => !files.has(file))
      || Object.values(bundle.metafile.outputs).some(file => file.imports.length !== 0)) {
    throw new Error(`${name} must be an independently deployable browser bundle`);
  }
  if (name === "home") {
    // Pre-size the existing hero at build time instead of requiring a Next
    // image optimizer or downloading the original 2400px image on phones.
    const { default: sharp } = await import("sharp");
    const source = join(root, "public/home/tarkov-key-art.webp");
    for (const width of HOME_HERO_WIDTHS) {
      const file = `hero-${width}.webp`;
      files.set(file, await sharp(source).resize({ width, withoutEnlargement: true }).webp({ quality: 80 }).toBuffer());
      names.push(file);
    }
  }
  const combined = createHash("sha256");
  const checked = {};
  for (const file of names) {
    const bytes = files.get(file);
    const sha256 = createHash("sha256").update(bytes).digest("hex");
    checked[file] = { bytes: bytes.length, sha256 };
    combined.update(file).update("\0").update(sha256).update("\0");
  }
  // Preserve the deployed contract for the one-file modules.
  const hash = moduleOnly ? checked[names[0]].sha256 : combined.digest("hex");
  const manifest = moduleOnly
    ? { version: 1, hash, bytes: checked[names[0]].bytes }
    : { version: 2, hash, files: checked };
  const directory = join(output, hash);
  await mkdir(directory, { recursive: true });
  for (const [file, bytes] of files) await writeFile(join(directory, file), bytes);
  await writeFile(join(output, "manifest.json"), JSON.stringify(manifest) + "\n");
  return manifest;
}
