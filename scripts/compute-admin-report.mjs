import { computeAdminReport } from "../lib/admin/report-compute.ts";
import { computeCalendarReport } from "../lib/admin/analytics-rollup.ts";

process.on("message", async ({ id, args: [job] }) => {
  try {
    const result = job.calendar
      ? await computeCalendarReport(job.calendar, job.domain, job.now)
      : await computeAdminReport(job);
    if (process.connected) process.send({ id, result });
  } catch (error) {
    if (process.connected) process.send({ id, error: error instanceof Error ? error.message : String(error) });
  }
});
process.on("disconnect", () => process.exit(0));
