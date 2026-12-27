"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import ProfileModeSwitch from "@/components/ProfileModeSwitch";
import NicknameHistory from "@/components/NicknameHistory";
import RefreshButton, { type RefreshCheckResult } from "@/components/RefreshButton";
import { useI18n } from "@/lib/i18n/context";
import type { GameMode } from "@/types/seasonal";
import "@/components/profile.css";

interface Props {
  aid: number;
  mode: GameMode;
  cycleId?: string;
  nickname?: string;
  missing: boolean;
  noRaids?: boolean;
  error: string;
  retryAt: number;
  archived?: boolean;
  onCheck: () => Promise<RefreshCheckResult>;
}

export default function ProfileEmpty({ archived, aid, mode, cycleId, nickname, missing, noRaids, error, retryAt, onCheck }: Props) {
  const { t } = useI18n();
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    const update = () => {
      const remaining = Math.max(0, Math.ceil((retryAt - Date.now()) / 1000));
      setSeconds(remaining);
      if (remaining > 0) timer = setTimeout(update, 1000);
    };
    let timer: ReturnType<typeof setTimeout>;
    update();
    return () => clearTimeout(timer);
  }, [retryAt]);
  const unavailable = missing && !error;
  const modeName = mode === "regular" ? "PvP" : mode === "seasonal" ? "PvPS" : t("fav.mode." + mode);
  const title = unavailable
    ? noRaids ? t("player.noRaids") : mode === "arena" ? t("player.emptyArena") : t("player.emptyTitle", { mode: modeName })
    : t("player.loadError");

  return (
    <main className="page-frame profile-page profile-summary profile-empty" data-profile-shell-mode={mode} data-profile-cycle={cycleId ?? "persistent"}>
      <div className="profile-summary__toolbar"><Link href="/" className="profile-back">{t("common.back")}</Link></div>
      <header id="overview" className="profile-header profile-anchor-section" tabIndex={-1}>
        <div className="profile-header__top">
          <div className="profile-header__person">
            <span className="profile-portrait" aria-hidden="true">{nickname?.slice(0, 2).toUpperCase() ?? "—"}</span>
            <div className="profile-header__identity">
              <div className="profile-header__title-row"><div className="profile-header__name"><h1 className="page-title break-words">{nickname || t("player.emptyProfile")}</h1><NicknameHistory key={`${mode}:${cycleId}:${aid}`} aid={aid} mode={mode} cycleId={cycleId} nickname={nickname} /></div></div>
              <div className="profile-header__meta"><span>#{aid}</span></div>
            </div>
          </div>
          <div className="profile-header__controls" aria-hidden="true" />
        </div>
        <div className="profile-header__bar"><div className="profile-header__mode"><ProfileModeSwitch current={mode} page="player" aid={aid} seasonalCycleId={cycleId} /></div><div className="profile-header__activity" /></div>
      </header>
      <section className="profile-empty__panel" aria-labelledby="profile-empty-title">
        <span className="profile-empty__icon" data-error={!unavailable}>
          <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d={unavailable ? "M4 5h16l2 10v4H2v-4L4 5ZM2 14h6l1.5 2h5l1.5-2h6" : "M12 8v5m0 3v.1M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0"} />
          </svg>
        </span>
        <div role={unavailable ? "status" : "alert"}>
          <h2 id="profile-empty-title">{title}</h2>
          <p>{archived ? t("seasonal.profileUnavailable") : unavailable ? t(noRaids ? "player.noRaidsHint" : "player.cacheInstructions")
            : error === t("player.rateLimited") ? error : t("player.retryHint")}</p>
        </div>
        {!archived && (mode === "seasonal" || !(unavailable && noRaids)) && (
          seconds > 0 ? <div className="profile-action">
            <button type="button" className="ghost-button profile-refresh-button profile-action__button" disabled>
              {t("player.retryCountdown", { n: seconds })}
            </button>
          </div> : mode === "seasonal" ? (
            <RefreshButton key={`${cycleId}:${aid}`} aid={aid} mode={mode} missing onCheck={onCheck} />
          ) : <RefreshButton key={unavailable ? "cache" : "retry"} aid={aid} mode={mode}
            direct={!unavailable} retry={!unavailable} missing={unavailable} onCheck={onCheck} />
        )}
        {!archived && unavailable && !noRaids && <small>{t("player.cacheReturn")}</small>}
      </section>
    </main>
  );
}
