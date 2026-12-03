import { ComputeWorker } from "../compute-worker.ts";
import type { AdminDomain, AdminPeriod } from "./types.ts";
import type { computeAdminReport } from "./report-compute.ts";
import type { CalendarPeriod, CalendarReport } from "./analytics-calendar.ts";

export type AdminReportJob = { period: AdminPeriod; domain: AdminDomain; now: number };
export type AdminReport = Awaited<ReturnType<typeof computeAdminReport>>;

export class AdminReportWorker extends ComputeWorker<[AdminReportJob], AdminReport> {
  constructor(options: { entry?: string; timeoutMs?: number; totalTimeoutMs?: number; maxPending?: number } = {}) {
    super({ name: "Admin report", entry: "scripts/compute-admin-report.mjs", timeoutMs: 90_000,
      totalTimeoutMs: 120_000, maxPending: 2, maxOldSpaceMb: 128, ...options });
  }
}

const worker = new AdminReportWorker();
export function computeAdminReportInBackground(job: AdminReportJob): Promise<AdminReport> {
  return worker.compute(job);
}

type CalendarJob = { calendar: CalendarPeriod; domain: AdminDomain; now: number };
const calendarWorker = new ComputeWorker<[CalendarJob], CalendarReport>({
  name: "Calendar analytics", entry: "scripts/compute-admin-report.mjs", timeoutMs: 40_000,
  totalTimeoutMs: 60_000, maxPending: 2, maxOldSpaceMb: 128,
});

export function computeCalendarReportInBackground(job: CalendarJob): Promise<CalendarReport> {
  return calendarWorker.compute(job);
}
