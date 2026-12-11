"use client";

import Image from "next/image";
import Link from "next/link";
import type { CSSProperties } from "react";
import { useLayoutEffect, useRef } from "react";
import { useI18n } from "@/lib/i18n/context";
import type { LeaderboardMeta, LeaderboardRow, LeaderboardSort } from "@/types/leaderboard";
import { LeaderboardPreviewLink } from "@/components/LeaderboardPreview";

// The two UI locales and three precisions reuse six formatters across all rows.
const numberFormats = new Map<string, Intl.NumberFormat>();
function formatNumber(value: number | null, locale: string, digits = 0): string {
  if (value == null) return "—";
  const key = `${locale}:${digits}`;
  let formatter = numberFormats.get(key);
  if (!formatter) {
    formatter = new Intl.NumberFormat(locale, { maximumFractionDigits: digits, minimumFractionDigits: digits });
    numberFormats.set(key, formatter);
  }
  return formatter.format(value);
}

function scoreValue(row: LeaderboardRow, meta: LeaderboardMeta, locale: string): string {
  const score = row.stats.performanceScore === undefined
    ? meta.primaryMetric === "performance" ? row.score : null
    : row.stats.performanceScore;
  return formatNumber(score, locale, 2);
}

function displayRank(row: LeaderboardRow, sort: LeaderboardSort): string {
  if (row.status === "insufficient_sample" && row.groupStart != null) return `#${row.groupStart}+`;
  const rank = sort === "primary" ? row.primaryRank : row.position;
  if (rank != null) return `#${rank}`;
  return "—";
}

function RankCell({ row, sort, href }: { row: LeaderboardRow; sort: LeaderboardSort; href: string }) {
  const rank = displayRank(row, sort);
  return rank === "—" ? rank : <Link href={href} prefetch={false}>{rank}</Link>;
}

export function prestigeIconUrl(level: number): string {
  if (!Number.isSafeInteger(level) || level <= 0) return "";
  return `https://assets.tarkov.dev/prestige-${level}-icon.webp`;
}

function prestigeLevelOf(row: LeaderboardRow): number | null {
  const prestige = row.stats.prestige;
  return typeof prestige === "number" && Number.isSafeInteger(prestige) && prestige > 0 ? prestige : null;
}

function PrestigeBadge({ level, label }: { level: number; label: string }) {
  return (
    <Image
      key={level}
      className="leaderboard-prestige"
      src={prestigeIconUrl(level)}
      alt={label}
      title={label}
      width={18}
      height={18}
      loading="lazy"
      unoptimized
      referrerPolicy="no-referrer"
      onError={(event) => {
        event.currentTarget.style.display = "none";
      }}
      onLoad={(event) => {
        event.currentTarget.style.display = "";
      }}
    />
  );
}

// FLIP: rows glide to their new positions on resort instead of swapping instantly.
// Positions come from getBoundingClientRect, which stays reliable for table rows
// under table-layout:fixed with a sticky thead (unlike offsetTop). Runs only when
// the row order changes; unchanged rows are no-ops. The previous FLIP animation
// on an element is cancelled before a new one starts so rapid resorts never stack.
// Skipped entirely under prefers-reduced-motion.
const flipActive = new WeakMap<Element, Animation>();
function flipRows(container: HTMLElement | null, prev: Map<number, number>): Map<number, number> {
  const current = new Map<number, number>();
  if (!container) return current;
  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const elements = Array.from(container.querySelectorAll<HTMLElement>("[data-aid]"));
  // Finish writes before reading geometry, then start all animations after the
  // reads. Alternating reads and animation writes forced layout for every row.
  elements.forEach((el) => flipActive.get(el)?.cancel());
  if (container.getClientRects().length === 0) return current;
  const containerTop = container.getBoundingClientRect().top;
  const positions = elements.flatMap((el) => el.getClientRects().length === 0 ? [] : [{
    el, top: el.getBoundingClientRect().top - containerTop,
  }]);
  positions.forEach(({ el, top }) => {
    const aid = Number(el.dataset.aid);
    current.set(aid, top);
    if (reduceMotion) return;
    const from = prev.get(aid);
    if (from == null || from === top) return;
    const anim = el.animate(
      [{ transform: `translateY(${from - top}px)` }, { transform: "translateY(0)" }],
      { duration: 340, easing: "cubic-bezier(.22,1,.36,1)" },
    );
    flipActive.set(el, anim);
    anim.onfinish = () => {
      if (flipActive.get(el) === anim) flipActive.delete(el);
    };
  });
  return current;
}

export default function LeaderboardTable({
  id,
  title,
  rows,
  meta,
  direction = "desc",
}: {
  id: string;
  title: string;
  rows: LeaderboardRow[];
  meta: LeaderboardMeta;
  direction?: "asc" | "desc";
}) {
  const { lang, t } = useI18n();
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const tbodyRef = useRef<HTMLTableSectionElement>(null);
  const cardsRef = useRef<HTMLOListElement>(null);
  const flipPrev = useRef({ tbody: new Map<number, number>(), cards: new Map<number, number>() });
  useLayoutEffect(() => {
    flipPrev.current.tbody = flipRows(tbodyRef.current, flipPrev.current.tbody);
    flipPrev.current.cards = flipRows(cardsRef.current, flipPrev.current.cards);
    const elements = [tbodyRef.current, cardsRef.current].flatMap((container) =>
      Array.from(container?.querySelectorAll("[data-aid]") ?? []));
    return () => elements.forEach((element) => flipActive.get(element)?.cancel());
  }, [rows]);
  const showBestArp = meta.mode === "arena" && meta.arenaMode === "blastGang";
  const rateLabel = meta.mode === "arena" ? t("leaderboard.column.killsPerMatch") : t("leaderboard.column.killsPerRaid");
  const killsLabel = meta.mode === "arena" ? t("leaderboard.column.arenaKills") : t("leaderboard.column.kills");

  return (
    <section id={id} tabIndex={-1} className="leaderboard-list data-panel">
      <div className="leaderboard-list__heading">
        <h2 className="section-heading">{title}</h2>
        <span>{t("leaderboard.total", { n: meta.rankedCount.toLocaleString(locale) })}</span>
      </div>
      <div className="leaderboard-table-wrap">
        <table className="leaderboard-table">
          <caption className="sr-only">{title}</caption>
          <thead>
            <tr>
              <th scope="col">{t("leaderboard.column.rank")}</th>
              <th scope="col" className="leaderboard-table__player">{t("leaderboard.column.player")}</th>
              {showBestArp && <th scope="col">{t("leaderboard.column.bestArp")}</th>}
              <th scope="col">{t("leaderboard.column.score")}</th>
              <th scope="col">{t("leaderboard.column.kd")}</th>
              <th scope="col">{rateLabel}</th>
              <th scope="col">{killsLabel}</th>
              <th scope="col">{t("leaderboard.column.hours")}</th>
            </tr>
          </thead>
          <tbody ref={tbodyRef}>
            {rows.map((row, index) => {
              const focusParams = new URLSearchParams({ mode: meta.mode, sort: meta.sort, dir: direction, aid: String(row.aid) });
              const profileParams = new URLSearchParams();
              if (meta.mode === "arena" && meta.arenaMode) {
                focusParams.set("arenaMode", meta.arenaMode);
                if (meta.arenaPeriod) focusParams.set("arenaPeriod", meta.arenaPeriod);
                profileParams.set("arenaMode", meta.arenaMode);
              }
              if (meta.mode === "pvp-season" && meta.cycleId) {
                focusParams.set("cycle", meta.cycleId);
                profileParams.set("cycle", meta.cycleId);
              }
              const profileQuery = profileParams.toString();
              const profileHref = `/player/${meta.mode}/${row.aid}${profileQuery ? `?${profileQuery}` : ""}`;
              const prestige = prestigeLevelOf(row);
              const showPrestige = prestige != null && meta.mode !== "arena";
              return (
                <tr
                  key={row.aid}
                  data-aid={row.aid}
                  style={{ "--lb-i": index } as CSSProperties}
                  data-leaderboard-selected={row.selected ? "true" : undefined}
                  aria-current={row.selected ? "true" : undefined}
                  tabIndex={row.selected ? -1 : undefined}
                >
                  <td className="leaderboard-table__number">
                    <RankCell row={row} sort={meta.sort} href={`/leaderboard?${focusParams}`} />
                  </td>
                  <th scope="row">
                    <span className="leaderboard-player">
                      <LeaderboardPreviewLink aid={row.aid} nickname={row.nickname} href={profileHref} className="leaderboard-player__name"
                        snapshot={meta.arenaPeriod === "before-pve" ? row.stats : undefined} />
                      {showPrestige && <PrestigeBadge key={prestige} level={prestige} label={t("player.prestigeLabel", { n: prestige })} />}
                    </span>
                    {row.selected && <span className="sr-only"> {t("leaderboard.selectedPlayer")}</span>}
                  </th>
                  {showBestArp && <td className="leaderboard-table__number">{formatNumber(row.stats.bestArp, locale)}</td>}
                  <td className="leaderboard-table__number">{scoreValue(row, meta, locale)}</td>
                  <td className="leaderboard-table__number">
                    {row.stats.deathless ? formatNumber(row.stats.kills, locale) : formatNumber(row.stats.kd, locale, 2)}
                  </td>
                  <td className="leaderboard-table__number">{formatNumber(row.stats.killsPerMatch, locale, 2)}</td>
                  <td className="leaderboard-table__number">{formatNumber(row.stats.kills, locale)}</td>
                  <td className="leaderboard-table__number">{formatNumber(row.stats.hours, locale, 1)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      <ol ref={cardsRef} className="leaderboard-cards">
        {rows.map((row, index) => {
          const focusParams = new URLSearchParams({ mode: meta.mode, sort: meta.sort, dir: direction, aid: String(row.aid) });
          const profileParams = new URLSearchParams();
          if (meta.mode === "arena" && meta.arenaMode) {
            focusParams.set("arenaMode", meta.arenaMode);
            if (meta.arenaPeriod) focusParams.set("arenaPeriod", meta.arenaPeriod);
            profileParams.set("arenaMode", meta.arenaMode);
          }
          if (meta.mode === "pvp-season" && meta.cycleId) {
            focusParams.set("cycle", meta.cycleId);
            profileParams.set("cycle", meta.cycleId);
          }
          const profileQuery = profileParams.toString();
          const profileHref = `/player/${meta.mode}/${row.aid}${profileQuery ? `?${profileQuery}` : ""}`;
          const rank = displayRank(row, meta.sort);
          const prestige = prestigeLevelOf(row);
          const showPrestige = prestige != null && meta.mode !== "arena";
          return (
            <li
              key={row.aid}
              data-aid={row.aid}
              style={{ "--lb-i": index } as CSSProperties}
              className="leaderboard-card"
              data-leaderboard-selected={row.selected ? "true" : undefined}
              aria-current={row.selected ? "true" : undefined}
              tabIndex={row.selected ? -1 : undefined}
            >
              <div className="leaderboard-card__top">
                <span className="leaderboard-card__player">
                  <LeaderboardPreviewLink aid={row.aid} nickname={row.nickname} href={profileHref} className="leaderboard-card__name"
                    snapshot={meta.arenaPeriod === "before-pve" ? row.stats : undefined} />
                  {showPrestige && <PrestigeBadge key={prestige} level={prestige} label={t("player.prestigeLabel", { n: prestige })} />}
                </span>
                {row.selected && <span className="sr-only"> {t("leaderboard.selectedPlayer")}</span>}
                <span className="leaderboard-card__rank">
                  {rank === "—" ? rank : <Link href={`/leaderboard?${focusParams}`} prefetch={false}>{rank}</Link>}
                </span>
              </div>
              <dl className="leaderboard-card__grid">
                {showBestArp && (
                  <div>
                    <dt>{t("leaderboard.column.bestArp")}</dt>
                    <dd>{formatNumber(row.stats.bestArp, locale)}</dd>
                  </div>
                )}
                <div>
                  <dt>{t("leaderboard.column.score")}</dt>
                  <dd>{scoreValue(row, meta, locale)}</dd>
                </div>
                <div>
                  <dt>{t("leaderboard.column.kd")}</dt>
                  <dd>{row.stats.deathless ? formatNumber(row.stats.kills, locale) : formatNumber(row.stats.kd, locale, 2)}</dd>
                </div>
                <div>
                  <dt>{rateLabel}</dt>
                  <dd>{formatNumber(row.stats.killsPerMatch, locale, 2)}</dd>
                </div>
                <div>
                  <dt>{killsLabel}</dt>
                  <dd>{formatNumber(row.stats.kills, locale)}</dd>
                </div>
                <div>
                  <dt>{t("leaderboard.column.hours")}</dt>
                  <dd>{row.stats.hours == null ? "—" : t("leaderboard.hoursValue", { v: formatNumber(row.stats.hours, locale, 1) })}</dd>
                </div>
              </dl>
            </li>
          );
        })}
      </ol>
    </section>
  );
}
