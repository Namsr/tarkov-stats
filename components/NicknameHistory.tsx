"use client";

import { useEffect, useRef, useState } from "react";
import { useI18n } from "@/lib/i18n/context";
import type { GameMode } from "@/types/seasonal";

type History = { names: string[] };

/** A small Steam-like disclosure, fetched only when explicitly opened. */
export default function NicknameHistory({ aid, mode, cycleId, nickname }: {
  aid: number; mode: GameMode; cycleId?: string; nickname?: string;
}) {
  const { t } = useI18n();
  const details = useRef<HTMLDetailsElement>(null);
  const [open, setOpen] = useState(false);
  const [history, setHistory] = useState<History | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    const params = new URLSearchParams({ aid: String(aid), mode });
    if (mode === "seasonal" && cycleId) params.set("cycle", cycleId);
    // Each opening rechecks our own database, never Tarkov.dev. Closing or
    // changing player/mode cancels the request and its eventual state update.
    fetch(`/api/player/nickname-history?${params}`, { signal: controller.signal, cache: "no-store" })
      .then(async (response) => {
        if (!response.ok) throw new Error("nickname history unavailable");
        const body: unknown = await response.json();
        if (!body || typeof body !== "object" || !("names" in body) || !Array.isArray(body.names)
          || !body.names.every((name: unknown) => typeof name === "string")) throw new Error("invalid nickname history");
        if (!controller.signal.aborted) setHistory({ names: body.names });
      })
      .catch(() => { if (!controller.signal.aborted) setFailed(true); });
    return () => controller.abort();
  }, [open, aid, mode, cycleId]);
  useEffect(() => {
    if (!open) return;
    const position = () => {
      const container = details.current;
      if (!container) return;
      const left = container.getBoundingClientRect().left;
      const width = Math.min(210, window.innerWidth - 24);
      const start = Math.max(12, Math.min(left, window.innerWidth - width - 12));
      container.style.setProperty("--nickname-history-offset", `${start - left}px`);
    };
    position();
    window.addEventListener("resize", position);
    return () => window.removeEventListener("resize", position);
  }, [open]);
  // Listen from mount: clicking outside immediately after reopening native
  // <details> must close it even before the asynchronous toggle event runs.
  useEffect(() => {
    const closeOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && details.current?.open && !details.current.contains(event.target)) details.current.open = false;
    };
    const closeEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !details.current?.open) return;
      details.current.open = false;
      details.current.querySelector("summary")?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeEscape);
    return () => { document.removeEventListener("pointerdown", closeOutside); document.removeEventListener("keydown", closeEscape); };
  }, []);
  const names = history?.names.filter((name) => name !== nickname?.trim()).slice(0, 10) ?? [];
  return <details ref={details} className="nickname-history" onToggle={(event) => {
    const next = event.currentTarget.open;
    if (next) { setFailed(false); setHistory(null); }
    setOpen(next);
  }}>
    <summary className="nickname-history__toggle" aria-label={t("profile.nicknameHistory")} title={t("profile.nicknameHistory")}>
      <svg width="18" height="18" viewBox="0 0 20 20" fill="none" aria-hidden="true"><path d="m5 7.5 5 5 5-5" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round"/></svg>
    </summary>
    <div className="nickname-history__panel" aria-live="polite">
      <strong>{t("profile.nicknameHistoryTitle")}</strong>
      {failed ? <span>{t("profile.nicknameHistoryError")}</span>
        : !history ? <span>{t("profile.nicknameHistoryLoading")}</span>
        : names.length === 0 ? <span>{t("profile.nicknameHistoryEmpty")}</span>
        : <ul>{names.map((name) => <li key={name}>{name}</li>)}</ul>}
    </div>
  </details>;
}
