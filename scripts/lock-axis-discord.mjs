import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const read = file => JSON.parse(readFileSync(file, "utf8"));
const rootLock = new URL("../package-lock.json", import.meta.url);
const manifestFile = new URL("../packages/axis-discord/package.json", import.meta.url);
const botLock = new URL("./package-lock.json", manifestFile);

export function projectDiscordLock(root, manifest) {
  const { name, version, dependencies, engines } = manifest;
  if (root.lockfileVersion !== 3 || Object.keys(dependencies).length !== 1 ||
      dependencies["discord.js"] !== root.packages[""].dependencies["discord.js"] ||
      dependencies["discord.js"] !== root.packages["node_modules/discord.js"]?.version) {
    throw new Error("Pin the standalone manifest to the exact root Discord.js version first");
  }
  const packages = { "": { name, version, dependencies, engines } };
  const included = new Set();

  const resolveFrom = (parent, name) => {
    for (let path = parent; path; ) {
      const candidate = `${path}/node_modules/${name}`;
      if (Object.hasOwn(root.packages, candidate)) return candidate;
      path = path.slice(0, Math.max(0, path.lastIndexOf("/node_modules/")));
    }
    const candidate = `node_modules/${name}`;
    return Object.hasOwn(root.packages, candidate) ? candidate : null;
  };
  const include = key => {
    if (included.has(key)) return;
    included.add(key);
    const entry = root.packages[key];
    if (!entry?.version || !entry?.resolved || !entry?.integrity || entry.dev || entry.link) {
      throw new Error(`Invalid locked Discord runtime dependency: ${key}`);
    }
    for (const dep of Object.keys({ ...entry.dependencies, ...entry.optionalDependencies, ...entry.peerDependencies })) {
      const resolved = resolveFrom(key, dep);
      if (resolved) include(resolved);
      else if (!entry.optionalDependencies?.[dep] && !entry.peerDependenciesMeta?.[dep]?.optional) {
        throw new Error(`Missing locked Discord dependency: ${key} -> ${dep}`);
      }
    }
  };
  include("node_modules/discord.js");
  for (const key of [...included].sort()) packages[key] = root.packages[key];
  return { name, version, lockfileVersion: 3, requires: true, packages };
}

export function expectedDiscordLock() {
  return projectDiscordLock(read(rootLock), read(manifestFile));
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const output = JSON.stringify(expectedDiscordLock(), null, 2) + "\n";
  if (process.argv[2] === "--write") writeFileSync(botLock, output);
  else if (readFileSync(botLock, "utf8") !== output) {
    throw new Error("Standalone Discord lock drifted; run node scripts/lock-axis-discord.mjs --write");
  }
}
