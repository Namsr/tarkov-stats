"use client";

import ProfileEmpty from "@/components/ProfileEmpty";

import { useCallback, useEffect, useRef, useState } from "react";
import { PlayerProfile, ParsedPlayerStats, SkillEntry } from "@/types/tarkov";
import StatCard from "@/components/StatCard";
import PlayerRadarComparison from "@/components/PlayerRadarComparison";
import CheaterScore from "@/components/CheaterScore";
import ProgressionPanel, { type ProgressionRiskPayload } from "@/components/ProgressionPanel";
import ProfileAchievements from "@/components/ProfileAchievements";
import ProfileSkills, { hasVisibleSkills } from "@/components/ProfileSkills";
import ProfileMastering, { hasVisibleMastery } from "@/components/ProfileMastering";
import type { RefreshCheckResult } from "@/components/RefreshButton";
import { useI18n } from "@/lib/i18n/context";
import { isReload } from "@/lib/is-reload";
import ProfileShell, { ProfileErrorNotice, ProfileShellLoading } from "@/components/ProfileShell";
import type { CrossSectionMode } from "@/lib/db";
import type { PublicRiskView } from "@/types/profile-view";
import { upsertRecentPlayer } from "@/lib/recent-players";
import {
  getCachedPlayerProfileResponse,
  isUncachedRegularProfile,
  loadPlayerProfileResponse,
  PlayerProfileResponseError,
} from "@/lib/client-profile-request";
import ArenaPlayer from "@/components/ArenaPlayer";
import { profileCards, profileNumber, regularProfileCards, regularProfileOverview, type RegularProfileOverview } from "@/lib/regular-profile-overview";
import { useProfileBenchmarks } from "@/components/useProfileBenchmarks";
import ProfilePrimaryActions, { ProfileActivity, ProfileLastPlayed } from "@/components/ProfileActions";

async function pollRegularRisk(input: {
  mode?: "regular" | "pve";
  aid: number;
  profileUpdatedAt: number;
  isCurrent: () => boolean;
  onRisk: (risk: PublicRiskView) => void;
}) {
  for (const delay of [0, 500, 1_000, 2_000, 4_000, 8_000]) {
    await new Promise((resolve) => setTimeout(resolve, delay));
    if (!input.isCurrent()) return;
    try {
      const response = await fetch(`/api/player/risk?aid=${input.aid}&mode=${input.mode ?? "regular"}&cycle=persistent`, { cache: "no-store" });
      if (!response.ok) continue;
      const body = await response.json() as { identity?: { aid?: number; mode?: string; cycleId?: string }; risk?: PublicRiskView | null };
      if (!input.isCurrent()) return;
      if (body.identity?.aid !== input.aid || body.identity.mode !== (input.mode ?? "regular") || body.identity.cycleId !== "persistent") return;
      if (!body.risk || (body.risk.profileUpdatedAt ?? 0) < input.profileUpdatedAt) continue;
      input.onRisk(body.risk);
      return;
    } catch {
      continue;
    }
  }
}

interface Props {
  aid: string;
  radarDemo?: string | string[];
  initialOverview?: RegularProfileOverview;
}


interface ProfileCollectionsViewModel {
  risk?: PublicRiskView | null;
  achievements?: { items?: unknown[] };
  mastering?: { items?: unknown[] };
  skills?: { items?: unknown[]; achievements?: unknown[] };
}

interface RegularProfileResponse {
  capture?: { status?: string };
  retryAfter?: number;
  code?: string;
  error?: string;
  profile?: PlayerProfile;
  stats?: ParsedPlayerStats;
  profileUpdatedAt?: number | null;
  identity?: { aid?: number; mode?: string; cycleId?: string };
  risk?: PublicRiskView | null;
  viewModel?: ProfileCollectionsViewModel;
}

function matchesCachedProfileIdentity(response: RegularProfileResponse | undefined, aid: string, mode: CrossSectionMode): boolean {
  return response?.identity?.aid === Number(aid) &&
    response.identity.mode === mode &&
    response.identity.cycleId === "persistent";
}

function viewModelAchievementItems(viewModel: ProfileCollectionsViewModel | null | undefined): unknown[] | null {
  if (Array.isArray(viewModel?.achievements?.items)) return viewModel.achievements.items;
  if (Array.isArray(viewModel?.skills?.achievements)) return viewModel.skills.achievements;
  return null;
}

function formatStoredCount(value: unknown, unavailable: string, options?: Intl.NumberFormatOptions): string {
  return typeof value === "number" && Number.isFinite(value)
    ? value.toLocaleString(undefined, options)
    : unavailable;
}


function LegacyPlayer({
  aid,
  radarDemo: radarDemoValue,
  mode = "regular",
  initialOverview,
}: Props & { mode?: "regular" | "pve" }) {
  const { lang, t } = useI18n();
  const radarDemoParam = Array.isArray(radarDemoValue) ? radarDemoValue[0] : radarDemoValue;
  const radarDemo = process.env.NODE_ENV === "development" && radarDemoParam === "1";
  const profileRequestUrl = `/api/player/profile?${new URLSearchParams({ aid, mode })}`;
  const cachedResponse = getCachedPlayerProfileResponse<RegularProfileResponse>(profileRequestUrl)?.body;
  const initialResponse = matchesCachedProfileIdentity(cachedResponse, aid, mode) ? cachedResponse : null;
  const initialUpdatedAt = initialResponse?.profileUpdatedAt ?? null;
  const [profile, setProfile] = useState<PlayerProfile | null>(initialResponse?.profile ?? null);
  const [stats, setStats] = useState<ParsedPlayerStats | null>(initialResponse?.stats ?? null);
  const [profileUpdatedAt, setProfileUpdatedAt] = useState<number | null>(initialUpdatedAt);
  const [modeUnavailable, setModeUnavailable] = useState(false);
  const [loading, setLoading] = useState(!initialResponse?.stats);
  const [error, setError] = useState("");
  const [retryAt, setRetryAt] = useState(0);
  const benchmarks = useProfileBenchmarks();
  const [progressionRisk, setProgressionRisk] = useState<ProgressionRiskPayload | null>(null);
  const [serverRisk, setServerRisk] = useState<PublicRiskView | null>(
    initialResponse?.viewModel?.risk ?? initialResponse?.risk ?? null,
  );
  const [viewModel, setViewModel] = useState<ProfileCollectionsViewModel | null>(initialResponse?.viewModel ?? null);
  const [progressionRefreshRevision, setProgressionRefreshRevision] = useState(0);
  const [forceProgressionRefresh, setForceProgressionRefresh] = useState(false);
  const refreshPromise = useRef<Promise<RefreshCheckResult> | null>(null);
  const requestGeneration = useRef(0);
  // `t` is memoized on `lang`, so it changes identity on every EN/RU switch. Keeping
  // it out of the load effect's dependencies is what stops a language toggle from
  // re-requesting the profile and discarding an in-flight «Обновить»; this ref keeps
  // the error strings inside that effect in the current language. Declared before the
  // load effect so it is already up to date when that one runs.
  const translate = useRef(t);
  useEffect(() => {
    translate.current = t;
  }, [t]);

  useEffect(() => {
    let cancelled = false;
    requestGeneration.current += 1;
    refreshPromise.current = null;
    const cachedResponse = getCachedPlayerProfileResponse<RegularProfileResponse>(profileRequestUrl)?.body;
    const cached = matchesCachedProfileIdentity(cachedResponse, aid, mode) ? cachedResponse : null;
    setLoading(!cached?.stats);
    setError("");
    setModeUnavailable(false);
    setProgressionRisk(null);
    setForceProgressionRefresh(false);
    setViewModel(cached?.viewModel ?? null);
    if (!cached?.stats) {
      setProfile(null);
      setStats(null);
      setProfileUpdatedAt(null);
      setServerRisk(null);
    }

    // На перезагрузке (F5) обходим 5-мин кэш — «обновил на tarkov.dev → F5 → свежее».
    const forceRefresh = isReload();
    setForceProgressionRefresh(forceRefresh);
    const requestParams = new URLSearchParams({ aid, mode });
    if (forceRefresh) requestParams.set("refresh", "1");
    loadPlayerProfileResponse<RegularProfileResponse>(`/api/player/profile?${requestParams}`, {
      force: forceRefresh,
    })
      .then(({ ok, status, body: data }) => {
        if (!ok || !data.stats) {
          const unavailable = data.code === "mode_profile_unavailable" ||
            isUncachedRegularProfile(status, data.identity, Number(aid), mode);
          if (unavailable) {
            if (!cancelled) {
              setModeUnavailable(true);
            }
            return null;
          }
          if (status === 429 && data?.retryAfter) setRetryAt(Date.now() + data.retryAfter * 1000);
          throw new Error(status === 429 ? translate.current("player.rateLimited") : translate.current("player.loadError"));
        }
        if (
          data.identity?.aid !== Number(aid) ||
          data.identity?.mode !== mode ||
          data.identity?.cycleId !== "persistent"
        ) {
          throw new Error(translate.current("player.loadError"));
        }
        return { ...data, stats: data.stats };
      })
      .then((data) => {
        if (cancelled || !data) return;
        const nickname = data.stats.nickname.trim();
        if (nickname) upsertRecentPlayer({ aid: String(aid), nickname, mode });
        setProfile(data.profile ?? null);
        setStats(data.stats);
        setViewModel(data.viewModel ?? null);
        const updatedAt = data.profileUpdatedAt ?? null;
        setProfileUpdatedAt(updatedAt);
        setServerRisk(data.viewModel?.risk ?? data.risk ?? null);
      })
      .catch((err) => {
        if (!cancelled) {
          const message = err instanceof Error ? err.message : "";
          setError(message === translate.current("player.rateLimited")
            ? message
            : translate.current("player.loadError"));
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
    // `t` is read through `translate` so a language switch cannot re-run this effect.
  }, [aid, mode, profileRequestUrl]);

  useEffect(() => {
    if ((mode !== "regular" && mode !== "pve") || !stats) return;
    // The profile/poll envelope validates AID; its public risk may omit that field.
    if (serverRisk && (serverRisk.aid == null || serverRisk.aid === Number(aid)) && serverRisk.mode === mode && serverRisk.cycleId === "persistent" &&
      (serverRisk.profileUpdatedAt ?? 0) >= (Number(stats.profileUpdatedAt) || 0) &&
      (mode === "pve" || Date.now() - (serverRisk.freshnessAt ?? 0) < 5 * 60 * 60 * 1000)) return;
    let cancelled = false;
    void pollRegularRisk({
      mode,
      aid: Number(aid),
      profileUpdatedAt: Number(stats.profileUpdatedAt) || 0,
      isCurrent: () => !cancelled,
      onRisk: setServerRisk,
    });
    return () => { cancelled = true; };
  }, [aid, mode, stats, serverRisk]);

  const refreshProfile = useCallback(() => {
    if (refreshPromise.current) return refreshPromise.current;

    const generation = requestGeneration.current;
    const previousStats = stats;
    const previousUpdatedAt = profileUpdatedAt;
    // wait=1: the user explicitly asked for fresh data and the button is already
    // showing «Проверяем свежие данные…», so the answer has to be the real one.
    const requestParams = new URLSearchParams({ aid, mode, refresh: "1", wait: "1" });
    const request = loadPlayerProfileResponse<RegularProfileResponse>(
      `/api/player/profile?${requestParams}`,
      { force: true },
    )
      .then(({ ok, status, body: data }): Promise<RefreshCheckResult> | RefreshCheckResult => {
        if (generation !== requestGeneration.current) return "unchanged";
        if (!ok || !data.stats) {
          if (data.code === "mode_profile_unavailable" ||
              isUncachedRegularProfile(status, data.identity, Number(aid), mode)) {
            setModeUnavailable(true);
            setError("");
            return "unchanged";
          }
          if (status === 429 && data?.retryAfter) setRetryAt(Date.now() + data.retryAfter * 1000);
          throw new Error(status === 429 ? t("player.rateLimited") : t("player.loadError"));
        }

        if (
          data.identity?.aid !== Number(aid) ||
          data.identity?.mode !== mode ||
          data.identity?.cycleId !== "persistent"
        ) {
          throw new Error(t("player.loadError"));
        }

        if (data.capture?.status === "refresh_failed") throw new Error(t("player.refreshStatus.error"));
        const updatedAt = data.profileUpdatedAt ?? data.stats.profileUpdatedAt ?? null;
        const changed =
          !previousStats ||
          updatedAt !== previousUpdatedAt ||
          JSON.stringify(data.stats) !== JSON.stringify(previousStats);
        const nickname = data.stats.nickname.trim();
        if (nickname) upsertRecentPlayer({ aid: String(aid), nickname, mode });
        setProfile(data.profile ?? null);
        setStats(data.stats);
        setViewModel(data.viewModel ?? null);
        setProfileUpdatedAt(updatedAt);
        setModeUnavailable(false);
        setServerRisk(data.viewModel?.risk ?? data.risk ?? null);
        setError("");
        setProgressionRefreshRevision((current) => current + 1);
        return changed ? "updated" : "unchanged";
      })
      .catch((error: unknown) => {
        const failure = error instanceof PlayerProfileResponseError ? new Error(t("player.loadError")) : error;
        const message = failure instanceof Error ? failure.message : "";
        if (generation === requestGeneration.current) {
          setError(message === t("player.rateLimited") || message === t("player.refreshStatus.error")
            ? message
            : t("player.loadError"));
        }
        throw failure;
      })
      .finally(() => {
        if (refreshPromise.current === request) refreshPromise.current = null;
      });
    refreshPromise.current = request;
    return request;
  }, [aid, mode, profileUpdatedAt, stats, t]);

  const initialCards = initialOverview && regularProfileCards(initialOverview, t, lang, mode === "pve" ? "pve" : "regular");
  if (loading) {
    return <ProfileShellLoading mode={mode} aid={Number(aid)} title={stats?.nickname ?? initialOverview?.nickname} overviewCards={initialCards} />;
  }

  if (modeUnavailable || !stats) {
    return <ProfileEmpty aid={Number(aid)} mode={mode} nickname={stats?.nickname ?? initialOverview?.nickname}
      missing={modeUnavailable} error={error} onCheck={refreshProfile} retryAt={retryAt} />;
  }


  const pvpStatsKnown = stats.pvpStatsKnown !== false;
  const raidStats: { label: string; value: string | number; suffix?: string }[] = [
    { label: t("player.totalRaids"), value: stats.totalRaids },
    { label: t("player.pmcRaids"), value: stats.pmcRaids },
    { label: t("player.scavRaids"), value: stats.scavRaids },
    { label: t("player.survivedRaids"), value: formatStoredCount(stats.survivedRaids, t("common.notAvailable")) },
    { label: t("player.kdAll"), value: profileNumber(stats.kdRatio, lang, 2, t("common.notAvailable")) },
    { label: t("player.pmcKd"), value: profileNumber(pvpStatsKnown ? stats.pmcKdRatio : null, lang, 2, t("common.notAvailable")) },
    { label: t("player.totalKills"), value: formatStoredCount(stats.totalKills, t("common.notAvailable")) },
    { label: t("player.pmcKills"), value: pvpStatsKnown ? formatStoredCount(stats.killedPmc, t("common.notAvailable")) : t("common.notAvailable") },
    { label: t("player.nonPmcKills"), value: formatStoredCount(
      pvpStatsKnown && Number.isFinite(stats.totalKills) && Number.isFinite(stats.killedPmc) && stats.killedPmc >= 0 && stats.totalKills >= stats.killedPmc
        ? stats.totalKills - stats.killedPmc : null, t("common.notAvailable")) },
    { label: t("player.deaths"), value: formatStoredCount(stats.deaths, t("common.notAvailable")) },
    { label: t("player.runThroughs"), value: stats.runThrough },
    { label: t("player.outcome.killed"), value: stats.pmcExitKilled },
    { label: t("player.outcome.left"), value: stats.pmcExitLeft },
    { label: t("player.outcome.transit"), value: stats.pmcExitTransit },
    { label: t("player.winStreakPmc"), value: stats.longestWinStreak },
  ];
  // MissingInAction is effectively retired in current wipes; surface it only when nonzero.
  if (stats.pmcExitMia > 0) {
    raidStats.push({ label: t("player.outcome.mia"), value: stats.pmcExitMia });
  }

  const progressionStats: { label: string; value: string | number; suffix?: string }[] = [
    { label: t("player.level"), value: stats.level },
    { label: t("player.prestige"), value: stats.prestige },
    { label: t("player.achievements"), value: stats.achievementsCount },
    { label: t("player.experience"), value: formatStoredCount(stats.experience, t("common.notAvailable")) },
  ];

  const skills: SkillEntry[] = profile?.skills?.Common ?? [];
  const lastPlayedAt = Number(stats.lastPlayedAt) || null;

    const regularOverviewCards = mode === "pve"
      ? profileCards(mode, [stats.kdRatio, stats.survivalRate, stats.totalRaids, stats.hoursPlayed], t, lang)
      : regularProfileCards(regularProfileOverview(stats), t, lang);
    const regularStatistics = (
      <div><h2 className="section-heading mb-7">{t("profile.section.statistics")}</h2><div className="profile-statistics">
        <section>
          <div className="mb-3 flex items-baseline justify-between gap-4">
            <h2 className="section-heading">{t("player.raidStats")}</h2>
          </div>
          <div className="data-ledger">
            {raidStats.map((item) => <StatCard key={item.label} {...item} />)}
          </div>
        </section>
        <section>
          <h2 className="section-heading mb-3">{t("profile.character")}</h2>
          <div className="detail-grid detail-grid--compact">
            {progressionStats.map((item) => <StatCard key={item.label} {...item} />)}
          </div>
        </section>
      </div></div>
    );
    const regularAchievementItems = viewModelAchievementItems(viewModel) ?? Object.entries(profile?.achievements ?? {}).map(([id, unlockedAt]) => ({
      id,
      unlockedAt,
    }));
    const regularSkillItems = viewModel?.skills?.items ?? skills;
    const masteryItems = viewModel?.mastering?.items ?? [];

    return (
      <ProfileShell
        aid={Number(aid)}
        mode={mode}
        cycleId="persistent"
        kicker={`#${aid}`}
        title={stats.nickname}
        prestige={stats.prestige}
        leaderboardRevision={`${profileUpdatedAt ?? "unknown"}:${progressionRefreshRevision}`}
        meta={
          <div className="profile-header__meta">
            <span>#{aid}</span>
            <span>{stats.side?.toUpperCase()}</span>
            <span>{t("profile.levelValue", { n: stats.level })}</span>
          </div>
        }
        actions={<ProfilePrimaryActions aid={Number(aid)} mode={mode} cycleId="persistent" nickname={stats.nickname} />}
        activity={<ProfileActivity aid={Number(aid)} mode={mode} updatedAt={profileUpdatedAt} onCheck={refreshProfile} />}
        lastPlayed={<ProfileLastPlayed value={lastPlayedAt} />}
        notes={mode === "pve" ? [
          <span key="kills">{t("player.totalKills")} {profileNumber(stats.totalKills, lang, 0, t("common.notAvailable"))} · {t("player.deaths")} {profileNumber(stats.deaths, lang, 0, t("common.notAvailable"))}</span>,
          <span key="raids">{t("player.totalRaids")} {profileNumber(stats.totalRaids, lang, 0, t("common.notAvailable"))}</span>,
          t("profile.raidSplit", { pmc: profileNumber(stats.pmcRaids, lang, 0, t("common.notAvailable")), scav: profileNumber(stats.scavRaids, lang, 0, t("common.notAvailable")) }),
          t("profile.lifetime"),
        ] : benchmarks.notes(regularProfileOverview(stats).pmcKdRatio, stats.scavRaids)}
        overviewCards={regularOverviewCards}
        statusNotice={error ? <ProfileErrorNotice>{error}</ProfileErrorNotice> : stats.totalRaids === 0 && <p role="status">{t("player.noRaids")}</p>}
        progression={<ProgressionPanel
          aid={Number(aid)}
          hours={stats.hoursPlayed}
          pmcRaids={stats.pmcRaids}
          mode={mode}
          cycleId="persistent"
          profileUpdatedAt={profileUpdatedAt}
          refreshRevision={progressionRefreshRevision}
          forceRefresh={forceProgressionRefresh}
          onRiskChange={setProgressionRisk}
        />}
        risk={<div className="profile-risk"><h2 className="section-heading">{t("cheater.heading")}</h2><div className="profile-risk__reading"><CheaterScore compact risk={mode === "regular" ? serverRisk : serverRisk ?? progressionRisk} mode={mode} cycleId="persistent" /><p>{t("cheater.disclaimer")}</p></div></div>}
        comparison={<PlayerRadarComparison onBenchmarks={mode === "regular" ? benchmarks.setGroup : undefined} aid={Number(aid)} stats={stats} mode={mode} cycleId="persistent" demo={radarDemo} />}
        statistics={regularStatistics}
        achievements={
          <ProfileAchievements
            items={regularAchievementItems}
          />
        }
        mastering={hasVisibleMastery(masteryItems) ? <ProfileMastering items={masteryItems} /> : undefined}
        skills={hasVisibleSkills(regularSkillItems) ? <ProfileSkills skills={regularSkillItems} /> : undefined}
      />
    );

}

export default function RegularPlayer(props: Props & { mode?: CrossSectionMode }) {
  if (props.mode === "arena") return <ArenaPlayer aid={props.aid} radarDemo={props.radarDemo} />;
  return <LegacyPlayer {...props} mode={props.mode} />;
}
