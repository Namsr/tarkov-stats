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

export function ProfileShellLoading({ mode, aid, title, overviewCards }: {
  mode: GameMode;
  aid?: number;
  title?: string;
  overviewCards?: readonly ProfileViewMetric[];
}) {
  const { t } = useI18n();
  const sectionIds = mode === "regular" || mode === "pve" || mode === "seasonal"
    ? SECTION_IDS
    : LEGACY_SECTION_IDS;
  return (
    <main className="page-frame profile-page" data-profile-shell-mode={mode}>
      <div className="mb-8 h-5 w-20 skeleton rounded" />
      <ProfileSectionNav
        label={t("profile.sectionNav")}
        items={sectionIds.map((id) => ({ id, label: t("profile.section." + id) }))}
      />
      <section id="overview" tabIndex={-1} className="profile-header surface profile-anchor-section">
        <div className="profile-header__top">
          <div className="profile-header__person">
            <div className="profile-portrait skeleton" aria-hidden="true" />
            <div className="profile-header__identity">
              <div className="page-kicker">{aid == null ? <span className="inline-block h-4 w-24 skeleton rounded" /> : `#${aid}`}</div>
              {title ? <h1 className="page-title break-words">{title}</h1> : <div className="mt-3 h-10 w-56 max-w-full skeleton rounded" />}
            </div>
          </div>
          <div className="profile-header__controls">
            <div className="profile-header__actions">
              <div className="h-12 w-full max-w-[520px] skeleton rounded" />
            </div>
            <div className="profile-header__mode">
              {aid == null ? (
                <div className="h-10 w-full max-w-[220px] skeleton rounded" aria-hidden="true" />
              ) : (
                <ProfileModeSwitch current={mode} page="player" aid={aid} />
              )}
            </div>
          </div>
        </div>
        {overviewCards ? <ProfileMetrics items={overviewCards} /> : <div className="detail-grid mt-7">
          {Array.from({ length: 4 }).map((_, index) => (
            <div key={index} className="metric-card h-24 skeleton rounded-lg" />
          ))}
        </div>}
      </section>
      <div className="mt-5 space-y-5">
        <ProfileShellLoadingSection id="progression" height="min-h-[320px]" />
        <ProfileShellLoadingSection id="risk" height="min-h-[280px]" />
        <ProfileShellLoadingSection id="comparison" height="min-h-[560px]" />
        <ProfileShellLoadingSection id="statistics" height="min-h-[360px]" />
        {(mode === "regular" || mode === "pve" || mode === "seasonal") && (
          <ProfileShellLoadingSection id="achievements" height="min-h-[360px]" />
        )}
        {(mode === "regular" || mode === "pve" || mode === "seasonal") && (
          <ProfileShellLoadingSection id="mastering" height="min-h-[240px]" />
        )}
        <ProfileShellLoadingSection id="skills" height="min-h-[240px]" />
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
