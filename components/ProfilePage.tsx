"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useI18n } from "@/lib/i18n/context";
import { useFavorites } from "@/lib/favorites/context";
import FavoritesList from "@/components/FavoritesList";
import FavoritesCompare from "@/components/FavoritesCompare";
import StatCard from "@/components/StatCard";
import ArenaAccountCard from "@/components/ArenaAccountCard";
import { isReload } from "@/lib/is-reload";
import type { ParsedPlayerStats } from "@/types/tarkov";
import { isArenaProfile, parsedStats, toArenaProfile, type ArenaCardStats } from "@/components/arena-ui";
import type { ArenaProfile } from "@/types/arena";
import { favoriteHref, favoriteKey } from "@/lib/favorites/identity";

import type { SeasonalFavorite } from "@/lib/favorites/seasonal";
import type { FavoriteTarget } from "@/lib/favorites/identity";
import { profileNumber } from "@/lib/regular-profile-overview";

interface FavStatsResponse {
  favorites: {
    mode: "regular" | "pve" | "arena" | "seasonal";
    cycleId: string;
    aid: number;
    stats: ParsedPlayerStats | null;
    seasonal?: SeasonalFavorite;
    arena?: ArenaProfile | null;
  }[];
}

export default function ProfilePage() {
  const { t, lang } = useI18n();
  const { enabled, loading, favorites, authStatus, refresh } = useFavorites();
  const [statsByFavorite, setStatsByFavorite] = useState<Map<string, ArenaCardStats>>(new Map());
  const [seasonalByFavorite, setSeasonalByFavorite] = useState(new Map<string, SeasonalFavorite>());
  const [statsLoading, setStatsLoading] = useState(true);
  const [statsError, setStatsError] = useState("");
  const [isAdmin, setIsAdmin] = useState(false);
  const [accountId, setAccountId] = useState("");

  useEffect(() => {
    if (!enabled) return;
    fetch("/api/auth/me", { cache: "no-store" })
      .then((response) => response.json() as Promise<{ isAdmin?: boolean; user?: { sub?: string } | null }>)
      .then((data) => { setIsAdmin(data.isAdmin === true); setAccountId(data.user?.sub ?? ""); })
      .catch(() => { setIsAdmin(false); });
  }, [enabled]);

  // force=true (страница открыта через перезагрузку) обходит 5-мин кэш upstream,
  // чтобы подтянуть то, что игрок только что обновил на tarkov.dev.
  const loadStats = useCallback(async (force = false, target?: FavoriteTarget) => {
    setStatsError("");
    try {
      const key = target && favoriteKey(target);
      const query = force ? "?refresh=1" + (key ? "&target=" + encodeURIComponent(key) : "") : "";
      const res = await fetch(`/api/favorites/stats${query}`);
      if (!res.ok) throw new Error();
      const data = (await res.json()) as FavStatsResponse;
      const map = new Map<string, ArenaCardStats>();
      const seasonal = new Map<string, SeasonalFavorite>();
      for (const favorite of data.favorites) {
        if (favorite.seasonal) seasonal.set(favoriteKey(favorite), favorite.seasonal);
        const raw = favorite.mode === "arena" ? favorite.arena ?? favorite.stats : favorite.stats;
        map.set(favoriteKey(favorite), raw);
      }
      if (key) {
        // A single refresh may finish after a newer response for another row.
        const season = seasonal.get(key);
        const stats = map.get(key);
        if (season) setSeasonalByFavorite(previous => new Map(previous).set(key, season));
        else if (stats) setStatsByFavorite(previous => new Map(previous).set(key, stats));
        return season?.profileUpdatedAt ?? stats?.profileUpdatedAt;
      }
      setStatsByFavorite(map);
      setSeasonalByFavorite(seasonal);
    } catch {
      setStatsError(t("profile.loadError"));
      if (target) throw new Error(t("profile.loadError"));
    } finally {
      setStatsLoading(false);
    }
  }, [t]);

  // Pull stats once the session resolves. Only the signed-in + has-pins case
  // needs an upstream round-trip; otherwise nothing renders the stats anyway.
  useEffect(() => {
    // Fetch-on-condition once the session resolves. On a full page reload (F5) we
    // force-bypass the cache so favorites reflect a just-refreshed tarkov.dev cache.
    if (enabled && favorites.length > 0) loadStats(isReload());
    // Intentionally keyed on `enabled` only — otherwise re-fetching is via reload.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enabled]);

  // Session still resolving.
  if (loading) {
    return (
      <main className="page-frame max-w-3xl">
        <div className="h-8 w-40 skeleton rounded mb-6" />
        <div className="space-y-2">
          {Array.from({ length: 4 }).map((_, i) => (
            <div key={i} className="h-20 skeleton rounded-xl" />
          ))}
        </div>
      </main>
    );
  }

  // A failed favorites read is not proof that the existing session is signed out.
  if (authStatus === "error") {
    return <main className="page-frame max-w-3xl"><h1>{t("profile.title")}</h1>
      <p role="alert">{t("profile.loadError")}</p>
      <button type="button" className="tactical-button" onClick={() => void refresh()}>{t("leaderboard.retry")}</button>
    </main>;
  }

  // Signed out.
  if (!enabled) {
    return (
      <main className="home-hero">
        <div className="home-command text-center">
        <p className="page-kicker">{t("nav.profile")}</p>
        <h1 className="home-command__title text-[clamp(2.7rem,10vw,5.4rem)]">{t("profile.title")}</h1>
        <p className="home-command__description">{t("profile.signInPrompt")}</p>
        <a
          href="/api/auth/google"
          className="tactical-button mt-7"
        >
          {t("auth.signIn")}
        </a>
        <Link href="/" className="block mt-5 text-sm text-[var(--muted)] hover:text-[var(--foreground)]">
          {t("common.back")}
        </Link>
        </div>
      </main>
    );
  }

  const main = favorites.find((f) => f.isMain);
  const mainStats = main ? statsByFavorite.get(favoriteKey(main)) ?? null : null;
  const normalizedMainArena = main?.mode === "arena" && isArenaProfile(mainStats) ? mainStats : null;
  const legacyMainArena = main?.mode === "arena" && !normalizedMainArena ? toArenaProfile(mainStats, main.aid) : null;
  const mainArena = normalizedMainArena ?? legacyMainArena;
  const mainLegacy = main?.mode === "arena" ? null : (main && seasonalByFavorite.get(favoriteKey(main))) ?? parsedStats(mainStats);
  const number = (value: number | null, digits = 0) => profileNumber(value, lang, digits, t("common.notAvailable"));

  return (
    <main className="page-frame max-w-5xl space-y-10">
      <div className="flex flex-wrap items-end justify-between gap-5">
        <div>
        <Link
          href="/"
          className="text-sm text-[var(--muted)] hover:text-[var(--foreground)] transition-colors mb-7 inline-block"
        >
          {t("common.back")}
        </Link>
        <p className="page-kicker">{t("nav.profile")}</p>
        <div className="flex flex-wrap items-baseline gap-x-4 gap-y-2">
          <h1 className="page-title">{t("profile.title")}</h1>
          {accountId && <code className="axis-profile-access" aria-label={t("profile.accountId")}>{accountId}</code>}
        </div>
        </div>
        {isAdmin && <Link href="/admin" className="tactical-button">{t("profile.admin")}</Link>}
      </div>

      {statsError && <p className="text-[var(--danger)] text-sm">{statsError}</p>}

      {favorites.length === 0 ? (
        <div className="surface text-center py-14 px-5">
          <p className="text-[var(--muted-strong)]">{t("profile.empty")}</p>
          <p className="text-sm text-[var(--muted)] mt-2">{t("profile.emptyHint")}</p>
          <Link href="/" className="inline-block mt-6 text-[var(--accent)] hover:underline underline-offset-4">
            {t("common.back")}
          </Link>
        </div>
      ) : (
        <>
          {main && (
            <section className="surface p-5 sm:p-6 space-y-5">
              <div className="flex items-center justify-between">
                <h2 className="section-heading text-base">
                  {t("profile.mainHeading")}
                </h2>
                <Link
                  href={favoriteHref(main)}
                  className="ghost-button !min-h-9 !px-3 !py-2 text-xs text-[var(--accent)]"
                >
                  {t("profile.open")}
                </Link>
              </div>
              <div className="font-[var(--heading-font)] text-3xl font-extrabold tracking-wide text-[var(--foreground)]">
                {mainArena?.nickname || mainLegacy?.nickname || main.nickname || `#${main.aid}`}
              </div>
              {mainArena ? (
                <ArenaAccountCard profile={mainArena} />
              ) : mainLegacy ? (
                <div className="detail-grid detail-grid--compact">
                  <StatCard label={t("player.hoursPlayed")} value={number(mainLegacy.hoursPlayed)} />
                  <StatCard label={t("player.level")} value={number(mainLegacy.level)} />
                  <StatCard label={t("player.survivalRate")} value={number(mainLegacy.survivalRate, 1)} suffix={mainLegacy.survivalRate == null ? undefined : "%"} />
                  <StatCard label={t("player.kdAll")} value={number(mainLegacy.kdRatio, 2)} />
                  <StatCard label={t("player.killsPerRaid")} value={number(mainLegacy.killsPerRaid, 2)} />
                  <StatCard label={t("player.totalKills")} value={number(mainLegacy.totalKills)} />
                </div>
              ) : (
                <p className="text-sm text-[var(--muted)]">
                  {statsLoading ? t("common.loading") : t("profile.statsUnavailable")}
                </p>
              )}
            </section>
          )}

          <FavoritesList seasonalByFavorite={seasonalByFavorite} onRefresh={loadStats} statsByFavorite={statsByFavorite} statsLoading={statsLoading} />

          <section className="data-panel p-5 sm:p-6 space-y-4">
            <div>
              <h2 className="section-heading text-base">
                {t("profile.compareHeading")}
              </h2>
              <p className="text-sm text-[var(--muted)] mt-2">{t("profile.compareHint")}</p>
            </div>
            <FavoritesCompare seasonalByFavorite={seasonalByFavorite} favorites={favorites} statsByFavorite={statsByFavorite} />
          </section>
        </>
      )}
    </main>
  );
}
