"use client";

import Image from "next/image";
import Link from "next/link";
import { useEffect, useRef, useState } from "react";
import ArenaCombatSummary from "@/components/ArenaCombatSummary";
import ArenaDetailedStatistics from "@/components/ArenaDetailedStatistics";
import ArenaModeBars from "@/components/ArenaModeBars";
import HomeArenaComparison from "@/components/home/HomeArenaComparison";
import AuthErrorBanner from "@/components/AuthErrorBanner";
import { toArenaProfile } from "@/components/arena-ui";
import CheaterScore from "@/components/CheaterScore";
import LeaderboardRankLink from "@/components/LeaderboardRankLink";
import ProfilePortrait from "@/components/ProfilePortrait";
import ProfilePrestige from "@/components/ProfilePrestige";
import SearchBar from "@/components/SearchBar";
import HomeComparison from "@/components/home/HomeComparison";
import HomeLeaderboard from "@/components/home/HomeLeaderboard";
import HomeProgress from "@/components/home/HomeProgress";
import HomeScanRail from "@/components/home/HomeScanRail";
import { useI18n } from "@/lib/i18n/context";
import { loadPlayerProfileResponse } from "@/lib/client-profile-request";
import { loadAverageJson } from "@/lib/client-average-request";
import { validHomeProgressionTimeline, type HomeProgressionTimeline } from "@/lib/home-progression";
import { isPlayerRiskCurrent, schedulePlayerRiskPoll } from "@/lib/client-risk";
import { scheduleArenaRiskPoll } from "@/lib/arena/client-risk";
import {
  HOME_EXAMPLE_AIDS,
  homeProfilePrestige,
  homeProfileSide,
  homeCohort,
  pickShowcaseAid,
  showcaseCohortRequest,
  showcaseMode,
  showcaseProfileHref,
  showcaseProfileRequest,
  hasShowcaseRaids,
  showcaseTimelineCycle,
  type HomeCohort,
  type HomeProfile,
  type ShowcaseConfig,
} from "@/lib/home-showcase";
import { rarestAchievements } from "@/lib/profile-achievements";
import type { ArenaTsRating } from "@/lib/arena/ts-rating";
import { ARENA_MODE_KEYS, type ArenaProfile, type ArenaProfileRisk, type ArenaStatistic, type ArenaStoredMode } from "@/types/arena";
import type { ProfileViewAchievement } from "@/types/player-profile-view";
import { GAME_MODES, type GameMode } from "@/types/seasonal";
import "@/components/home/home.css";
import "@/components/profile.css";
import "@/components/arena-profile.css";

interface ShowcaseSnapshot {
  mode: GameMode;
  profile: HomeProfile | null;
  arena: { profile: ArenaProfile; risk: ArenaProfileRisk | null; rating: ArenaTsRating | null } | null;
  timeline: HomeProgressionTimeline | null | undefined;
  cohort: HomeCohort | null | undefined;
  retryCohort?: () => void;
}

type ShowcaseProfileResponse = HomeProfile | {
  identity: HomeProfile["identity"];
  arena: ArenaProfile | null;
  risk?: ArenaProfileRisk | null;
  tsRating?: ArenaTsRating | null;
};

/** One row of artwork on the showcase card: the five rarest unlocks. */
const ACHIEVEMENT_ICON_COUNT = 5;

/** Only achievements with artwork can render an icon, so the picker gets a typed list. */
function achievementWithImage(item: ProfileViewAchievement): item is ProfileViewAchievement & { imageUrl: string } {
  return Boolean(item.imageUrl);
}

export default function HomePage() {
  const { t, lang } = useI18n();
  const [aid, setAid] = useState<number | null>(null);
  const [seasonalCycleId, setSeasonalCycleId] = useState<string | null>(null);
  const [mode, setMode] = useState<GameMode>("regular");
  const [availableModes, setAvailableModes] = useState<readonly GameMode[] | null>(null);
  const [arenaScope, setArenaScope] = useState<ArenaStoredMode>("overall");
  const [arenaStatistic, setArenaStatistic] = useState<ArenaStatistic>("trimmed_mean");
  const [snapshot, setSnapshot] = useState<ShowcaseSnapshot | null>(null);
  const [attempt, setAttempt] = useState(0);
  // The button records the URL it is retrying in a ref, not in state: the load
  // effect has to read it without depending on it, or clearing it after a mode
  // or cycle switch would re-run that effect a second time.
  const forceUrl = useRef<string | null>(null);
  const secondaryForceUrl = useRef<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    async function resolveShowcase() {
      try {
        const response = await fetch("/api/home/showcase", { signal: controller.signal });
        const config = response.ok ? await response.json() as ShowcaseConfig : null;
        if (!cancelled) {
          setAid(pickShowcaseAid(config));
          setSeasonalCycleId(config?.seasonalCycleId ?? null);
          setMode(showcaseMode(config));
        }
      } catch {
        if (!cancelled) setAid(pickShowcaseAid(null));
      }
    }
    void resolveShowcase();
    return () => { cancelled = true; controller.abort(); };
  }, []);

  // Named outside the effect so the retry button can ask for exactly this URL.
  const profileUrl = aid == null ? null : showcaseProfileRequest(mode, aid, seasonalCycleId);

  useEffect(() => {
    if (profileUrl == null || aid == null) return;
    // A 200 can carry a body this page cannot use, and that body stays in the
    // response cache for its whole TTL, so the load the retry button asked for
    // has to bypass the cache or it re-reads the same unusable payload and never
    // recovers. Every other URL is an ordinary load: forcing one would spend a
    // rate-limit slot on a switch that did not ask for it.
    const force = forceUrl.current === profileUrl;
    const forceSecondary = force || secondaryForceUrl.current === profileUrl;
    secondaryForceUrl.current = null;
    if (!force) forceUrl.current = null;
    let cancelled = false;
    const controller = new AbortController();
    const cycle = showcaseTimelineCycle(mode, seasonalCycleId);
    const cohortUrl = showcaseCohortRequest(mode, aid, seasonalCycleId);
    const identity = { aid, mode, cycleId: cycle ?? "persistent" };
    let profileSettled = false;
    let refreshedTimeline: ShowcaseSnapshot["timeline"] = cycle == null ? null : undefined;
    let refreshedCohort: ShowcaseSnapshot["cohort"] = cohortUrl == null ? null : undefined;
    let retryCohort: (() => void) | undefined;
    function publishTimeline(timeline: ShowcaseSnapshot["timeline"]) {
      refreshedTimeline = timeline;
      if (!cancelled && profileSettled) setSnapshot((current) => !cancelled && current?.mode === mode && current.profile?.identity.aid === aid
        ? { ...current, timeline } : current);
    }
    function publishCohort(cohort: ShowcaseSnapshot["cohort"]) {
      refreshedCohort = cohort;
      if (!cancelled && profileSettled) setSnapshot((current) => !cancelled && current?.mode === mode && current.profile?.identity.aid === aid
        ? { ...current, cohort, retryCohort } : current);
    }
    const loadProfile = async (): Promise<Pick<ShowcaseSnapshot, "profile" | "arena"> | null> => {
      try {
        const response = await loadPlayerProfileResponse<ShowcaseProfileResponse>(profileUrl, { force, signal: controller.signal });
        const body = response.body;
        if (!response.ok || body.identity?.aid !== aid || body.identity.mode !== mode
          || body.identity.cycleId !== (cycle ?? "persistent")) return null;
        if (mode === "arena") {
          const arena = toArenaProfile(body, aid);
          return arena?.aid === aid && (arena.overall.counters.matches ?? 0) > 0 ? { profile: null, arena: {
            profile: arena,
            risk: "arena" in body && body.risk?.aid === aid ? body.risk : null,
            rating: "arena" in body ? body.tsRating ?? null : null,
          } } : null;
        }
        return "viewModel" in body && body.viewModel && hasShowcaseRaids(body.viewModel) ? { profile: body, arena: null } : null;
      } catch { return null; }
    };
    async function load<T>(url: string, validate: (body: unknown) => T | null, onUpdate: (body: T) => void, forceRefresh = forceSecondary, onUnavailable?: () => void): Promise<T | null> {
      try {
        const body = await loadAverageJson<unknown>(url, {
          signal: controller.signal, forceRefresh, retryUnavailable: true, maxUnavailableRetries: 2, onUnavailable,
          onUpdate: (payload) => {
            const next = validate(payload);
            if (!cancelled && next !== null) onUpdate(next);
          },
        });
        return validate(body);
      } catch {
        if (!cancelled) onUnavailable?.();
        return null;
      }
    }
    // Profile availability is independent of the optional history and cohort.
    // Keep the previous mode until its replacement arrives, then fill each chart
    // as it settles. A retrying 503 must never hide an already usable profile.
    void loadProfile().then((profileData) => {
      if (cancelled) return;
      profileSettled = true;
      setSnapshot({ mode, profile: profileData?.profile ?? null, arena: profileData?.arena ?? null,
        timeline: profileData ? refreshedTimeline : null, cohort: profileData ? refreshedCohort : null, retryCohort });
    });
    void (cycle == null ? Promise.resolve(null)
      : load(`/api/progression/timeline?${new URLSearchParams({ mode, cycle, aid: String(aid), view: "home" })}`,
        (body) => validHomeProgressionTimeline(body, identity) ? body : null,
        publishTimeline)).then((timeline) => publishTimeline(refreshedTimeline ?? timeline));
    function requestCohort(manual = false) {
      void (cohortUrl == null ? Promise.resolve(null)
        : load(cohortUrl, (body) => homeCohort(body, identity), publishCohort, manual || forceSecondary, () => {
          if (cancelled || mode !== "pve") return;
          retryCohort = () => {
            if (cancelled || !retryCohort) return;
            retryCohort = undefined;
            publishCohort(refreshedCohort);
            requestCohort(true);
          };
          publishCohort(refreshedCohort ?? null);
        }))
        .then((cohort) => publishCohort(manual ? cohort ?? refreshedCohort : refreshedCohort ?? cohort));
    }
    requestCohort();
    return () => { cancelled = true; controller.abort(); };
  }, [aid, mode, attempt, profileUrl, seasonalCycleId]);

  // Share the profile cache and in-flight requests with the active card. Only
  // the selected mode needs the much larger timeline and cohort responses.
  useEffect(() => {
    if (aid == null) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]);
    async function check(candidate: GameMode, playerId: number) {
      if (candidate === "seasonal" && !seasonalCycleId) return false;
      const url = showcaseProfileRequest(candidate, playerId, seasonalCycleId);
      try {
        const { ok, body, status } = await loadPlayerProfileResponse<ShowcaseProfileResponse>(url, { signal });
        if (!ok) return status === 404 || (body && "code" in body && body.code === "mode_profile_unavailable") ? false : null;
        const cycle = candidate === "seasonal" ? seasonalCycleId : "persistent";
        if (body.identity?.aid !== playerId || body.identity.mode !== candidate || body.identity.cycleId !== cycle) return null;
        if (candidate === "arena") {
          const arena = toArenaProfile(body, playerId);
          return arena?.aid === playerId && (arena.overall.counters.matches ?? 0) > 0;
        }
        if (!("viewModel" in body) || !body.viewModel) return false;
        return hasShowcaseRaids(body.viewModel);
      } catch {
        return null;
      }
    }
    // Publish one ordered set, so slow responses cannot move a button under the pointer.
    void Promise.all(GAME_MODES.map((candidate) => check(candidate, aid))).then((results) => {
      if (controller.signal.aborted) return;
      const ready = GAME_MODES.filter((_, i) => results[i] === true);
      setAvailableModes((previous) => GAME_MODES.filter((candidate, i) =>
        results[i] === true || (results[i] === null && previous?.includes(candidate))));
      const first = ready[0];
      if (first) setMode((selected) => results[GAME_MODES.indexOf(selected)] === false ? first : selected);
    });
    return () => controller.abort();
  }, [aid, seasonalCycleId, attempt]);

  useEffect(() => {
    if (!snapshot || snapshot.mode !== mode || aid == null) return;
    const arena = snapshot.arena;
    if (mode === "arena") {
      if (!arena || arena.profile.aid !== aid || arena.risk) return;
      return scheduleArenaRiskPoll(aid, arena.profile.profileUpdatedAt, (risk) => {
        setSnapshot((current) => current === snapshot ? { ...current, arena: { ...arena, risk } } : current);
      });
    }
    const profile = snapshot.profile;
    const cycleId = showcaseTimelineCycle(mode, seasonalCycleId);
    if (!profile || profile.identity.aid !== aid || profile.identity.cycleId !== cycleId || !cycleId) return;
    // A retained verdict can be unavailable or older while its replacement is computing.
    if (isPlayerRiskCurrent(profile.risk, profile.viewModel.freshness.profileUpdatedAt ?? 0)) return;
    return schedulePlayerRiskPoll({
      aid, mode, cycleId, profileUpdatedAt: profile.viewModel.freshness.profileUpdatedAt ?? 0,
    }, (risk) => {
      setSnapshot((current) => current === snapshot ? { ...current, profile: { ...profile, risk } } : current);
    });
  }, [aid, mode, seasonalCycleId, snapshot]);

  // Stale-while-revalidate: keep the previous mode's card on screen while the
  // next mode loads. Wiping to the loading panel collapses the section and
  // shifts the whole page on every switch. The stale snapshot keeps its own
  // mode for labels, values and links so data never mixes across modes.
  const current = snapshot && snapshot.mode === mode ? snapshot : null;
  const switching = current == null && snapshot != null;
  const display = current ?? snapshot;
  const displayMode: GameMode = display?.mode ?? mode;
  const view = display?.profile?.viewModel;
  const arena = display?.arena?.profile;
  const arenaRisk = display?.arena?.risk ?? null;
  const arenaRating = display?.arena?.rating ?? null;
  const showingArena = displayMode === "arena";
  const name = view?.identity.nickname ?? arena?.nickname ?? "";
  const side = homeProfileSide(display?.profile);
  const prestige = homeProfilePrestige(display?.profile, displayMode);
  const displayAid = aid ?? HOME_EXAMPLE_AIDS[0];
  const href = showcaseProfileHref(displayMode, displayAid, seasonalCycleId);
  const unavailable = availableModes != null && display != null && display.profile == null && display.arena == null && !switching;
  const riskScorable = display?.profile?.comparisonStats?.pvpStatsKnown !== false;
  const n = (value: number | null | undefined, digits = 0) => value == null ? "—" : value.toLocaleString(lang, { maximumFractionDigits: digits });
  const modes = availableModes && (availableModes.length > 1 || (availableModes.length === 1 && !availableModes.includes(mode))) && (
    <div className="home-segments home-showcase-modes" role="group" aria-label={t("home.showcaseMode")}>
      {GAME_MODES.map((gameMode) => availableModes.includes(gameMode) && (
        <button key={gameMode} type="button" aria-pressed={gameMode === mode} onClick={() => setMode(gameMode)}>{t("fav.mode." + gameMode)}</button>
      ))}
    </div>
  );
  function delta(metric: "pmc_kd_ratio" | "pmc_survival_rate", value: number | null | undefined) {
    const median = display?.cohort?.averages[metric]?.value;
    if (display?.cohort?.quality !== "sufficient" || median == null || value == null) return null;
    const percent = metric === "pmc_survival_rate";
    const diff = Number((value - median).toFixed(percent ? 1 : 2));
    if (!diff) return null;
    return <span className={diff > 0 ? "home-positive" : "home-negative"} title={t("home.median90")}>
      {diff > 0 ? "↑" : "↓"} {n(Math.abs(diff), percent ? 1 : 2)}{percent && ` ${t("home.percentPoints")}`}
    </span>;
  }
  function heading(title: string, anchor: string, action: string) {
    return <div className="home-section-head"><h2>{t(title)}</h2><Link prefetch={false} className="home-text-link" href={`${href}#${anchor}`}>{t(action)}<span aria-hidden="true">↗</span></Link></div>;
  }

  return (
    <main className="home-page">
      <section className="home-search-hero" id="search">
        <div className="home-hero-art" aria-hidden="true"><Image src="/home/tarkov-key-art.webp" alt="" fill sizes="(max-width: 760px) 100vw, 70vw" preload /></div>
        <div className="home-wrap home-hero-inner">
          <AuthErrorBanner />
          <h1>{t("home.title")}<br />{t("home.game")}</h1>
          <SearchBar landing />
          <HomeScanRail />
        </div>
      </section>

      <div className={`home-dashboard home-wrap${showingArena ? " home-dashboard--arena" : ""}`}>
      <section id="stats" className="home-section home-stats-section">
        <h2 className="sr-only">{t("home.statsTitle")}</h2>
        <div className="home-profile-top">
            {view || arena ? <div className="home-player-identity">
              <ProfilePortrait key={`${displayMode}:${displayAid}`} aid={displayAid} mode={displayMode} cycleId={displayMode === "seasonal" ? seasonalCycleId ?? undefined : undefined} nickname={name} />
              <div><div className="home-player-name-row"><Link prefetch={false} className="home-player-name" href={href}>{name}</Link><ProfilePrestige level={prestige} />
                <LeaderboardRankLink aid={displayAid} mode={displayMode === "seasonal" ? "pvp-season" : displayMode}
                  cycleId={displayMode === "seasonal" ? seasonalCycleId ?? undefined : undefined} />
              </div><div className="home-player-mode"><span>{t("fav.mode." + displayMode)}</span>{side && <span className="home-player-side">{side}</span>}{view && <span className="home-player-side">{t("metric.level")} {n(view.progression.level)}</span>}</div></div>
            </div> : <div aria-hidden="true" />}
            {modes}
        </div>
        {view || arena ? <div className={`home-profile-preview${switching ? " home-showcase-switching" : ""}`} aria-busy={switching || undefined}>
          {arena ? <div className="home-arena-content">
            <div className="home-arena-account"><span>{t("arena.account.hours")}: {n(arena.overall.hours)}{arena.overall.hours != null && ` ${t("unit.h")}`}</span>{arena.overall.bestArp != null && <span>{t("arena.bestArp")}: {n(arena.overall.bestArp)}</span>}</div>
            <div className="profile-arena-scopes" role="group" aria-label={t("arena.modePicker.label")}>
              {(["overall", ...ARENA_MODE_KEYS] as const).map((scope) => (scope === "overall" || (arena.modes[scope].counters.matches ?? 0) > 0) && <button key={scope} type="button" aria-pressed={scope === arenaScope} onClick={() => setArenaScope(scope)}>{t(scope === "overall" ? "profile.allModes" : "arena.mode." + scope)}</button>)}
            </div>
            <ArenaCombatSummary profile={arena} risk={arenaRisk} rating={arenaRating} scope={arenaScope} onModeChange={setArenaScope} />
            <details className="arena-tsr-details home-arena-details">
              <summary>{t("arena.combat.details")}</summary>
              <ArenaDetailedStatistics profile={arena} scope={arenaScope} />
            </details>
          </div> : view && <dl className="home-profile-metrics">
            <div><dt>{t("metric.pmc_kd_ratio")}</dt><dd>{n(view.overview.pmcKdRatio, 2)}{delta("pmc_kd_ratio", view.overview.pmcKdRatio)}</dd></div>
            <div><dt>{t("metric.pmc_survival_rate")}</dt><dd>{n(view.overview.pmcSurvivalRate, 1)}<span className="home-unit">%</span>{delta("pmc_survival_rate", view.overview.pmcSurvivalRate)}</dd></div>
            <div><dt>{t("metric.pmc_raids")}</dt><dd>{n(view.overview.pmcRaids)}</dd></div>
            <div><dt>{t("metric.hours")}</dt><dd>{n(view.overview.lifetimePvpHours)}<span className="home-unit">{t("unit.h")}</span></dd></div>
          </dl>}
          <div className="home-profile-bottom">
            {view && <><div className="home-achievement-count"><strong>{n(view.progression.achievementsCount)}</strong><span>{t("metric.achv_count")}</span></div>
            <div className="home-achievement-icons">{rarestAchievements(view.achievements.items.filter(achievementWithImage), ACHIEVEMENT_ICON_COUNT).map((item) => {
              const name = (lang === "ru" ? item.nameRu : item.name)?.trim();
              const isSlug = name ? /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(name) : false;
              const alt = name && name !== item.id && !isSlug
                ? t("home.achievement", { name })
                : t("home.achievementIcon");
              return <Image key={item.id} src={item.imageUrl} width={42} height={42} alt={alt} />;
            })}</div>
            </>}
            <Link prefetch={false} className="home-text-link" href={href}>{t("home.openProfile")}<span aria-hidden="true">→</span></Link>
          </div>
        </div> : <div className="home-loading-panel" role="status"><p>{t(unavailable ? "home.unavailable" : "common.loading")}</p>{unavailable && profileUrl != null && <button className="home-text-link" onClick={() => { forceUrl.current = profileUrl; setAttempt((value) => value + 1); }}>{t("leaderboard.retry")}</button>}</div>}
      </section>

      {!showingArena && view && <><section id="progress" className="home-section">
        {heading("home.progressShort", "progression", "home.openHistory")}
        <HomeProgress timeline={display?.timeline} name={name} onRetry={current?.profile ? () => { forceUrl.current = null; secondaryForceUrl.current = profileUrl; setAttempt((value) => value + 1); } : undefined} />
      </section>

      <section id="risk" className="home-section home-risk-section">
        <div className="home-wrap">
          {heading("home.riskTitle", "risk", "home.openAnalysis")}
          <CheaterScore compact risk={display?.profile?.risk ?? null} loading={display == null}
            mode={displayMode} cycleId={display?.profile?.identity?.cycleId ?? "persistent"} statsKnown={riskScorable} />
          <p className="home-risk-note">{t("home.riskNote")}</p>
        </div>
      </section></>}

      {(view || arena) && <section id="compare" className={`home-section home-wrap${showingArena ? " home-arena-content" : ""}`}>
        {heading("profile.section.comparison", showingArena ? "arena-comparison" : "comparison", "home.openCompare")}
        {showingArena ? arena ? <HomeArenaComparison key={displayAid} profile={arena} scope={arenaScope} statistic={arenaStatistic} onStatisticChange={setArenaStatistic} />
          : <p className="home-empty" role="status">{t(unavailable ? "home.unavailable" : "common.loading")}</p>
          : <HomeComparison profile={display?.profile} cohort={display?.cohort} gameMode={displayMode} cycleId={display?.profile?.identity.cycleId ?? null} onRetryCohort={current?.retryCohort} />}
      </section>}
      {showingArena && arena && <div className="home-section home-wrap home-arena-content"><ArenaModeBars profile={arena} selected={arenaScope} onSelect={setArenaScope} aid={displayAid} statistic={arenaStatistic} /></div>}
      <HomeLeaderboard />
      </div>
    </main>
  );
}
