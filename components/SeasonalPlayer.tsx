"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import ProfileShell, { ProfileErrorNotice, ProfileShellLoading } from "@/components/ProfileShell";
import ProfileSeasonPicker from "@/components/ProfileSeasonPicker";
import PlayerRadarComparison from "@/components/PlayerRadarComparison";
import ProfileAchievements from "@/components/ProfileAchievements";
import ProfileSkills, { hasVisibleSkills } from "@/components/ProfileSkills";
import ProfileMastering, { hasVisibleMastery } from "@/components/ProfileMastering";
import ProgressionPanel, { type ProgressionRiskPayload } from "@/components/ProgressionPanel";
import StatCard from "@/components/StatCard";
import { killedPmcPerRaid } from "@/lib/killed-pmc-per-raid";
import FavoriteButton from "@/components/FavoriteButton";
import CheaterReportButton from "@/components/CheaterReportButton";
import RefreshButton, { type RefreshCheckResult } from "@/components/RefreshButton";
import CheaterScore from "@/components/CheaterScore";
import ProfilePrimaryActions, { ProfileActivity } from "@/components/ProfileActions";
import { useI18n } from "@/lib/i18n/context";
import { isReload } from "@/lib/is-reload";
import { levelAtExperience, seasonalKdRatio, type LevelBand } from "@/lib/seasonal/ui";
import type { SeasonalProfile, SeasonalStats } from "@/types/seasonal";
import type { SeasonPresentation } from "@/lib/seasonal/presentation";
import type { PublicRiskView, SeasonalAchievementView } from "@/types/profile-view";
import { upsertRecentPlayer } from "@/lib/recent-players";
import {
  getCachedPlayerProfileResponse,
  loadPlayerProfileResponse,
  PlayerProfileResponseError,
} from "@/lib/client-profile-request";

interface SeasonalProfileResponse {
  code?: string;
  error?: string;
  identity?: { aid?: number; mode?: string; cycleId?: string };
  profile?: SeasonalProfile;
  risk?: PublicRiskView | null;
  viewModel?: ProfileCollectionsViewModel;
}

interface ProfileCollectionsViewModel {
  risk?: PublicRiskView | null;
  achievements?: { items?: unknown[] };
  mastering?: { items?: unknown[] };
  skills?: { items?: unknown[]; achievements?: unknown[]; kind?: string };
}

function displayNumber(value: number | null | undefined, digits = 1, fallback = ""): string {
  return value == null || !Number.isFinite(value)
    ? fallback
    : value.toLocaleString(undefined, { maximumFractionDigits: digits });
}

function seasonalStatsFor(profile: SeasonalProfile, levelBands: LevelBand[]): SeasonalStats {
  const existing = profile.seasonalStats;
  const counters = profile.counters;
  const totalRaids = existing?.totalRaids ?? counters.pmcRaids + counters.scavRaids;
  const survivedRaids = existing?.survivedRaids ?? counters.pmcSurvived;
  const deaths = existing?.deaths ?? counters.pmcDeaths;
  const pmcKdRatio = existing?.pmcKdRatio ?? (counters.pmcDeaths > 0 ? counters.killedPmc / counters.pmcDeaths : null);
  const pmcSurvivalRate = existing?.pmcSurvivalRate ?? (counters.pmcRaids > 0 ? (counters.pmcSurvived / counters.pmcRaids) * 100 : null);
  const level = existing?.level ?? levelAtExperience(counters.experience, levelBands);
  return {
    totalRaids,
    survivedRaids,
    totalKills: existing?.totalKills ?? counters.pmcKills,
    deaths,
    runThrough: existing?.runThrough ?? null,
    survivalRate: existing?.survivalRate ?? (totalRaids && survivedRaids != null ? (survivedRaids / totalRaids) * 100 : null),
    // Same rule as buildSeasonalComparisonStats, and one implementation of it.
    kdRatio: seasonalKdRatio(existing, counters),
    pmcKdRatio,
    killsPerRaid: existing?.killsPerRaid ?? (counters.pmcRaids > 0 ? counters.pmcKills / counters.pmcRaids : null),
    pmcSurvivalRate,
    level,
    prestige: existing?.prestige ?? profile.staticSignals?.prestige ?? null,
    longestWinStreak: existing?.longestWinStreak ?? profile.staticSignals?.longestWinStreak ?? null,
    achievementsCount: existing?.achievementsCount ?? profile.staticSignals?.achievementIds.length ?? null,
  };
}

function achievementsFor(profile: SeasonalProfile): SeasonalAchievementView[] {
  const raw = (profile as SeasonalProfile & {
    seasonalAchievements?: unknown;
    achievements?: unknown;
  }).seasonalAchievements ?? (profile as SeasonalProfile & { achievements?: unknown }).achievements;
  if (!Array.isArray(raw)) return [];
  return raw.flatMap((item): SeasonalAchievementView[] => {
    if (typeof item === "string") {
      return [{ id: item, name: item, rarity: "common", unlockedAt: null, owners: null, eligibleN: null, percentage: null }];
    }
    if (!item || typeof item !== "object") return [];
    const value = item as Record<string, unknown>;
    const id = typeof value.id === "string" ? value.id : null;
    if (!id) return [];
    return [{
      id,
      name: typeof value.name === "string" ? value.name : id,
      rarity: typeof value.rarity === "string" ? value.rarity : "common",
      unlockedAt: typeof value.unlockedAt === "number" ? value.unlockedAt : null,
      owners: typeof value.owners === "number" ? value.owners : null,
      eligibleN: typeof value.eligibleN === "number" ? value.eligibleN : null,
      percentage: typeof value.percentage === "number" ? value.percentage : null,
    }];
  });
}

function achievementsFromViewModel(
  viewModel: ProfileCollectionsViewModel | undefined,
): unknown[] | null {
  if (Array.isArray(viewModel?.achievements?.items)) return viewModel.achievements.items;
  if (Array.isArray(viewModel?.skills?.achievements)) return viewModel.skills.achievements;
  return null;
}

function skillsFromViewModel(viewModel: ProfileCollectionsViewModel | undefined): unknown[] | null {
  return Array.isArray(viewModel?.skills?.items) ? viewModel.skills.items : null;
}

function masteryFromViewModel(viewModel: ProfileCollectionsViewModel | undefined): unknown[] | null {
  return Array.isArray(viewModel?.mastering?.items) ? viewModel.mastering.items : null;
}

function SeasonalProfileActions({
  aid,
  cycleId,
  nickname,
  stale = false,
  missing = false,
  onCheck,
}: {
  aid: number;
  cycleId: string;
  nickname?: string;
  stale?: boolean;
  missing?: boolean;
  onCheck?: () => Promise<RefreshCheckResult>;
}) {
  const { t } = useI18n();
  return (
    <div className="profile-actions-grid">
      {onCheck && <div className="profile-action-stack">
        <RefreshButton
          key={`${aid}:seasonal:${cycleId}`}
          aid={aid}
          mode="seasonal"
          stale={stale}
          missing={missing}
          onCheck={onCheck}
          className="whitespace-nowrap"
        />
        {stale && <p className="max-w-56 text-xs font-medium leading-snug text-[var(--danger)]">{t("player.refreshStaleMessage")}</p>}
      </div>}
      <FavoriteButton aid={aid} nickname={nickname} identity={{ mode: "seasonal", cycleId }} />
      {onCheck && <CheaterReportButton aid={aid} mode="seasonal" cycle={cycleId} />}
    </div>
  );
}

interface SeasonalRiskResponse {
  identity?: { aid?: number; mode?: string; cycleId?: string };
  risk?: PublicRiskView | null;
}

async function pollSeasonalRisk(input: {
  aid: number;
  cycleId: string;
  isCurrent: () => boolean;
  onRisk: (risk: PublicRiskView) => void;
}) {
  for (const delay of [1_500, 3_000, 5_000]) {
    await new Promise((resolve) => setTimeout(resolve, delay));
    if (!input.isCurrent()) return;
    try {
      const params = new URLSearchParams({
        aid: String(input.aid),
        mode: "seasonal",
        cycle: input.cycleId,
      });
      const response = await fetch(`/api/player/risk?${params}`, { cache: "no-store" });
      if (!response.ok) continue;
      const body = await response.json() as SeasonalRiskResponse;
      if (!input.isCurrent()) return;
      if (
        body.identity?.aid !== input.aid ||
        body.identity?.mode !== "seasonal" ||
        body.identity?.cycleId !== input.cycleId
      ) return;
      if (!body.risk) continue;
      input.onRisk(body.risk);
      return;
    } catch {
      continue;
    }
  }
}

export default function SeasonalPlayer({
  aid,
  cycleId,
  levelBands,
  seasons,
  liveCycleId,
}: {
  aid: number;
  cycleId: string;
  levelBands: LevelBand[];
  seasons: SeasonPresentation[];
  liveCycleId: string | null;
}) {
  const { t } = useI18n();
  const archived = cycleId !== liveCycleId;
  const profileRequestUrl = `/api/player/profile?${new URLSearchParams({
    aid: String(aid),
    mode: "seasonal",
    cycle: cycleId,
  })}`;
  const cachedBody = getCachedPlayerProfileResponse<SeasonalProfileResponse>(profileRequestUrl)?.body;
  const initialProfile = cachedBody?.profile &&
    cachedBody.identity?.aid === aid &&
    cachedBody.identity.mode === "seasonal" &&
    cachedBody.identity.cycleId === cycleId
    ? cachedBody.profile
    : null;
  const [profile, setProfile] = useState<SeasonalProfile | null>(initialProfile);
  const [achievements, setAchievements] = useState<unknown[] | null>(
    initialProfile
      ? achievementsFromViewModel(cachedBody?.viewModel) ?? achievementsFor(initialProfile)
      : null,
  );
  const [skillItems, setSkillItems] = useState<unknown[] | null>(
    initialProfile ? skillsFromViewModel(cachedBody?.viewModel) : null,
  );
  const [masteryItems, setMasteryItems] = useState<unknown[] | null>(
    initialProfile ? masteryFromViewModel(cachedBody?.viewModel) : null,
  );
  const [serverRisk, setServerRisk] = useState<PublicRiskView | null>(
    initialProfile ? cachedBody?.viewModel?.risk ?? cachedBody?.risk ?? null : null,
  );
  const [progressionRisk, setProgressionRisk] = useState<ProgressionRiskPayload | null>(null);
  const [loading, setLoading] = useState(!initialProfile);
  const [error, setError] = useState("");
  const [modeUnavailable, setModeUnavailable] = useState(false);
  const [progressionRefreshRevision, setProgressionRefreshRevision] = useState(0);
  const [forceProgressionRefresh, setForceProgressionRefresh] = useState(false);
  const [displayNickname, setDisplayNickname] = useState<string | undefined>(initialProfile?.nickname);
  const refreshPromise = useRef<Promise<RefreshCheckResult> | null>(null);
  const requestGeneration = useRef(0);
  // Risk polling outlives a single request, so it needs its own generation.
  // Without it a poll started for an older profile can land after a manual
  // refresh and overwrite the newer risk value.
  const riskPollGeneration = useRef(0);
  // `t` is memoized on `lang`, so it changes identity on every EN/RU switch. In the
  // load effect's dependencies it made a language toggle bump requestGeneration and
  // discard an in-flight «Обновить» (wait=1), which then reported 'unchanged'. The
  // ref keeps the error strings current without re-running the effect. `lang` was
  // never read in the body, so it goes as well. Declared before the load effect so
  // it is already up to date when that one runs.
  const translate = useRef(t);
  useEffect(() => {
    translate.current = t;
  }, [t]);

  useEffect(() => {
    let cancelled = false;
    requestGeneration.current += 1;
    const generation = requestGeneration.current;
    const pollGeneration = ++riskPollGeneration.current;
    refreshPromise.current = null;
    const cached = getCachedPlayerProfileResponse<SeasonalProfileResponse>(profileRequestUrl)?.body;
    const cachedProfile = cached?.profile &&
      cached.identity?.aid === aid &&
      cached.identity.mode === "seasonal" &&
      cached.identity.cycleId === cycleId
      ? cached.profile
      : null;
    setLoading(!cachedProfile);
    setError("");
    setProgressionRisk(null);
    setModeUnavailable(false);
    setProgressionRefreshRevision(0);
    setForceProgressionRefresh(!archived && isReload());
    if (!cachedProfile) {
      // Keep the header nickname while the profile itself resets. Reading the
      // previous profile here keeps the reset a pure `setProfile(null)`; doing it
      // inside the updater would be a render-phase side effect, which React may
      // run for a render it discards.
      if (profile?.nickname) setDisplayNickname(profile.nickname);
      setProfile(null);
      setAchievements(null);
      setSkillItems(null);
      setMasteryItems(null);
      setServerRisk(null);
    }

    loadPlayerProfileResponse<SeasonalProfileResponse>(profileRequestUrl)
      .then(({ ok, status, body }) => {
        if (!ok || !body.profile) {
          if (body.code === "mode_profile_unavailable") {
            if (!cancelled && generation === requestGeneration.current) setModeUnavailable(true);
            return null;
          }
          throw new Error(status === 429 ? translate.current("player.rateLimited") : translate.current("seasonal.profileUnavailable"));
        }
        if (
          body.identity?.aid !== aid ||
          body.identity?.mode !== "seasonal" ||
          body.identity?.cycleId !== cycleId
        ) {
          throw new Error(translate.current("seasonal.profileUnavailable"));
        }
        if (cancelled || generation !== requestGeneration.current) return null;
        const initialRisk = body.viewModel?.risk ?? body.risk ?? null;
        setServerRisk(initialRisk);
        if (!archived && initialRisk == null) {
          void pollSeasonalRisk({
            aid,
            cycleId,
            isCurrent: () => !cancelled && generation === requestGeneration.current && riskPollGeneration.current === pollGeneration,
            onRisk: setServerRisk,
          });
        }
        setAchievements(achievementsFromViewModel(body.viewModel) ?? achievementsFor(body.profile));
        setSkillItems(skillsFromViewModel(body.viewModel));
        setMasteryItems(masteryFromViewModel(body.viewModel));
        return body.profile;
      })
      .then((nextProfile) => {
        if (cancelled || generation !== requestGeneration.current || !nextProfile) return;
        const nickname = nextProfile.nickname.trim();
        if (nickname) upsertRecentPlayer({ aid: String(aid), nickname, mode: "pvp-season", cycle: cycleId });
        setProfile(nextProfile);
        setDisplayNickname(nextProfile.nickname);
        setModeUnavailable(false);
      })
      .catch((caught: unknown) => {
        if (cancelled || generation !== requestGeneration.current) return;
        const message = caught instanceof Error ? caught.message : "";
        setError(message === translate.current("player.rateLimited")
          ? message
          : translate.current("seasonal.profileUnavailable"));
      })
      .finally(() => {
        if (!cancelled && generation === requestGeneration.current) setLoading(false);
      });
    return () => {
      cancelled = true;
      riskPollGeneration.current += 1;
    };
    // `profile` is read only to carry the nickname across the reset above; adding
    // it would re-run this reset every time a new profile arrives.
    // `t` is read through `translate` so a language switch cannot re-run this effect.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [aid, archived, cycleId, profileRequestUrl]);

  const refreshProfile = useCallback(() => {
    if (refreshPromise.current) return refreshPromise.current;
    const generation = requestGeneration.current;
    const previousProfile = profile;
    // wait=1: the user explicitly asked for fresh data and the button is already
    // showing «Проверяем свежие данные…», so the answer has to be the real one.
    const params = new URLSearchParams({ aid: String(aid), mode: "seasonal", cycle: cycleId, refresh: "1", wait: "1" });
    const request = loadPlayerProfileResponse<SeasonalProfileResponse>(
      `/api/player/profile?${params}`,
      { force: true },
    )
      .then(({ ok, status, body }): Promise<RefreshCheckResult> | RefreshCheckResult => {
        if (generation !== requestGeneration.current) return "unchanged";
        if (!ok || !body.profile) {
          if (body.code === "mode_profile_unavailable") {
            setModeUnavailable(true);
            setError("");
            return "unchanged";
          }
          throw new Error(status === 429 ? t("player.rateLimited") : t("seasonal.profileUnavailable"));
        }
        if (
          body.identity?.aid !== aid ||
          body.identity?.mode !== "seasonal" ||
          body.identity?.cycleId !== cycleId
        ) {
          throw new Error(t("seasonal.profileUnavailable"));
        }
        const nextProfile = body.profile;
        const changed = !previousProfile || previousProfile.profileUpdatedAt !== nextProfile.profileUpdatedAt || JSON.stringify(previousProfile) !== JSON.stringify(nextProfile);
        const nickname = nextProfile.nickname.trim();
        if (nickname) upsertRecentPlayer({ aid: String(aid), nickname, mode: "pvp-season", cycle: cycleId });
        setProfile(nextProfile);
        setDisplayNickname(nextProfile.nickname);
        setAchievements(achievementsFromViewModel(body.viewModel) ?? achievementsFor(nextProfile));
        setSkillItems(skillsFromViewModel(body.viewModel));
        setMasteryItems(masteryFromViewModel(body.viewModel));
        const nextRisk = body.viewModel?.risk ?? body.risk ?? null;
        setServerRisk(nextRisk);
        // Retire the mount poll only now that the refresh actually answered.
        // Bumping before the request would kill a poll that is still able to fill
        // the risk section, because a failed refresh never reaches this block.
        const pollGeneration = ++riskPollGeneration.current;
        // A manual refresh can return before the risk row is recomputed. Poll the
        // risk-only endpoint so the section does not stay blank until reload.
        if (nextRisk == null) {
          void pollSeasonalRisk({
            aid,
            cycleId,
            isCurrent: () => generation === requestGeneration.current && riskPollGeneration.current === pollGeneration,
            onRisk: setServerRisk,
          });
        }
        setModeUnavailable(false);
        setError("");
        setProgressionRefreshRevision((current) => current + 1);
        return changed ? "updated" : "unchanged";
      })
      .catch((error: unknown) => {
        const failure = error instanceof PlayerProfileResponseError ? new Error(t("seasonal.profileUnavailable")) : error;
        const message = failure instanceof Error ? failure.message : "";
        if (generation === requestGeneration.current) {
          setError(message === t("player.rateLimited") || message === t("player.refreshStatus.error")
            ? message
            : t("seasonal.profileUnavailable"));
        }
        throw failure;
      })
      .finally(() => {
        if (refreshPromise.current === request) refreshPromise.current = null;
      });
    refreshPromise.current = request;
    return request;
  }, [aid, cycleId, profile, t]);

  if (loading || seasons.length === 0) return <ProfileShellLoading mode="seasonal" aid={aid} title={displayNickname} />;

  const unknownValue = t("common.unknown");
  const overviewLabels = [t("player.hoursPlayed"), t("player.pmcKd"), t("seasonal.pmcSurvival"), t("player.pmcRaids")];
  const seasonPicker = <ProfileSeasonPicker seasons={seasons} cycleId={cycleId} />;

  if (modeUnavailable || !profile) {
    return (
      <ProfileShell
        aid={aid}
        mode="seasonal"
        cycleId={cycleId}
        archived={archived}
        kicker={t("seasonal.profileKicker", { cycle: cycleId, aid })}
        title={displayNickname}
        leaderboardRevision={`${cycleId}:${progressionRefreshRevision}`}
        seasonPicker={seasonPicker}
        actions={<SeasonalProfileActions aid={aid} cycleId={cycleId} nickname={displayNickname} missing={modeUnavailable} onCheck={archived ? undefined : refreshProfile} />}
        overviewCards={overviewLabels.map((label) => ({ label, value: unknownValue }))}
        progression={undefined}
        risk={undefined}
        comparison={undefined}
        statistics={undefined}
        statusNotice={<ProfileErrorNotice>{error || t(modeUnavailable ? "seasonal.profileSeasonEmpty" : "seasonal.profileUnavailable")}</ProfileErrorNotice>}
      />
    );
  }

  const stats = seasonalStatsFor(profile, levelBands);
  const comparisonStats = {
    killedPmcPerRaid: killedPmcPerRaid({ ...profile.counters, pvpStatsVersion: profile.pvpStatsVersion }),
    hoursPlayed: profile.lifetimePvpHours,
    pmcRaids: profile.counters.pmcRaids,
    kdRatio: stats.kdRatio,
    pmcKdRatio: stats.pmcKdRatio,
    killsPerRaid: stats.killsPerRaid,
    pmcSurvivalRate: stats.pmcSurvivalRate,
    longestWinStreak: stats.longestWinStreak,
    level: stats.level,
  };
  const statistics = (
    <div><h2 className="section-heading mb-7">{t("profile.section.statistics")}</h2><div className="profile-statistics">
      <section>
        <div className="mb-3 flex items-baseline justify-between gap-4">
          <h2 className="section-heading">{t("player.raidStats")}</h2>
        </div>
        <div className="data-ledger">
          <StatCard label={t("player.totalRaids")} value={stats.totalRaids ?? unknownValue} />
          <StatCard label={t("player.pmcRaids")} value={profile.counters.pmcRaids} />
          <StatCard label={t("player.scavRaids")} value={profile.counters.scavRaids} />
          <StatCard label={t("player.pmcKills")} value={profile.counters.killedPmc} />
          <StatCard label={t("player.deaths")} value={stats.deaths ?? unknownValue} />
          <StatCard label={t("seasonal.metric.pvpKd")} value={displayNumber(stats.pmcKdRatio, 2, unknownValue)} />
          <StatCard label={t("seasonal.metric.survival")} value={displayNumber(stats.pmcSurvivalRate, 1, unknownValue)} suffix={stats.pmcSurvivalRate == null ? undefined : "%"} />
        </div>
      </section>
      <section>
        <h2 className="section-heading mb-3">{t("profile.character")}</h2>
        <div className="detail-grid detail-grid--compact">
          <StatCard label={t("player.level")} value={stats.level ?? unknownValue} />
          <StatCard label={t("player.prestige")} value={stats.prestige ?? unknownValue} />
          <StatCard label={t("player.achievements")} value={stats.achievementsCount ?? unknownValue} />
          <StatCard label={t("player.experience")} value={profile.counters.experience.toLocaleString()} />
        </div>
      </section>
    </div></div>
  );

  return (
    <ProfileShell
      aid={aid}
      mode="seasonal"
      cycleId={cycleId}
      archived={archived}
      kicker={`#${aid}`}
      title={profile.nickname}
      prestige={stats.prestige}
      leaderboardRevision={`${cycleId}:${profile.profileUpdatedAt}:${progressionRefreshRevision}`}
      seasonPicker={seasonPicker}
      meta={
        <div className="profile-header__meta">
          <span>{t("player.sideLabel", { side: profile.side ?? unknownValue })}</span>
          {stats.level != null && <span>{t("profile.levelValue", { n: stats.level })}</span>}
        </div>
      }
      actions={<ProfilePrimaryActions aid={aid} mode="seasonal" cycleId={cycleId} nickname={profile.nickname} hideReport={archived} />}
      activity={<ProfileActivity aid={aid} mode="seasonal" updatedAt={profile.profileUpdatedAt} lastPlayedAt={profile.lastAccessAt} onCheck={archived ? undefined : refreshProfile} />}
      statusNotice={error && <ProfileErrorNotice>{error}</ProfileErrorNotice>}
      overviewCards={[
        { label: t("player.pmcKd"), value: displayNumber(stats.pmcKdRatio, 2, unknownValue) },
        { label: t("seasonal.pmcSurvival"), value: displayNumber(stats.pmcSurvivalRate, 1, unknownValue), suffix: stats.pmcSurvivalRate == null ? undefined : "%" },
        { label: t("player.pmcRaids"), value: profile.counters.pmcRaids },
        { label: t("metric.hours"), value: displayNumber(profile.lifetimePvpHours, 0, unknownValue) },
      ]}
      progression={<ProgressionPanel
        aid={aid}
        hours={profile.lifetimePvpHours ?? 0}
        pmcRaids={profile.counters.pmcRaids}
        mode="seasonal"
        cycleId={cycleId}
        profileUpdatedAt={profile.profileUpdatedAt}
        refreshRevision={progressionRefreshRevision}
        forceRefresh={forceProgressionRefresh}
        archived={archived}
        onRiskChange={setProgressionRisk}
      />}
      risk={<div className="profile-risk"><h2 className="section-heading">{t("cheater.heading")}</h2><div className="profile-risk__reading"><CheaterScore compact risk={serverRisk ?? progressionRisk} mode="seasonal" cycleId={cycleId} /><p>{t("cheater.disclaimer")}</p></div></div>}
      comparison={<PlayerRadarComparison aid={aid} nickname={profile.nickname} stats={comparisonStats} mode="seasonal" cycleId={cycleId} archived={archived} />}
      statistics={statistics}
      achievements={
        <ProfileAchievements
          items={achievements}
          loading={achievements === null}
          playerHours={profile.lifetimePvpHours ?? 0}
          ownedIds={(achievements ?? []).flatMap((item) => {
            if (typeof item === "string") return [item];
            if (item && typeof item === "object" && typeof (item as { id?: unknown }).id === "string") return [(item as { id: string }).id];
            return [];
          })}
          mode="seasonal"
          cycleId={cycleId}
        />
      }
      mastering={hasVisibleMastery(masteryItems) ? <ProfileMastering items={masteryItems} /> : undefined}
      skills={hasVisibleSkills(skillItems) ? <ProfileSkills skills={skillItems} /> : undefined}
    />
  );
}
