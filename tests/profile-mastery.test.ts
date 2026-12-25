import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { createRequire } from "node:module";
import { createElement, type ComponentType, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ts from "typescript";
import * as overview from "../lib/regular-profile-overview.ts";
import { buildWeaponMasteryRows, displayedWeaponMasteryProgress, normalizeWeaponMastery, parseWeaponMastery, sortWeaponMastery, weaponMasteryLevel } from "../lib/profile-mastery.ts";
import { getWeaponMastery, parseProfileStats } from "../lib/tarkov-api.ts";

test("weapon mastery parser validates handbook rows and level boundaries", () => {
  const references = parseWeaponMastery({ data: { mastering: [
    { id: "mastering-ak", weapons: ["AK-74"], level2: 100, level3: 300 },
  ] } });
  assert.equal(weaponMasteryLevel(99, references[0]), 1);
  assert.equal(weaponMasteryLevel(100, references[0]), 2);
  assert.equal(weaponMasteryLevel(299, references[0]), 2);
  assert.equal(weaponMasteryLevel(300, references[0]), 3);
  assert.throws(() => parseWeaponMastery({ data: { mastering: [
    { id: "bad", weapons: [], level2: 4, level3: 3 },
  ] } }));
});

test("stored profile mastery starts one background refresh without waiting for upstream", async () => {
  const directory = mkdtempSync(join(tmpdir(), "mastery-cache-"));
  const previousDirectory = process.env.ACHIEVEMENTS_CACHE_DIR;
  const previousFetch = globalThis.fetch;
  process.env.ACHIEVEMENTS_CACHE_DIR = directory;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  let requests = 0;
  globalThis.fetch = async () => {
    requests += 1;
    await gate;
    return new Response(JSON.stringify({ data: { mastering: [
      { id: "mastering-ak", weapons: ["AK-74"], level2: 100, level3: 300 },
    ] } }), { status: 200 });
  };
  try {
    assert.deepEqual(await getWeaponMastery({ staleOnly: true }), []);
    assert.deepEqual(await getWeaponMastery({ staleOnly: true }), []);
    assert.equal(requests, 1);
    release();
    const loaded = await getWeaponMastery();
    assert.equal(loaded[0]?.id, "mastering-ak");
  } finally {
    release();
    globalThis.fetch = previousFetch;
    if (previousDirectory === undefined) delete process.env.ACHIEVEMENTS_CACHE_DIR;
    else process.env.ACHIEVEMENTS_CACHE_DIR = previousDirectory;
    rmSync(directory, { recursive: true, force: true });
  }
});

test("profile parsing retains normalized Mastering rows for stats_json", () => {
  const stats = parseProfileStats({
    aid: 42,
    info: { nickname: "Mastery", side: "Usec", experience: 0 },
    skills: {
      Common: [{ Id: "Endurance", Progress: 4, LastAccess: 123, PointsEarnedDuringSession: 0 }],
      Mastering: [
        { Id: "AK", Progress: 12 },
        { Id: "bad", Progress: -1 },
      ],
    },
    achievements: { first_raid: 456 },
  });
  assert.deepEqual(stats.weaponMastery, [{ id: "AK", progress: 12 }]);
  assert.deepEqual(stats.commonSkills, [{ Id: "Endurance", Progress: 4, LastAccess: 123, PointsEarnedDuringSession: 0 }]);
  assert.deepEqual(stats.achievementUnlocks, { first_raid: 456 });
});

test("weapon mastery normalizes profile rows, joins names, and sorts progress descending", () => {
  const references = [
    { id: "ak", weapons: ["AK-74"], level2: 10, level3: 20 },
    { id: "sr", weapons: ["SR-2"], level2: 10, level3: 20 },
  ];
  const progress = normalizeWeaponMastery([
    { Id: "ak", Progress: 20 },
    { Id: "sr", Progress: 10 },
    { Id: "invalid", Progress: -1 },
    { Id: "ak", Progress: 1 },
  ]);
  const rows = buildWeaponMasteryRows(progress, references);
  assert.deepEqual(rows.map((row) => [row.weapon, row.progress, row.level]), [
    ["ak", 20, 3], ["sr", 10, 2],
  ]);
  assert.deepEqual(sortWeaponMastery(rows).map((row) => row.id), ["ak", "sr"]);
  assert.deepEqual(sortWeaponMastery(rows, "progress", "asc").map((row) => row.id), ["sr", "ak"]);
  assert.deepEqual(sortWeaponMastery(rows, "weapon", "asc").map((row) => row.id), ["ak", "sr"]);
  assert.deepEqual(sortWeaponMastery(rows, "weapon", "desc").map((row) => row.id), ["sr", "ak"]);
  assert.deepEqual(sortWeaponMastery([
    { id: "level1", weapon: "A", progress: 999, level: 1 },
    { id: "level3", weapon: "B", progress: 1, level: 3 },
  ]).map((row) => row.id), ["level3", "level1"]);
});

test("weapon mastery keeps sortable headers and one responsive disclosure", () => {
  const source = readFileSync("components/ProfileMastering.tsx", "utf8");
  assert.match(source, /aria-sort=/);
  assert.match(source, /className="mastering-table__sort/);
  assert.match(source, /<caption className="sr-only">/);
  assert.match(source, /showZero \|\| displayedWeaponMasteryProgress\(row.progress\) > 0/);
  assert.match(source, /previewRows=\{5\}/);
  assert.match(source, /<ProfileCollapseToggle/);
  assert.match(source, /type="checkbox" checked=\{showZero\}/);
  assert.match(source, /if \(event.target.checked\) setExpanded\(true\)/);
});

test("mastery rows use the displayed rounded value for zero partitioning", () => {
  assert.equal(displayedWeaponMasteryProgress(0.49), 0);
  assert.equal(displayedWeaponMasteryProgress(0.5), 1);
});

test("mastery API, seasonal shell and profile section order remain wired", () => {
  const route = readFileSync("app/api/player/profile/route.ts", "utf8");
  const seasonal = readFileSync("components/SeasonalPlayer.tsx", "utf8");
  const shell = readFileSync("components/ProfileShell.tsx", "utf8");

  assert.match(route, /enrichRegularViewModel[\s\S]*?enrichPersistentViewModel\("regular"/);
  assert.match(route, /enrichPersistentViewModel\("pve"/);
  assert.match(route, /async function enrichSeasonalViewModel[\s\S]*?buildWeaponMasteryRows\(viewModel\.mastering\.items, masteryReferences\)/);
  assert.match(route, /getWeaponMastery\(\{ staleOnly: true \}\)/);
  const tarkovApi = readFileSync("lib/tarkov-api.ts", "utf8");
  assert.match(tarkovApi, /signal: AbortSignal\.timeout\(MASTERY_REQUEST_TIMEOUT_MS\)/);
  assert.match(tarkovApi, /weapon-mastery\.json/);
  assert.match(seasonal, /masteryFromViewModel[\s\S]*?mastering=\{hasVisibleMastery\(masteryItems\) \? <ProfileMastering items=\{masteryItems\} \/>/);

  const sectionOrder = shell.match(/const SECTION_IDS = \[([\s\S]*?)\] as const/)?.[1] ?? "";
  const achievements = sectionOrder.indexOf("\"achievements\"");
  const mastering = sectionOrder.indexOf("\"mastering\"");
  const skills = sectionOrder.indexOf("\"skills\"");
  assert.ok(achievements >= 0 && mastering > achievements && skills > mastering);
});

test("persistent profile shells render valid mastery rows, hide invalid rows, and keep Arena separate", () => {
  const localRequire = createRequire(import.meta.url);
  const empty = () => null;
  // Execute the actual TSX modules in React SSR; isolate unrelated widgets and
  // supply the cached response just as it would arrive from the profile API.
  function compile(path: string, bindings: Record<string, unknown>) {
    const source = readFileSync(path, "utf8");
    const code = ts.transpileModule(source, { compilerOptions: {
      target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true,
    } }).outputText;
    const compiledModule = { exports: {} as Record<string, unknown> };
    new Function("require", "module", "exports", code)((name: string) => {
      if (Object.hasOwn(bindings, name)) return bindings[name];
      if (name.startsWith("@/components/")) return empty;
      return localRequire(name);
    }, compiledModule, compiledModule.exports);
    return compiledModule.exports;
  }
  const i18n = { useI18n: () => ({ lang: "en", t: (key: string) => key }) };
  const mastering = compile("components/ProfileMastering.tsx", {
    "@/lib/i18n/context": i18n,
    "@/lib/profile-mastery": { displayedWeaponMasteryProgress, sortWeaponMastery },
    "@/components/ProfileCollapsible": {
      __esModule: true, default: ({ children }: { children: ReactNode }) => children,
      ProfileCollapseToggle: empty,
    },
  });
  const shells: { mode: string; hasMastering: boolean }[] = [];
  const requests: string[] = [];
  const stats = parseProfileStats({ aid: 42, info: { nickname: "Mastery", side: "Usec", experience: 0 } });
  let response: { identity: { aid: number; mode: string; cycleId: string }; stats: typeof stats;
    viewModel: { mastering: { items: unknown[] } } };
  const { default: RegularPlayer } = compile("components/RegularPlayer.tsx", {
    "@/lib/i18n/context": i18n,
    "@/lib/is-reload": { isReload: () => false },
    "@/lib/recent-players": { upsertRecentPlayer: empty },
    "@/lib/client-profile-request": {
      getCachedPlayerProfileResponse: (url: string) => {
        requests.push(url);
        return { body: response };
      },
    },
    "@/lib/regular-profile-overview": overview,
    "@/components/ProfileMastering": mastering,
    "@/components/ProfileSkills": { __esModule: true, default: empty, hasVisibleSkills: () => false },
    "@/components/ProfileShell": {
      __esModule: true,
      default: ({ mode, mastering }: { mode: string; mastering?: ReactNode }) => {
        shells.push({ mode, hasMastering: Boolean(mastering) });
        return mastering ?? null;
      },
      ProfileShellLoading: empty, ProfileErrorNotice: empty,
    },
    "@/components/useProfileBenchmarks": { useProfileBenchmarks: () => ({ notes: () => [], setGroup: empty }) },
    "@/components/ArenaPlayer": () => createElement("div", { "data-mode": "arena" }),
  });
  const Player = RegularPlayer as ComponentType<{ aid: string; mode?: "regular" | "pve" | "arena" }>;
  const valid = { id: "ak", weapon: "Fixture weapon", progress: 10, level: 2 };
  for (const mode of [undefined, "regular", "pve"] as const) {
    for (const visible of [true, false]) {
      requests.length = 0;
      shells.length = 0;
      response = { identity: { aid: 42, mode: mode ?? "regular", cycleId: "persistent" }, stats,
        viewModel: { mastering: { items: visible ? [valid] : [{ ...valid, progress: -1 }] } } };
      const html = renderToStaticMarkup(createElement(Player, { aid: "42", mode }));
      assert.deepEqual(requests, [`/api/player/profile?aid=42&mode=${mode ?? "regular"}`]);
      assert.deepEqual(shells, [{ mode: mode ?? "regular", hasMastering: visible }]);
      if (visible) {
        assert.match(html, /class="mastering-table"/);
        assert.match(html, /Fixture weapon/);
      } else {
        assert.doesNotMatch(html, /mastering-table|Fixture weapon/);
      }
    }
  }
  requests.length = 0;
  shells.length = 0;
  const arena = renderToStaticMarkup(createElement(Player, { aid: "42", mode: "arena" }));
  assert.match(arena, /data-mode="arena"/);
  assert.deepEqual(requests, []);
  assert.deepEqual(shells, []);
});
