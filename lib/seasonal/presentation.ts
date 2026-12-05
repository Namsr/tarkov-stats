import type { SeasonCycle } from "@/types/seasonal";

type SeasonTheme = "field" | "ember" | "frost";

export type SeasonPresentation = Pick<SeasonCycle, "cycleId" | "startsAt" | "endsAt"> & {
  name: string | null;
  nameRu: string | null;
  theme: SeasonTheme;
};

const SEASON_CATALOG = new Map<string, {
  name: string;
  theme: SeasonTheme;
  startsAt?: number;
  endsAt?: number;
}>([
  ["kord-breach-s1", {
    name: "Kord Breach",
    theme: "ember",
    startsAt: Date.parse("2026-08-03T00:00:00+03:00"),
    endsAt: Date.parse("2026-12-07T00:00:00+03:00"),
  }],
  ["untar-control-s2", { name: "Untar Control", theme: "frost" }],
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function seasonName(value: unknown): string | null {
  return typeof value === "string" ? value.trim().slice(0, 80) || null : null;
}

export function presentSeasons(
  seasons: Pick<SeasonCycle, "cycleId" | "startsAt" | "endsAt">[],
  configured = process.env.SEASONAL_PRESENTATION_JSON,
): SeasonPresentation[] {
  let settings: unknown;
  try {
    settings = configured ? JSON.parse(configured) : null;
  } catch {
    settings = null;
  }
  return seasons.map(({ cycleId, startsAt, endsAt }) => {
    const listed = SEASON_CATALOG.get(cycleId);
    const entry = isRecord(settings) && Object.hasOwn(settings, cycleId) ? settings[cycleId] : null;
    const { name, nameRu, theme } = isRecord(entry) ? entry : {};
    return {
      cycleId,
      startsAt: listed?.startsAt ?? startsAt,
      endsAt: listed?.endsAt ?? endsAt,
      name: seasonName(name) ?? listed?.name ?? null,
      nameRu: seasonName(nameRu),
      theme: theme === "field" || theme === "ember" || theme === "frost" ? theme : listed?.theme ?? "field",
    };
  });
}
