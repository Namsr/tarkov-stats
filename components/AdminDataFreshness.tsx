"use client";

import { useEffect, useState } from "react";
import { useI18n } from "@/lib/i18n/context";

type Row = {
  dataset: "index" | "leaderboard" | "progression";
  mode: "regular" | "pve" | "arena" | "seasonal";
  scope: string | null;
  state: "current" | "stale" | "missing" | "unknown" | "error" | "incomplete";
  publishedAt: number | null;
  lastCheckedAt: number | null;
};

export default function AdminDataFreshness({ refreshKey }: { refreshKey: number }) {
  const { lang, t } = useI18n();
  const [rows, setRows] = useState<Row[] | null>(null);
  const [error, setError] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    const load = async () => {
      try {
        const response = await fetch("/api/admin/data-freshness", {
          cache: "no-store",
          signal: controller.signal,
        });
        // The transitional Next-only admin doesn't implement this Rust report.
        if (response.status === 404) return;
        if (!response.ok) throw new Error(String(response.status));
        const body = await response.json() as { rows: Row[] };
        if (!Array.isArray(body.rows)) throw new Error("Missing freshness rows");
        if (!controller.signal.aborted) {
          setRows(body.rows);
          setError(false);
        }
      } catch {
        if (!controller.signal.aborted) {
          setRows(null);
          setError(true);
        }
      }
    };
    void load();
    return () => controller.abort();
  }, [refreshKey]);

  if (rows === null && !error) return null;
  const formatter = new Intl.DateTimeFormat(lang === "ru" ? "ru-RU" : "en-GB", {
    dateStyle: "medium", timeStyle: "short", timeZone: "Europe/Moscow",
  });
  const date = (value: number | null) => value === null
    ? t("common.notAvailable")
    : formatter.format(value);

  return <section className="data-panel admin-panel">
    <h2 className="section-heading">{t("admin.dataFreshness.title")}</h2>
    <p className="admin-chart-description">{t("admin.dataFreshness.description")}</p>
    {error ? <p className="admin-empty" role="status">{t("admin.error.load")}</p> : <div className="admin-health-table-wrap">
      <table className="admin-health-table">
        <thead><tr>
          <th scope="col">{t("admin.health.table.operation")}</th>
          <th scope="col">{t("admin.health.table.mode")}</th>
          <th scope="col">{t("admin.health.table.state")}</th>
          <th scope="col">{t("admin.health.publication.generatedAt")}</th>
          <th scope="col">{t("admin.dataFreshness.lastChecked")}</th>
        </tr></thead>
        <tbody>{rows?.map((row) => <tr key={`${row.dataset}:${row.mode}:${row.scope ?? ""}`}>
          <th scope="row">{t("admin.dataFreshness.dataset." + row.dataset)}</th>
          <td>{t("admin.mode." + row.mode)}{row.scope ? " · " + t("arena.mode." + row.scope) : ""}</td>
          <td>{t("admin.dataFreshness.state." + row.state)}</td>
          <td>{date(row.publishedAt)}</td>
          <td>{date(row.lastCheckedAt)}</td>
        </tr>)}</tbody>
      </table>
    </div>}
  </section>;
}
