import type { SeasonCycle } from "@/types/seasonal";

export type Season = Pick<SeasonCycle, "cycleId" | "startsAt" | "endsAt">;

// Display dates from the profile archive catalog. Never use these for collection.
const catalog = new Map<string, Partial<Season> & { name: string }>([
  ["kord-breach-s1", {
    name: "Kord Breach",
    startsAt: Date.parse("2026-08-03T00:00:00+03:00"),
    endsAt: Date.parse("2026-12-07T00:00:00+03:00"),
  }],
  ["untar-control-s2", { name: "Untar Control" }],
]);

export function seasonName(id: string) {
  return catalog.get(id)?.name ?? id;
}

export function isArchivedSeason(seasons: Season[], id: string | null | undefined) {
  const end = seasons.find(season => season.cycleId === id)?.endsAt;
  return end != null && end <= Date.now();
}

export function seasonLabel(season: Season, lang: string) {
  const entry = catalog.get(season.cycleId);
  const date = new Intl.DateTimeFormat(lang, { dateStyle: "medium", timeZone: "Europe/Moscow" });
  const start = entry?.startsAt ?? season.startsAt;
  const end = entry?.endsAt ?? season.endsAt;
  const range = end !== null && end >= start ? date.formatRange(start, end)
    : (lang === "ru" ? "с " : "since ") + date.format(start);
  return seasonName(season.cycleId) + " · " + range;
}
