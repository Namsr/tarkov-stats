import { isSeasonalRolloutReady, loadSeasonalCycleConfig } from "@/lib/seasonal/config";
import { getSeasonalStore } from "@/lib/seasonal/storage";
import { normalizeCycleId, type SeasonCycle } from "@/types/seasonal";

export function configuredPublicCycles(now = Date.now()) {
  const current = loadSeasonalCycleConfig();
  if (!current?.enabled) return null;
  // The operator's established read contract is independent of the collection
  // window. The public catalog and live portraits still respect its dates.
  const ready = isSeasonalRolloutReady();
  const live = ready && current.startsAt <= now &&
    (current.endsAt === null || current.endsAt >= now);
  return { current, ready, live, now };
}

export async function resolvePublicSeason(
  value: unknown,
  configuration = configuredPublicCycles(),
): Promise<{ cycle: SeasonCycle; archiveAt: number | null } | null> {
  const cycleId = normalizeCycleId(value, "seasonal");
  if (!cycleId || !configuration) return null;
  const { current, ready, now } = configuration;
  if (cycleId === current.cycleId) {
    if (current.endsAt !== null && current.endsAt < now) {
      return { cycle: current, archiveAt: current.endsAt };
    }
    return ready ? { cycle: current, archiveAt: null } : null;
  }
  if (current.startsAt > now) return null;
  const store = await getSeasonalStore();
  const cycle = await store?.getCycle(cycleId);
  if (!cycle?.enabled || cycle.startsAt >= Math.min(current.startsAt, now)) return null;
  return { cycle, archiveAt: Math.min(cycle.endsAt ?? Infinity, cycle.nextStartsAt ?? Infinity, current.startsAt, now) };
}
