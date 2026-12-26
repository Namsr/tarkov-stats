"use client";

import { useEffect, useState } from "react";
import { useI18n } from "@/lib/i18n/context";
import { isArchivedSeason, seasonLabel, type Season } from "@/lib/seasonal/presentation";

export function useSeasons(enabled: boolean) {
  const [seasons, setSeasons] = useState<Season[]>([]);
  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    fetch("/api/seasonal/cycles", { signal: controller.signal })
      .then(response => response.ok ? response.json() : [])
      .then(list => {
        if (!controller.signal.aborted && Array.isArray(list)) setSeasons(list);
      })
      .catch(() => { /* Keep the current scope usable without the catalog. */ });
    return () => controller.abort();
  }, [enabled]);
  return seasons;
}

export function SeasonPicker({ seasons, cycleId, onChange }: {
  seasons: Season[];
  cycleId?: string | null;
  onChange?: (cycle: string) => void;
}) {
  const { lang } = useI18n();
  if (!seasons.length) return null;
  const selected = cycleId ?? seasons[0].cycleId;
  const describe = (season: Season) => seasonLabel(season, lang) +
    (isArchivedSeason(seasons, season.cycleId) ? (lang === "ru" ? " · Архив" : " · Archive") : "");
  const label = lang === "ru" ? "Сезон PvP" : "PvP season";
  function select(id: string) {
    if (onChange) return onChange(id);
    const url = new URL(window.location.href);
    url.searchParams.set("cycle", id);
    window.location.assign(url.href);
  }
  if (seasons.length === 1 && seasons[0].cycleId === selected) {
    return <span className="sample-status">{describe(seasons[0])}</span>;
  }
  return <label className="native-select season-picker">
    <select aria-label={label} value={selected} onChange={event => select(event.target.value)}>
      {!seasons.some(season => season.cycleId === selected) && <option value={selected} disabled>{label}</option>}
      {seasons.map(season => <option key={season.cycleId} value={season.cycleId}>{describe(season)}</option>)}
    </select>
  </label>;
}
