"use client";

import Link from "next/link";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import StatCard from "@/components/StatCard";
import AdminAudienceCharts from "@/components/AdminAudienceCharts";
import { DevicePanel, GoogleAuthPanel, VisitorEngagementPanel } from "@/components/AdminTrafficAudience";
import type { AuthSummary, VisitorEngagement } from "@/lib/admin/analytics-db";
import type { AudienceSummary, HealthPhaseSummary, LocalSummary } from "@/lib/admin/analytics-db";
import { useI18n } from "@/lib/i18n/context";
import type { AdminDomain, AdminPeriod } from "@/lib/admin/types";
import { CALENDAR_PERIODS, parseCalendarPeriod, type CalendarPeriod, type CalendarReport } from "@/lib/admin/analytics-calendar";
import type { AccountModeration } from "@/lib/admin/moderation-db";
import { loadAdminReport } from "@/lib/admin/report-client";
import type { AdminReport } from "@/lib/admin/report-worker";
import { appRouteMode, GAME_MODES, type GameMode } from "@/types/seasonal";

import ShowcasePanel from "@/components/AdminShowcase";
import AdminSupport from "@/components/AdminSupport";
import AdminAchievementTempo from "@/components/AdminAchievementTempo";
import AdminAxisLeague from "@/components/AdminAxisLeague";
import type { AxisLeagueResponse } from "@/lib/axis-league";
import type { ShowcaseGroup } from "@/lib/admin/showcase-db";
import type { FundraisingGoal, SupportNotification } from "@/lib/admin/support-db";

type Tab = "overview" | "showcase" | "axis" | "support" | "traffic" | "accounts" | "suspicious" | "health" | "monitoring" | "achievements";
type MetricName = "visits" | "pageviews" | "accountRequests" | "newSuspicious" | "severeRisk" | "errors";
type Metrics = Record<MetricName, number>;
type SeriesPoint = { at: string; domains: Record<string, { pageviews: number; visits: number }> };
type HealthOperationVariant = { source: string | null; cache: string | null; force: boolean | null; requests: number; p50Ms: number | null; p95Ms: number | null; p99Ms: number | null };
type HealthPhase = HealthPhaseSummary;
type HealthSeriesPoint = { at: number; requests: number; problems: number; p50Ms: number | null; p95Ms: number | null; p99Ms: number | null; p999Ms: number | null; maxMs: number | null };
type Health = LocalSummary["health"];
import type { AveragePublicationState as AveragePublication } from "@/lib/average-publication";
import { healthOperationEntry, healthReport, type HealthDiagnostics } from "@/lib/admin/health-report";
import { BROWSER_METRICS, BROWSER_ENDPOINTS } from "@/lib/observability/browser-performance";

type Summary = { generatedAt: number; period: AdminPeriod; domain: AdminDomain; metrics: Metrics; previous: Metrics; series: SeriesPoint[]; own: OwnTraffic | null; previousOwn: OwnTraffic | null; health: Health | null; freshness: { lastEventAt: number | null; lastProfileRequestAt: number | null } | null; auth?: AuthSummary | null; audience?: AudienceSummary | null; storageAvailable: boolean; traffic: { available: boolean; reason?: string; sampled: boolean; from: string; to: string }; averagePublications?: AveragePublication[]; diagnostics?: HealthDiagnostics };
type HealthSignal = { status: "healthy" | "degraded" | "incident"; activeIssueCount: number; firstSeenAt: number | null; lastSeenAt: number | null; storageAvailable?: boolean };
type AuditDataset = { mode: "regular" | "pve" | "arena" | "pvp-season"; dataset: "index" | "updated"; status: "ok" | "unavailable"; upstreamRecordCount: number | null; localRecordCount: number | null; differenceCount: number | null; coveragePercent: number | null; lastCheckedAt: number | null; lastReceivedAt: number | null; lastLocalApplyAt: number | null; latestUpstreamUpdatedAt: number | null; error: string | null };
type DataAudit = { available: boolean; running: boolean; runId: string | null; startedAt: number | null; error: string | null; snapshot: { status: "success" | "partial" | "error"; finishedAt: number; datasets: AuditDataset[] } | null };
type Rank = { key: string; pageviews: number; visits: number };
type OwnRank = { key: string; pageviews: number; visitors: number };
type OwnTraffic = { available: boolean; pageviews: number; visits: number; visitors: number; series: SeriesPoint[]; pages: OwnRank[]; referrers: OwnRank[] };
type Traffic = { engagement: VisitorEngagement | null; auth: AuthSummary | null; audience: AudienceSummary | null; available: boolean; reason?: string; sampled: boolean; pageviews: number; visits: number; series: SeriesPoint[]; domains: Rank[]; pages: Rank[]; referrers: Rank[]; countries: Rank[]; devices: Rank[]; browsers: Rank[] };
type Account = { aid: number; nickname: string | null; modes: string[]; requestCount: number; snapshotCount: number; lastRequestedAt: number; reportedAt?: number; reportedMode?: string; reportedModes?: string[]; outcomes: Record<string, number>; refreshCount: number; sources: string[]; moderation?: AccountModeration; risk?: AccountModeration["risk"]; reportCount?: number; confirmedBan?: boolean; review?: AccountModeration["review"]; canRestoreManualBan?: boolean };
type Accounts = { available: boolean; accounts: Account[]; nextCursor: string | null };
type SystemMetricPoint = { at: number; cpuPercent: number | null; memoryUsedBytes: number; memoryPercent: number; swapUsedBytes: number; swapPercent: number | null; diskUsedBytes: number; diskPercent: number; diskReadBytesPerSecond: number | null; diskWriteBytesPerSecond: number | null; networkRxBytesPerSecond: number | null; networkTxBytesPerSecond: number | null; load1: number; load5: number; load15: number; uptimeSeconds: number };
type SystemMetricSnapshot = SystemMetricPoint & { memoryTotalBytes: number; swapTotalBytes: number; diskTotalBytes: number; diskAvailableBytes: number };
type SystemMetrics = { available: boolean; configured: boolean; reason?: string; latest: SystemMetricSnapshot | null; points: SystemMetricPoint[]; sampleCount?: number; from?: number; to?: number };

const tabs: Tab[] = ["overview", "showcase", "axis", "support", "traffic", "accounts", "suspicious", "achievements", "health", "monitoring"];
const periods: AdminPeriod[] = ["15m", "24h", "7d", "30d", "90d"];
const overviewPeriods = [...CALENDAR_PERIODS, ...periods];
const usesCalendar = (tab: Tab) => tab === "overview" || tab === "traffic";
const domains: AdminDomain[] = ["all", "tarkovstats.ru", "tarkovstats.online"];
const EMPTY_METRICS: Metrics = { visits: 0, pageviews: 0, accountRequests: 0, newSuspicious: 0, severeRisk: 0, errors: 0 };

function isProfileMode(value: string): value is GameMode { return GAME_MODES.includes(value as GameMode); }
function profileHref(aid: number, mode: GameMode): string { return `/player/${appRouteMode(mode)}/${aid}`; }

function finite(value: unknown): number { return typeof value === "number" && Number.isFinite(value) ? value : 0; }
const DEFAULT_NUMBER_FORMAT = new Intl.NumberFormat();
function formatNumber(value: number): string { return DEFAULT_NUMBER_FORMAT.format(value); }
const LOCALE_NUMBER_FORMATS = new Map<string, Intl.NumberFormat>();
function localeNumberFormat(locale: string, options?: Intl.NumberFormatOptions): Intl.NumberFormat {
  const key = `${locale}:${options?.maximumFractionDigits ?? ""}`;
  const cached = LOCALE_NUMBER_FORMATS.get(key);
  if (cached) return cached;
  const created = new Intl.NumberFormat(locale, options);
  LOCALE_NUMBER_FORMATS.set(key, created);
  return created;
}
function metricDiff(current: number, previous: number): number | null { return previous > 0 ? (current - previous) / previous * 100 : null; }
function validTab(value: string | null): Tab { return tabs.includes(value as Tab) ? value as Tab : "overview"; }

async function getJson<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(String(response.status));
  return response.json() as Promise<T>;
}

export default function AdminDashboard() {
  const { t, lang } = useI18n();
  const router = useRouter();
  const pathname = usePathname();
  const searchParams = useSearchParams();
  const [tab, setTab] = useState<Tab>(() => validTab(searchParams.get("tab")));
  const [period, setPeriod] = useState<AdminPeriod>(() => periods.includes(searchParams.get("period") as AdminPeriod) ? searchParams.get("period") as AdminPeriod : "7d");
  const [trafficPeriod, setTrafficPeriod] = useState<CalendarPeriod | AdminPeriod>(() => {
    const current = searchParams.get("period");
    return parseCalendarPeriod(current) ?? (periods.includes(current as AdminPeriod) ? current as AdminPeriod : "this-week");
  });
  const [domain, setDomain] = useState<AdminDomain>(() => domains.includes(searchParams.get("domain") as AdminDomain) ? searchParams.get("domain") as AdminDomain : "all");
  const [search, setSearch] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [mode, setMode] = useState("");
  const [sort, setSort] = useState<"last" | "requests" | "snapshots">("last");
  const [summary, setSummary] = useState<Summary | null>(null);
  const [healthSummary, setHealthSummary] = useState<AdminReport | null>(null);
  const [reportRunning, setReportRunning] = useState(false);
  const [traffic, setTraffic] = useState<Traffic | null>(null);
  const [calendarReport, setCalendarReport] = useState<CalendarReport | null>(null);
  const calendar = usesCalendar(tab) ? parseCalendarPeriod(trafficPeriod) : null;
  const [accounts, setAccounts] = useState<Accounts | null>(null);
  const [showcase, setShowcase] = useState<{ groups: ShowcaseGroup[]; available: boolean } | null>(null);
  const [axis, setAxis] = useState<AxisLeagueResponse | null>(null);
  const [support, setSupport] = useState<{ notifications: SupportNotification[]; goals: FundraisingGoal[]; available: boolean } | null>(null);
  const [systemMetrics, setSystemMetrics] = useState<SystemMetrics | null>(null);
  const [healthSignal, setHealthSignal] = useState<HealthSignal | null>(null);
  const [audit, setAudit] = useState<DataAudit | null>(null);
  const [auditBusy, setAuditBusy] = useState(false);
  const [auditError, setAuditError] = useState("");
  const [loading, setLoading] = useState(true);
  const [reloading, setReloading] = useState(false);
  const [error, setError] = useState("");
  const [refreshError, setRefreshError] = useState("");
  const [resultMessage, setResultMessage] = useState("");
  const [refreshKey, setRefreshKey] = useState(0);
  // Every filter control re-creates `load`, so requests overlap. Only the newest
  // one may write state: the counter gates the writes, the abort frees the loser.
  // An aborted request always has a newer generation, so it never reaches setError.
  const loadGeneration = useRef(0);
  const loadRequest = useRef<AbortController | null>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; loadRequest.current?.abort(); };
  }, []);

  const updateUrl = useCallback((nextTab: Tab, nextPeriod = usesCalendar(nextTab) ? trafficPeriod : period, nextDomain = domain) => {
    const params = new URLSearchParams();
    if (nextTab !== "overview") params.set("tab", nextTab);
    if (nextPeriod !== (usesCalendar(nextTab) ? "this-week" : "7d")) params.set("period", nextPeriod);
    if (nextDomain !== "all") params.set("domain", nextDomain);
    router.replace(`${pathname}${params.size ? `?${params}` : ""}`, { scroll: false });
  }, [domain, pathname, period, router, trafficPeriod]);

  // Moderation reloads keep the form mounted while the parent holds its result.
  // The newest load owns both flags, including when it started silently.
  const load = useCallback(async (options?: { silent?: boolean }) => {
    if (!mounted.current) return;
    const generation = ++loadGeneration.current;
    loadRequest.current?.abort();
    const request = new AbortController();
    loadRequest.current = request;
    const stale = () => !mounted.current || generation !== loadGeneration.current;
    setRefreshError("");
    setReloading(true);
    if (!options?.silent) { setLoading(true); setError(""); }
    setReportRunning(tab === "health");
    let hasHealthReport = false;
    const params = new URLSearchParams({ period: usesCalendar(tab) ? trafficPeriod : period, domain });
    try {
      if (calendar) {
        const report = await getJson<CalendarReport>(`/api/admin/calendar?${params}`, { signal: request.signal });
        if (stale()) return;
        setCalendarReport(report);
      } else if (tab === "overview") {
        const nextSummary = await getJson<Summary>(`/api/admin/summary?${params}`, { signal: request.signal });
        if (stale()) return;
        setSummary(nextSummary);
      } else if (tab === "health") {
        const nextReport = await loadAdminReport(params, { signal: request.signal, onState: (state) => {
          if (stale()) return;
          if (state.report) {
            hasHealthReport = true;
            setHealthSummary(state.report);
            setLoading(false);
          }
          setReportRunning(state.status === "running");
        } });
        if (stale()) return;
        setHealthSummary(nextReport);
        setAuditError("");
        try {
          const nextAudit = await getJson<DataAudit>("/api/admin/data-audit", { signal: request.signal });
          if (stale()) return;
          setAudit(nextAudit);
        }
        catch { if (!stale()) setAuditError(t("admin.error.load")); }
      } else if (tab === "showcase") {
        const nextShowcase = await getJson<{ groups: ShowcaseGroup[]; available: boolean }>("/api/admin/showcase", { signal: request.signal });
        if (stale()) return;
        setShowcase(nextShowcase);
      } else if (tab === "support") {
        const nextSupport = await getJson<{ notifications: SupportNotification[]; goals: FundraisingGoal[]; available: boolean }>("/api/admin/support", { signal: request.signal });
        if (stale()) return;
        setSupport(nextSupport);
      } else if (tab === "axis") {
        const nextAxis = await getJson<AxisLeagueResponse>("/api/admin/axis-league", { signal: request.signal });
        if (stale()) return;
        setAxis(nextAxis);
      } else if (tab === "traffic") {
        const nextTraffic = await getJson<Traffic>(`/api/admin/traffic?${params}`, { signal: request.signal });
        if (stale()) return;
        setTraffic(nextTraffic);
      } else if (tab === "monitoring") {
        const nextMetrics = await getJson<SystemMetrics>(`/api/admin/system-metrics?${params}`, { signal: request.signal });
        if (stale()) return;
        setSystemMetrics(nextMetrics);
      } else if (tab === "achievements") {
        // This panel owns its scoped read-only requests and account selection.
      } else {
        if (mode) params.set("mode", mode);
        if (searchQuery.trim()) params.set("search", searchQuery.trim());
        params.set("sort", sort);
        if (tab === "suspicious") params.set("source", "suspicious");
        const nextAccounts = await getJson<Accounts>(`/api/admin/accounts?${params}`, { signal: request.signal });
        if (stale()) return;
        setAccounts(nextAccounts);
      }
    } catch { if (stale()) return; if (options?.silent || hasHealthReport) setRefreshError(t("admin.error.load")); else setError(t("admin.error.load")); }
    finally { if (!stale()) { setReloading(false); setLoading(false); setReportRunning(false); } }
  }, [calendar, domain, mode, period, searchQuery, sort, tab, t, trafficPeriod]);

  const runAudit = useCallback(async () => {
    setAuditBusy(true); setAuditError("");
    try {
      const response = await fetch("/api/admin/data-audit", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        cache: "no-store",
        body: "{}",
      });
      const body = await response.json() as DataAudit;
      if (!response.ok && response.status !== 409) throw new Error(String(response.status));
      if (mounted.current) setAudit(body);
      if (response.status === 409 && mounted.current) setAuditError(t("admin.audit.running"));
    } catch { if (mounted.current) setAuditError(t("admin.error.load")); }
    finally { if (mounted.current) setAuditBusy(false); }
  }, [t]);

  // The search box writes on every keystroke; copy the term `load` depends on
  // only after a pause, the way app/average/page.tsx debounces its selection.
  useEffect(() => {
    const timer = window.setTimeout(() => setSearchQuery(search), 250);
    return () => window.clearTimeout(timer);
  }, [search]);

  useEffect(() => { void load(); }, [load, refreshKey]);
  useEffect(() => {
    let current = true;
    setHealthSignal(null);
    void getJson<HealthSignal>(`/api/admin/health-signal?domain=${encodeURIComponent(domain)}`)
      .then((value) => { if (current) setHealthSignal(value); })
      .catch(() => { if (current) setHealthSignal({ status: "degraded", activeIssueCount: 0, firstSeenAt: null, lastSeenAt: null, storageAvailable: false }); });
    return () => { current = false; };
  }, [domain, refreshKey]);

  function chooseTab(value: Tab) { setTab(value); updateUrl(value); }
  function choosePeriod(value: string) {
    if (usesCalendar(tab)) setTrafficPeriod(value as typeof trafficPeriod);
    else setPeriod(value as AdminPeriod);
    updateUrl(tab, value as AdminPeriod | typeof trafficPeriod, domain);
  }
  function chooseDomain(value: AdminDomain) { setDomain(value); updateUrl(tab, undefined, value); }

  return (
    <main className="page-frame admin-page">
      <div className="admin-heading">
        <div>
          <Link href="/profile" className="admin-back">{t("admin.back")}</Link>
          <p className="page-kicker">{t("admin.kicker")}</p>
          <h1 className="page-title">{t("admin.title")}</h1>
          <p className="admin-description">{t("admin.description")}</p>
        </div>
        <button type="button" className="tactical-button" disabled={loading || reloading} onClick={() => setRefreshKey((key) => key + 1)}>
          {loading ? t("common.loading") : t("admin.refresh")}
        </button>
      </div>

      <div className="admin-tabs" role="tablist" aria-label={t("admin.tabsLabel")}>
        {tabs.map((item) => <button key={item} type="button" role="tab" aria-selected={tab === item} className={tab === item ? "is-active" : ""} onClick={() => chooseTab(item)}><span>{t("admin.tab." + item)}</span>{item === "health" && healthSignal && (healthSignal.activeIssueCount > 0 || healthSignal.storageAvailable === false) && <span className={`admin-tab-alert admin-tab-alert--${healthSignal.status}`} aria-label={t("admin.health.tabAlert", { n: healthSignal.activeIssueCount })}>{healthSignal.activeIssueCount || "!"}</span>}</button>)}
      </div>

      {tab !== "showcase" && tab !== "support" && tab !== "axis" && tab !== "achievements" && <section className="admin-filters" aria-label={t("admin.filters") }>
        <label><span>{t("admin.period")}</span><select value={usesCalendar(tab) ? trafficPeriod : period} onChange={(event) => choosePeriod(event.target.value)}>{(usesCalendar(tab) ? overviewPeriods : periods).map((item) => <option key={item} value={item}>{t("admin.period." + item)}</option>)}</select></label>
        {tab !== "monitoring" && <label><span>{t("admin.domain")}</span><select value={domain} onChange={(event) => chooseDomain(event.target.value as AdminDomain)}>{domains.map((item) => <option key={item} value={item}>{item === "all" ? t("admin.domain.all") : item}</option>)}</select></label>}
        {(tab === "accounts" || tab === "suspicious") && <>
          <label className="admin-filter-search"><span>{t("admin.search")}</span><input value={search} onChange={(event) => setSearch(event.target.value)} placeholder={t("admin.searchPlaceholder")} /></label>
          <label><span>{t("admin.mode")}</span><select value={mode} onChange={(event) => setMode(event.target.value)}><option value="">{t("admin.mode.all")}</option>{["regular", "pve", "arena", "seasonal"].map((item) => <option key={item} value={item}>{t("admin.mode." + item)}</option>)}</select></label>
          <label><span>{t("admin.sort")}</span><select value={sort} onChange={(event) => setSort(event.target.value as "last" | "requests" | "snapshots")}><option value="last">{t("admin.sort.last")}</option><option value="requests">{t("admin.sort.requests")}</option><option value="snapshots">{t("admin.sort.snapshots")}</option></select></label>
        </>}
      </section>}

      {error && <div className="admin-notice admin-notice--error" role="alert">{error} <button type="button" onClick={() => setRefreshKey((key) => key + 1)}>{t("admin.retry")}</button></div>}
      {refreshError && <div className="admin-notice admin-notice--error" role="alert">{refreshError} <button type="button" onClick={() => setRefreshKey((key) => key + 1)}>{t("admin.retry")}</button></div>}
      {resultMessage && <p className="admin-notice" role="status">{resultMessage}</p>}
      {!error && tab === "health" && reportRunning && <p className="admin-notice" role="status">{t("admin.health.reportRunning")}</p>}
      {!error && !loading && tab === "health" && healthSummary && <p className="admin-notice" role="status">{t("admin.health.reportGenerated", { date: formatDate(healthSummary.generatedAt, lang, t) })}</p>}
      {!error && loading && tab !== "achievements" && <AdminLoading />}
      {!error && !loading && calendar && calendarReport && <CalendarPanel report={calendarReport} lang={lang} t={t} />}
      {!error && !loading && !calendar && tab === "overview" && <Overview summary={summary} lang={lang} t={t} />}
      {!error && !loading && tab === "showcase" && <ShowcasePanel groups={showcase?.groups ?? []} available={showcase?.available ?? true} t={t} lang={lang} onChange={(groups) => setShowcase({ groups, available: true })} />}
      {!error && !loading && tab === "axis" && <AdminAxisLeague data={axis} onChange={setAxis} />}
      {tab === "achievements" && <AdminAchievementTempo refreshKey={refreshKey} />}
      {!error && !loading && tab === "support" && (
        <AdminSupport
          notifications={support?.notifications ?? []}
          goals={support?.goals ?? []}
          available={support?.available ?? true}
          t={t}
          onChange={({ notifications, goals }) => setSupport({ notifications, goals, available: true })}
        />
      )}
      {!error && !loading && !calendar && tab === "traffic" && <TrafficPanel key={`${trafficPeriod}:${domain}`} traffic={traffic} lang={lang} t={t} />}
      {!error && !loading && (tab === "health" || tab === "accounts" ||
        (usesCalendar(tab) && !calendar && trafficPeriod !== "15m" && trafficPeriod !== "24h")) &&
        <p className="admin-notice">{t("admin.calendar.detailRetention")}</p>}
      {!error && !loading && (tab === "accounts" || tab === "suspicious") && <AccountsPanel data={accounts} suspicious={tab === "suspicious"} lang={lang} t={t} reload={load} onResult={setResultMessage} />}
      {!error && !loading && tab === "health" && <HealthPanel summary={healthSummary} lang={lang} t={t} audit={audit} auditBusy={auditBusy} auditError={auditError} onRunAudit={runAudit} />}
      {!error && !loading && tab === "monitoring" && <SystemMonitoringPanel data={systemMetrics} lang={lang} t={t} />}
    </main>
  );
}

function CalendarPanel({ report, lang, t }: { report: CalendarReport; lang: string; t: T }) {
  const date = new Intl.DateTimeFormat(lang === "ru" ? "ru-RU" : "en-US", { timeZone: "Europe/Moscow", dateStyle: "medium" });
  const number = new Intl.NumberFormat(lang === "ru" ? "ru-RU" : "en-US");
  const labels = {
    requests: t("admin.calendar.requests"),
    errors: t("admin.metric.errors"),
    pageviews: t("admin.own.pageviews"),
  };
  const metrics = ["requests", "errors", "pageviews"] as const;
  return <section className="admin-stack">
    <div className="data-panel admin-panel">
      <h2 className="section-heading">{t("admin.period." + report.period)}</h2>
      <p className="admin-chart-description">{date.formatRange(report.from, Math.max(report.from, report.to - 1))}</p>
      <p className="admin-chart-description">{t("admin.calendar.updated", { date: formatDate(report.generatedAt, lang, t) })}</p>
      <div className="admin-metrics">
        {metrics.map((metric) => <StatCard key={metric} label={labels[metric]} value={number.format(report.days.reduce((sum, day) => sum + day[metric], 0))} />)}
        <StatCard label={t("admin.own.visitors")} value={number.format(report.visitors)} />
      </div>
    </div>
    <div className="data-panel admin-panel overflow-x-auto" role="region" tabIndex={0} aria-label={t("admin.calendar.daily")}>
      <table className="w-full text-start tabular-nums">
        <caption className="section-heading text-start">{t("admin.calendar.daily")}</caption>
        <thead><tr><th scope="col" className="text-start">{t("admin.calendar.day")}</th>{metrics.map((metric) => <th scope="col" className="text-end" key={metric}>{labels[metric]}</th>)}</tr></thead>
        <tbody>{report.days.map((day) => <tr key={day.day}>
          <th scope="row" className="text-start font-normal">{date.format(Date.parse(day.day))}</th>
          {metrics.map((metric) => <td className="text-end" key={metric}>{number.format(day[metric])}</td>)}
        </tr>)}</tbody>
      </table>
    </div>
  </section>;
}

type T = (key: string, vars?: Record<string, string | number>) => string;

function AdminLoading() { return <div className="admin-metrics" aria-hidden>{Array.from({ length: 6 }, (_, index) => <div key={index} className="h-28 skeleton rounded-xl" />)}</div>; }

function Overview({ summary, lang, t }: { summary: Summary | null; lang: string; t: T }) {
  if (!summary) return <Empty t={t} />;
  const metrics = summary.metrics ?? EMPTY_METRICS;
  const previous = summary.previous ?? EMPTY_METRICS;
  return <div className="admin-stack">
    {(!summary.traffic?.available || !summary.storageAvailable) && <div className="admin-notice">{t(!summary.traffic?.available ? "admin.warning.traffic" : "admin.warning.storage")}</div>}
    {summary.traffic?.sampled && <div className="admin-notice">{t("admin.warning.sampled")}</div>}
    <div className="admin-metrics">{(["visits", "pageviews", "accountRequests", "newSuspicious", "severeRisk", "errors"] as MetricName[]).map((name) => <StatCard key={name} label={t("admin.metric." + name)} value={formatNumber(finite(metrics[name]))} benchmarkDiff={metricDiff(finite(metrics[name]), finite(previous[name]))} />)}</div>
    <TrendChart series={summary.series ?? []} lang={lang} t={t} />
    <OwnPanel own={summary.own} previous={summary.previousOwn} storageAvailable={summary.storageAvailable} lang={lang} t={t} />
    {summary.auth && <GoogleAuthPanel auth={summary.auth} />}
    {summary.audience && <AdminAudienceCharts key={`${summary.period}:${summary.domain}`} audience={summary.audience} />}
  </div>;
}

function OwnPanel({ own, previous, storageAvailable, lang, t }: { own: OwnTraffic | null; previous: OwnTraffic | null; storageAvailable: boolean; lang: string; t: T }) {
  // The storage warning above already covers the unavailable case.
  if (!storageAvailable || !own) return null;
  if (own.pageviews === 0) {
    return <section className="data-panel admin-panel"><h2 className="section-heading">{t("admin.own.heading")}</h2><p className="admin-chart-description">{t("admin.own.description")}</p><p className="admin-empty">{t("admin.own.empty")}</p></section>;
  }
  return <section className="data-panel admin-panel"><h2 className="section-heading">{t("admin.own.heading")}</h2><p className="admin-chart-description">{t("admin.own.description")}</p>
    <div className="admin-metrics admin-metrics--small">
      <StatCard label={t("admin.own.visits")} value={formatNumber(finite(own.visits))} benchmarkDiff={metricDiff(finite(own.visits), finite(previous?.visits))} />
      <StatCard label={t("admin.own.pageviews")} value={formatNumber(finite(own.pageviews))} benchmarkDiff={metricDiff(finite(own.pageviews), finite(previous?.pageviews))} />
      <StatCard label={t("admin.own.visitors")} value={formatNumber(finite(own.visitors))} benchmarkDiff={metricDiff(finite(own.visitors), finite(previous?.visitors))} />
    </div>
    <TrendChart series={own.series ?? []} lang={lang} t={t} headingKey="admin.own.chart.heading" descriptionKey="admin.own.chart.description" />
    <div className="admin-ranks">
      <RankList title={t("admin.own.pages")} rows={(own.pages ?? []).map((row) => ({ key: row.key, pageviews: row.pageviews, visits: row.visitors }))} visitsKey="admin.own.rank.visitors" t={t} />
      <RankList title={t("admin.own.referrers")} rows={(own.referrers ?? []).map((row) => ({ key: row.key, pageviews: row.pageviews, visits: row.visitors }))} visitsKey="admin.own.rank.visitors" t={t} />
    </div>
  </section>;
}

function TrendChart({ series, lang, t, headingKey = "admin.chart.heading", descriptionKey = "admin.chart.description" }: { series: SeriesPoint[]; lang: string; t: T; headingKey?: string; descriptionKey?: string }) {
  const points = useMemo(() => {
    const buckets = new Map<number, { at: string; time: number; pageviews: number; visits: number }>();
    for (const point of series) {
      const time = Date.parse(point.at);
      if (!Number.isFinite(time)) continue;
      const current = buckets.get(time) ?? { at: new Date(time).toISOString(), time, pageviews: 0, visits: 0 };
      for (const value of Object.values(point.domains ?? {})) {
        current.pageviews += finite(value.pageviews);
        current.visits += finite(value.visits);
      }
      buckets.set(time, current);
    }
    return [...buckets.values()].sort((a, b) => a.time - b.time);
  }, [series]);
  const [selectedIndex, setSelectedIndex] = useState(0);
  useEffect(() => { setSelectedIndex(points.length ? points.length - 1 : 0); }, [points]);
  if (!points.length) return <Empty t={t} />;

  const left = 8;
  const right = 92;
  const top = 7;
  const bottom = 43;
  const chartHeight = 58;
  const firstTime = points[0].time;
  const lastTime = points.at(-1)!.time;
  const timeSpan = Math.max(1, lastTime - firstTime);
  const max = Math.max(1, ...points.flatMap((point) => [point.pageviews, point.visits]));
  const xFor = (time: number) => points.length === 1 ? 50 : left + (time - firstTime) / timeSpan * (right - left);
  const yFor = (value: number) => bottom - value / max * (bottom - top);
  const selected = points[Math.min(selectedIndex, points.length - 1)];
  const selectedX = xFor(selected.time);
  const date = formatChartDate(selected.time, lang);
  const pageviewsPath = points.map((point) => `${xFor(point.time)},${yFor(point.pageviews)}`).join(" ");
  const visitsPath = points.map((point) => `${xFor(point.time)},${yFor(point.visits)}`).join(" ");
  const tickIndexes = points.length < 3 ? points.map((_, index) => index) : [0, Math.floor((points.length - 1) / 2), points.length - 1];
  const anchorFor = (x: number) => x < 20 ? "start" : x > 80 ? "end" : "middle";
  const moveToPointer = (event: ReactPointerEvent<SVGSVGElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    const targetX = Math.min(right, Math.max(left, (event.clientX - rect.left) / Math.max(1, rect.width) * 100));
    let nearest = 0;
    for (let index = 1; index < points.length; index += 1) {
      if (Math.abs(xFor(points[index].time) - targetX) < Math.abs(xFor(points[nearest].time) - targetX)) nearest = index;
    }
    setSelectedIndex(nearest);
  };
  const moveByKeyboard = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    setSelectedIndex((index) => event.key === "Home" ? 0 : event.key === "End" ? points.length - 1 : Math.max(0, Math.min(points.length - 1, index + (event.key === "ArrowLeft" ? -1 : 1))));
  };
  const selectedPageviewsY = yFor(selected.pageviews);
  const selectedVisitsY = yFor(selected.visits);
  let pageviewsLabelY = Math.max(top + 3, Math.min(bottom - 2, selectedPageviewsY - 2));
  let visitsLabelY = Math.max(top + 3, Math.min(bottom - 2, selectedVisitsY + 4));
  if (Math.abs(pageviewsLabelY - visitsLabelY) < 4) {
    if (Math.max(pageviewsLabelY, visitsLabelY) < top + 9) {
      pageviewsLabelY = top + 3;
      visitsLabelY = top + 8;
    } else {
      pageviewsLabelY = bottom - 7;
      visitsLabelY = bottom - 2;
    }
  }
  const dateTransform = selectedX < 20 ? "translateX(0)" : selectedX > 80 ? "translateX(-100%)" : "translateX(-50%)";

  const labelTransform = anchorFor(selectedX) === "start" ? "translate(8px, -50%)" : anchorFor(selectedX) === "end" ? "translate(calc(-100% - 8px), -50%)" : "translate(-50%, -50%)";
  return <section className="data-panel admin-panel"><h2 className="section-heading">{t(headingKey)}</h2><p className="admin-chart-description">{t(descriptionKey)}</p><div className="admin-chart-wrap" tabIndex={0} role="group" aria-label={t("admin.chart.aria")} aria-keyshortcuts="ArrowLeft ArrowRight Home End" onKeyDown={moveByKeyboard}>
    <div className="admin-chart-stage">
      <svg className="admin-chart" viewBox="0 0 100 58" preserveAspectRatio="none" aria-hidden="true" onPointerMove={moveToPointer} onPointerDown={moveToPointer}>
      <line className="admin-chart__grid" x1={left} x2={right} y1={top} y2={top} /><line className="admin-chart__grid" x1={left} x2={right} y1={bottom} y2={bottom} />
      <polyline className="admin-chart__line admin-chart__line--pageviews" points={pageviewsPath} /><polyline className="admin-chart__line admin-chart__line--visits" points={visitsPath} />
      <line className="admin-chart__crosshair" x1={selectedX} x2={selectedX} y1={top} y2={bottom} />
      <rect className="admin-chart__hit-area" x={left} y={top} width={right - left} height={bottom - top} fill="transparent" pointerEvents="all" />
      </svg>
      <div className="admin-chart-overlay" aria-hidden="true">
        <span className="admin-chart__axis admin-chart__axis--max" style={{ top: `${(top + 1) / chartHeight * 100}%` }}>{formatNumber(max)}</span><span className="admin-chart__axis admin-chart__axis--zero" style={{ top: `${(bottom + 1) / chartHeight * 100}%` }}>0</span>
        <span className="admin-chart__marker admin-chart__marker--pageviews" style={{ left: `${selectedX}%`, top: `${selectedPageviewsY / chartHeight * 100}%` }} />
        <span className="admin-chart__marker admin-chart__marker--visits" style={{ left: `${selectedX}%`, top: `${selectedVisitsY / chartHeight * 100}%` }} />
        <span className="admin-chart__value admin-chart__value--pageviews" style={{ left: `${selectedX}%`, top: `${pageviewsLabelY / chartHeight * 100}%`, transform: labelTransform }}>{formatNumber(selected.pageviews)}</span>
        <span className="admin-chart__value admin-chart__value--visits" style={{ left: `${selectedX}%`, top: `${visitsLabelY / chartHeight * 100}%`, transform: labelTransform }}>{formatNumber(selected.visits)}</span>
      </div>
    </div>
    <div className="admin-chart-axis" aria-hidden="true">{tickIndexes.map((index) => { const x = xFor(points[index].time); return <span key={points[index].time} style={{ left: `${x}%`, transform: `translateX(${anchorFor(x) === "start" ? "0" : anchorFor(x) === "end" ? "-100%" : "-50%"})` }}>{formatChartAxis(points[index].time, lang, timeSpan)}</span>; })}</div>
    <div className="admin-chart-date" style={{ left: `${selectedX}%`, transform: dateTransform }} aria-hidden="true">{date}</div>
  </div><div className="admin-chart-selection" aria-live="polite">{t("admin.chart.selection", { date, pageviews: formatNumber(selected.pageviews), visits: formatNumber(selected.visits) })}</div><div className="admin-chart-legend" aria-label={t("admin.chart.legend")}><span><i className="admin-chart-legend__swatch admin-chart-legend__swatch--pageviews" />{t("admin.metric.pageviews")}</span><span><i className="admin-chart-legend__swatch admin-chart-legend__swatch--visits" />{t("admin.metric.visits")}</span></div><p className="admin-chart-hint">{t("admin.chart.keyboard")}</p></section>;
}

function TrafficPanel({ traffic, lang, t }: { traffic: Traffic | null; lang: string; t: T }) {
  if (!traffic) return <Empty t={t} />;
  return <div className="admin-stack">
    <VisitorEngagementPanel engagement={traffic.engagement} />
    {traffic.auth && <GoogleAuthPanel auth={traffic.auth} />}
    {traffic.audience && <AdminAudienceCharts audience={traffic.audience} />}
    {!traffic.available ? <div className="admin-notice">{t("admin.warning.traffic")}</div> : <>
      {traffic.sampled && <div className="admin-notice">{t("admin.warning.sampled")}</div>}
      <DevicePanel devices={traffic.devices ?? []} />
      <div className="admin-metrics admin-metrics--small"><StatCard label={t("admin.metric.visits")} value={formatNumber(traffic.visits)} /><StatCard label={t("admin.metric.pageviews")} value={formatNumber(traffic.pageviews)} /></div>
      <TrendChart series={traffic.series ?? []} lang={lang} t={t} />
      <div className="admin-ranks">{(["domains", "pages", "referrers", "countries", "browsers"] as const).map((name) => <RankList key={name} title={t("admin.rank." + name)} rows={traffic[name] ?? []} t={t} />)}</div>
    </>}
  </div>;
}

type SystemSeriesKey = keyof Pick<SystemMetricPoint,
  "cpuPercent" | "memoryPercent" | "swapPercent" | "diskPercent" |
  "diskReadBytesPerSecond" | "diskWriteBytesPerSecond" |
  "networkRxBytesPerSecond" | "networkTxBytesPerSecond" |
  "load1" | "load5" | "load15">;
type SystemChartSeries = { key: SystemSeriesKey; label: string; format: (value: number) => string };

function SystemMonitoringPanel({ data, lang, t }: { data: SystemMetrics | null; lang: string; t: T }) {
  if (!data?.available) return <div className="admin-notice">{t("admin.monitoring.storageUnavailable")}</div>;
  const latest = data.latest;
  if (!latest) return <div className="admin-stack">{!data.configured && <div className="admin-notice">{t("admin.monitoring.notConfigured")}</div>}<Empty t={t} /></div>;
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const percentValue = (value: number | null) => value == null ? t("common.notAvailable") : formatPercent(value, locale);
  const byteValue = (value: number) => formatBytes(value, locale, t);
  const rateValue = (value: number | null) => value == null ? t("common.notAvailable") : t("admin.monitoring.perSecond", { value: byteValue(value) });
  const points = data.points ?? [];
  const stale = (data.to ?? latest.at) - latest.at > 3 * 60_000;
  const memoryValue = t("admin.monitoring.usedOf", { used: byteValue(latest.memoryUsedBytes), total: byteValue(latest.memoryTotalBytes) });
  const diskValue = t("admin.monitoring.usedOf", { used: byteValue(latest.diskUsedBytes), total: byteValue(latest.diskTotalBytes) });
  const percentage = (key: SystemSeriesKey) => ({ key, label: t("admin.monitoring.series." + key), format: (value: number) => formatPercent(value, locale) });
  const throughput = (key: SystemSeriesKey) => ({ key, label: t("admin.monitoring.series." + key), format: (value: number) => t("admin.monitoring.perSecond", { value: byteValue(value) }) });
  const load = (key: SystemSeriesKey) => ({ key, label: t("admin.monitoring.series." + key), format: (value: number) => new Intl.NumberFormat(locale, { maximumFractionDigits: 2 }).format(value) });

  return <div className="admin-stack">
    {!data.configured && <div className="admin-notice">{t("admin.monitoring.notConfigured")}</div>}
    <div className={`admin-monitoring-status ${stale ? "is-stale" : "is-current"}`} role="status">
      <span>{t(stale ? "admin.monitoring.stale" : "admin.monitoring.current")}</span>
      <time dateTime={new Date(latest.at).toISOString()}>{formatDate(latest.at, lang, t)}</time>
    </div>
    <div className="admin-metrics">
      <StatCard className="admin-monitoring-metric" label={t("admin.monitoring.cpu")} value={percentValue(latest.cpuPercent)} />
      <StatCard className="admin-monitoring-metric" label={t("admin.monitoring.memory")} value={memoryValue} />
      <StatCard className="admin-monitoring-metric" label={t("admin.monitoring.disk")} value={diskValue} />
      <StatCard className="admin-monitoring-metric admin-monitoring-metric--rate" label={t("admin.monitoring.networkIn")} value={rateValue(latest.networkRxBytesPerSecond)} />
      <StatCard className="admin-monitoring-metric admin-monitoring-metric--rate" label={t("admin.monitoring.networkOut")} value={rateValue(latest.networkTxBytesPerSecond)} />
      <StatCard className="admin-monitoring-metric" label={t("admin.monitoring.uptime")} value={formatUptime(latest.uptimeSeconds, t)} />
    </div>
    <div className="admin-monitoring-grid">
      <SystemMetricChart title={t("admin.monitoring.chart.cpu")} points={points} series={[percentage("cpuPercent")]} fixedMax={100} lang={lang} t={t} />
      <SystemMetricChart title={t("admin.monitoring.chart.memory")} points={points} series={[percentage("memoryPercent"), percentage("swapPercent")]} fixedMax={100} lang={lang} t={t} />
      <SystemMetricChart title={t("admin.monitoring.chart.diskIo")} points={points} series={[throughput("diskReadBytesPerSecond"), throughput("diskWriteBytesPerSecond")]} lang={lang} t={t} />
      <SystemMetricChart title={t("admin.monitoring.chart.network")} points={points} series={[throughput("networkRxBytesPerSecond"), throughput("networkTxBytesPerSecond")]} lang={lang} t={t} />
      <SystemMetricChart title={t("admin.monitoring.chart.diskUsage")} points={points} series={[percentage("diskPercent")]} fixedMax={100} lang={lang} t={t} />
      <SystemMetricChart title={t("admin.monitoring.chart.load")} points={points} series={[load("load1"), load("load5"), load("load15")]} lang={lang} t={t} />
    </div>
    <SystemMetricsTable points={points} lang={lang} t={t} />
  </div>;
}

function SystemMetricChart({ title, points, series, fixedMax, lang, t }: { title: string; points: SystemMetricPoint[]; series: SystemChartSeries[]; fixedMax?: number; lang: string; t: T }) {
  const visibleSeries = series.filter((item) => points.some((point) => typeof point[item.key] === "number"));
  const [selectedIndex, setSelectedIndex] = useState(0);
  useEffect(() => { setSelectedIndex(points.length ? points.length - 1 : 0); }, [points]);
  if (!points.length || !visibleSeries.length) return <section className="data-panel admin-panel admin-monitoring-chart"><h2 className="section-heading">{title}</h2><p className="admin-empty">{t("admin.empty")}</p></section>;

  const left = 17;
  const right = 96;
  const top = 6;
  const bottom = 43;
  const chartHeight = 58;
  const firstTime = points[0].at;
  const lastTime = points.at(-1)!.at;
  const timeSpan = Math.max(1, lastTime - firstTime);
  const values = points.flatMap((point) => visibleSeries.map((item) => point[item.key]).filter((value): value is number => typeof value === "number"));
  const rawMax = Math.max(1, ...values);
  const max = fixedMax ?? rawMax * 1.08;
  const xFor = (time: number) => points.length === 1 ? 50 : left + (time - firstTime) / timeSpan * (right - left);
  const yFor = (value: number) => bottom - Math.min(max, Math.max(0, value)) / max * (bottom - top);
  const pathFor = (key: SystemSeriesKey) => {
    let drawing = false;
    return points.map((point) => {
      const value = point[key];
      if (typeof value !== "number") { drawing = false; return ""; }
      const command = drawing ? "L" : "M";
      drawing = true;
      return `${command}${xFor(point.at).toFixed(2)},${yFor(value).toFixed(2)}`;
    }).filter(Boolean).join(" ");
  };
  const selected = points[Math.min(selectedIndex, points.length - 1)];
  const selectedX = xFor(selected.at);
  const selectedText = visibleSeries.map((item) => {
    const value = selected[item.key];
    return `${item.label}: ${typeof value === "number" ? item.format(value) : t("common.notAvailable")}`;
  }).join(" · ");
  const moveToPointer = (event: ReactPointerEvent<SVGSVGElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    const targetX = Math.min(right, Math.max(left, (event.clientX - rect.left) / Math.max(1, rect.width) * 100));
    let nearest = 0;
    for (let index = 1; index < points.length; index += 1) if (Math.abs(xFor(points[index].at) - targetX) < Math.abs(xFor(points[nearest].at) - targetX)) nearest = index;
    setSelectedIndex(nearest);
  };
  const moveByKeyboard = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    setSelectedIndex((index) => event.key === "Home" ? 0 : event.key === "End" ? points.length - 1 : Math.max(0, Math.min(points.length - 1, index + (event.key === "ArrowLeft" ? -1 : 1))));
  };
  const tickIndexes = points.length < 3 ? points.map((_, index) => index) : [0, Math.floor((points.length - 1) / 2), points.length - 1];
  const anchorFor = (x: number) => x < 20 ? "start" : x > 80 ? "end" : "middle";
  const dateTransform = selectedX < 20 ? "translateX(0)" : selectedX > 80 ? "translateX(-100%)" : "translateX(-50%)";

  return <section className="data-panel admin-panel admin-monitoring-chart">
    <h2 className="section-heading">{title}</h2>
    <div className="admin-chart-wrap admin-monitoring-chart__wrap" tabIndex={0} role="group" aria-label={t("admin.monitoring.chartAria", { title })} aria-keyshortcuts="ArrowLeft ArrowRight Home End" onKeyDown={moveByKeyboard}>
      <div className="admin-chart-stage admin-monitoring-chart__stage">
        <svg className="admin-chart" viewBox="0 0 100 58" preserveAspectRatio="none" aria-hidden="true" onPointerMove={moveToPointer} onPointerDown={moveToPointer}>
          {[top, (top + bottom) / 2, bottom].map((y) => <line key={y} className="admin-chart__grid" x1={left} x2={right} y1={y} y2={y} />)}
          {visibleSeries.map((item, index) => <path key={item.key} className={`admin-chart__line admin-monitoring-chart__line admin-monitoring-chart__line--${index + 1}`} d={pathFor(item.key)} />)}
          <line className="admin-chart__crosshair" x1={selectedX} x2={selectedX} y1={top} y2={bottom} />
          <rect className="admin-chart__hit-area" x={left} y={top} width={right - left} height={bottom - top} fill="transparent" pointerEvents="all" />
        </svg>
        <div className="admin-chart-overlay" aria-hidden="true">
          <span className="admin-chart__axis admin-chart__axis--max" style={{ top: `${top / chartHeight * 100}%` }}>{visibleSeries[0].format(max)}</span>
          <span className="admin-chart__axis admin-chart__axis--zero" style={{ top: `${bottom / chartHeight * 100}%` }}>{visibleSeries[0].format(0)}</span>
          {visibleSeries.map((item, index) => {
            const value = selected[item.key];
            return typeof value === "number" ? <span key={item.key} className={`admin-chart__marker admin-monitoring-chart__marker admin-monitoring-chart__marker--${index + 1}`} style={{ left: `${selectedX}%`, top: `${yFor(value) / chartHeight * 100}%` }} /> : null;
          })}
        </div>
      </div>
      <div className="admin-chart-axis" aria-hidden="true">{tickIndexes.map((index) => { const x = xFor(points[index].at); return <span key={points[index].at} style={{ left: `${x}%`, transform: `translateX(${anchorFor(x) === "start" ? "0" : anchorFor(x) === "end" ? "-100%" : "-50%"})` }}>{formatChartAxis(points[index].at, lang, timeSpan)}</span>; })}</div>
      <div className="admin-chart-date" style={{ left: `${selectedX}%`, transform: dateTransform }} aria-hidden="true">{formatChartDate(selected.at, lang)}</div>
    </div>
    <div className="admin-chart-selection" aria-live="polite">{formatChartDate(selected.at, lang)} · {selectedText}</div>
    <div className="admin-chart-legend" aria-label={t("admin.monitoring.legend")}>{visibleSeries.map((item, index) => <span key={item.key}><i className={`admin-chart-legend__swatch admin-monitoring-chart__swatch--${index + 1}`} />{item.label}</span>)}</div>
    <p className="admin-chart-hint">{t("admin.chart.keyboard")}</p>
  </section>;
}

function SystemMetricsTable({ points, lang, t }: { points: SystemMetricPoint[]; lang: string; t: T }) {
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const loadFormat = localeNumberFormat(locale, { maximumFractionDigits: 2 });
  const percentage = (value: number | null) => value == null ? t("common.notAvailable") : formatPercent(value, locale);
  const rate = (value: number | null) => value == null ? t("common.notAvailable") : t("admin.monitoring.perSecond", { value: formatBytes(value, locale, t) });
  return <details className="data-panel admin-monitoring-table"><summary>{t("admin.monitoring.table.show")}</summary><div className="admin-monitoring-table__scroll"><table><thead><tr>
    <th scope="col">{t("admin.monitoring.table.time")}</th><th scope="col">{t("admin.monitoring.cpu")}</th><th scope="col">{t("admin.monitoring.memory")}</th><th scope="col">{t("admin.monitoring.table.swap")}</th><th scope="col">{t("admin.monitoring.disk")}</th><th scope="col">{t("admin.monitoring.table.read")}</th><th scope="col">{t("admin.monitoring.table.write")}</th><th scope="col">{t("admin.monitoring.networkIn")}</th><th scope="col">{t("admin.monitoring.networkOut")}</th><th scope="col">{t("admin.monitoring.table.load")}</th>
  </tr></thead><tbody>{points.map((point) => <tr key={point.at}><th scope="row">{formatChartDate(point.at, lang)}</th><td>{percentage(point.cpuPercent)}</td><td>{percentage(point.memoryPercent)}</td><td>{percentage(point.swapPercent)}</td><td>{percentage(point.diskPercent)}</td><td>{rate(point.diskReadBytesPerSecond)}</td><td>{rate(point.diskWriteBytesPerSecond)}</td><td>{rate(point.networkRxBytesPerSecond)}</td><td>{rate(point.networkTxBytesPerSecond)}</td><td>{loadFormat.format(point.load1)}</td></tr>)}</tbody></table></div></details>;
}

function formatPercent(value: number, locale: string): string {
  return localeNumberFormat(locale, { maximumFractionDigits: 1 }).format(value) + "%";
}

function formatBytes(value: number, locale: string, t: T): string {
  const units = ["b", "kb", "mb", "gb", "tb"] as const;
  let amount = Math.max(0, value);
  let unit = 0;
  while (amount >= 1024 && unit < units.length - 1) { amount /= 1024; unit += 1; }
  const digits = unit === 0 || amount >= 100 ? 0 : amount >= 10 ? 1 : 2;
  return `${localeNumberFormat(locale, { maximumFractionDigits: digits }).format(amount)} ${t("admin.monitoring.unit." + units[unit])}`;
}

function formatUptime(seconds: number, t: T): string {
  const totalHours = Math.floor(Math.max(0, seconds) / 3600);
  const days = Math.floor(totalHours / 24);
  const hours = totalHours % 24;
  return days > 0 ? t("admin.monitoring.uptimeDays", { days, hours }) : t("admin.monitoring.uptimeHours", { hours });
}

function RankList({ title, rows, t, visitsKey = "admin.rank.visits" }: { title: string; rows: Rank[]; t: T; visitsKey?: string }) {
  const max = Math.max(1, ...rows.map((row) => row.pageviews));
  return <section className="data-panel admin-panel"><h2 className="section-heading">{title}</h2>{rows.length ? <ol className="admin-rank-list">{rows.slice(0, 10).map((row) => <li key={row.key}><div><span title={row.key}>{row.key}</span><strong>{formatNumber(row.pageviews)}</strong></div><div className="admin-rank-bar" aria-hidden><i style={{ width: `${row.pageviews / max * 100}%` }} /></div><small>{t(visitsKey, { n: formatNumber(row.visits) })}</small></li>)}</ol> : <p className="admin-empty">{t("admin.empty")}</p>}</section>;
}

function AccountsPanel({ data, suspicious, lang, t, reload, onResult }: { data: Accounts | null; suspicious: boolean; lang: string; t: T; reload: (options?: { silent?: boolean }) => Promise<void>; onResult: (message: string) => void }) {
  if (!data?.available) return <div className="admin-notice">{t("admin.warning.storage")}</div>;
  if (!data.accounts?.length && !suspicious) return <Empty t={t} />;
  if (!suspicious) return <AccountList accounts={data.accounts} suspicious={false} lang={lang} t={t} reload={reload} onResult={onResult} />;
  const confirmed = data.accounts.filter((account) => moderationFor(account)?.sources.confirmedBan);
  const pending = data.accounts.filter((account) => !moderationFor(account)?.sources.confirmedBan);
  return <div className="admin-stack">
    <AccountList accounts={pending} suspicious title={t("admin.suspicious.heading")} description={t("admin.suspicious.description")} empty={t("admin.suspicious.empty")} lang={lang} t={t} reload={reload} onResult={onResult} />
    <AccountList accounts={confirmed} suspicious title={t("admin.suspicious.confirmedHeading")} description={t("admin.suspicious.confirmedDescription")} empty={t("admin.suspicious.confirmedEmpty")} lang={lang} t={t} reload={reload} onResult={onResult} />
  </div>;
}

function AccountList({ accounts, suspicious, title, description, empty, lang, t, reload, onResult }: { accounts: Account[]; suspicious: boolean; title?: string; description?: string; empty?: string; lang: string; t: T; reload: (options?: { silent?: boolean }) => Promise<void>; onResult: (message: string) => void }) {
  return <section className="data-panel admin-accounts">
    {title && <div className="admin-accounts__heading"><h2 className="section-heading">{title}</h2>{description && <p>{description}</p>}</div>}
    {accounts.length ? <><div className="admin-account-head"><span>{t("admin.account.account")}</span><span>{t("admin.account.requests")}</span><span>{t("admin.account.snapshots")}</span><span>{t("admin.account.last")}</span><span>{t("admin.account.signals")}</span></div>{accounts.map((account) => <AccountRow key={account.aid} account={account} suspicious={suspicious} reportOnly={suspicious} lang={lang} t={t} reload={reload} onResult={onResult} />)}</> : <p className="admin-empty">{empty ?? t("admin.empty")}</p>}
  </section>;
}

function AccountRow({ account, suspicious, reportOnly = false, lang, t, reload, onResult }: { account: Account; suspicious: boolean; reportOnly?: boolean; lang: string; t: T; reload: (options?: { silent?: boolean }) => Promise<void>; onResult: (message: string) => void }) {
  const moderation = moderationFor(account);
  const accountModes = Array.from(new Set((account.modes ?? []).filter(isProfileMode)));
  const reportedModes = Array.from(new Set((account.reportedModes ?? []).filter(isProfileMode)));
  const reportedMode = account.reportedMode && isProfileMode(account.reportedMode) ? account.reportedMode : undefined;
  const riskMode = moderation?.risk?.mode;
  const profileModes = Array.from(new Set([...accountModes, ...reportedModes, ...(riskMode ? [riskMode] : [])]));
  const defaultMode: GameMode = reportedMode && profileModes.includes(reportedMode) ? reportedMode : riskMode && profileModes.includes(riskMode) ? riskMode : profileModes.includes("regular") ? "regular" : profileModes[0] ?? "regular";
  const availableProfileModes = profileModes.length ? profileModes : [defaultMode];
  const reportedModeNames = reportedModes.map((mode) => t("admin.mode." + mode)).join(", ");
  const profileLabel = (mode: GameMode) => t("admin.account.openProfile", { mode: t("admin.mode." + mode) });
  const lastLabel = reportOnly ? t("admin.account.lastReported") : t("admin.account.last");
  const lastAt = reportOnly ? account.reportedAt ?? account.lastRequestedAt : account.lastRequestedAt;
  return <details className="admin-account"><summary><span><strong><Link className="admin-account__profile-link" href={profileHref(account.aid, defaultMode)} prefetch={false} aria-label={profileLabel(defaultMode)} onClick={(event) => event.stopPropagation()} onKeyDown={(event) => event.stopPropagation()}>{account.nickname || `#${account.aid}`}</Link></strong><small><span>AID {account.aid}</span><span aria-hidden="true"> / </span><span className="admin-account__mode-links" aria-label={t("admin.account.profileModes")}>{availableProfileModes.map((mode) => <Link className="admin-account__mode-link" key={mode} href={profileHref(account.aid, mode)} prefetch={false} aria-label={profileLabel(mode)} onClick={(event) => event.stopPropagation()} onKeyDown={(event) => event.stopPropagation()}>{t("admin.mode." + mode)}</Link>)}</span></small></span><span data-label={t("admin.account.requests")}>{formatNumber(account.requestCount)}</span><span data-label={t("admin.account.snapshots")}>{formatNumber(account.snapshotCount)}</span><span data-label={lastLabel}>{new Date(lastAt).toLocaleString(lang === "ru" ? "ru-RU" : "en-US", { timeZone: "Europe/Moscow" })}</span><span className="admin-signals" data-label={t("admin.account.signals")}><Signals moderation={moderation} sources={account.sources} reportedModes={reportedModeNames} t={t} /></span></summary><div className="admin-account-details"><dl><div><dt>{t("admin.account.snapshots")}</dt><dd>{formatNumber(account.snapshotCount)}</dd></div><div><dt>{t("admin.account.refreshes")}</dt><dd>{formatNumber(account.refreshCount)}</dd></div>{Object.entries(account.outcomes ?? {}).map(([key, value]) => <div key={key}><dt>{outcomeLabel(key, t)}</dt><dd>{formatNumber(value)}</dd></div>)}{reportOnly && <div><dt>{t("admin.account.reportedAt")}</dt><dd>{formatDate(account.reportedAt ?? null, lang, t)}</dd></div>}{reportOnly && reportedModeNames && <div><dt>{t("admin.account.reportedModes")}</dt><dd>{reportedModeNames}</dd></div>}<div><dt>{t("admin.account.profileUpdated")}</dt><dd>{formatDate(moderation?.risk?.profileUpdatedAt ?? null, lang, t)}</dd></div>{moderation?.risk && <div><dt>{t("admin.account.risk")}</dt><dd>{moderation.risk.score} / {t("admin.risk." + moderation.risk.tier)} / {t("admin.mode." + moderation.risk.mode)}</dd></div>}</dl>{(suspicious || moderation) && <ModerationForm account={account} moderation={moderation} t={t} reload={reload} onResult={onResult} />}</div></details>;
}

function moderationFor(account: Account): AccountModeration | undefined {
  if (account.moderation) return account.moderation;
  if (account.risk === undefined && account.review === undefined && account.reportCount === undefined && account.confirmedBan === undefined) return undefined;
  return {
    aid: account.aid,
    risk: account.risk ?? null,
    review: account.review ?? { status: "new", note: null, updatedAt: null },
    sources: { automaticRisk: finite(account.risk?.score) >= 20, communityReports: finite(account.reportCount), confirmedBan: account.confirmedBan === true },
    banSource: null,
    canRestoreManualBan: account.canRestoreManualBan === true,
  };
}

function outcomeLabel(key: string, t: T): string {
  return ["success", "not_found", "error", "rate_limited", "unavailable", "invalid"].includes(key) ? t("admin.outcome." + key) : t("common.notAvailable");
}

function Signals({ moderation, sources, reportedModes, t }: { moderation?: AccountModeration; sources: string[]; reportedModes?: string; t: T }) {
  const labels = sources?.length ? [t("admin.source.other")] : [];
  if (moderation?.sources.automaticRisk) labels.push(t("admin.source.risk"));
  if (moderation?.sources.communityReports) labels.push(t(reportedModes ? "admin.source.reportedIn" : "admin.source.reported", { n: moderation.sources.communityReports, modes: reportedModes ?? "" }));
  if (moderation?.sources.confirmedBan) labels.push(t("admin.source.ban"));
  return labels.length ? <>{labels.map((label) => <span className="admin-badge" key={label}>{label}</span>)}</> : <span>{t("common.notAvailable")}</span>;
}

function ModerationForm({ account, moderation, t, reload, onResult }: { account: Account; moderation?: AccountModeration; t: T; reload: (options?: { silent?: boolean }) => Promise<void>; onResult: (message: string) => void }) {
  const [status, setStatus] = useState<"reviewed" | "false_positive">(moderation?.review.status === "false_positive" ? "false_positive" : "reviewed");
  const [note, setNote] = useState(moderation?.review.note ?? "");
  const [confirmAid, setConfirmAid] = useState("");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  async function mutate(url: string, method: "PATCH" | "POST", body: object) { setBusy(true); onResult(""); try { await getJson(url, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }); onResult(t("admin.saved")); await reload({ silent: true }); } catch { onResult(t("admin.error.save")); } finally { setBusy(false); } }
  const confirmedBan = moderation?.sources.confirmedBan === true;
  const lockedUpstreamBan = confirmedBan && !moderation?.canRestoreManualBan;
  return <div className="admin-moderation">
    {!confirmedBan && <><label><span>{t("admin.review.status")}</span><select value={status} onChange={(event) => setStatus(event.target.value as "reviewed" | "false_positive")}>{["reviewed", "false_positive"].map((item) => <option key={item} value={item}>{t("admin.review." + item)}</option>)}</select></label><label className="admin-note"><span>{t("admin.review.note")}</span><textarea maxLength={2000} value={note} onChange={(event) => setNote(event.target.value)} placeholder={t("admin.review.notePlaceholder")} /></label><button className="ghost-button" disabled={busy} type="button" onClick={() => mutate("/api/admin/reviews", "PATCH", { aid: account.aid, status, note })}>{t("admin.review.save")}</button></>}
    {lockedUpstreamBan ? <p className="admin-form-message">{t("admin.ban.upstreamLocked")}</p> : <div className="admin-ban"><label><span>{t("admin.ban.confirmAid")}</span><input inputMode="numeric" value={confirmAid} onChange={(event) => setConfirmAid(event.target.value)} placeholder={String(account.aid)} /></label>{!moderation?.canRestoreManualBan && <label><span>{t("admin.ban.reason")}</span><input maxLength={500} value={reason} onChange={(event) => setReason(event.target.value)} /></label>}<button type="button" className="ghost-button admin-danger" disabled={busy || Number(confirmAid) !== account.aid || (!moderation?.canRestoreManualBan && !reason.trim())} onClick={() => moderation?.canRestoreManualBan ? mutate("/api/admin/bans/restore", "POST", { aid: account.aid, confirmAid: Number(confirmAid) }) : mutate("/api/admin/bans", "POST", { aid: account.aid, confirmAid: Number(confirmAid), reason })}>{t(moderation?.canRestoreManualBan ? "admin.ban.restore" : "admin.ban.confirm")}</button></div>}
  </div>;
}

function healthPercent(value: number, total: number, lang: string): string {
  return new Intl.NumberFormat(lang === "ru" ? "ru-RU" : "en-US", { maximumFractionDigits: 2 }).format(total > 0 ? value / total * 100 : 0) + "%";
}

function healthLatency(value: number | null, t: T): string {
  return value == null ? t("common.notAvailable") : t("admin.health.milliseconds", { n: formatNumber(value) });
}

function healthOperationLabel(operation: string, t: T): string {
  const known = ["player_profile", "player_search", "average", "average_cohort", "baseline", "average_achievements", "risk_evaluation"];
  return known.includes(operation) ? t("admin.health.operation." + operation) : t("admin.health.operation.other");
}

function healthModeLabel(mode: string | null, t: T): string {
  return mode && ["regular", "pve", "arena", "seasonal"].includes(mode) ? t("admin.mode." + mode) : t("admin.health.allModes");
}

function healthVariantLabel(variant: HealthOperationVariant, t: T): string {
  const source = variant.source && ["stored", "upstream", "cache", "index", "publication", "dynamic"].includes(variant.source)
    ? t("admin.health.source." + variant.source) : t("common.notAvailable");
  const cache = variant.cache && ["hit", "miss", "bypass"].includes(variant.cache)
    ? t("admin.health.cache." + variant.cache) : t("common.notAvailable");
  const force = variant.force === null ? t("common.notAvailable")
    : t(variant.force ? "admin.health.force.manual" : "admin.health.force.normal");
  return t("admin.health.variant", {
    source, cache, force, n: variant.requests,
    p50: healthLatency(variant.p50Ms, t), p95: healthLatency(variant.p95Ms, t),
  });
}

function healthPhaseLabel(phase: HealthPhase, t: T): string {
  return t("admin.health.phaseLine", {
    phase: t("admin.health.phase." + phase.phase),
    p50: healthLatency(phase.p50Ms, t),
    p95: healthLatency(phase.p95Ms, t),
    n: phase.samples,
  });
}

function healthStageLabel(stage: string, t: T): string {
  return ["request", "rate_limit", "upstream", "dependency", "storage", "application"].includes(stage)
    ? t("admin.health.stage." + stage) : t("admin.health.stage.unknown");
}

/** Chart-scale latency split into its number and unit so the unit can be dimmed. Each chip
 *  picks its own unit from its own value, which is what the value itself calls for. */
function healthLatencyParts(value: number | null, locale: string, t: T): { value: string; unit: string } | null {
  if (value == null) return null;
  const seconds = Math.abs(value) >= 1000;
  const amount = new Intl.NumberFormat(locale, { minimumFractionDigits: 1, maximumFractionDigits: 1 }).format(seconds ? value / 1000 : value);
  return { value: amount, unit: seconds ? t("admin.health.unitSeconds") : t("admin.health.unitMilliseconds") };
}

/** One unit for a whole axis, taken from its maximum, so labels never mix ms and seconds.
 *  The unit is decided here and applied to the number directly: routing it back through
 *  `healthLatencyParts` would let a label near the boundary re-choose its own unit, and an
 *  axis whose top rounds up past 1000 ms would read in two units. */
function healthLatencyAxisFormat(max: number, locale: string, t: T): (value: number) => string {
  const seconds = max >= 1000;
  const unit = seconds ? t("admin.health.unitSeconds") : t("admin.health.unitMilliseconds");
  const amount = new Intl.NumberFormat(locale, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  return (value: number) => `${amount.format(seconds ? value / 1000 : value)} ${unit}`;
}

/** Bucket width as a compact duration, matching the widths the server buckets by. */
function healthBucketLabel(ms: number, locale: string, t: T): string {
  if (!(ms > 0)) return t("common.notAvailable");
  const count = new Intl.NumberFormat(locale).format(ms < 3_600_000 ? Math.round(ms / 60_000) : Math.round(ms / 3_600_000));
  return ms < 3_600_000 ? t("admin.health.durationMinutes", { n: count }) : t("admin.health.durationHours", { n: count });
}

/** Round the top label up to a readable 1/2/2.5/5 step, so a 44 s outlier cannot set the scale. */
function healthNiceMax(rawMax: number, divisions: number): number {
  const target = Math.max(rawMax, 0) / divisions;
  if (target <= 0) return divisions;
  const magnitude = 10 ** Math.floor(Math.log10(target));
  const normalized = target / magnitude;
  const nice = normalized <= 1 ? 1 : normalized <= 2 ? 2 : normalized <= 2.5 ? 2.5 : normalized <= 5 ? 5 : 10;
  // toPrecision drops the float noise of the power-of-ten step, which would print
  // as duplicate one-decimal gridline labels.
  return Number((nice * magnitude * divisions).toPrecision(6));
}

function healthBucketTime(value: number, lang: string, withDate = false): string {
  return new Date(value).toLocaleString(lang === "ru" ? "ru-RU" : "en-US", withDate
    ? { timeZone: "Europe/Moscow", day: "2-digit", month: "short" }
    : { timeZone: "Europe/Moscow", hour: "2-digit", minute: "2-digit" });
}

/** Zone name in the same zone the clock is rendered in, so the two cannot disagree. */
function healthZoneName(value: number): string {
  return new Intl.DateTimeFormat(undefined, { timeZone: "Europe/Moscow", timeZoneName: "short" }).formatToParts(new Date(value)).find((part) => part.type === "timeZoneName")?.value ?? "";
}

type HealthLatencySeries = { key: "p50Ms" | "p95Ms" | "p99Ms"; tone: "p50" | "p95" | "p99" };

const HEALTH_LATENCY_SERIES: readonly HealthLatencySeries[] = [{ key: "p50Ms", tone: "p50" }, { key: "p95Ms", tone: "p95" }, { key: "p99Ms", tone: "p99" }];

/** Latest non-null value of a percentile, so a chip agrees with the line's end marker. */
function healthLatest(points: HealthSeriesPoint[], key: "p50Ms" | "p95Ms" | "p99Ms" | "p999Ms"): number | null {
  for (let index = points.length - 1; index >= 0; index -= 1) {
    const value = points[index][key];
    if (value != null) return value;
  }
  return null;
}

/** Slowest request anywhere in the window, so an outlier stays visible next to the percentiles. */
function healthSlowest(points: HealthSeriesPoint[]): number | null {
  const values = points.flatMap((point) => point.maxMs == null ? [] : [point.maxMs]);
  return values.length ? Math.max(...values) : null;
}

export function HealthSeriesCharts({ points, bucketMs, lang, t, onShowTable, latencyOnly = false, referenceMs = null }: { points: HealthSeriesPoint[]; bucketMs: number; lang: string; t: T; onShowTable: () => void; latencyOnly?: boolean; referenceMs?: number | null }) {
  // useId keeps the gradient ids unique when the panel mounts more than once, so
  // its characters have to survive a `url(#...)` reference.
  const gradientId = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const [latencyOpen, setLatencyOpen] = useState(true);
  const [volumeOpen, setVolumeOpen] = useState(true);
  if (!points.length) return <Empty t={t} />;
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const firstAt = points[0].at;
  const lastAt = points.at(-1)!.at;
  const span = Math.max(1, lastAt - firstAt);
  // The y axis labels sit in their own gutter on the left, so the plot starts at 16.
  const left = 16;
  const right = 99;
  const top = 6;
  const bottom = 43;
  const chartHeight = 58;
  const divisions = 3;
  const xFor = (at: number) => points.length === 1 ? (left + right) / 2 : left + (at - firstAt) / span * (right - left);
  const yFor = (value: number, max: number) => bottom - Math.min(max, Math.max(0, value)) / max * (bottom - top);
  // Only the top line sets the scale; p99.9 and the slowest request stay off it.
  const reference = referenceMs != null && Number.isFinite(referenceMs) && referenceMs > 0 ? referenceMs : null;
  const latencyPeak = Math.max(reference ?? 0, ...points.map((point) => point.p99Ms ?? point.p95Ms ?? point.p50Ms ?? 0));
  const latencyMax = healthNiceMax(latencyPeak, divisions);
  // Counts stay whole, so the volume labels never show a fraction of a request.
  const volumeStep = Math.max(1, Math.ceil(healthNiceMax(Math.max(1, ...points.flatMap((point) => [point.requests, point.problems])), divisions) / divisions));
  const volumeMax = volumeStep * divisions;
  const gridLines = [0, 1, 2, 3].map((index) => bottom - index / divisions * (bottom - top));
  // A bucket with no successful request repeats the previous value, so one quiet
  // bucket cannot cut a band in two. Each series remembers the index it starts at.
  const raw = HEALTH_LATENCY_SERIES.map((series) => {
    const start = Math.max(0, points.findIndex((point) => point[series.key] != null));
    let carried: number | null = null;
    const track: { x: number; y: number }[] = [];
    for (let index = start; index < points.length; index += 1) {
      const value = points[index][series.key];
      if (value != null) carried = value;
      if (carried != null) track.push({ x: xFor(points[index].at), y: yFor(carried, latencyMax) });
    }
    return { ...series, start, track };
  });
  // A band needs both edges on the same buckets, so trim every series back to the
  // last one to start rather than losing the whole fill over a leading gap.
  const from = Math.max(...raw.map((series) => series.start));
  const tracks = raw.map((series) => ({ ...series, points: series.track.slice(from - series.start) }));
  // Each band fills from its own line down to the one below it: p99 over p95 over p50 over the baseline.
  const band = (upper: { x: number; y: number }[], lower: { x: number; y: number }[]) => upper.length < 2 || lower.length !== upper.length
    ? null
    : `M${upper.map((point) => `${point.x},${point.y}`).join("L")}L${lower.map((point) => `${point.x},${point.y}`).reverse().join("L")}Z`;
  const baseline = tracks[0].points.map((point) => ({ x: point.x, y: bottom }));
  const bands = tracks.map((series, index) => ({ ...series, d: band(series.points, index === 0 ? baseline : tracks[index - 1].points) }));
  const volumeTrack = (key: "requests" | "problems") => points.map((point) => `${xFor(point.at)},${yFor(point[key], volumeMax)}`).join(" ");
  const grid = <>{gridLines.map((y, index) => <line key={y} className={`admin-chart__grid${index === 0 ? "" : " admin-chart__grid--dashed"}`} x1={left} x2={right} y1={y} y2={y} />)}</>;
  const yAxis = (max: number, format: (value: number) => string) => <div className="admin-chart-overlay" aria-hidden="true">{gridLines.map((y, index) => <span key={y} className="admin-chart__axis" style={{ top: `${y / chartHeight * 100}%` }}>{format(index / divisions * max)}</span>)}</div>;
  // Clock ticks: every three hours over a day, then daily, weekly, and monthly.
  const tickStep = span <= 2 * 86_400_000 ? 3 * 3_600_000 : span <= 14 * 86_400_000 ? 86_400_000 : span <= 60 * 86_400_000 ? 7 * 86_400_000 : 30 * 86_400_000;
  const tickTimes: number[] = [];
  for (let at = Math.ceil(firstAt / tickStep) * tickStep; at <= lastAt; at += tickStep) tickTimes.push(at);
  const ticks = tickTimes.length > 1 ? tickTimes : points.length === 1 ? [firstAt] : [firstAt, lastAt];
  const withDate = tickStep >= 86_400_000;
  const xAxis = <div className="admin-chart-axis admin-health-chart__axis-x" aria-hidden="true">{ticks.map((at) => {
    const x = (xFor(at) - left) / (right - left) * 100;
    return <span key={at} style={{ left: `${x}%`, transform: `translateX(${x <= 0 ? "0" : x >= 100 ? "-100%" : "-50%"})` }}>{healthBucketTime(at, lang, withDate)}</span>;
  })}</div>;
  const clock = <p className="admin-health-chart__clock"><b>{healthBucketTime(lastAt, lang)}</b>{" "}<span>{healthZoneName(lastAt)}</span><small>{t("admin.health.resolution", { n: healthBucketLabel(bucketMs, locale, t) })}</small></p>;
  const historyPath = (key: HealthLatencySeries["key"]) => {
    let previous: number | null = null;
    return points.map((point) => {
      const value = point[key];
      if (value == null) { previous = null; return ""; }
      const command = previous == null || point.at - previous > bucketMs ? "M" : "L";
      previous = point.at;
      return `${command}${xFor(point.at)},${yFor(value, latencyMax)}`;
    }).join("");
  };
  const latestValue = (key: "p50Ms" | "p95Ms" | "p99Ms" | "p999Ms") => latencyOnly ? points.at(-1)?.[key] ?? null : healthLatest(points, key);
  const chip = (tone: string, label: string, value: number | null, note?: string) => {
    const parts = healthLatencyParts(value, locale, t);
    return <div key={tone} className="admin-health-chart__chip" title={note}><dt><span className={`admin-health-chart__dot admin-health-chart__dot--${tone}`} aria-hidden="true" />{label}:</dt><dd>{parts ? <>{parts.value}<span className="admin-health-chart__unit">{parts.unit}</span></> : t("common.notAvailable")}{reference !== null && ["p50", "p95", "p99"].includes(tone) && <small className="admin-health-chart__comparison">{healthReferenceRatio(value, reference, lang, t)}</small>}{note && <span className="sr-only">{note}</span>}</dd></div>;
  };
  const heading = (label: string, open: boolean, toggle: () => void) => <h2 className="admin-health-chart__heading"><button type="button" className="admin-health-chart__title" aria-expanded={open} onClick={toggle}>{label}<i className="admin-health-chart__chevron" aria-hidden="true" /></button></h2>;
  return <div className={`admin-health-chart-grid${latencyOnly ? " admin-health-chart-grid--single" : ""}`}>
    <section className="data-panel admin-panel admin-health-chart">
      <div className="admin-health-chart__head">{heading(t("admin.health.latencyChart"), latencyOpen, () => setLatencyOpen(!latencyOpen))}<button type="button" className="admin-health-chart__action" onClick={onShowTable}>{t("admin.health.queryInsights")}</button></div>
      <p className="admin-chart-description">{t(latencyOnly ? "admin.health.timeline.description" : "admin.health.latencyChartDescription")}</p>
      {latencyOpen && <>
      <div className="admin-health-chart__summary"><dl className="admin-health-chart__chips">
        {HEALTH_LATENCY_SERIES.map((series) => chip(series.tone, t("admin.health." + series.key.replace("Ms", "Short")), latestValue(series.key)))}
        {(!latencyOnly || points.some((point) => point.p999Ms != null)) && chip("p999", t("admin.health.p999Short"), latestValue("p999Ms"))}
        {chip("max", t("admin.health.maxShort"), healthSlowest(points), t("admin.health.maxShortTitle"))}
        {reference !== null && chip("reference", t("admin.health.timeline.reference"), reference)}
      </dl>{clock}</div>
      <div className="admin-health-chart-stage"><svg viewBox="0 0 100 58" preserveAspectRatio="none" aria-hidden="true"><defs>{HEALTH_LATENCY_SERIES.map((series) => <linearGradient key={series.tone} id={`${gradientId}-${series.tone}`} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" style={{ stopColor: `var(--health-${series.tone})` }} stopOpacity=".34" /><stop offset="100%" style={{ stopColor: `var(--health-${series.tone})` }} stopOpacity="0" /></linearGradient>)}</defs>
        {grid}
        {latencyOnly ? HEALTH_LATENCY_SERIES.map((series) => <path key={series.tone} className={`admin-health-chart__line admin-health-chart__line--${series.tone}`} d={historyPath(series.key)} />) : <>
          {bands.map((series) => series.d && <path key={series.tone} className="admin-health-chart__band" fill={`url(#${gradientId}-${series.tone})`} d={series.d} />)}
          {tracks.map((series) => <polyline key={series.tone} className={`admin-health-chart__line admin-health-chart__line--${series.tone}`} points={series.points.map((point) => `${point.x},${point.y}`).join(" ")} />)}
        </>}
        {reference !== null && <line className="admin-health-chart__reference" x1={left} x2={right} y1={yFor(reference, latencyMax)} y2={yFor(reference, latencyMax)} />}
      </svg>
        {/* The unit follows the data, not the rounded axis top, so a sub-second p99
            still reads in milliseconds instead of flipping to seconds at 1500 ms. */}
        {yAxis(latencyMax, healthLatencyAxisFormat(latencyPeak, locale, t))}
        {HEALTH_LATENCY_SERIES.map((series) => {
          const last = latencyOnly ? points.at(-1)?.[series.key] : healthLatest(points, series.key);
          return last != null && <span key={series.tone} className={`admin-health-chart__marker admin-health-chart__marker--${series.tone}`} style={{ left: `${xFor(lastAt)}%`, top: `${yFor(last, latencyMax) / chartHeight * 100}%` }} />;
        })}
        {latencyOnly && HEALTH_LATENCY_SERIES.flatMap((series) => points.slice(0, -1).map((point, index) => {
          const value = point[series.key];
          if (value == null) return null;
          const previous = points[index - 1];
          const next = points[index + 1];
          const joinedBefore = previous?.[series.key] != null && point.at - previous.at <= bucketMs;
          const joinedAfter = next?.[series.key] != null && next.at - point.at <= bucketMs;
          // An isolated SVG move has no visible stroke. Keep sparse measurements
          // visible without drawing a line across unmeasured intervals.
          return !joinedBefore && !joinedAfter && <span key={`${series.tone}-${point.at}`} className={`admin-health-chart__sample admin-health-chart__marker--${series.tone}`} style={{ left: `${xFor(point.at)}%`, top: `${yFor(value, latencyMax) / chartHeight * 100}%` }} />;
        }))}
      </div>
      {xAxis}
      </>}
    </section>
    {!latencyOnly && <section className="data-panel admin-panel admin-health-chart">
      <div className="admin-health-chart__head">{heading(t("admin.health.volumeChart"), volumeOpen, () => setVolumeOpen(!volumeOpen))}</div>
      <p className="admin-chart-description">{t("admin.health.volumeChartDescription")}</p>
      {volumeOpen && <>
      <div className="admin-health-chart-stage"><svg viewBox="0 0 100 58" preserveAspectRatio="none" aria-hidden="true">
        {grid}
        <polyline className="admin-health-chart__line admin-health-chart__line--requests" points={volumeTrack("requests")} />
        <polyline className="admin-health-chart__line admin-health-chart__line--problems" points={volumeTrack("problems")} />
      </svg>
        {yAxis(volumeMax, formatNumber)}
      </div>
      <div className="admin-chart-legend"><span><i className="admin-chart-legend__swatch admin-health-chart__swatch--requests" />{t("admin.health.requests")}</span><span><i className="admin-chart-legend__swatch admin-health-chart__swatch--problems" />{t("admin.health.problems")}</span></div>
      {xAxis}
      </>}
    </section>}
  </div>;
}

type HealthComparisonRow = { key: string; label: string; samples: number; p50: number | null; p95: number | null; p99: number | null; series?: HealthSeriesPoint[] };

// Browser document targets: https://web.dev/articles/{ttfb,fcp,lcp}.
// API and background defaults below are editable display budgets, not measured
// averages of other sites. They never change request or worker configuration.
const BROWSER_LATENCY_REFERENCES: Record<string, number> = { ttfb: 800, fcp: 1800, lcp: 2500, api_total: 1000 };

function healthReferenceRatio(value: number | null, reference: number | null, lang: string, t: T): string {
  if (value == null || !Number.isFinite(value)) return t("common.notAvailable");
  if (reference == null) return t("admin.health.comparison.noReference");
  const ratio = value / reference;
  if (!Number.isFinite(ratio)) return t("common.notAvailable");
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const n = ratio > 0 && ratio < .01 ? `<${localeNumberFormat(locale, { maximumFractionDigits: 2 }).format(.01)}` : localeNumberFormat(locale, { maximumFractionDigits: 2 }).format(ratio);
  return ratio > 1 ? t("admin.health.comparison.above." + new Intl.PluralRules(locale).select(ratio), { n }) : t("admin.health.comparison.within", { n });
}

export function HealthLatencyComparison({ rows, referenceKey, defaultReferenceMs, bucketMs = 300_000, lang, t }: { rows: HealthComparisonRow[]; referenceKey: string; defaultReferenceMs: number | null; bucketMs?: number; lang: string; t: T }) {
  const [selectedKeys, setSelectedKeys] = useState<Record<string, string>>({});
  const [references, setReferences] = useState<Record<string, string>>({});
  const table = useRef<HTMLDetailsElement>(null);
  const id = useId();
  const selected = rows.find((row) => row.key === selectedKeys[referenceKey]) ?? rows[0];
  const points = selected?.series ?? [];
  const defaultReference = defaultReferenceMs != null && Number.isFinite(defaultReferenceMs) && defaultReferenceMs > 0 && defaultReferenceMs <= 3_600_000 ? String(defaultReferenceMs) : "";
  const rawReference = references[referenceKey] ?? defaultReference;
  const parsed = rawReference.trim() === "" ? NaN : Number(rawReference);
  const reference = Number.isFinite(parsed) && parsed > 0 && parsed <= 3_600_000 ? parsed : null;
  const showTable = () => { if (table.current) { table.current.open = true; table.current.scrollIntoView({ block: "start" }); table.current.querySelector("summary")?.focus(); } };
  return <div className="admin-health-comparison">
    <div className="admin-health-comparison__controls">
      <label htmlFor={`${id}-group`}>{t("admin.health.timeline.group")}<select id={`${id}-group`} value={selected?.key ?? ""} disabled={!rows.length} onChange={(event) => setSelectedKeys((previous) => ({ ...previous, [referenceKey]: event.target.value }))}>{rows.map((row) => <option key={row.key} value={row.key}>{row.label}</option>)}</select></label>
      <label htmlFor={`${id}-reference`}>{t("admin.health.comparison.reference")}<input id={`${id}-reference`} type="number" min="0.001" max="3600000" step="any" inputMode="decimal" value={rawReference} onChange={(event) => setReferences((previous) => ({ ...previous, [referenceKey]: event.target.value }))} /></label>
    </div>
    <p className="admin-chart-description">{t("admin.health.comparison.description")}</p>
    {points.length ? <>
      <HealthSeriesCharts points={points} bucketMs={bucketMs} lang={lang} t={t} onShowTable={showTable} latencyOnly referenceMs={reference} />
      <details className="admin-health-operation-table" ref={table}><summary>{t("admin.health.timeline.table")}</summary><div className="admin-health-table-wrap"><table className="admin-health-table"><thead><tr><th scope="col">{t("admin.monitoring.table.time")}</th><th scope="col">{t("admin.health.browser.samples")}</th>{["p50", "p95", "p99"].map((key) => <th key={key} scope="col">{t("admin.health." + key + "Short")}</th>)}<th scope="col">{t("admin.health.maxShort")}</th></tr></thead><tbody>{points.map((point) => <tr key={point.at}><th scope="row">{formatDate(point.at, lang, t)}</th><td>{formatNumber(point.requests)}</td><td>{healthLatency(point.p50Ms, t)}</td><td>{healthLatency(point.p95Ms, t)}</td><td>{healthLatency(point.p99Ms, t)}</td><td>{healthLatency(point.maxMs, t)}</td></tr>)}</tbody></table></div></details>
    </> : <>
      <p className="admin-notice">{t(selected ? "admin.health.timeline.unavailable" : "admin.health.browser.noSamples")}</p>
      {selected && <dl className="admin-health-chart__chips">{(["p50", "p95", "p99"] as const).map((key) => <div key={key} className="admin-health-chart__chip"><dt>{t("admin.health." + key + "Short")}</dt><dd>{healthLatency(selected[key], t)}<small className="admin-health-chart__comparison">{healthReferenceRatio(selected[key], reference, lang, t)}</small></dd></div>)}</dl>}
    </>}
  </div>;
}

function BrowserHealthPanel({ diagnostics, lang, t }: { diagnostics?: HealthDiagnostics; lang: string; t: T }) {
  const [metric, setMetric] = useState<string>("api_total");
  const selectId = useId();
  const browser = diagnostics?.browser;
  const rows = (browser?.metrics ?? []).filter((row) => row.metric === metric).sort((a, b) => b.p95 - a.p95);
  return <section id="health-user" className="admin-stack admin-health-group" tabIndex={-1} aria-labelledby="health-user-title">
    <div><h2 id="health-user-title" className="section-heading">{t("admin.health.group.user")}</h2><p className="admin-chart-description">{t("admin.health.userDescription")}</p></div>
    {!browser?.available ? <p className="admin-notice">{t("admin.health.browser.unavailable")}</p> : <div className="data-panel admin-panel">
      <p className="admin-chart-description">{t("admin.health.browser.coverage", { n: formatNumber(browser.samples), date: formatDate(browser.lastSampleAt, lang, t) })}</p>
      <label className="admin-health-selector" htmlFor={selectId}>{t("admin.health.browser.metric")}<select id={selectId} value={metric} onChange={(event) => setMetric(event.target.value)}>{BROWSER_METRICS.map((key) => <option key={key} value={key}>{t("admin.health.browser.metric." + key)}</option>)}</select></label>
      <p className="admin-chart-description">{t(metric.startsWith("api_") ? "admin.health.browser.apiNote" : "admin.health.browser.documentNote")}</p>
      <HealthLatencyComparison rows={rows.map((row) => ({ ...row, key: `${row.path}-${row.endpoint ?? "document"}`, label: `${row.path} · ${row.endpoint ? t("admin.health.browser.endpoint." + row.endpoint) : t("admin.health.browser.document")}`, series: row.series?.map((point) => ({ at: point.at, requests: point.samples, problems: 0, p50Ms: point.p50, p95Ms: point.p95, p99Ms: point.p99, p999Ms: null, maxMs: point.max })) }))} bucketMs={browser.bucketMs} referenceKey={`browser:${metric}`} defaultReferenceMs={BROWSER_LATENCY_REFERENCES[metric] ?? null} lang={lang} t={t} />
      {rows.length ? <div className="admin-health-table-wrap admin-health-browser-scroll"><table className="admin-health-table admin-health-browser-table"><thead><tr>
        <th scope="col">{t("admin.health.browser.page")}</th><th scope="col">{t("admin.health.browser.endpoint")}</th><th scope="col">{t("admin.health.browser.samples")}</th>
        <th scope="col">{t("admin.health.p50Short")}</th><th scope="col">{t("admin.health.p95Short")}</th><th scope="col">{t("admin.health.p99Short")}</th><th scope="col">{t("admin.health.maxShort")}</th>
      </tr></thead><tbody>{rows.map((row) => <tr key={`${row.path}-${row.endpoint ?? "document"}`}>
        <th scope="row"><code>{row.path}</code></th><td>{row.endpoint && BROWSER_ENDPOINTS.some((endpoint) => endpoint === row.endpoint) ? t("admin.health.browser.endpoint." + row.endpoint) : t("admin.health.browser.document")}</td><td>{formatNumber(row.samples)}{row.samples < 100 && <span className="admin-health-confidence" title={t("admin.health.lowConfidence")}>*</span>}</td>
        <td>{healthLatency(row.p50, t)}</td><td>{healthLatency(row.p95, t)}</td><td>{healthLatency(row.p99, t)}</td><td>{healthLatency(row.max, t)}</td>
      </tr>)}</tbody></table></div> : <p className="admin-empty">{t("admin.health.browser.noSamples")}</p>}
      <p className="admin-chart-description">{t("admin.health.browser.limits")}</p>
    </div>}
  </section>;
}

function runtimeMetric(sample: unknown, ...path: string[]): number | null {
  let value = sample;
  for (const key of path) {
    if (!value || typeof value !== "object" || Array.isArray(value)) return null;
    value = (value as Record<string, unknown>)[key];
  }
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function RuntimeHealthPanel({ runtime, lang, t }: { runtime?: HealthDiagnostics["runtime"]; lang: string; t: T }) {
  const sample = runtime?.available ? runtime.latest : null;
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  const cpu = runtimeMetric(sample, "cpuPercent");
  const rss = runtimeMetric(sample, "memory", "rss");
  return <section className="data-panel admin-panel"><h3 className="section-heading">{t("admin.health.runtime.heading")}</h3>
    {!sample ? <p className="admin-notice">{t("admin.health.runtime.unavailable")}</p> : <>
      <p className="admin-chart-description">{t("admin.health.runtime.scope", { n: runtime?.sampleCount ?? 0, limit: runtime?.retentionSamples ?? 120, date: formatDate(runtimeMetric(sample, "at"), lang, t), window: healthLatency(runtimeMetric(sample, "windowMs"), t) })}</p>
      <div className="admin-metrics admin-metrics--small">
        <StatCard label={t("admin.health.runtime.loopP99")} value={healthLatency(runtimeMetric(sample, "eventLoop", "p99Ms"), t)} />
        <StatCard label={t("admin.health.runtime.loopMax")} value={healthLatency(runtimeMetric(sample, "eventLoop", "maxMs"), t)} />
        <StatCard label={t("admin.health.runtime.cpu")} value={cpu == null ? t("common.notAvailable") : formatPercent(cpu, locale)} />
        <StatCard label={t("admin.health.runtime.rss")} value={rss == null ? t("common.notAvailable") : formatBytes(rss, locale, t)} />
      </div>
    </>}
  </section>;
}

function VpsHealthPanel({ diagnostics, lang, t }: { diagnostics?: HealthDiagnostics; lang: string; t: T }) {
  const system = diagnostics?.system;
  const data = system?.available ? system.data : null;
  const latest = data?.latest;
  const locale = lang === "ru" ? "ru-RU" : "en-US";
  return <section id="health-vps" className="admin-stack admin-health-group" tabIndex={-1} aria-labelledby="health-vps-title">
    <div><h2 id="health-vps-title" className="section-heading">{t("admin.health.group.vps")}</h2><p className="admin-chart-description">{t("admin.health.vpsDescription")}</p></div>
    {!latest || !data || !system ? <p className="admin-notice">{t(system?.configured === false ? "admin.monitoring.notConfigured" : "admin.monitoring.storageUnavailable")}</p> : <>
      <p className="admin-notice">{t("admin.health.vps.sample", { date: formatDate(latest.at, lang, t) })}{diagnostics && diagnostics.to - latest.at > 180_000 && <> {t("admin.monitoring.stale")}</>}</p>
      <div className="admin-metrics admin-metrics--small">
        <StatCard label={t("admin.monitoring.cpu")} value={latest.cpuPercent == null ? t("common.notAvailable") : formatPercent(latest.cpuPercent, locale)} />
        <StatCard label={t("admin.monitoring.memory")} value={formatPercent(latest.memoryPercent, locale)} />
        <StatCard label={t("admin.health.vps.swap")} value={latest.swapPercent == null ? t("common.notAvailable") : formatPercent(latest.swapPercent, locale)} />
        <StatCard label={t("admin.health.vps.diskAvailable")} value={formatBytes(latest.diskAvailableBytes, locale, t)} />
      </div>
      <details className="data-panel admin-monitoring-table"><summary>{t("admin.health.vps.details")}</summary><SystemMonitoringPanel data={{ ...data, available: true, configured: system?.configured ?? false }} lang={lang} t={t} /></details>
    </>}
  </section>;
}

function HealthOperationsPanel({ operations, heading, description, kind, bucketMs, lang, t }: { operations: Health["operations"]; heading: string; description: string; kind: "api" | "background"; bucketMs: number; lang: string; t: T }) {
  return <section className="data-panel admin-panel"><h2 className="section-heading">{t(heading)}</h2><p className="admin-chart-description">{t(description)}</p><HealthLatencyComparison rows={operations.map((operation) => ({ key: `${operation.operation}-${operation.mode ?? "all"}`, label: `${healthOperationLabel(operation.operation, t)} · ${healthModeLabel(operation.mode, t)}`, samples: operation.requests, p50: operation.p50Ms, p95: operation.p95Ms, p99: operation.p99Ms, series: operation.series }))} bucketMs={bucketMs} referenceKey={kind} defaultReferenceMs={kind === "api" ? 100 : 1000} lang={lang} t={t} /><details className="admin-health-operation-table"><summary>{t("admin.health.comparison.operationTable")}</summary><div className="admin-health-table-wrap"><table className="admin-health-table"><thead><tr><th scope="col">{t("admin.health.table.operation")}</th><th scope="col">{t("admin.health.table.mode")}</th><th scope="col">{t("admin.health.table.requests")}</th><th scope="col">{t("admin.health.table.success")}</th><th scope="col">{t("admin.health.table.server5xx")}</th><th scope="col">{t("admin.health.p50Short")}</th><th scope="col">{t("admin.health.p95Short")}</th><th scope="col">{t("admin.health.p99Short")}</th><th scope="col">{t("admin.health.table.lastSuccess")}</th><th scope="col">{t("admin.health.table.lastIssue")}</th></tr></thead><tbody>{operations.map((operation) => <tr key={`${operation.operation}-${operation.mode ?? "all"}`}><th scope="row">{healthOperationLabel(operation.operation, t)}{(operation.variants.length > 0 || operation.phases.length > 0) && <details className="admin-health-operation-details"><summary>{t("admin.health.operationDetails")}</summary>{operation.variants.map((variant, index) => <small key={`${variant.source}-${variant.cache}-${String(variant.force)}-${index}`}>{healthVariantLabel(variant, t)}</small>)}{operation.phases.map((phase) => <small key={phase.phase}>{healthPhaseLabel(phase, t)}</small>)}</details>}</th><td>{healthModeLabel(operation.mode, t)}</td><td>{formatNumber(operation.requests)}</td><td>{healthPercent(operation.success, operation.requests, lang)}</td><td>{formatNumber(operation.serverErrors)}</td><td>{healthLatency(operation.p50Ms, t)}</td><td>{healthLatency(operation.p95Ms, t)}</td><td>{healthLatency(operation.p99Ms, t)}{operation.requests < 100 && <span className="admin-health-confidence" title={t("admin.health.lowConfidence")}>*</span>}</td><td>{formatDate(operation.lastSuccessAt, lang, t)}</td><td>{formatDate(operation.lastIssueAt, lang, t)}</td></tr>)}</tbody></table></div></details></section>;
}

export function HealthPanel({ summary, lang, t, audit, auditBusy, auditError, onRunAudit }: { summary: AdminReport | null; lang: string; t: T; audit: DataAudit | null; auditBusy: boolean; auditError: string; onRunAudit: () => Promise<void> }) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "error">("idle");
  const seriesTable = useRef<HTMLDetailsElement>(null);
  const health = summary?.health;
  if (!health || !summary) return <div className="admin-stack"><div className="admin-notice admin-notice--error" role="alert">{t("admin.warning.storage")}</div><DataAuditPanel audit={audit} auditBusy={auditBusy} auditError={auditError} onRunAudit={onRunAudit} lang={lang} t={t} /></div>;
  const cached = health.cacheHits + health.cacheMisses;
  const publications = summary.averagePublications ?? [];
  const values: Array<[string, string]> = [
    ["requests", formatNumber(health.requests)],
    ["successRate", healthPercent(health.success, health.requests, lang)],
    ["serverErrorRate", healthPercent(health.serverErrors, health.requests, lang)],
    ["p50", healthLatency(health.p50Ms, t)],
    ["p95", healthLatency(health.p95Ms, t)],
    ["p99", healthLatency(health.p99Ms, t)],
    ["cacheHitRate", healthPercent(health.cacheHits, cached, lang)],
    ["rateLimited", formatNumber(health.rateLimited)],
  ];
  const copyReport = async () => {
    try { await navigator.clipboard.writeText(healthReport(summary)); setCopyState("copied"); }
    catch { setCopyState("error"); }
  };
  // The panel's own "view all" chip opens the series table instead of dead-ending.
  const showSeriesTable = () => {
    if (!seriesTable.current) return;
    seriesTable.current.open = true;
    seriesTable.current.scrollIntoView({ block: "start" });
    // Revealing content off-screen is invisible to a keyboard or screen reader
    // user unless focus follows it.
    seriesTable.current.querySelector("summary")?.focus();
  };
  const statusDescription = health.status === "healthy" && health.recentIssueCount > 0
    ? t("admin.health.status.recovered", { n: health.recentIssueCount })
    : t("admin.health.status." + health.status + "Description", { active: health.activeIssueCount, recent: health.recentIssueCount });
  return <div className="admin-stack">
    <section className={`admin-health-status admin-health-status--${health.status}`} aria-live="polite"><div><p className="admin-health-status__eyebrow">{t("admin.health.currentStatus")}</p><h2>{t("admin.health.status." + health.status)}</h2><p>{statusDescription}</p>{health.statusSinceAt && <small>{t("admin.health.status.since", { date: formatDate(health.statusSinceAt, lang, t) })}</small>}</div><div className="admin-health-report"><button type="button" className="ghost-button" onClick={() => { void copyReport(); }}>{t("admin.health.copyReport")}</button><span role="status">{copyState === "copied" ? t("admin.health.reportCopied") : copyState === "error" ? t("admin.health.reportError") : t("admin.health.reportSafe")}</span></div></section>
    <nav className="admin-health-nav" aria-label={t("admin.health.group.navigation")}>{(["user", "site", "background", "vps"] as const).map((group) => <a key={group} href={`#health-${group}`}>{t("admin.health.group." + group)}</a>)}</nav>
    <BrowserHealthPanel diagnostics={summary.diagnostics} lang={lang} t={t} />
    <section id="health-site" className="admin-stack admin-health-group" tabIndex={-1} aria-labelledby="health-site-title">
    <div><h2 id="health-site-title" className="section-heading">{t("admin.health.group.site")}</h2><p className="admin-chart-description">{t("admin.health.siteDescription")}</p></div>
    <p className="admin-notice">{t("admin.health.scope")}</p>
    <div className="admin-metrics admin-health-metrics">{values.map(([key, value]) => <StatCard key={key} label={t("admin.health." + key)} value={value} />)}</div>
    {health.requests > 0 && health.requests < 100 && <p className="admin-notice">{t("admin.health.p99LowConfidence", { n: health.requests })}</p>}
    <HealthSeriesCharts points={health.series ?? []} bucketMs={health.bucketMs} lang={lang} t={t} onShowTable={showSeriesTable} />
    <HealthOperationsPanel operations={health.operations.filter((operation) => healthOperationEntry(operation.operation) === "api")} heading="admin.health.operationsHeading" description="admin.health.operationsDescription" kind="api" bucketMs={health.bucketMs} lang={lang} t={t} />
    <RuntimeHealthPanel runtime={summary.diagnostics?.runtime} lang={lang} t={t} />
    <section className="data-panel admin-panel"><h2 className="section-heading">{t("admin.health.issuesHeading")}</h2><p className="admin-chart-description">{t("admin.health.issuesDescription")}</p>{health.issues.length ? <div className="admin-health-table-wrap"><table className="admin-health-table admin-health-issues"><thead><tr><th scope="col">{t("admin.health.table.state")}</th><th scope="col">{t("admin.health.table.operation")}</th><th scope="col">{t("admin.health.table.aid")}</th><th scope="col">{t("admin.health.table.stage")}</th><th scope="col">{t("admin.health.table.code")}</th><th scope="col">{t("admin.health.table.http")}</th><th scope="col">{t("admin.health.table.count")}</th><th scope="col">{t("admin.health.table.firstSeen")}</th><th scope="col">{t("admin.health.table.lastSeen")}</th><th scope="col">{t("admin.health.table.maxLatency")}</th></tr></thead><tbody>{health.issues.map((issue) => <tr key={`${issue.operation}-${issue.mode}-${issue.aid ?? "all"}-${issue.stage}-${issue.code}-${issue.status}`}><td><span className={`admin-health-issue-badge admin-health-issue-badge--${issue.active ? issue.severity : "resolved"}`}>{t(issue.active ? "admin.health.issue.active" : "admin.health.issue.resolved")}</span></td><th scope="row">{healthOperationLabel(issue.operation, t)}<small>{healthModeLabel(issue.mode, t)}</small></th><td>{issue.aid ?? t("common.notAvailable")}</td><td>{healthStageLabel(issue.stage, t)}</td><td><code>{issue.code}</code></td><td>{issue.status}</td><td>{formatNumber(issue.count)}{issue.activeCount > 0 && <small>{t("admin.health.issue.activeCount", { n: issue.activeCount })}</small>}</td><td>{formatDate(issue.firstSeenAt, lang, t)}</td><td>{formatDate(issue.lastSeenAt, lang, t)}</td><td>{healthLatency(issue.maxLatencyMs, t)}</td></tr>)}</tbody></table></div> : <p className="admin-empty">{t("admin.health.noIssues")}</p>}</section>
    <details className="data-panel admin-monitoring-table" ref={seriesTable}><summary>{t("admin.health.seriesTable")}</summary><div className="admin-monitoring-table__scroll"><table><thead><tr><th scope="col">{t("admin.monitoring.table.time")}</th><th scope="col">{t("admin.health.requests")}</th><th scope="col">{t("admin.health.problems")}</th><th scope="col">{t("admin.health.p50Short")}</th><th scope="col">{t("admin.health.p95Short")}</th><th scope="col">{t("admin.health.p99Short")}</th><th scope="col">{t("admin.health.p999Short")}</th><th scope="col">{t("admin.health.maxShort")}</th></tr></thead><tbody>{health.series.map((point) => <tr key={point.at}><th scope="row">{formatChartDate(point.at, lang)}</th><td>{formatNumber(point.requests)}</td><td>{formatNumber(point.problems)}</td><td>{healthLatency(point.p50Ms, t)}</td><td>{healthLatency(point.p95Ms, t)}</td><td>{healthLatency(point.p99Ms, t)}</td><td>{healthLatency(point.p999Ms, t)}</td><td>{healthLatency(point.maxMs, t)}</td></tr>)}</tbody></table></div></details>
    </section>
    <section id="health-background" className="admin-stack admin-health-group" tabIndex={-1} aria-labelledby="health-background-title">
      <div><h2 id="health-background-title" className="section-heading">{t("admin.health.group.background")}</h2><p className="admin-chart-description">{t("admin.health.backgroundDescription")}</p></div>
      <HealthOperationsPanel operations={health.operations.filter((operation) => healthOperationEntry(operation.operation) === "background")} heading="admin.health.backgroundOperations" description="admin.health.backgroundNote" kind="background" bucketMs={health.bucketMs} lang={lang} t={t} />
    <section className="data-panel admin-panel"><h2 className="section-heading">{t("admin.health.publicationsHeading")}</h2><p className="admin-chart-description">{t("admin.health.publicationsDescription")}</p>{publications.length ? <div className="admin-health-table-wrap"><table className="admin-health-table"><thead><tr><th scope="col">{t("admin.health.publication.scope")}</th><th scope="col">{t("admin.health.table.state")}</th><th scope="col">{t("admin.health.publication.generation")}</th><th scope="col">{t("admin.health.publication.generatedAt")}</th><th scope="col">{t("admin.health.publication.duration")}</th><th scope="col">{t("admin.health.publication.variants")}</th><th scope="col">{t("admin.health.publication.error")}</th></tr></thead><tbody>{publications.map((publication) => <tr key={publication.scope}><th scope="row">{publication.scope}</th><td>{t("admin.health.publication.status." + publication.status)}</td><td>{publication.generation == null ? t("common.notAvailable") : formatNumber(publication.generation)}</td><td>{formatDate(publication.generatedAt, lang, t)}</td><td>{healthLatency(publication.lastDurationMs, t)}</td><td>{formatNumber(publication.variants)}</td><td>{publication.lastError ?? t("common.notAvailable")}</td></tr>)}</tbody></table></div> : <p className="admin-empty">{t("admin.health.publication.empty")}</p>}</section>
    </section>
    <VpsHealthPanel diagnostics={summary.diagnostics} lang={lang} t={t} />
    <section className="data-panel admin-panel"><h2 className="section-heading">{t("admin.health.freshness")}</h2><dl className="admin-health-dates"><div><dt>{t("admin.health.lastSuccess")}</dt><dd>{formatDate(health.lastSuccessAt, lang, t)}</dd></div><div><dt>{t("admin.health.lastEvent")}</dt><dd>{formatDate(summary.freshness?.lastEventAt ?? null, lang, t)}</dd></div><div><dt>{t("admin.health.lastProfile")}</dt><dd>{formatDate(summary.freshness?.lastProfileRequestAt ?? null, lang, t)}</dd></div></dl></section>
    <DataAuditPanel audit={audit} auditBusy={auditBusy} auditError={auditError} onRunAudit={onRunAudit} lang={lang} t={t} />
  </div>;
}

const auditModes = ["regular", "pve", "arena", "pvp-season"] as const;
const auditDatasets = ["index", "updated"] as const;

function auditValue(value: number | null, t: T): string { return value == null ? t("common.notAvailable") : formatNumber(value); }
function auditPercent(value: number | null, lang: string, t: T): string {
  if (value == null) return t("common.notAvailable");
  return t("admin.audit.percent", { n: new Intl.NumberFormat(lang === "ru" ? "ru-RU" : "en-US", { maximumFractionDigits: 2 }).format(value) });
}

function auditDifference(value: number | null, lang: string, t: T): string {
  if (value == null) return t("common.notAvailable");
  const formatted = new Intl.NumberFormat(lang === "ru" ? "ru-RU" : "en-US").format(value);
  return value > 0 ? `+${formatted}` : formatted;
}

function DataAuditPanel({ audit, auditBusy, auditError, onRunAudit, lang, t }: { audit: DataAudit | null; auditBusy: boolean; auditError: string; onRunAudit: () => Promise<void>; lang: string; t: T }) {
  const datasets = audit?.snapshot?.datasets ?? [];
  const resultFor = (mode: AuditDataset["mode"], dataset: AuditDataset["dataset"]) => datasets.find((row) => row.mode === mode && row.dataset === dataset) ?? null;
  return <section className="data-panel admin-panel admin-audit-panel"><div className="admin-audit-heading"><div><h2 className="section-heading">{t("admin.audit.heading")}</h2><p className="admin-chart-description">{t("admin.audit.description")}</p></div><button type="button" className="tactical-button" disabled={auditBusy || audit?.running === true} onClick={() => { void onRunAudit(); }}>{auditBusy || audit?.running ? t("common.loading") : t("admin.audit.button")}</button></div>{auditError && <div className="admin-notice admin-notice--error" role="alert">{auditError}</div>}{audit?.running && <div className="admin-notice">{t("admin.audit.running")}</div>}{!audit?.snapshot && !audit?.running && <p className="admin-empty">{t("admin.audit.notRun")}</p>}{audit?.snapshot && <div className="admin-audit-table-wrap"><table className="admin-audit-table"><thead><tr><th scope="col">{t("admin.audit.mode")}</th><th scope="col">{t("admin.audit.dataset")}</th><th scope="col">{t("admin.audit.upstream")}</th><th scope="col">{t("admin.audit.local")}</th><th scope="col">{t("admin.audit.difference")}</th><th scope="col">{t("admin.audit.coverage")}</th><th scope="col">{t("admin.audit.lastChecked")}</th><th scope="col">{t("admin.audit.lastReceived")}</th><th scope="col">{t("admin.audit.lastLocalApply")}</th><th scope="col">{t("admin.audit.latestUpdated")}</th></tr></thead><tbody>{auditModes.flatMap((mode) => auditDatasets.map((dataset) => { const row = resultFor(mode, dataset); const status = row?.status ?? "unavailable"; return <tr key={`${mode}-${dataset}`}><th scope="row">{t("admin.audit.mode." + mode)}</th><td><span>{t("admin.audit.dataset." + dataset)}</span><small className={`admin-audit-status admin-audit-status--${status}`}>{t("admin.audit.status." + status)}</small></td><td>{auditValue(row?.upstreamRecordCount ?? null, t)}</td><td>{auditValue(row?.localRecordCount ?? null, t)}</td><td>{auditDifference(row?.differenceCount ?? null, lang, t)}</td><td>{auditPercent(row?.coveragePercent ?? null, lang, t)}</td><td>{formatDate(row?.lastCheckedAt ?? null, lang, t)}</td><td>{formatDate(row?.lastReceivedAt ?? null, lang, t)}</td><td>{formatDate(row?.lastLocalApplyAt ?? null, lang, t)}</td><td>{formatDate(row?.latestUpstreamUpdatedAt ?? null, lang, t)}</td></tr>; }))}</tbody></table><p className="admin-audit-note">{t("admin.audit.localLegend")}</p></div>}</section>;
}
function formatDate(value: number | null, lang: string, t: T) { return value ? new Date(value).toLocaleString(lang === "ru" ? "ru-RU" : "en-US", { timeZone: "Europe/Moscow" }) : t("common.notAvailable"); }
function formatChartAxis(value: number, lang: string, span: number) { return new Date(value).toLocaleString(lang === "ru" ? "ru-RU" : "en-US", span <= 2 * 86_400_000 ? { timeZone: "Europe/Moscow", day: "2-digit", month: "short", hour: "2-digit" } : { timeZone: "Europe/Moscow", day: "2-digit", month: "short" }); }
function formatChartDate(value: number, lang: string) { return new Date(value).toLocaleString(lang === "ru" ? "ru-RU" : "en-US", { timeZone: "Europe/Moscow", dateStyle: "medium", timeStyle: "short" }); }
function Empty({ t }: { t: T }) { return <div className="surface admin-empty">{t("admin.empty")}</div>; }
