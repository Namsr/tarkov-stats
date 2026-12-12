import StatCard from "@/components/StatCard";
import type { MonthlyArchive } from "@/lib/admin/analytics-db";

type Props = {
  months: MonthlyArchive[] | null;
  lang: string;
  t: (key: string) => string;
};

export default function AdminArchive({ months, lang, t }: Props) {
  if (!months?.length) {
    return <p className="admin-notice">{t(months ? "admin.archive.empty" : "admin.archive.unavailable")}</p>;
  }
  const number = new Intl.NumberFormat(lang);
  const month = new Intl.DateTimeFormat(lang, { month: "long", year: "numeric", timeZone: "Europe/Moscow" });
  const date = new Intl.DateTimeFormat(lang, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", timeZone: "Europe/Moscow" });
  return <div className="admin-stack">
    <p className="admin-notice">{t("admin.archive.note")}</p>
    {months.map((row) => <section key={row.month} className="data-panel admin-panel">
      <h2 className="section-heading">{month.format(row.firstMs)}</h2>
      <p className="admin-description">{date.format(row.firstMs)} – {date.format(row.lastMs)} {t("admin.archive.msk")}</p>
      <div className="admin-metrics admin-health-metrics">
        <StatCard label={t("admin.metric.pageviews")} value={number.format(row.pageviews)} />
        <StatCard label={t("admin.health.requests")} value={number.format(row.requests)} />
        <StatCard label={t("admin.health.success")} value={number.format(row.successes)} />
        <StatCard label={t("admin.archive.average")} value={row.averageMs == null ? "—" : number.format(row.averageMs)} />
        <StatCard label={t("admin.health.serverErrors")} value={number.format(row.serverErrors)} />
        <StatCard label={t("admin.health.notFound")} value={number.format(row.notFound)} />
        <StatCard label={t("admin.health.rateLimited")} value={number.format(row.rateLimited)} />
        <StatCard label={t("admin.health.cacheHits")} value={number.format(row.cacheHits)} />
      </div>
    </section>)}
  </div>;
}
