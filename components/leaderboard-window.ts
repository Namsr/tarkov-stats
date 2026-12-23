"use client";

import { startTransition, useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { flushSync } from "react-dom";

export const LEADERBOARD_ROW_BATCH = 30;
export const LEADERBOARD_REVEAL_EDGE = "leaderboard-reveal-edge";

type Identity = { selected?: boolean };
type WindowState<T> = {
  rows: readonly T[];
  ready: ReadonlySet<number>;
  nearby: ReadonlySet<number>;
};

export function leaderboardChunk(index: number): number {
  return Math.floor(index / LEADERBOARD_ROW_BATCH);
}

export function leaderboardInitialChunks<T extends Identity>(rows: readonly T[], nearby: ReadonlySet<number> = new Set()): Set<number> {
  const count = Math.ceil(rows.length / LEADERBOARD_ROW_BATCH);
  const chunks = new Set<number>();
  if (count > 0) chunks.add(0);
  nearby.forEach((chunk) => { if (chunk >= 0 && chunk < count) chunks.add(chunk); });
  rows.forEach((row, i) => { if (row.selected) chunks.add(leaderboardChunk(i)); });
  return chunks;
}

export type LeaderboardSlot<T> =
  | { type: "row"; row: T; index: number }
  | { type: "gap"; chunk: number; count: number; rows: readonly T[] };

export function leaderboardSlots<T>(rows: readonly T[], ready: ReadonlySet<number>): LeaderboardSlot<T>[] {
  const result: LeaderboardSlot<T>[] = [];
  for (let first = 0; first < rows.length; first += LEADERBOARD_ROW_BATCH) {
    const chunk = leaderboardChunk(first);
    const end = Math.min(rows.length, first + LEADERBOARD_ROW_BATCH);
    if (!ready.has(chunk)) {
      result.push({ type: "gap", chunk, count: end - first, rows: rows.slice(first, end) });
      continue;
    }
    for (let index = first; index < end; index++) result.push({ type: "row", row: rows[index], index });
  }
  return result;
}

const equalSets = (left: ReadonlySet<number>, right: ReadonlySet<number>) =>
  left.size === right.size && [...left].every((value) => right.has(value));

type WindowRefs = {
  section: RefObject<HTMLElement | null>;
  table: RefObject<HTMLTableSectionElement | null>;
  cards: RefObject<HTMLOListElement | null>;
};

function visibleChunks(list: HTMLElement | null, margin: number): Set<number> {
  const result = new Set<number>();
  if (!list?.getClientRects().length) return result;
  const bounds = list.getBoundingClientRect();
  const top = -margin;
  const bottom = window.innerHeight + margin;
  if (bounds.bottom <= top || bounds.top >= bottom) return result;
  // One marker per block, even after all rows are mounted. A fast scroll or
  // scrollbar drag does not need to walk the hundreds of individual rows.
  const markers = Array.from(list.querySelectorAll<HTMLElement>("[data-lb-chunk]"));
  const positions = markers.map((element) => element.getBoundingClientRect().top);
  markers.forEach((element, index) => {
    const end = positions[index + 1] ?? bounds.bottom;
    if (positions[index] < bottom && end > top) {
      const chunk = Number(element.dataset.lbChunk);
      if (Number.isSafeInteger(chunk) && chunk >= 0) result.add(chunk);
    }
  });
  return result;
}

function collectNearby(refs: WindowRefs, margin: number): Set<number> {
  return new Set([...visibleChunks(refs.table.current, margin), ...visibleChunks(refs.cards.current, margin)]);
}

function measuredRows(list: HTMLElement | null): HTMLElement[] {
  return list?.getClientRects().length
    ? Array.from(list.querySelectorAll<HTMLElement>("[data-lb-index]")).slice(0, LEADERBOARD_ROW_BATCH)
    : [];
}

/**
 * Reserve the real layout's pitch. The table is almost uniform; prestige
 * badges account for the fractional difference. Cards use the existing grid
 * gap. Only the visible responsive copy may supply geometry.
 */
function measurePitch(refs: WindowRefs): void {
  const section = refs.section.current;
  if (!section?.getClientRects().length) return;
  const table = refs.table.current;
  const cards = refs.cards.current;
  if (table?.getClientRects().length) {
    section.style.removeProperty("--lb-row-height");
    section.style.removeProperty("--lb-prestige-height");
    const rows = measuredRows(table);
    const plain = rows.filter((row) => row.dataset.lbPrestige !== "true").map((row) => row.getBoundingClientRect().height);
    const marked = rows.filter((row) => row.dataset.lbPrestige === "true").map((row) => row.getBoundingClientRect().height);
    const fallback = Math.max(0, ...plain, ...marked);
    if (fallback > 0) {
      // Measure each class independently. A first block with no prestige (or
      // only prestige) must not use the other class's height for hundreds of
      // reserved rows. The CSS baseline is 22px padding + 1px border + 1.11rem.
      const fontSize = Number.parseFloat(window.getComputedStyle(document.documentElement).fontSize);
      const plainDefault = Math.ceil((23 + 1.11 * (Number.isFinite(fontSize) ? fontSize : 16)) * 64) / 64;
      const normal = Math.max(plainDefault, ...plain);
      const prestige = Math.max(41, normal, ...marked);
      section.style.setProperty("--lb-row-height", `${normal}px`);
      section.style.setProperty("--lb-prestige-height", `${prestige}px`);
    }
  }
  if (cards?.getClientRects().length) {
    section.style.removeProperty("--lb-card-height");
    const height = Math.max(0, ...measuredRows(cards).map((card) => card.getBoundingClientRect().height));
    if (height > 0) section.style.setProperty("--lb-card-height", `${height}px`);
  }
}

/**
 * Progressive, retained blocks rather than a permanently virtualized list.
 * Start with 30; prioritize the viewport/adjacent blocks (including arbitrary
 * scroll jumps), then fill the remainder in interruptible idle batches. Once
 * a block is present it stays present for keyboard, browser Find and AT.
 * A resort of the same list retains every revealed block; changing mode or
 * publication identity remounts the surrounding provider and starts fresh.
 * This keeps keyboard targets and the scroll range stable during ordinary sorts.
 */
export function useLeaderboardWindow<T extends Identity>(rows: readonly T[], refs: WindowRefs, layoutKey: string): ReadonlySet<number> {
  const count = Math.ceil(rows.length / LEADERBOARD_ROW_BATCH);
  const enabled = rows.length > LEADERBOARD_ROW_BATCH;
  const [stored, setStored] = useState<WindowState<T>>(() => ({
    rows, ready: leaderboardInitialChunks(rows), nearby: new Set(),
  }));
  let state = stored;
  if (stored.rows !== rows) {
    // React's derived-state pattern: commit only the matching server rows.
    const retained = new Set([...stored.ready, ...stored.nearby]);
    state = { rows, ready: leaderboardInitialChunks(rows, retained), nearby: stored.nearby };
    setStored(state);
  }
  const latest = useRef(state);
  useLayoutEffect(() => { latest.current = state; }, [state]);

  const reveal = useCallback((required: ReadonlySet<number>, nearby?: ReadonlySet<number>, urgent = false) => {
    const current = latest.current;
    if (current.rows !== rows) return;
    const valid = [...required].filter((chunk) => chunk >= 0 && chunk < count);
    const missing = valid.some((chunk) => !current.ready.has(chunk));
    if (!missing && (!nearby || equalSets(current.nearby, nearby))) return;
    const apply = () => setStored((previous) => {
      if (previous.rows !== rows) return previous;
      const ready = new Set(previous.ready);
      valid.forEach((chunk) => ready.add(chunk));
      const nextNearby = nearby ?? previous.nearby;
      if (equalSets(ready, previous.ready) && equalSets(nextNearby, previous.nearby)) return previous;
      return { rows, ready: equalSets(ready, previous.ready) ? previous.ready : ready, nearby: nextNearby };
    });
    if (urgent && missing) flushSync(apply);
    else apply();
  }, [rows, count]);

  const readNearby = useCallback((margin: number) => collectNearby(refs, margin), [refs]);

  useLayoutEffect(() => {
    if (!enabled) return;
    measurePitch(refs);
    const visible = readNearby(0);
    // If mounted while the window is already scrolled (history restore,
    // focused query or resort), fill the visible blocks before paint.
    reveal(visible, visible);
  }, [enabled, rows, layoutKey, refs, readNearby, reveal]);

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    const space = () => Math.max(800, window.innerHeight);
    const sync = (urgent: boolean) => {
      if (latest.current.ready.size >= count) return;
      const visible = readNearby(0);
      if (visible.size === 0) return;
      reveal(readNearby(space()), visible, urgent);
    };
    const onScroll = () => sync(true);
    const section = refs.section.current;
    const onEdge = (event: Event) => {
      const edge = (event as CustomEvent<ScrollLogicalPosition>).detail;
      reveal(new Set(edge === "end" ? [count - 2, count - 1] : [0, 1]), undefined, true);
    };
    const onFocus = (event: FocusEvent) => {
      const target = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-lb-index]") : null;
      if (!target) return;
      const index = Number(target.dataset.lbIndex);
      if (!Number.isInteger(index)) return;
      const chunk = leaderboardChunk(index);
      // The next Tab (or Shift-Tab) should reach the adjacent player, not skip
      // an unmounted block. Keep a few rows of keyboard lead time.
      const offset = index % LEADERBOARD_ROW_BATCH;
      if (offset >= LEADERBOARD_ROW_BATCH - 5) reveal(new Set([chunk + 1]), undefined, true);
      if (offset < 5) reveal(new Set([chunk - 1]), undefined, true);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || !section?.getClientRects().length) return;
      if (event.target instanceof Element && event.target.closest("input,textarea,select,[contenteditable=true]")) return;
      if (event.key === "End") reveal(new Set([count - 2, count - 1]), undefined, true);
      if (event.key === "Home") reveal(new Set([0, 1]), undefined, true);
    };
    let width = section?.clientWidth ?? 0;
    const resize = () => {
      if (!active) return;
      measurePitch(refs);
      if (latest.current.ready.size < count) {
        const visible = readNearby(0);
        reveal(visible, visible);
      }
    };
    const observer = section && typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => {
      const current = section.clientWidth;
      if (current === width) return;
      width = current;
      if (current > 0) resize();
    }) : null;
    if (section) observer?.observe(section);
    window.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("resize", resize, { passive: true });
    window.addEventListener("keydown", onKey);
    section?.addEventListener(LEADERBOARD_REVEAL_EDGE, onEdge);
    section?.addEventListener("focusin", onFocus);
    // Let the first block paint, then prepare the scroll buffer.
    let secondFrame = 0;
    const frame = window.requestAnimationFrame(() => { secondFrame = window.requestAnimationFrame(() => sync(false)); });
    void document.fonts?.ready.then(() => { if (active) resize(); });
    return () => {
      active = false;
      window.cancelAnimationFrame(frame);
      window.cancelAnimationFrame(secondFrame);
      observer?.disconnect();
      window.removeEventListener("scroll", onScroll);
      window.removeEventListener("resize", resize);
      window.removeEventListener("keydown", onKey);
      section?.removeEventListener(LEADERBOARD_REVEAL_EDGE, onEdge);
      section?.removeEventListener("focusin", onFocus);
    };
  }, [enabled, count, rows, layoutKey, refs, reveal, readNearby]);

  useEffect(() => {
    if (!enabled || state.ready.size >= count) return;
    const fill = () => {
      const current = latest.current;
      if (current.rows !== rows) return;
      let next = 0;
      while (next < count && current.ready.has(next)) next++;
      if (next < count) startTransition(() => reveal(new Set([next])));
    };
    // Small yielded batches make all 500 eventually searchable/accessible
    // without blocking the first view or requiring a later scroll.
    if (typeof window.requestIdleCallback === "function") {
      const id = window.requestIdleCallback(fill, { timeout: 300 });
      return () => window.cancelIdleCallback(id);
    }
    const timer = window.setTimeout(fill, 64);
    return () => window.clearTimeout(timer);
  }, [enabled, rows, count, state.ready, reveal]);

  return state.ready;
}
