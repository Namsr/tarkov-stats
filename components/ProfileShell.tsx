"use client";

import Link from "next/link";
import type { ReactNode } from "react";
import { ProfilePanels } from "./ProfilePanels";
import ProfileHeader from "@/components/ProfileHeader";
import ProfileModeSwitch from "@/components/ProfileModeSwitch";
import ProfileSectionNav from "@/components/ProfileSectionNav";
import { useI18n } from "@/lib/i18n/context";
import type { GameMode } from "@/types/seasonal";
import type { ProfileShellMode, ProfileViewMetric } from "@/types/profile-view";
import "@/components/profile.css";

const SECTION_IDS = ["overview", "progression", "risk", "comparison", "statistics", "achievements", "mastering", "skills"] as const;
const LEGACY_SECTION_IDS = ["overview", "progression", "risk", "comparison", "statistics", "skills"] as const;

export function ProfileErrorNotice({ children }: { children: ReactNode }) {
  return <div className="data-panel mt-5 p-5 text-center text-[var(--danger)]" role="alert">{children}</div>;
}

export function ProfileSlotPlaceholder({ className = "min-h-44" }: { className?: string }) {
  return <div className={`data-panel ${className} skeleton rounded-xl`} aria-hidden="true" />;
}

export function ProfileShellLoading({ mode, aid, title, overviewCards, seasonalCycle }: {
  mode: GameMode;
  aid?: number;
  title?: string;
  overviewCards?: readonly ProfileViewMetric[];
  seasonalCycle?: string;
}) {
  const { t } = useI18n();
  const arena = mode === "arena";
  const sectionIds = arena ? ["arena-overview", "arena-comparison", "statistics", "arena-modes"] : SECTION_IDS.slice(1);
  const sectionLabels = arena ? [t("profile.section.overview"), t("profile.section.statistics"), t("arena.combat.details"), t("arena.byMode")] : sectionIds.map(id => t("profile.section." + id));
  return (
    <main className="page-frame profile-page profile-summary profile-shell-loading" data-profile-shell-mode={mode} aria-busy="true">
      <div className="profile-summary__toolbar">
        <Link href="/" className="profile-back">{t("common.back")}</Link>
        <div className="profile-activity profile-loading-activity" aria-hidden="true">
          <div className="profile-activity__times"><span className="profile-loading-time skeleton" /></div>
          <span className="profile-loading-refresh skeleton" />
        </div>
      </div>
      <section id="overview" tabIndex={-1} className="profile-header surface profile-anchor-section">
        <div className="profile-header__top">
          <div className="profile-header__person">
            <div className="profile-portrait skeleton" aria-hidden="true" />
            <div className="profile-header__identity">
              <div className="profile-header__title-row">
                <h1 className="page-title break-words">{title ?? (aid == null ? t("common.loading") : `#${aid}`)}</h1>
              </div>
              <div className="profile-header__meta"><span>{aid == null ? "—" : `#${aid}`}</span><span className="profile-loading-meta skeleton" aria-hidden="true" /></div>
            </div>
          </div>
          <div className="profile-header__controls">
            <div className="profile-header__actions profile-loading-actions" aria-hidden="true"><span className="skeleton" /></div>
          </div>
        </div>
        <div className="profile-header__bar">
          <div className="profile-header__mode">
            {aid == null ? <div className="h-10 w-full max-w-[220px] skeleton rounded" aria-hidden="true" /> : <ProfileModeSwitch current={mode} page="player" aid={aid} seasonalCycleId={mode === "seasonal" ? seasonalCycle : undefined} />}
          </div>
          <div className="profile-header__activity">{!arena && <span className="profile-loading-time skeleton" aria-hidden="true" />}</div>
        </div>
        {!arena && (overviewCards
          ? <ProfileMetrics items={overviewCards} notes={overviewCards.map(item => <span key={item.label} className="profile-loading-note skeleton" aria-hidden="true" />)} />
          : <div className="profile-metrics" aria-hidden="true">{Array.from({ length: 4 }).map((_, index) => <div key={index} className="profile-metric profile-loading-metric"><span className="skeleton" /><span className="skeleton" /><span className="skeleton" /></div>)}</div>)}
        <ProfileSectionNav label={t("profile.sectionNav")} items={sectionIds.map((id, i) => ({ id, label: sectionLabels[i] }))} />
      </section>
      <div className="profile-content" aria-label={t("common.loading")} role="status">
        {sectionIds.map(id => <ProfileShellLoadingSection key={id} id={id} height={id === "progression" || id === "arena-overview" ? "min-h-[320px]" : "min-h-[280px]"} />)}
      </div>
    </main>
  );
}

function ProfileShellLoadingSection({ id, height }: { id: string; height: string }) {
  return <section id={id} tabIndex={-1} className="profile-anchor-section"><ProfileSlotPlaceholder className={height} /></section>;
}

export default function ProfileShell({
  aid,
  mode,
  cycleId,
  kicker,
  title,
  prestige,
  leaderboardRevision,
  meta,
  actions,
  activity,
  lastPlayed,
  notes,
  overviewCards,
  progression,
  seasonalPerkIds, perkDefinitions, personalOnly,
  risk,
  comparison,
  statistics,
  achievements,
  mastering,
  skills,
  statusNotice,
}: {
  aid: number;
  mode: ProfileShellMode;
  cycleId: string;
  kicker: string;
  title?: string;
  prestige?: number | null;
  leaderboardRevision?: string | number | null;
  meta?: ReactNode;
  actions: ReactNode;
  activity?: ReactNode;
  lastPlayed?: ReactNode;
  notes: readonly ReactNode[];
  overviewCards: readonly ProfileViewMetric[];
  progression: ReactNode;
  seasonalPerkIds?: readonly string[];
  perkDefinitions?: import("@/types/seasonal").SeasonalProfile["seasonalPerkDefinitions"];
  personalOnly?: boolean;
  risk: ReactNode;
  comparison: ReactNode;
  statistics: ReactNode;
  achievements?: ReactNode;
  mastering?: ReactNode;
  skills?: ReactNode;
  statusNotice?: ReactNode;
}) {
  const { t } = useI18n();
  const baseSectionIds = achievements === undefined
    ? LEGACY_SECTION_IDS
    : SECTION_IDS;
  const sectionContent: Record<string, ReactNode> = {
    progression,
    risk,
    comparison,
    statistics,
    achievements,
    mastering,
    skills,
  };
  const sectionIds = baseSectionIds.filter((id) =>
    id === "overview" || hasSectionContent(sectionContent[id]),
  );
  const sectionLinks = sectionIds.map((id) => ({
    id,
    label: t("profile.section." + id),
  }));

  return (
    <main className="page-frame profile-page profile-summary" data-profile-shell-mode={mode} data-profile-cycle={cycleId}>
      <div className="profile-summary__toolbar">
        <Link href="/" className="profile-back">{t("common.back")}</Link>
        {activity}
      </div>

      <ProfileHeader
        summary
        aid={aid}
        mode={mode}
        seasonalCycleId={mode === "seasonal" ? cycleId : undefined}
        kicker={kicker}
        title={title}
        prestige={prestige}
        leaderboardRevision={leaderboardRevision}
        meta={meta}
        actions={actions}
        activity={lastPlayed}
      >
        <ProfileMetrics items={overviewCards} notes={notes} />
        <ProfileSectionNav label={t("profile.sectionNav")} items={sectionLinks.filter((item) => item.id !== "overview")} />
      </ProfileHeader>

      {statusNotice}

      <ProfilePanels perkIds={seasonalPerkIds} cycle={mode === "seasonal" ? cycleId : undefined} definitions={perkDefinitions} personalOnly={personalOnly}>
        <div className="profile-content">
          <ProfileShellSection id="progression">{progression}</ProfileShellSection>
          {(hasSectionContent(risk) || hasSectionContent(comparison)) && (
            <div className="profile-analysis">
              <ProfileShellSection id="risk">{risk}</ProfileShellSection>
              <ProfileShellSection id="comparison">{comparison}</ProfileShellSection>
            </div>
          )}
          <ProfileShellSection id="statistics">{statistics}</ProfileShellSection>
          <ProfileShellSection id="achievements">{achievements}</ProfileShellSection>
          <ProfileShellSection id="mastering">{mastering}</ProfileShellSection>
          <ProfileShellSection id="skills">{skills}</ProfileShellSection>
        </div>
      </ProfilePanels>
    </main>
  );
}

function ProfileMetrics({ items, notes }: { items: readonly ProfileViewMetric[]; notes?: readonly ReactNode[] }) {
  return (
    <div className="profile-metrics">
      {items.map((item, index) => (
        <dl key={item.label} className="profile-metric">
          <dt>{item.label}</dt>
          <dd>{item.value}{item.suffix && <span>{item.suffix}</span>}</dd>
          {notes && <dd className="profile-metric__note">{notes[index]}</dd>}
        </dl>
      ))}
    </div>
  );
}

function hasSectionContent(children: ReactNode): boolean {
  return children !== undefined && children !== null && children !== false;
}

function ProfileShellSection({ id, children }: { id: string; children: ReactNode }) {
  if (!hasSectionContent(children)) return null;
  return (
    <section id={id} tabIndex={-1} className="profile-anchor-section min-h-44">
      {children}
    </section>
  );
}
