import type { LeaderboardSort } from "../types/leaderboard";
import { ARENA_MODE_KEYS, type ArenaModeKey } from "../types/arena.ts";
import { leaderboardPillKey, leaderboardSorts } from "./leaderboard/display.ts";

export type OverlayTarget = {
  aid: number;
  mode: "regular" | "pve" | "arena" | "seasonal";
  cycleId?: string;
};
export const OVERLAY_PRESETS = ["panel", "strip", "outline", "text"] as const;
export type OverlayPreset = (typeof OVERLAY_PRESETS)[number];
export const OVERLAY_FONTS = ["sans", "mono", "condensed"] as const;
export type OverlayAppearance = {
  preset: OverlayPreset;
  accentColor: string;
  textColor: string;
  backgroundColor: string;
  opacity: number;
  radius: number;
  scale: number;
  font: (typeof OVERLAY_FONTS)[number];
};

export const OVERLAY_MODES = ["regular", "pve", "arena", "seasonal"] as const;
export const DEFAULT_OVERLAY_ARENA_MODE = "blastGang";
const leaderboardMode = (mode: OverlayTarget["mode"]) => mode === "seasonal" ? "pvp-season" as const : mode;

export function overlayLeaderboardSorts(mode: OverlayTarget["mode"] = "regular", arenaMode: ArenaModeKey = DEFAULT_OVERLAY_ARENA_MODE) {
  return leaderboardSorts(leaderboardMode(mode), arenaMode);
}

export function overlayMetricKey(sort: LeaderboardSort, mode: OverlayTarget["mode"] = "regular", arenaMode: ArenaModeKey = DEFAULT_OVERLAY_ARENA_MODE) {
  return leaderboardPillKey(sort, leaderboardMode(mode), arenaMode);
}

export type OverlayPlayer = { aid: number };

export type OverlayMetricCard = {
  id: string;
  mode: OverlayTarget["mode"];
  arenaMode: ArenaModeKey;
  durationSeconds: number;
  display: "place" | "percentile" | "none";
  sort: LeaderboardSort;
};
export type OverlayPauseCard = { id: string; mode: "pause"; durationSeconds: number };
export type OverlayCard = OverlayMetricCard | OverlayPauseCard;
export type OverlayConfig = {
  locale: "ru" | "en";
  player: OverlayPlayer | null;
  cards: OverlayCard[];
  appearance: OverlayAppearance;
  brandDurationSeconds: number;
};
export type OverlayRank = { place: number; population: number };
export type OverlayStats = {
  nickname: string;
  kdDeathlessKills?: number;
  bestArp?: number;
  arpRankSource?: "current" | "best";
  ranks?: Partial<Record<LeaderboardSort, OverlayRank>>;
  rankValues?: Partial<Record<LeaderboardSort, number>>;
  observedPlaces?: Partial<Record<LeaderboardSort, number>>;
};

export const MIN_OVERLAY_BRAND_SECONDS = 10;
export const MAX_OVERLAY_EXTENDED_SECONDS = 600;
export const MAX_OVERLAY_CARDS = 8;
const MAX_CONFIG_LENGTH = 3_000;
const MODES = new Set<string>(OVERLAY_MODES);
const CARD_ID_PATTERN = /^[a-z0-9][a-z0-9_-]{0,31}$/i;

export const DEFAULT_OVERLAY_APPEARANCE: OverlayAppearance = {
  preset: "panel",
  accentColor: "#e5ded2",
  textColor: "#f7f5ef",
  backgroundColor: "#181715",
  opacity: 85,
  radius: 8,
  scale: 100,
  font: "sans",
};

function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  return value as Record<string, unknown>;
}

function bounded(value: unknown, fallback: number, min: number, max: number) {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, Math.round(value)));
}

function option<T extends string>(input: unknown, options: readonly T[]): T | undefined {
  return typeof input === "string" ? options.find((value) => value === input) : undefined;
}

function overlayColor(input: unknown, fallback: string): string {
  return typeof input === "string" && /^#[a-f0-9]{6}$/i.test(input) ? input.toLowerCase() : fallback;
}

function normalizeAppearance(input: unknown): OverlayAppearance {
  const appearance = object(input);
  const defaults = DEFAULT_OVERLAY_APPEARANCE;
  return {
    preset: option(appearance.preset, OVERLAY_PRESETS) ?? defaults.preset,
    accentColor: overlayColor(appearance.accentColor, defaults.accentColor),
    textColor: overlayColor(appearance.textColor, defaults.textColor),
    backgroundColor: overlayColor(appearance.backgroundColor, defaults.backgroundColor),
    opacity: bounded(appearance.opacity, defaults.opacity, 0, 100),
    radius: bounded(appearance.radius, defaults.radius, 0, 32),
    scale: bounded(appearance.scale, defaults.scale, 75, 125),
    font: option(appearance.font, OVERLAY_FONTS) ?? defaults.font,
  };
}

export function normalizeOverlayTarget(input: unknown): OverlayTarget | null {
  const { aid, mode, cycleId } = object(input);
  if (typeof aid !== "number" || !Number.isSafeInteger(aid) || aid < 1 ||
      typeof mode !== "string" || !MODES.has(mode)) return null;
  const target: OverlayTarget = { aid, mode: mode as OverlayTarget["mode"] };
  if (mode === "seasonal" && typeof cycleId === "string" && /^[a-z0-9][a-z0-9._-]{0,63}$/iu.test(cycleId)) {
    target.cycleId = cycleId;
  }
  return target;
}

function validCardId(value: unknown): value is string {
  return typeof value === "string" && CARD_ID_PATTERN.test(value) && value !== "brand";
}

function normalizeOverlayPlayer(input: unknown): OverlayPlayer | null {
  const { aid } = object(input);
  return typeof aid === "number" && Number.isSafeInteger(aid) && aid > 0 ? { aid } : null;
}

export function resolveOverlayPlayer(saved: OverlayPlayer | null, favoriteIds: readonly number[]): OverlayPlayer | null {
  if (saved && favoriteIds.includes(saved.aid)) return saved;
  return favoriteIds.length === 1 ? { aid: favoriteIds[0] } : null;
}

export function overlayTargetForPlayer(player: OverlayPlayer | null, mode: OverlayTarget["mode"]): OverlayTarget | null {
  return player ? { aid: player.aid, mode } : null;
}

export function makeOverlayCard(partial: Partial<OverlayMetricCard> = {}): OverlayMetricCard {
  const mode = option(partial.mode, OVERLAY_MODES) ?? "regular";
  const arenaMode = mode === "arena"
    ? option(partial.arenaMode, ARENA_MODE_KEYS) ?? DEFAULT_OVERLAY_ARENA_MODE
    : DEFAULT_OVERLAY_ARENA_MODE;
  const sort = option(partial.sort, overlayLeaderboardSorts(mode, arenaMode)) ??
    (mode === "arena" && arenaMode === "lastHero" ? "killsPerMatch" : "primary");
  return {
    id: validCardId(partial.id) ? partial.id : "rank",
    mode,
    arenaMode,
    durationSeconds: bounded(partial.durationSeconds, 9, 1, 60),
    display: option(partial.display, ["place", "percentile", "none"]) ?? "place",
    sort,
  };
}

export function makeOverlayPause(id: string, durationSeconds?: number): OverlayPauseCard {
  return {
    id: validCardId(id) ? id : "pause",
    mode: "pause",
    durationSeconds: bounded(durationSeconds, 60, 1, MAX_OVERLAY_EXTENDED_SECONDS),
  };
}

export const DEFAULT_OVERLAY_CONFIG: OverlayConfig = {
  locale: "en",
  appearance: DEFAULT_OVERLAY_APPEARANCE,
  player: null,
  brandDurationSeconds: MIN_OVERLAY_BRAND_SECONDS,
  cards: [makeOverlayCard()],
};

export function normalizeOverlayConfig(input: unknown): OverlayConfig {
  const value = object(input);
  const rows = Array.isArray(value.cards) ? value.cards.slice(0, 40).map(object) : null;
  const oldTargets = rows?.flatMap((row) => {
    const target = normalizeOverlayTarget(row.target);
    return target && target.mode === row.mode ? [target] : [];
  }) ?? [];
  const firstOld = oldTargets[0] ?? normalizeOverlayTarget(value.target);
  const player = "player" in value ? normalizeOverlayPlayer(value.player)
    : normalizeOverlayPlayer(firstOld);
  const cards: OverlayCard[] = [];
  if (rows === null || rows.some((row) => "enabled" in row)) {
    // Migrate old playlists: retain only the single ranking card and its previous source.
    const rank = rows?.find((row) => row.id === "rank") ?? {};
    const target = normalizeOverlayTarget(value.target);
    cards.push(makeOverlayCard({
      ...rank,
      id: "rank",
      mode: target?.mode ?? option(value.mode, OVERLAY_MODES),
      arenaMode: option(value.arenaMode, ARENA_MODE_KEYS),
    }));
  } else {
    const seen = new Set<string>();
    for (const row of rows) {
      if (!validCardId(row.id) || (row.mode !== "pause" && !option(row.mode, OVERLAY_MODES)) || seen.has(row.id)) continue;
      seen.add(row.id);
      cards.push(row.mode === "pause"
        ? makeOverlayPause(row.id, typeof row.durationSeconds === "number" ? row.durationSeconds : undefined)
        : makeOverlayCard({ ...row, id: row.id }));
      if (cards.length >= MAX_OVERLAY_CARDS) break;
    }
  }
  return {
    locale: value.locale === "ru" ? "ru" : "en",
    player,
    appearance: normalizeAppearance(value.appearance),
    brandDurationSeconds: bounded(value.brandDurationSeconds, MIN_OVERLAY_BRAND_SECONDS,
      MIN_OVERLAY_BRAND_SECONDS, MAX_OVERLAY_EXTENDED_SECONDS),
    cards,
  };
}

export function parseOverlayConfig(value?: string): OverlayConfig {
  if (value && value.length <= MAX_CONFIG_LENGTH) {
    try { return normalizeOverlayConfig(JSON.parse(value)); }
    catch { /* Invalid links fall back to the default playlist. */ }
  }
  return normalizeOverlayConfig(undefined);
}

export function overlayPath(config: OverlayConfig): string {
  return `/obs-overlay?config=${encodeURIComponent(JSON.stringify(normalizeOverlayConfig(config)))}`;
}

export function overlayDataPath(target: OverlayTarget, options?: { sort?: LeaderboardSort; arenaMode?: ArenaModeKey }): string {
  const params = new URLSearchParams({ aid: String(target.aid), mode: target.mode });
  if (target.cycleId) params.set("cycleId", target.cycleId);
  if (options) {
    if (target.mode === "arena" && options.arenaMode) params.set("arenaMode", options.arenaMode);
    if (options.sort && options.sort !== "primary") params.set("sort", options.sort);
  }
  return `/api/obs-overlay/data?${params}`;
}

export function normalizeOverlayRank(place: unknown, population: unknown): OverlayRank | null {
  if (typeof place !== "number" || typeof population !== "number" ||
      !Number.isSafeInteger(place) || !Number.isSafeInteger(population) ||
      place < 1 || place > population) return null;
  return { place, population };
}

export function formatOverlayRank(rank: OverlayRank, display: Exclude<OverlayMetricCard["display"], "none">, locale: OverlayConfig["locale"]): string {
  const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 });
  if (display !== "percentile") return `#${number.format(rank.place)}`;
  const top = locale === "ru" ? "Топ" : "Top";
  const numerator = BigInt(rank.place) * BigInt(10_000);
  const denominator = BigInt(rank.population);
  if (numerator < denominator) return `${top} <${number.format(0.01)}%`;
  const hundredths = (numerator + denominator - BigInt(1)) / denominator;
  return `${top} ${number.format(Number(hundredths) / 100)}%`;
}

export type OverlayStage = {
  id: string;
  durationSeconds: number;
};

export function buildOverlayCycle(config: OverlayConfig, available?: ReadonlySet<string>): OverlayStage[] {
  return [
    ...config.cards.filter((card) => card.mode === "pause" || !available || available.has(card.id))
      .map(({ id, durationSeconds }) => ({ id, durationSeconds })),
    { id: "brand", durationSeconds: config.brandDurationSeconds },
  ];
}
