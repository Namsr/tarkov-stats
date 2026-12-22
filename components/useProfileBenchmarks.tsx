import { useState } from "react";
import { useI18n } from "@/lib/i18n/context";

export type ProfileBenchmarks = {
  kd: number | null;
  survival: number | null;
  median: boolean;
};

export function useProfileBenchmarks() {
  const { t, lang } = useI18n();
  const [group, setGroup] = useState<ProfileBenchmarks | null>(null);

  function notes(kd: number | null, scavRaids: number) {
    const delta = kd != null && group?.kd != null && group.kd > 0
      ? (kd / group.kd - 1) * 100 : null;
    return [
      delta != null && Number.isFinite(delta) && <>
        <strong className={delta < 0 ? "is-below" : undefined}>
          {delta.toLocaleString(lang, { maximumFractionDigits: 1, signDisplay: "exceptZero" })}%
        </strong>{" "}{t(group?.median ? "profile.vsMedian" : "profile.vsMean")}
      </>,
      group?.survival != null && t(group.median ? "profile.groupMedian" : "profile.groupMean", {
        value: group.survival.toLocaleString(lang, { maximumFractionDigits: 1 }),
      }),
      Number.isFinite(scavRaids) && <>{t("player.scavRaids")} {scavRaids.toLocaleString(lang)}</>,
      t("profile.lifetime"),
    ];
  }
  return { notes, setGroup };
}
