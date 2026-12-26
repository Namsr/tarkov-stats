import { isSeasonalRolloutReady, loadSeasonalCycleConfig } from "@/lib/seasonal/config";
import { getSeasonalStore } from "@/lib/seasonal/storage";
import { normalizeCycleId, type SeasonCycle } from "@/types/seasonal";

export function configuredPublicCycles(now = Date.now()) {
  const current = loadSeasonalCycleConfig();
  if (!current?.enabled || current.startsAt > now) return null;
  const live = current.startsAt <= now &&
    (current.endsAt === null || current.endsAt > now) && isSeasonalRolloutReady();
  return { current, live, now };
}

export async function resolvePublicSeason(
  value: unknown,
  configuration = configuredPublicCycles(),
): Promise<{ cycle: SeasonCycle; archiveAt: number | null } | null> {
  const cycleId = normalizeCycleId(value, "seasonal");
  if (!cycleId || !configuration) return null;
  const { current, live, now } = configuration;
  if (cycleId === current.cycleId) {
    if (live) return { cycle: current, archiveAt: null };
    if (current.enabled && current.endsAt !== null && current.endsAt <= now) {
      return { cycle: current, archiveAt: current.endsAt };
    }
    return null;
  }
  const store = await getSeasonalStore();
  const cycle = await store?.getCycle(cycleId);
  if (!cycle?.enabled || cycle.startsAt >= Math.min(current.startsAt, now)) return null;
  return { cycle, archiveAt: Math.min(cycle.endsAt ?? Infinity, cycle.nextStartsAt ?? Infinity, current.startsAt, now) };
}
