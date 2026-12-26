"use client";
import { isArchivedSeason } from "@/lib/seasonal/presentation";
import { SeasonPicker, useSeasons } from "@/components/SeasonPicker";

import Link from "next/link";
import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import LeaderboardTable from "@/components/LeaderboardTable";
import { LEADERBOARD_REVEAL_EDGE } from "./leaderboard-window";
import { LeaderboardPreviewProvider } from "@/components/LeaderboardPreview";
import { useI18n } from "@/lib/i18n/context";
import { ARENA_MODE_KEYS, type ArenaModeKey } from "@/types/arena";
import type {
  ArenaLeaderboardPeriod,
  LeaderboardErrorResponse,
  LeaderboardMode,
  LeaderboardPageResponse,
  LeaderboardSort,
} from "@/types/leaderboard";

const MODES: LeaderboardMode[] = ["regular", "pve", "arena", "pvp-season"];
const ARENA_PERIODS: ArenaLeaderboardPeriod[] = ["before-pve", "after-pve"];
const SORTS: LeaderboardSort[] = ["primary", "score", "kd", "killsPerMatch", "kills", "hours"];

// Fail fast and retry on the client instead of hanging until Caddy's 20s
// response_header_timeout turns the request into a 504 with no recovery UI.
const LEADERBOARD_FETCH_TIMEOUT_MS = 15_000;
const LEADERBOARD_FETCH_RETRIES = 1;
const LEADERBOARD_RETRY_DELAY_MS = 800;

function positiveAid(value: string | null): number | null {
  if (!value || !/^\d+$/.test(value)) return null;
  const aid = Number(value);
  return Number.isSafeInteger(aid) && aid > 0 ? aid : null;
}

function queryMode(value: string | null): LeaderboardMode {
  return MODES.find((mode) => mode === value) ?? "regular";
}

function queryArenaMode(value: string | null): ArenaModeKey {
  return ARENA_MODE_KEYS.find((mode) => mode === value) ?? "blastGang";
}

function querySort(value: string | null): LeaderboardSort {
  return SORTS.find((sort) => sort === value) ?? "primary";
}

function queryDir(value: string | null): "desc" | "asc" {
  return value === "asc" ? "asc" : "desc";
}

function queryCycle(value: string | null): string | null {
  const cycle = value?.trim();
  return cycle || null;
}

export default function LeaderboardPage({ searchParams, push }: {
  searchParams: Pick<URLSearchParams, "get">;
  push: (href: string) => void;
}) {
  const { lang, t } = useI18n();
  const tRef = useRef(t);
  useEffect(() => { tRef.current = t; }, [t]);
  const mode = queryMode(searchParams.get("mode"));
  const arenaMode = queryArenaMode(searchParams.get("arenaMode"));
  const arenaPeriod = searchParams.get("arenaPeriod") === "before-pve" ? "before-pve" : "after-pve";
  const hasAlternatePrimary = mode === "arena" && (arenaMode === "blastGang" || arenaMode === "lastHero");
  // LastHero's primary order duplicates the per-match order (both rank by
  // kills per match), so the primary pill would render a second "per match".
  // Score (performance) stays first; the per-match pill keeps the second slot.
  const isLastHero = mode === "arena" && arenaMode === "lastHero";
  const requestedSort = querySort(searchParams.get("sort"));
  const sort = requestedSort === "score" && !hasAlternatePrimary ? "primary"
    : requestedSort === "primary" && isLastHero ? "killsPerMatch"
    : requestedSort;
  const direction = queryDir(searchParams.get("dir"));
  const seasons = useSeasons(mode === "pvp-season");
  const cycle = queryCycle(searchParams.get("cycle"));
  const aid = positiveAid(searchParams.get("aid"));
  const [result, setResult] = useState<{
    key: string;
    data: LeaderboardPageResponse | null;
  } | null>(null);
  const [mobileList, setMobileList] = useState<"top" | "around">("top");
  // Manual retry that re-issues the API request instead of reloading the page.
  const [retryNonce, setRetryNonce] = useState(0);
  // The request URL that last failed. Shown as a banner over the stale table
  // when one exists, so mode tabs stay usable while a fetch is down.
  const [failedUrl, setFailedUrl] = useState<string | null>(null);
  // Edge-jump toggle: one button, both arrows inside. The lit arrow is the
  // last jump target (starts at top); press jumps to the other end.
  const [jumpDir, setJumpDir] = useState<"top" | "end">("top");

  const requestUrl = useMemo(() => {
    const params = new URLSearchParams({ mode, sort, dir: direction });
    if (mode === "arena") {
      params.set("arenaMode", arenaMode);
      params.set("arenaPeriod", arenaPeriod);
    }
    if (mode === "pvp-season" && cycle) params.set("cycle", cycle);
    if (aid != null) params.set("aid", String(aid));
    return `/api/leaderboard?${params}`;
  }, [aid, arenaMode, arenaPeriod, cycle, mode, sort, direction]);
  const data = result?.key === requestUrl ? result.data : null;
  const loading = result?.key !== requestUrl;
  const previous = result?.data;
  const periodMatches = mode !== "arena" || previous?.meta.arenaPeriod === arenaPeriod;
  const cycleMatches = mode !== "pvp-season" || (previous?.meta.mode === mode && (!cycle || previous.meta.cycleId === cycle));
  const visible = data ?? (loading && periodMatches && cycleMatches ? previous : null);
  const switching = loading && visible != null;
  const failed = failedUrl === requestUrl;

  useEffect(() => {
    const supersede = new AbortController();
    let cancelled = false;
    const load = async (retriesLeft: number): Promise<void> => {
      const controller = new AbortController();
      const onSupersede = () => controller.abort();
      supersede.signal.addEventListener("abort", onSupersede);
      const timeout = setTimeout(() => controller.abort(), LEADERBOARD_FETCH_TIMEOUT_MS);
      try {
        const response = await fetch(requestUrl, { signal: controller.signal, cache: "no-store" });
        const body = await response.json() as LeaderboardPageResponse | LeaderboardErrorResponse;
        if (!response.ok || !("meta" in body)) throw new Error(tRef.current("leaderboard.error"));
        if (cancelled) return;
        setResult({ key: requestUrl, data: body });
        setFailedUrl((current) => (current === requestUrl ? null : current));
      } catch {
        if (cancelled) return;
        if (retriesLeft > 0) {
          await new Promise((resolve) => setTimeout(resolve, LEADERBOARD_RETRY_DELAY_MS));
          if (cancelled) return;
          await load(retriesLeft - 1);
          return;
        }
        // Keep the previous table on screen instead of wiping to the error
        // panel: mode tabs and controls stay usable while this fetch is down.
        setResult((prev) => (prev?.data ? prev : { key: requestUrl, data: null }));
        setFailedUrl(requestUrl);
      } finally {
        clearTimeout(timeout);
        supersede.signal.removeEventListener("abort", onSupersede);
      }
    };
    void load(LEADERBOARD_FETCH_RETRIES);
    return () => {
      cancelled = true;
      supersede.abort();
    };
  }, [requestUrl, retryNonce]);

  function updateQuery(next: {
    mode?: LeaderboardMode;
    arenaMode?: ArenaModeKey;
    arenaPeriod?: ArenaLeaderboardPeriod;
    sort?: LeaderboardSort;
    dir?: "desc" | "asc";
    aid?: number | null;
    cycle?: string | null;
  }) {
    const nextMode = next.mode ?? mode;
    const params = new URLSearchParams();
    params.set("mode", nextMode);
    const nextSort = next.sort ?? sort;
    if (nextMode === "arena") {
      params.set("arenaMode", next.arenaMode ?? arenaMode);
      params.set("arenaPeriod", next.arenaPeriod ?? arenaPeriod);
    }
    const nextCycle = next.cycle === undefined ? cycle ?? visible?.meta.cycleId : next.cycle;
    if (nextMode === "pvp-season" && nextCycle) params.set("cycle", nextCycle);
    if (nextSort !== "primary") params.set("sort", nextSort);
    const nextDir = next.dir ?? direction;
    if (nextDir === "asc") params.set("dir", "asc");
    const nextAid = next.aid === undefined ? aid : next.aid;
    if (nextAid != null) params.set("aid", String(nextAid));
    const url = `/leaderboard?${params}`;
    push(url);
  }

  function changeMode(nextMode: LeaderboardMode) {
    updateQuery({
      mode: nextMode,
      arenaMode: nextMode === "arena" ? "blastGang" : undefined,
      sort: sort === "hours" || sort === "kills" ? sort : "primary",
    });
  }

  function changeArenaMode(nextMode: ArenaModeKey) {
    if (nextMode === "lastHero") {
      updateQuery({ arenaMode: nextMode, sort: sort === "hours" || sort === "kills" ? sort : "killsPerMatch" });
      return;
    }
    updateQuery({ arenaMode: nextMode, sort: sort === "hours" || sort === "kills" ? sort : "primary" });
  }

  function handleSortClick(key: LeaderboardSort) {
    if (key === sort) {
      updateQuery({ dir: direction === "desc" ? "asc" : "desc" });
    } else {
      updateQuery({ sort: key, dir: "desc" });
    }
  }

  const orderedTop = visible?.top ?? [];
  const orderedAround = visible?.around;

  function jumpEdge(target: "top" | "end") {
    setJumpDir(target);
    jump(target);
  }

  function scrollToPlayer(retries: number): void {
    const around = [
      ...Array.from(document.querySelectorAll<HTMLElement>("#leaderboard-around [data-leaderboard-selected='true']")),
      ...Array.from(document.querySelectorAll<HTMLElement>("#leaderboard-around[data-leaderboard-selected='true']")),
    ];
    // The marker exists twice: on the table row (hidden on mobile) and on the
    // card (the visible copy). Scroll the visible one.
    const visible = around.find((item) => item.getClientRects().length > 0);
    if (visible) {
      visible.scrollIntoView({ block: "center" });
      visible.focus({ preventScroll: true });
      return;
    }
    if (around.length > 0 && retries < 10) {
      // Around-list exists but is still hidden (mobile list flip pending) — wait for it.
      window.requestAnimationFrame(() => scrollToPlayer(retries + 1));
      return;
    }
    if (around.length === 0) {
      const top = Array.from(document.querySelectorAll<HTMLElement>("#leaderboard-top [data-leaderboard-selected='true']")).find((item) => item.getClientRects().length > 0);
      top?.scrollIntoView({ block: "center" });
      top?.focus({ preventScroll: true });
    }
  }

  function scrollEdge(listId: "leaderboard-top" | "leaderboard-around", block: "start" | "end", retries: number): void {
    const element = document.getElementById(listId);
    if (element && element.getClientRects().length > 0) {
      element.dispatchEvent(new CustomEvent(LEADERBOARD_REVEAL_EDGE, { detail: block }));
      element.scrollIntoView({ block });
      element.focus({ preventScroll: true });
      return;
    }
    // The target list can still be hidden right after a mobile list switch — wait for it.
    if (retries < 10) {
      window.requestAnimationFrame(() => scrollEdge(listId, block, retries + 1));
      return;
    }
    element?.scrollIntoView({ block });
  }

  function jump(target: "top" | "end" | "player") {
    if (target === "player") {
      setMobileList(visible?.around ? "around" : "top");
      window.requestAnimationFrame(() => scrollToPlayer(0));
      return;
    }
    if (target === "top") {
      // Top always means the main list, even when the around list is the active mobile list.
      setMobileList("top");
      window.requestAnimationFrame(() => scrollEdge("leaderboard-top", "start", 0));
      return;
    }
    window.requestAnimationFrame(() => {
      const mobile = window.matchMedia("(max-width: 767px)").matches;
      // Desktop shows both lists side by side: end means the end of the main
      // list. On mobile only the active list is visible, so end follows it.
      if (mobile && mobileList === "around" && visible?.around) {
        scrollEdge("leaderboard-around", "end", 0);
      } else {
        scrollEdge("leaderboard-top", "end", 0);
      }
    });
  }

  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const focused = aid != null;
  const isBlastGang = mode === "arena" && arenaMode === "blastGang";
  function pillLabel(key: LeaderboardSort): string {
    if (key === "score") return t("leaderboard.pills.score");
    if (key === "primary") return isBlastGang ? t("leaderboard.pills.arp") : mode === "arena" && arenaMode === "lastHero" ? t("leaderboard.pills.perMatch") : t("leaderboard.pills.score");
    if (key === "kd") return t("leaderboard.pills.kd");
    if (key === "killsPerMatch") return mode === "arena" ? t("leaderboard.pills.perMatch") : t("leaderboard.pills.perRaid");
    if (key === "kills") return t("leaderboard.pills.kills");
    return t("leaderboard.pills.hours");
  }
  const modeLabels: Record<LeaderboardMode, string> = {
    regular: t("fav.mode.regular"),
    pve: t("fav.mode.pve"),
    arena: t("fav.mode.arena"),
    "pvp-season": t("fav.mode.seasonal"),
  };
  const arenaModeLabels: Record<ArenaModeKey, string> = {
    teamFight: t("arena.mode.teamFight"),
    lastHero: t("arena.mode.lastHero"),
    checkpoint: t("arena.mode.checkpoint"),
    blastGang: t("arena.mode.blastGang"),
    shootOutDuo: t("arena.mode.shootOutDuo"),
  };
  const subjectMessages = {
    ranked: t("leaderboard.subject.ranked"),
    insufficient_sample: t("leaderboard.subject.insufficient_sample"),
    missing_metrics: t("leaderboard.subject.missing_metrics"),
    inactive: t("leaderboard.subject.inactive"),
    season_unverified: t("leaderboard.subject.season_unverified"),
    reference_unavailable: t("leaderboard.subject.reference_unavailable"),
    excluded: t("leaderboard.subject.excluded"),
  };
  const archived = mode === "pvp-season" && isArchivedSeason(seasons, visible?.meta.cycleId);
  const publicationKey = visible && visible.meta.publicationStatus !== "ready"
    && !(archived && visible.meta.publicationStatus === "stale")
    ? `leaderboard.publication.${visible.meta.publicationStatus}`
    : null;
  const arenaTabs = visible?.meta.arenaTabs ?? (["blastGang", ...ARENA_MODE_KEYS.filter((key) => key !== "blastGang")] as const)
    .map((key) => ({ mode: key, knownMatchProfiles: null }));

  return (
    <main className={`page-frame leaderboard-page${focused ? " leaderboard-page--focused" : ""}`}>
      <Link prefetch={false} href="/" className="inline-block text-sm text-[var(--muted)] transition-colors hover:text-[var(--foreground)]">
        {t("common.back")}
      </Link>
      <h1 className="page-title mt-7">{t("leaderboard.title")}</h1>

      <section className="leaderboard-controls data-panel" aria-label={t("leaderboard.settings") }>
        <div className="leaderboard-mode-switch" role="group" aria-label={t("leaderboard.mode") }>
          {MODES.map((item) => item === "arena" ? (
            <div key={item} className="leaderboard-mode-switch__arena" data-expanded={mode === "arena"}>
              <button type="button" aria-pressed={mode === "arena"} onClick={() => changeMode(item)}>
                {modeLabels[item]}
              </button>
              <div className="leaderboard-arena-period" inert={mode !== "arena"}>
                <div className="leaderboard-arena-period__choices" role="radiogroup" aria-label={t("leaderboard.arenaPeriod")}>
                  {ARENA_PERIODS.map((period) => (
                    <label key={period}>
                      <input type="radio" name="arenaPeriod" value={period} checked={arenaPeriod === period}
                        onChange={() => { setMobileList("top"); updateQuery({ arenaPeriod: period }); }} />
                      <span>{period === "before-pve" ? t("leaderboard.arenaPeriod.before-pve") : t("leaderboard.arenaPeriod.after-pve")}</span>
                    </label>
                  ))}
                </div>
              </div>
            </div>
          ) : (
            <button key={item} type="button" aria-pressed={mode === item} onClick={() => changeMode(item)}>
              {modeLabels[item]}
            </button>
          ))}
        </div>

        {mode === "pvp-season" && <SeasonPicker seasons={seasons} cycleId={cycle ?? visible?.meta.cycleId}
          onChange={cycle => { setMobileList("top"); updateQuery({ cycle }); }} />}
        {mode === "arena" && (
          <div className="leaderboard-arena-tabs" role="group" aria-label={t("leaderboard.arenaModes") }>
            {arenaTabs.map((tab) => (
              <button key={tab.mode} type="button" aria-pressed={arenaMode === tab.mode} onClick={() => changeArenaMode(tab.mode)}>
                <span>{arenaModeLabels[tab.mode]}</span>
                {tab.knownMatchProfiles != null && <small>{t("leaderboard.knownProfiles", { n: tab.knownMatchProfiles.toLocaleString(locale) })}</small>}
              </button>
            ))}
          </div>
        )}

      </section>

      {publicationKey && <p className="leaderboard-publication" role="status">{t(publicationKey)}</p>}
      {data && mode === "arena" && focused && !data.subject && (
        <p className="leaderboard-publication" role="status">{t("leaderboard.subject.notInPeriod")}</p>
      )}

      {loading && !visible && !failed && <LeaderboardLoading />}
      {failed && (
        <div className="data-panel leaderboard-state" role="alert">
          <p>{t("leaderboard.error")}</p>
          <button type="button" className="ghost-button" onClick={() => setRetryNonce((nonce) => nonce + 1)}>{t("leaderboard.retry")}</button>
        </div>
      )}

      {visible && (
        <div className={switching ? "leaderboard-switching" : undefined} aria-busy={switching || undefined}>
          <div className="leaderboard-sticky">
            <div className="leaderboard-sort-pills" role="group" aria-label={t("leaderboard.sort.label")}>
              <button
                type="button"
                className="leaderboard-jump-toggle"
                disabled={loading}
                aria-label={jumpDir === "top" ? t("leaderboard.jump.end") : t("leaderboard.jump.start")}
                onClick={() => jumpEdge(jumpDir === "top" ? "end" : "top")}
              >
                <span aria-hidden="true" className={`leaderboard-jump-toggle__arrow${jumpDir === "top" ? "" : " is-dim"}`}>↑</span>
                <span aria-hidden="true" className={`leaderboard-jump-toggle__arrow${jumpDir === "end" ? "" : " is-dim"}`}>↓</span>
              </button>
              {SORTS.filter((key) => (key !== "score" || hasAlternatePrimary) && (key !== "primary" || !isLastHero)).map((key) => (
                <Fragment key={key}>
                  {key === "kills" && <span aria-hidden="true" className="leaderboard-sort-pills__break" />}
                  <button type="button" className="leaderboard-sort-pill" aria-label={`${pillLabel(key)}: ${t(sort === key && direction === "desc" ? "leaderboard.sort.ascending" : "leaderboard.sort.descending")}`} aria-pressed={sort === key} onClick={() => handleSortClick(key)}>
                    {pillLabel(key)}
                    {sort === key && (
                      <span aria-hidden="true" className="leaderboard-sort-pills__arrow">{direction === "desc" ? "↓" : "↑"}</span>
                    )}
                  </button>
                </Fragment>
              ))}
              {focused && (
                <button type="button" className="leaderboard-jump-player" disabled={loading || !visible.subject} onClick={() => jump("player")}>{t("leaderboard.jump.player")}</button>
              )}
            </div>
          </div>

          {focused && visible.around && (
            <div className="leaderboard-mobile-lists" role="group" aria-label={t("leaderboard.mobileLists") }>
              <button type="button" aria-pressed={mobileList === "top"} onClick={() => setMobileList("top")}>{t("leaderboard.top100")}</button>
              <button type="button" aria-pressed={mobileList === "around"} onClick={() => setMobileList("around")}>{t("leaderboard.aroundPlayer")}</button>
            </div>
          )}

          {/* No key here on purpose: rows keep their DOM nodes across sorts,
              so updates swap instantly instead of flashing. The entrance
              cascade (lb-rise) plays once on first mount. */}
          <LeaderboardPreviewProvider key={`${visible.meta.mode}:${visible.meta.cycleId}:${visible.meta.arenaMode}:${visible.meta.arenaPeriod}:${visible.meta.generation}`} meta={visible.meta}>
          <div className={`leaderboard-lists${focused ? " leaderboard-lists--focused" : ""}${visible.around ? " leaderboard-lists--has-around" : ""}`} data-mobile-list={mobileList}>
            <LeaderboardTable
              id="leaderboard-top"
              title={t(focused ? "leaderboard.top100" : "leaderboard.top500")}
              rows={orderedTop}
              meta={visible.meta}
              direction={direction}
            />
            {focused && visible.around && orderedAround && (
              <LeaderboardTable id="leaderboard-around" title={t("leaderboard.aroundPlayer")} rows={orderedAround} meta={visible.meta} direction={direction} />
            )}
            {focused && !visible.around && visible.subject && (
              <section id="leaderboard-around" tabIndex={-1} data-leaderboard-selected="true" className="leaderboard-insufficient data-panel">
                <h2 className="section-heading">{t("leaderboard.insufficient.title")}</h2>
                <p>{subjectMessages[visible.subject.status]}</p>
                <dl>
                  <div><dt>{t("leaderboard.column.player")}</dt><dd>{visible.subject.nickname}</dd></div>
                  <div><dt>{t("leaderboard.column.kd")}</dt><dd>{visible.subject.stats.deathless ? (visible.subject.stats.kills?.toLocaleString(locale) ?? "—") : visible.subject.stats.kd?.toLocaleString(locale, { maximumFractionDigits: 2 }) ?? "—"}</dd></div>
                  <div><dt>{mode === "arena" ? t("leaderboard.column.matches") : t("leaderboard.column.raids")}</dt><dd>{visible.subject.stats.raidsOrMatches?.toLocaleString(locale) ?? "—"}</dd></div>
                </dl>
              </section>
            )}
          </div>
          </LeaderboardPreviewProvider>
        </div>
      )}
    </main>
  );
}

export function LeaderboardLoading() {
  const { t } = useI18n();
  return (
    <div className="leaderboard-loading" role="status" aria-live="polite">
      <span className="sr-only">{t("common.loading")}</span>
      <div className="h-16 skeleton rounded-xl" aria-hidden="true" />
      {Array.from({ length: 8 }).map((_, index) => <div key={index} className="h-12 skeleton rounded-lg" aria-hidden="true" />)}
    </div>
  );
}
