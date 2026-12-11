"use client";

import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties } from "react";
import { messagesFor } from "@/lib/i18n/dictionary";
import type { LeaderboardSort } from "@/types/leaderboard";
import {
  buildOverlayCycle,
  formatOverlayRank,
  normalizeOverlayConfig,
  normalizeOverlayRank,
  overlayDataPath,
  overlayMetricKey,
  overlayTargetForPlayer,
  type OverlayCard,
  type OverlayMetricCard,
  type OverlayConfig,
  type OverlayStage,
  type OverlayStats,
} from "@/lib/obs-overlay";
import "./obs-overlay.css";

const copy = {
  en: { place: "Rank", hourUnit: "h" },
  ru: { place: "Место", hourUnit: "ч" },
};

const symbols: Record<LeaderboardSort, string> = {
  primary: "M5 8h14M5 16h14M10 4 8 20M16 4l-2 16",
  score: "M3 3v18h18M6 17l4-6 4 2 6-7",
  kd: "M12 3v4m0 10v4M3 12h4m10 0h4M19 12a7 7 0 1 1-14 0 7 7 0 0 1 14 0Z",
  killsPerMatch: "M3 17l6-6 4 4 8-8M15 7h6v6",
  kills: "M12 3v4m0 10v4M3 12h4m10 0h4M19 12a7 7 0 1 1-14 0 7 7 0 0 1 14 0Z",
  hours: "M12 6v6l4 2m4-2a8 8 0 1 1-16 0 8 8 0 0 1 16 0Z",
};

function requestFor(card: OverlayCard, config: OverlayConfig, liveReference: boolean): string | null {
  if (card.mode === "pause") return null;
  const target = overlayTargetForPlayer(config.player, card.mode);
  if (!target) {
    if (!liveReference) return null;
    const search = new URLSearchParams({ mode: card.mode === "seasonal" ? "pvp-season" : card.mode, sort: card.sort });
    if (card.mode === "arena") search.set("arenaMode", card.arenaMode);
    return `/profile/overlay-preview/leaderboard?${search}`;
  }
  return overlayDataPath(target, { sort: card.sort, arenaMode: card.arenaMode });
}

const STALE_GRACE_MS = 10 * 60_000;

function useOverlaySnapshots(requestKey: string) {
  const requests = useMemo(() => JSON.parse(requestKey) as string[], [requestKey]);
  const [snapshot, setSnapshot] = useState<ReadonlyMap<string, { data: OverlayStats; receivedAt: number } | null>>(() => new Map());
  useEffect(() => {
    if (!requests.length) return;
    let active = true;
    const pending = new Map<string, AbortController>();

    function update(url: string, value: OverlayStats | null, retainPrevious = false) {
      if (!active) return;
      const now = Date.now();
      setSnapshot((previous) => {
        const last = previous.get(url);
        if (retainPrevious && last && now - last.receivedAt < STALE_GRACE_MS) return previous;
        const next = new Map(requests
          .filter((requested) => previous.has(requested))
          .map((requested) => [requested, previous.get(requested) ?? null] as const));
        next.set(url, value ? { data: value, receivedAt: now } : null);
        return next;
      });
    }
    async function refresh(url: string) {
      if (pending.has(url)) return;
      const controller = new AbortController();
      pending.set(url, controller);
      const timeout = window.setTimeout(() => controller.abort(), 8_000);
      try {
        const response = await fetch(url, { signal: controller.signal, credentials: "omit" });
        if (!response.ok) return update(url, null, ![400, 404].includes(response.status));
        const result = await response.json() as OverlayStats | null;
        if (!result || typeof result.nickname !== "string" || !result.nickname.trim()) {
          return update(url, null, true);
        }
        update(url, result);
      } catch {
        update(url, null, true);
      } finally {
        window.clearTimeout(timeout);
        pending.delete(url);
      }
    }
    const refreshAll = () => { for (const url of requests) void refresh(url); };
    const initial = window.setTimeout(refreshAll, 0);
    const interval = window.setInterval(refreshAll, 120_000);
    return () => {
      active = false;
      window.clearTimeout(initial);
      window.clearInterval(interval);
      for (const controller of pending.values()) controller.abort();
    };
  }, [requests]);

  return { snapshot, ready: requests.every((url) => snapshot.has(url)) };
}

type CardPresentation = { card: OverlayMetricCard; label: string; value: string; detail: string | null };

function present(card: OverlayMetricCard, locale: OverlayConfig["locale"], stats: OverlayStats): CardPresentation | null {
  const strings = copy[locale];
  const dict = messagesFor(locale);
  const scope = card.mode === "arena" ? dict["arena.mode." + card.arenaMode] : dict["fav.mode." + card.mode];
  const blastArp = card.sort === "primary" && card.mode === "arena" && card.arenaMode === "blastGang";
  const currentArp = blastArp && stats.arpRankSource === "current";
  const metric = dict[currentArp ? "leaderboard.pills.arp" : overlayMetricKey(card.sort, card.mode, card.arenaMode)];
  if (!metric) return null;
  const label = scope ? `${metric} · ${scope}` : metric;
  const source = stats.ranks?.[card.sort];
  const rank = normalizeOverlayRank(source?.place, source?.population);
  const place = rank?.place ?? stats.observedPlaces?.[card.sort];
  const integer = new Intl.NumberFormat(locale, { maximumFractionDigits: 0 });
  let detail: string | null = null;
  if (card.display !== "none") {
    if (typeof place !== "number" || !Number.isSafeInteger(place) || place < 1) return null;
    detail = card.display === "percentile" && rank
      ? formatOverlayRank(rank, card.display, locale)
      : `${strings.place}: ${integer.format(place)}`;
  }
  if (card.sort === "kd" && typeof stats.kdDeathlessKills === "number" &&
      Number.isSafeInteger(stats.kdDeathlessKills) && stats.kdDeathlessKills > 0) {
    return { card, label, value: `${integer.format(stats.kdDeathlessKills)}/0`, detail };
  }
  const value = blastArp && !currentArp ? stats.bestArp : stats.rankValues?.[card.sort];
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return null;
  const precision = card.sort === "hours" ? 1 : card.sort === "kills" || blastArp ? 0 : 2;
  const number = new Intl.NumberFormat(locale, { minimumFractionDigits: precision, maximumFractionDigits: precision });
  return { card, label, value: `${number.format(value)}${card.sort === "hours" ? ` ${strings.hourUnit}` : ""}`, detail };
}

function Playback({ config, cards }: { config: OverlayConfig; cards: ReadonlyMap<string, CardPresentation> }) {
  const stages = useMemo(() => buildOverlayCycle(config, new Set(cards.keys())), [config, cards]);
  const agenda = useRef({ stages, cards });
  useEffect(() => { agenda.current = { stages, cards }; }, [stages, cards]);
  const [cursor, setCursor] = useState<{ sequence: number; stage: OverlayStage; presentation?: CardPresentation }>(
    () => ({ sequence: 0, stage: stages[0], presentation: cards.get(stages[0].id) }),
  );
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setCursor(({ stage, sequence }) => {
        const plan = agenda.current;
        const index = plan.stages.findIndex(({ id }) => id === stage.id);
        const next = plan.stages[(index + 1) % plan.stages.length];
        return { sequence: sequence + 1, stage: next, presentation: plan.cards.get(next.id) };
      });
    }, cursor.stage.durationSeconds * 1_000);
    return () => window.clearTimeout(timer);
  }, [cursor]);

  if (cursor.stage.id === "brand") {
    return (
      <div className="obs-stage-footprint obs-stage-brand" data-obs-stage="brand">
        {/* eslint-disable-next-line @next/next/no-img-element -- original vector asset, no raster optimization */}
        <img src="/tarkovstats-logo.svg" alt="" width={684} height={836} />
        <span className="obs-stage-value">TARKOVSTATS.ONLINE</span>
      </div>
    );
  }
  const item = cursor.presentation;
  if (!item) return null;
  const { card } = item;
  return (
    <div key={card.id} className="obs-stage-footprint obs-stage obs-stage-stat" data-obs-stage={card.id}
      data-obs-mode={card.mode} data-obs-arena={card.mode === "arena" ? card.arenaMode : undefined}
      data-obs-sort={card.sort} data-obs-preset={config.appearance.preset}>
      <div className="obs-stage-icon" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" focusable="false">
          <path d={symbols[card.sort]} strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </div>
      <div className="obs-stage-content">
        <div className="obs-stage-label" title={item.label}>{item.label}</div>
        <div className="obs-stage-value-row" data-obs-value-only={item.detail === null || undefined}>
          <span className="obs-stage-value" title={item.value}>{item.value}</span>
          {item.detail !== null && <span className="obs-stage-rank" title={item.detail}>{item.detail}</span>}
        </div>
      </div>
    </div>
  );
}

function OverlayFeed({ config, playbackKey, liveReference }: { config: OverlayConfig; playbackKey: string; liveReference: boolean }) {
  const assignments = useMemo(() => config.cards.map((card) =>
    ({ card, request: requestFor(card, config, liveReference) })), [config, liveReference]);
  const requestKey = JSON.stringify([...new Set(assignments.flatMap(({ request }) => request ? [request] : []))].sort());
  const { ready, snapshot } = useOverlaySnapshots(requestKey);
  const cards = useMemo(() => {
    const result = new Map<string, CardPresentation>();
    for (const { card, request } of assignments) {
      const stats = request ? snapshot.get(request)?.data : null;
      const item = stats && card.mode !== "pause" ? present(card, config.locale, stats) : null;
      if (item) result.set(card.id, item);
    }
    return result;
  }, [assignments, config.locale, snapshot]);
  return ready ? <Playback key={playbackKey} config={config} cards={cards} /> : null;
}
function colorChannels(hex: string): string {
  return [1, 3, 5].map((index) => Number.parseInt(hex.slice(index, index + 2), 16)).join(" ");
}

const subscribeToMount = () => () => {};
const clientMounted = () => true;
const serverMounted = () => false;

export function ObsOverlayPreview({ config, liveReference = false }: { config: OverlayConfig; liveReference?: boolean }) {
  const key = JSON.stringify(normalizeOverlayConfig(config));
  const stable = useMemo(() => normalizeOverlayConfig(JSON.parse(key)), [key]);
  const appearance = stable.appearance;
  // OBS is a timed client-only view. Mount its clock after hydration; the server emits only the stable shell.
  const mounted = useSyncExternalStore(subscribeToMount, clientMounted, serverMounted);
  const variables = {
    "--obs-text": appearance.textColor,
    "--obs-accent-rgb": colorChannels(appearance.accentColor),
    "--obs-background-rgb": colorChannels(appearance.backgroundColor),
    "--obs-opacity": appearance.opacity / 100,
    "--obs-radius": `${appearance.radius}px`,
    "--obs-scale": appearance.scale / 100,
  } as CSSProperties;
  return (
    <div className="obs-stage-surface" lang={stable.locale} data-obs-font={appearance.font} style={variables}>
      {mounted && <OverlayFeed playbackKey={key} config={stable} liveReference={liveReference} />}
    </div>
  );
}
