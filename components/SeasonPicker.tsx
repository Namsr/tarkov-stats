"use client";

import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { useI18n } from "@/lib/i18n/context";
import { isArchivedSeason, seasonDateLabel, seasonName, seasonTheme, type Season } from "@/lib/seasonal/presentation";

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
  const details = useRef<HTMLDetailsElement>(null);
  const summary = useRef<HTMLElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const positionPanel = useCallback(() => {
    const node = details.current;
    const panel = list.current;
    if (!node?.open || !panel) return;
    const { left, width } = node.getBoundingClientRect();
    const available = document.documentElement.clientWidth - 12 - left;
    const preferred = panel.offsetWidth <= available ? 0 : width - panel.offsetWidth;
    const offset = Math.max(12 - left, Math.min(preferred, available - panel.offsetWidth));
    panel.style.setProperty("--season-picker-offset", offset + "px");
  }, []);
  useEffect(() => {
    const closeOutside = (event: PointerEvent) => {
      const node = details.current;
      if (node?.open && !node.contains(event.target as Node)) node.open = false;
    };
    document.addEventListener("pointerdown", closeOutside);
    const resize = () => {
      if (details.current?.open) positionPanel();
    };
    window.addEventListener("resize", resize);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      window.removeEventListener("resize", resize);
    };
  }, [positionPanel]);

  if (!seasons.length) return null;
  const selected = cycleId ?? seasons[0].cycleId;
  const active = seasons.find(season => season.cycleId === selected);
  const label = lang === "ru" ? "Сезон PvP" : "PvP season";
  const status = (season: Season) => isArchivedSeason(seasons, season.cycleId)
    ? (lang === "ru" ? "Архив" : "Archive")
    : (lang === "ru" ? "Текущий" : "Current");
  const name = active ? seasonName(active.cycleId) : label;
  const theme = active ? seasonTheme(active.cycleId) : undefined;

  function close(restoreFocus: boolean) {
    if (details.current) details.current.open = false;
    if (restoreFocus) summary.current?.focus();
  }

  function select(id: string) {
    close(true);
    if (id === selected) return;
    if (onChange) return onChange(id);
    const url = new URL(window.location.href);
    url.searchParams.set("cycle", id);
    window.location.assign(url.href);
  }

  function handleKey(event: KeyboardEvent<HTMLDetailsElement>) {
    const node = details.current;
    if (!node) return;
    if (event.key === "Escape" && node.open) {
      event.preventDefault();
      close(true);
      return;
    }
    const arrow = event.key === "ArrowDown" || event.key === "ArrowUp";
    if (!arrow && !(node.open && (event.key === "Home" || event.key === "End"))) return;
    event.preventDefault();
    node.open = true;
    positionPanel();
    const options = Array.from(list.current?.querySelectorAll<HTMLButtonElement>("button") ?? []);
    const index = options.indexOf(document.activeElement as HTMLButtonElement);
    if (options.length === 0) return;
    const last = options.length - 1;
    const next = event.key === "Home" ? 0 : event.key === "End" ? last
      : event.key === "ArrowDown" ? (index + 1) % options.length
      : index <= 0 ? last : index - 1;
    options[next]?.focus();
  }

  if (seasons.length === 1 && active) {
    const description = status(active) + " · " + seasonDateLabel(active, lang);
    return <span className="season-picker season-picker--single" data-theme={theme}
      title={description}><strong>{name}</strong><span className="sr-only"> · {description}</span></span>;
  }

  return <details className="season-picker" ref={details} data-theme={theme}
    onToggle={positionPanel}
    onBlur={event => {
      if (!event.currentTarget.contains(event.relatedTarget)) close(false);
    }}
    onKeyDown={handleKey}>
    <summary ref={summary} aria-label={label + ": " + name}>
      <strong>{name}</strong>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m4 6 4 4 4-4" /></svg>
    </summary>
    <ul className="season-picker__list" ref={list} aria-label={label}>
      {seasons.map(season => <li key={season.cycleId} data-theme={seasonTheme(season.cycleId)}>
        <button type="button" aria-current={season.cycleId === selected ? "true" : undefined}
          onClick={() => select(season.cycleId)}>
          <span>
            <strong>{seasonName(season.cycleId)}</strong>
            <small className="season-picker__description">
              <span className={isArchivedSeason(seasons, season.cycleId) ? "season-picker__archive" : "season-picker__current"}>{status(season)}</span>
              <span>{seasonDateLabel(season, lang)}</span>
            </small>
          </span>
          {season.cycleId === selected && <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m3.5 8 3 3 6-6" /></svg>}
        </button>
      </li>)}
    </ul>
  </details>;
}
