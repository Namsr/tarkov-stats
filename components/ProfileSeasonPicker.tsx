"use client";

import Link from "next/link";
import { usePathname, useSearchParams } from "next/navigation";
import { useRef } from "react";
import { useI18n } from "@/lib/i18n/context";
import type { SeasonPresentation } from "@/lib/seasonal/presentation";

export default function ProfileSeasonPicker({ seasons, cycleId }: {
  seasons: SeasonPresentation[];
  cycleId: string;
}) {
  const { lang, t } = useI18n();
  const pathname = usePathname();
  const query = useSearchParams();
  const disclosure = useRef<HTMLDetailsElement>(null);
  const trigger = useRef<HTMLElement>(null);
  const selected = seasons.find((season) => season.cycleId === cycleId);
  if (!selected) return null;

  const date = new Intl.DateTimeFormat(lang, { dateStyle: "medium", timeZone: "Europe/Moscow" });
  const month = new Intl.DateTimeFormat(lang, { month: "long", year: "numeric", timeZone: "Europe/Moscow" });
  const title = (season: SeasonPresentation) =>
    (lang === "ru" ? season.nameRu ?? season.name : season.name ?? season.nameRu)
    ?? t("seasonal.profileSeasonName", { month: month.format(season.startsAt) });
  const dates = ({ startsAt, endsAt }: SeasonPresentation) => endsAt !== null
    ? date.formatRange(startsAt, endsAt)
    : t("seasonal.profileSeasonSince", { date: date.format(startsAt) });
  const close = () => { if (disclosure.current) disclosure.current.open = false; };

  return <details className="profile-season-picker" ref={disclosure} data-theme={selected.theme}
    onBlur={(event) => {
      if (!event.currentTarget.contains(event.relatedTarget)) close();
    }}
    onKeyDown={(event) => {
      if (event.key === "Escape" && event.currentTarget.open) {
        event.preventDefault();
        close();
        trigger.current?.focus();
      }
    }}>
    <summary ref={trigger} aria-label={t("seasonal.profileSeasonChoose", { name: title(selected), dates: dates(selected) })}>
      <span className="profile-season-picker__text">
        <strong>{title(selected)}</strong>
        <span>{dates(selected)}</span>
      </span>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m4 6 4 4 4-4" /></svg>
    </summary>
    <ul className="profile-season-picker__list">
      {seasons.map((season) => {
        const params = new URLSearchParams(query.toString());
        params.set("cycle", season.cycleId);
        const active = season.cycleId === cycleId;
        return <li key={season.cycleId} data-theme={season.theme}>
          <Link href={`${pathname}?${params}`} scroll={false} prefetch={false}
            aria-current={active ? "true" : undefined} onNavigate={close}>
            <span className="profile-season-picker__text">
              <strong>{title(season)}</strong>
              <span>{dates(season)}</span>
            </span>
            {active && <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m3.5 8 3 3 6-6" /></svg>}
          </Link>
        </li>;
      })}
    </ul>
  </details>;
}
