import { resolve } from "node:path";
import { ComputeUnavailableError, ComputeWorker, type ComputeScheduling } from "./compute-worker.ts";
import { DynamicComputeTimeoutError } from "./average-dynamic-cache.ts";
import type { CohortJob, CohortResults } from "@/lib/cohort-compute";

export class CohortComputeWorker extends ComputeWorker<[CohortJob], CohortResults[keyof CohortResults]> {
  constructor(options: {
    executableForArgs?: (args: [CohortJob]) => string | undefined;
    retryOnNode?: (args: [CohortJob], result: CohortResults[keyof CohortResults]) => boolean;
    executable?: string;
    entry?: string;
    timeoutMs?: number;
    maxPending?: number;
    totalTimeoutMs?: number;
  } = {}) {
    super({
      name: "Comparison cohort",
      entry: "scripts/compute-cohort-worker.mjs",
      timeoutMs: 15_000,
      totalTimeoutMs: 15_000,
      maxPending: 8,
      ...options,
    });
  }
}

/** Comparison backends opt in independently; unrelated jobs retain their worker. */
export function cohortComputeBackend(job: CohortJob, backend?: string): "rust" | "typescript" {
  let configured: string | undefined;
  switch (job.kind) {
    case "persistent_snapshot": return "rust";
    case "persistent":
      if (job.mode !== "regular" && job.mode !== "pve") return "typescript";
      configured = job.mode === "pve" ? process.env.PVE_COHORT_BACKEND : process.env.REGULAR_COHORT_BACKEND;
      break;
    case "arena":
    case "arena_population": configured = process.env.ARENA_COHORT_BACKEND; break;
    case "seasonal": configured = process.env.SEASONAL_COHORT_BACKEND; break;
    case "seasonal_average": configured = process.env.SEASONAL_AVERAGE_BACKEND; break;
    case "average_metrics": configured = process.env.AVERAGE_METRICS_BACKEND; break;
    case "baseline": configured = process.env.BASELINE_COHORT_BACKEND; break;
    default: return "typescript";
  }
  return (backend ?? configured) === "rust" ? "rust" : "typescript";
}

const worker = new CohortComputeWorker({
  executableForArgs: ([job]) => cohortComputeBackend(job) === "rust"
    ? process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release", `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`)
    : undefined,
  // Only baseline uses a null native result to report that schema initialization is needed.
  retryOnNode: ([job], result) => job.kind === "baseline" && result === null,
});

/** Release child handles between isolated fixtures and benchmark series. */
export function stopCohortWorkersForTests(): void {
  worker.stop();
}

export function computeCohortInBackground<Job extends CohortJob>(job: Job,
  observe?: (timing: { queueMs: number; workerMs?: number }) => void,
  scheduling: ComputeScheduling = job.kind === "baseline" || job.kind === "arena_population" ? "fifo" : "interactive",
): Promise<CohortResults[Job["kind"]]> {
  // One bounded diagnostic per actual worker job, with no account IDs, filters
  // or payloads. Cache hits do not produce jobs or extra events.
  const startedAt = Date.now();
  let phases: { queueMs: number; workerMs?: number; nodeFallback?: true } | undefined;
  const report = (outcome: string) => {
    try {
      console.info(JSON.stringify({ event: "cohort_job_v1", at: Date.now(), kind: job.kind,
        ...(scheduling === "batch" ? { batch: true } : {}),
        outcome, backend: phases?.nodeFallback ? "typescript" : cohortComputeBackend(job), elapsed_ms: Date.now() - startedAt,
        ...(phases?.nodeFallback ? { fallback_from: "rust" } : {}),
        ...(phases ? { queue_ms: phases.queueMs, worker_ms: phases.workerMs } : {}),
      }));
    } catch { /* Diagnostics must not change the compute result. */ }
  };
  return worker.computeObserved([job], (timing) => { phases = timing; observe?.(timing); }, scheduling).then(
    (value) => { report("success"); return value; },
    (error: unknown) => {
      report(error instanceof ComputeUnavailableError ? error.reason : "calculation_error");
      throw error;
    },
  ) as Promise<CohortResults[Job["kind"]]>;
}

export function cohortFailureDiagnostic(error: unknown) {
  const reason = error instanceof DynamicComputeTimeoutError ? "response_timeout"
    : error instanceof ComputeUnavailableError ? error.reason : "calculation_error";
  return { failureStage: reason === "calculation_error" ? "application" as const : "dependency" as const,
    errorCode: `average_cohort_${reason}` };
}
