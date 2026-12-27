"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { useI18n } from "@/lib/i18n/context";
import { tarkovDevMode, type GameMode } from "@/types/seasonal";
import { isProfileStale, PROFILE_STALE_MS } from "@/lib/profile-refresh-policy";


export type RefreshCheckResult = "updated" | "unchanged";

export default function RefreshButton({
  aid,
  mode = "regular",
  stale = false,
  updatedAt,
  missing = false,
  className = "",
  retry = false,
  direct = false,
  onCheck,
}: {
  aid: number;
  mode?: GameMode;
  stale?: boolean;
  updatedAt?: number | null;
  missing?: boolean;
  className?: string;
  retry?: boolean;
  direct?: boolean;
  onCheck?: () => Promise<RefreshCheckResult>;
}) {
  const { t } = useI18n();
  const [status, setStatus] = useState<"idle" | "waiting" | "checking" | RefreshCheckResult | "error">("idle");
  const [aged, setAged] = useState(() => isProfileStale(updatedAt));
  const awaitingReturn = useRef(false);
  const checking = useRef(false);
  const isStale = updatedAt === undefined ? stale : aged;
  const seasonalCache = mode === "seasonal" && (missing || retry);
  const prominent = isStale || missing || seasonalCache;

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const update = () => {
      clearTimeout(timer);
      setAged(isProfileStale(updatedAt));
      if (updatedAt != null && Number.isFinite(updatedAt) && updatedAt > 0) {
        const remaining = updatedAt + PROFILE_STALE_MS - Date.now();
        if (remaining > 0) timer = setTimeout(update, Math.min(remaining, 2_147_483_647));
      }
    };
    update();
    document.addEventListener("visibilitychange", update);
    return () => { clearTimeout(timer); document.removeEventListener("visibilitychange", update); };
  }, [updatedAt]);

  const check = useCallback(async () => {
    if (!onCheck || checking.current) return;
    checking.current = true;
    setStatus("checking");
    try {
      setStatus(await onCheck());
    } catch {
      setStatus("error");
    } finally {
      checking.current = false;
    }
  }, [onCheck]);

  useEffect(() => {
    // Keyed on page visibility rather than a bare window focus: a ctrl/cmd or
    // middle click opens tarkov.dev in a background tab, so this tab never
    // regains focus and the flag would otherwise survive until the next
    // unrelated focus, firing a blocking refresh the user never asked for.
    const handleVisible = () => {
      if (document.visibilityState !== "visible" || !awaitingReturn.current) return;
      awaitingReturn.current = false;
      void check();
    };
    document.addEventListener("visibilitychange", handleVisible);
    return () => document.removeEventListener("visibilitychange", handleVisible);
  }, [check]);

  const statusKey = status === "idle" ? null : `player.refreshStatus.${status}`;

  const buttonClassName = `ghost-button profile-refresh-button ${prominent ? "is-stale" : ""} profile-action__button !text-sm !normal-case !tracking-normal ${className}`;
  const label = seasonalCache ? t("player.openTarkovDev")
    : t(retry ? "leaderboard.retry" : missing ? "player.refreshCache" : "player.refresh");

  return (
    <div className="profile-action">
      {direct && !seasonalCache ? (
        <button
          type="button"
          title={t("player.refreshDirectHint")}
          onClick={() => void check()}
          disabled={!onCheck || status === "checking"}
          aria-busy={status === "checking" || undefined}
          className={buttonClassName}
        >
          {label}
          {retry && <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round"><path d="M3 11a9 9 0 1 1 2.5 7M3 5v6h6" /></svg>}
        </button>
      ) : (
        <a
          href={`https://tarkov.dev/players/${tarkovDevMode(mode)}/${aid}`}
          target="_blank"
          rel="noopener noreferrer"
          title={t(missing ? "player.refreshMissingHint" : isStale ? "player.refreshStaleHint" : "player.refreshHint")}
          onClick={(event) => {
            if (!onCheck) return;
            if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            awaitingReturn.current = true;
            setStatus("waiting");
          }}
          className={buttonClassName}
        >
          {!missing && mode !== "arena" && <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M3 4v6h6M3 10a9 9 0 1 1 1 7" /></svg>}
          {label}
          {missing && <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round"><path d="M14 4h6v6M20 4L10 14M10 5H5a1 1 0 0 0-1 1v13a1 1 0 0 0 1 1h13a1 1 0 0 0 1-1v-5" /></svg>}
        </a>
      )}
      {onCheck && statusKey && (
        <p
          className={`text-xs leading-snug ${status === "error" ? "text-[var(--danger)]" : "text-[var(--muted)]"}`}
          role={status === "error" ? "alert" : "status"}
          aria-live="polite"
        >
          {t(statusKey)}
        </p>
      )}
      {onCheck && (status !== "idle" || seasonalCache) && (!retry || seasonalCache) && (
        <button
          type="button"
          onClick={() => void check()}
          disabled={status === "checking"}
          className="min-h-11 text-xs text-[var(--accent)] underline-offset-2 hover:underline disabled:cursor-wait disabled:opacity-60"
        >
          {t("player.refreshCheckAgain")}
        </button>
      )}
    </div>
  );
}
