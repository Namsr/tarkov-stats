"use client";

import { useEffect, useRef, useState, type FocusEvent, type PointerEvent } from "react";
import { ObsOverlayPreview } from "@/components/obs-overlay/ObsOverlayPreview";
import { useI18n } from "@/lib/i18n/context";
import { ARENA_MODE_KEYS } from "@/types/arena";
import {
  DEFAULT_OVERLAY_CONFIG,
  MAX_OVERLAY_CARDS,
  MAX_OVERLAY_EXTENDED_SECONDS,
  MIN_OVERLAY_BRAND_SECONDS,
  OVERLAY_MODES,
  OVERLAY_PRESETS,
  makeOverlayCard,
  makeOverlayPause,
  normalizeOverlayConfig,
  overlayLeaderboardSorts,
  overlayMetricKey,
  overlayPath,
  resolveOverlayPlayer,
  type OverlayConfig,
  type OverlayMetricCard,
  type OverlayPlayer,
  type OverlayTarget,
} from "@/lib/obs-overlay";
import styles from "./ObsOverlayEditor.module.css";

type Player = Omit<OverlayTarget, "cycleId"> & { nickname: string | null; isMain: boolean; cycleId: string };
type Props = { storageScope: string; players?: Player[]; liveReference?: boolean };
type Card = OverlayConfig["cards"][number];
type DragView = { id: string; from: number; over: number };
type DragSession = DragView & {
  pointer: number;
  startX: number;
  startY: number;
  x: number;
  y: number;
  listX: number;
  listY: number;
  row: HTMLElement;
  rowBottoms: number[];
  pitch: number;
  active: boolean;
};
type Appearance = OverlayConfig["appearance"];
type OverlayColor = "accentColor" | "textColor" | "backgroundColor";

const fontLabels: Record<Appearance["font"], string> = {
  sans: "overlay.editor.fontSans",
  mono: "overlay.editor.fontMono",
  condensed: "overlay.editor.fontCondensed",
};
const presetLabels: Record<Appearance["preset"], string> = {
  panel: "overlay.editor.presetPanel",
  strip: "overlay.editor.presetStrip",
  outline: "overlay.editor.presetOutline",
  text: "overlay.editor.presetText",
};
const colorLabels: Record<OverlayColor, string> = {
  accentColor: "overlay.editor.accentColor",
  textColor: "overlay.editor.textColor",
  backgroundColor: "overlay.editor.backgroundColor",
};
const colorFields = Object.keys(colorLabels) as OverlayColor[];
const fonts = Object.keys(fontLabels) as Appearance["font"][];
const modeLabels: Record<Card["mode"], string> = {
  pause: "overlay.editor.pause",
  regular: "fav.mode.regular",
  pve: "fav.mode.pve",
  arena: "fav.mode.arena",
  seasonal: "fav.mode.seasonal",
};

function uniqueFavorites(players: Player[]): Player[] {
  const accounts = new Map<number, Player>();
  for (const player of players) {
    const saved = accounts.get(player.aid);
    if (!saved || player.isMain || (!saved.isMain && !saved.nickname && player.nickname)) accounts.set(player.aid, player);
  }
  return [...accounts.values()].sort((a, b) => Number(b.isMain) - Number(a.isMain));
}

function playerFor(player?: Player): OverlayPlayer | null {
  return player ? { aid: player.aid } : null;
}

function defaultConfig(lang: OverlayConfig["locale"], players: Player[]): OverlayConfig {
  const favorites = uniqueFavorites(players);
  const first = favorites.length === 1 ? favorites[0] : undefined;
  return normalizeOverlayConfig({
    ...DEFAULT_OVERLAY_CONFIG,
    locale: lang,
    player: playerFor(first),
    cards: [makeOverlayCard(first ? { mode: first.mode } : {})],
  });
}
function storedConfig(key: string, fallback: OverlayConfig): OverlayConfig {
  try {
    const saved = window.localStorage.getItem(key);
    return saved ? normalizeOverlayConfig(JSON.parse(saved)) : fallback;
  } catch {
    return fallback;
  }
}

function NumberField({ label, ariaLabel, value, min, max, update }: {
  label: string;
  ariaLabel?: string;
  value: number;
  min: number;
  max: number;
  update: (value: number) => void;
}) {
  function commit(event: FocusEvent<HTMLInputElement>) {
    const parsed = event.currentTarget.valueAsNumber;
    const valid = Number.isFinite(parsed) ? Math.min(max, Math.max(min, Math.round(parsed))) : value;
    event.currentTarget.value = String(valid);
    if (valid !== value) update(valid);
  }
  return (
    <label className={styles.field}>
      <span>{label}</span>
      <input type="number" inputMode="numeric" min={min} max={max} step={1} key={value}
        aria-label={ariaLabel} defaultValue={value} onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            event.currentTarget.blur();
          }
        }}
      />
    </label>
  );
}

export function ObsOverlayEditor({ storageScope, players = [], liveReference = false }: Props) {
  return <Editor key={storageScope} storageScope={storageScope} players={players} liveReference={liveReference} />;
}

function Editor({ storageScope, players, liveReference }: Required<Props>) {
  const { t, lang } = useI18n();
  const storageKey = `tarkovstats.obs-overlay.v1:${storageScope}`;
  const [stored, setConfig] = useState<OverlayConfig>(() => defaultConfig(lang, players));
  const favorites = uniqueFavorites(players);
  const config = {
    ...stored,
    player: liveReference ? null : resolveOverlayPlayer(stored.player, favorites.map(({ aid }) => aid)),
  };
  const [origin, setOrigin] = useState("");
  const [status, setStatus] = useState<"copied" | "select" | "unsaved" | null>(null);
  const [replay, setReplay] = useState(0);
  const [addMode, setAddMode] = useState<Card["mode"]>("regular");
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLOListElement>(null);
  const addButtonRef = useRef<HTMLButtonElement>(null);
  const gripRefs = useRef(new Map<string, HTMLButtonElement>());
  const drag = useRef<DragSession | null>(null);
  const dragFrame = useRef<number | null>(null);
  const [dragView, setDragView] = useState<DragView | null>(null);
  const [announcement, announce] = useState("");

  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      setConfig((fallback) => storedConfig(storageKey, fallback));
      setOrigin(window.location.origin);
    });
    return () => cancelAnimationFrame(frame);
  }, [storageKey]);
  useEffect(() => () => {
    if (dragFrame.current !== null) cancelAnimationFrame(dragFrame.current);
  }, []);

  function change(newConfig: OverlayConfig) {
    const next = normalizeOverlayConfig(newConfig);
    setConfig(next);
    try {
      window.localStorage.setItem(storageKey, JSON.stringify(next));
      setStatus(null);
    } catch {
      setStatus("unsaved");
    }
  }

  function updateAppearance(patch: Partial<Appearance>) {
    change({ ...config, appearance: { ...config.appearance, ...patch } });
  }

  function updateCard(id: string, patch: Partial<Omit<OverlayMetricCard, "id">>) {
    change({
      ...config,
      cards: config.cards.map((card) => {
        if (card.id !== id) return card;
        if (card.mode !== "pause") return { ...card, ...patch };
        return { ...card, durationSeconds: patch.durationSeconds ?? card.durationSeconds };
      }),
    });
  }

  function addCard() {
    if (config.cards.length >= MAX_OVERLAY_CARDS) return;
    const prefix = addMode === "pause" ? "pause-" : "rank-";
    let suffix = 1;
    while (config.cards.some((card) => card.id === prefix + suffix)) suffix += 1;
    const id = prefix + suffix;
    const card = addMode === "pause" ? makeOverlayPause(id) : makeOverlayCard({ id, mode: addMode });
    change({ ...config, cards: [...config.cards, card] });
    announce(t("overlay.editor.cardAdded", { mode: t(modeLabels[card.mode]) }));
    requestAnimationFrame(() => gripRefs.current.get(card.id)?.focus());
  }

  function removeCard(index: number) {
    const cards = [...config.cards];
    const [card] = cards.splice(index, 1);
    if (!card) return;
    change({ ...config, cards });
    announce(t("overlay.editor.cardRemoved", { mode: t(modeLabels[card.mode]) }));
    requestAnimationFrame(() => {
      const next = cards[index] ?? cards[index - 1];
      if (next) gripRefs.current.get(next.id)?.focus({ preventScroll: true });
      else addButtonRef.current?.focus({ preventScroll: true });
    });
  }

  function moveCard(index: number, to: number, retainFocus = false) {
    const cards = [...config.cards];
    if (index < 0 || to < 0 || to >= cards.length || index === to) return;
    const [card] = cards.splice(index, 1);
    cards.splice(to, 0, card);
    change({ ...config, cards });
    announce(t("overlay.editor.reordered", { card: t(modeLabels[card.mode]), n: to + 1 }));
    if (retainFocus) requestAnimationFrame(() => gripRefs.current.get(card.id)?.focus({ preventScroll: true }));
  }

  function beginDrag(event: PointerEvent<HTMLButtonElement>, id: string, index: number) {
    const list = listRef.current;
    const row = list?.children[index];
    if (!event.isPrimary || event.button !== 0 || drag.current || !list || !(row instanceof HTMLElement)) return;
    const bounds = list.getBoundingClientRect();
    const rowBottoms = Array.from(list.children, (child) => child.getBoundingClientRect().bottom - bounds.top);
    const gap = Number.parseFloat(window.getComputedStyle(list).rowGap) || 0;
    drag.current = {
      id, from: index, over: index, pointer: event.pointerId,
      startX: event.clientX, startY: event.clientY, x: event.clientX, y: event.clientY,
      listX: bounds.left, listY: bounds.top, row, rowBottoms,
      pitch: row.getBoundingClientRect().height + gap, active: false,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
  }
  function drawDrag(current: DragSession) {
    const list = listRef.current;
    if (!list) return;
    const bounds = list.getBoundingClientRect();
    current.row.style.setProperty("--obs-drag-x", String(current.x - current.startX - bounds.left + current.listX) + "px");
    current.row.style.setProperty("--obs-drag-y", String(current.y - current.startY - bounds.top + current.listY) + "px");
    // Use resting positions, not transformed sibling bounds, to avoid oscillation at a slot boundary.
    const withinList = current.y - bounds.top;
    const slot = current.rowBottoms.findIndex((bottom) => withinList <= bottom);
    const over = slot < 0 ? current.rowBottoms.length - 1 : slot;
    if (over !== current.over) {
      current.over = over;
      setDragView({ id: current.id, from: current.from, over });
    }
  }
  function trackDragScroll() {
    const current = drag.current;
    if (!current?.active) return;
    const edge = 56;
    const above = current.y >= 0 && current.y < edge ? edge - current.y : 0;
    const below = current.y <= window.innerHeight && current.y > window.innerHeight - edge
      ? current.y - window.innerHeight + edge : 0;
    const delta = Math.round((below - above) * 0.27);
    if (delta) window.scrollBy({ top: delta, behavior: "instant" });
    drawDrag(current);
    dragFrame.current = requestAnimationFrame(trackDragScroll);
  }
  function updateDrag(event: PointerEvent<HTMLButtonElement>) {
    const current = drag.current;
    const list = listRef.current;
    if (!current || current.pointer !== event.pointerId || !list) return;
    current.x = event.clientX;
    current.y = event.clientY;
    if (!current.active) {
      if (Math.hypot(current.x - current.startX, current.y - current.startY) < 5) return;
      current.active = true;
      list.style.setProperty("--obs-drag-step", String(current.pitch) + "px");
      setDragView({ id: current.id, from: current.from, over: current.over });
      dragFrame.current = requestAnimationFrame(trackDragScroll);
    }
    drawDrag(current);
  }
  function finishDrag(save: boolean) {
    const current = drag.current;
    if (!current) return;
    drag.current = null;
    if (dragFrame.current !== null) cancelAnimationFrame(dragFrame.current);
    dragFrame.current = null;
    current.row.style.removeProperty("--obs-drag-x");
    current.row.style.removeProperty("--obs-drag-y");
    listRef.current?.style.removeProperty("--obs-drag-step");
    setDragView(null);
    if (save && current.active) moveCard(config.cards.findIndex((card) => card.id === current.id), current.over);
  }
  function endDrag(event: PointerEvent<HTMLButtonElement>, save: boolean) {
    if (drag.current?.pointer === event.pointerId) finishDrag(save);
  }

  const path = overlayPath(config) + (liveReference ? "&reference=leaderboard" : "");
  const canShare = liveReference || config.player !== null;
  const url = origin && canShare ? origin + path : "";

  async function copyLink() {
    try {
      await navigator.clipboard.writeText(url);
      setStatus("copied");
    } catch {
      inputRef.current?.focus();
      inputRef.current?.select();
      setStatus("select");
    }
  }

  if (!liveReference && favorites.length === 0) {
    return <section id="obs-overlay" className={styles.emptyState}><p>{t("overlay.editor.pinHint")}</p></section>;
  }

  return (
    <section className={styles.editor} aria-labelledby="obs-overlay-title" id="obs-overlay" data-drag-active={!!dragView || undefined}>
      <header className={styles.heading}>
        <div>
          <p className={styles.eyebrow}>{t("overlay.editor.kicker")}</p>
          <h2 className={styles.title} id="obs-overlay-title">{t("overlay.editor.title")}</h2>
          <p className={styles.description}>{t("overlay.editor.rankDescription")}</p>
        </div>
      </header>

      {origin && !liveReference && (
        <div className={styles.playerPicker}>
          <label className={styles.field}>
            <span>{t("overlay.editor.player")}</span>
            <select value={config.player?.aid ?? ""} onChange={(event) => {
              const chosen = favorites.find((player) => String(player.aid) === event.currentTarget.value);
              if (chosen) change({ ...config, player: playerFor(chosen) });
            }}>
              {!config.player && <option value="" disabled>{t("overlay.editor.selectPlayer")}</option>}
              {favorites.map((player) => (
                <option key={player.aid} value={player.aid}>{player.nickname || `#${player.aid}`}</option>
              ))}
            </select>
          </label>
        </div>
      )}
      {!origin ? <div className={styles.grid}><p className={styles.help}>{t("common.loading")}</p></div> : canShare ? (
        <div className={styles.grid}>
          <div className={styles.settings}>
            <div className={styles.panel}>
              <div className={styles.previewHeader}>
                <h3 className={styles.panelTitle}>{t("overlay.editor.playlist")}</h3>
                <span className={styles.help} aria-label={t("overlay.editor.count", { n: config.cards.length, max: MAX_OVERLAY_CARDS })}>
                  {config.cards.length} / {MAX_OVERLAY_CARDS}
                </span>
              </div>
              <ol className={styles.list} ref={listRef}>
                {config.cards.map((card, index) => {
                  const pause = card.mode === "pause";
                  const name = t(pause ? "overlay.editor.pauseCardTitle" : "overlay.editor.rankCardTitle", { n: index + 1 });
                  const sorts = pause ? [] : overlayLeaderboardSorts(card.mode, card.arenaMode);
                  const shift = !dragView ? undefined
                    : index > dragView.from && index <= dragView.over ? "up"
                    : index < dragView.from && index >= dragView.over ? "down" : undefined;
                  return (
                    <li key={card.id} className={styles.card}
                      data-dragging={dragView?.id === card.id || undefined} data-drag-shift={shift}>
                      <div className={styles.cardHeader}>
                        <span className={styles.cardName}>{name}</span>
                        <div className={styles.cardActions}>
                          <button className={styles.grip} type="button"
                            ref={(button) => {
                              if (button) gripRefs.current.set(card.id, button);
                              else gripRefs.current.delete(card.id);
                            }}
                            aria-label={t("overlay.editor.reorder", { card: name })}
                            aria-describedby="obs-reorder-instructions"
                            onPointerDown={(event) => beginDrag(event, card.id, index)} onPointerMove={updateDrag}
                            onPointerUp={(event) => endDrag(event, true)}
                            onPointerCancel={(event) => endDrag(event, false)}
                            onLostPointerCapture={(event) => endDrag(event, false)}
                            onKeyDown={(event) => {
                              const current = drag.current;
                              if (current) {
                                if (event.key === "Escape") {
                                  event.preventDefault();
                                  finishDrag(false);
                                  if (event.currentTarget.hasPointerCapture(current.pointer)) {
                                    event.currentTarget.releasePointerCapture(current.pointer);
                                  }
                                }
                                return;
                              }
                              const offset = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
                              if (!offset) return;
                              event.preventDefault();
                              moveCard(index, index + offset, true);
                            }}>
                            <svg aria-hidden="true" width="13" height="16" viewBox="0 0 13 16" fill="currentColor">
                              <circle cx="4" cy="3" r="1.25" /><circle cx="9" cy="3" r="1.25" />
                              <circle cx="4" cy="8" r="1.25" /><circle cx="9" cy="8" r="1.25" />
                              <circle cx="4" cy="13" r="1.25" /><circle cx="9" cy="13" r="1.25" />
                            </svg>
                          </button>
                          <button className={styles.remove} type="button" aria-label={t("overlay.editor.removeCard", { card: name })}
                            onClick={() => removeCard(index)}>
                            <svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
                              <path d="M3 6h18M8 6V3h8v3m2 0-1 15H7L6 6m4 4v7m4-7v7" />
                            </svg>
                          </button>
                        </div>
                      </div>
                      <div className={styles.cardFields}>
                        {!pause && <>
                          <label className={styles.field}>
                            <span>{t("overlay.editor.gameMode")}</span>
                            <select value={card.mode} onChange={(event) => {
                              const mode = OVERLAY_MODES.find((choice) => choice === event.currentTarget.value);
                              if (mode) updateCard(card.id, { mode });
                            }}>
                              {OVERLAY_MODES.map((mode) => <option key={mode} value={mode}>{t(modeLabels[mode])}</option>)}
                            </select>
                          </label>
                          {card.mode === "arena" && (
                            <label className={styles.field}>
                              <span>{t("leaderboard.arenaModes")}</span>
                              <select value={card.arenaMode} onChange={(event) => {
                                const arenaMode = ARENA_MODE_KEYS.find((mode) => mode === event.currentTarget.value);
                                if (arenaMode) updateCard(card.id, { arenaMode });
                              }}>
                                {ARENA_MODE_KEYS.map((mode) => <option key={mode} value={mode}>{t("arena.mode." + mode)}</option>)}
                              </select>
                            </label>
                          )}
                          <label className={styles.field}>
                            <span>{t("overlay.editor.rankMetric")}</span>
                            <select value={card.sort} onChange={(event) => {
                              const sort = sorts.find((option) => option === event.currentTarget.value);
                              if (sort) updateCard(card.id, { sort });
                            }}>
                              {sorts.map((sort) => (
                                <option key={sort} value={sort}>{t(overlayMetricKey(sort, card.mode, card.arenaMode))}</option>
                              ))}
                            </select>
                          </label>
                          <label className={styles.field}>
                            <span>{t("overlay.editor.metricFormat")}</span>
                            <select value={card.display}
                              onChange={(event) => {
                                const display = event.currentTarget.value;
                                if (display === "place" || display === "percentile" || display === "none") updateCard(card.id, { display });
                              }}>
                              <option value="place">{t("overlay.editor.displayPlace")}</option>
                              <option value="percentile">{t("overlay.editor.displayPercentile")}</option>
                              <option value="none">{t("overlay.editor.displayNone")}</option>
                            </select>
                          </label>
                        </>}
                        <NumberField label={t("overlay.editor.duration")} ariaLabel={t("overlay.editor.durationFor", { card: name })}
                          value={card.durationSeconds} min={1} max={pause ? MAX_OVERLAY_EXTENDED_SECONDS : 60}
                          update={(durationSeconds) => updateCard(card.id, { durationSeconds })} />
                      </div>
                    </li>
                  );
                })}
              </ol>
              <p id="obs-reorder-instructions" className="sr-only">{t("overlay.editor.reorderHint")}</p>
              <p className="sr-only" aria-live="polite">{announcement}</p>
              <div className={styles.addCard}>
                <label className={styles.field}>
                  <span>{t("overlay.editor.newCardMode")}</span>
                  <select value={addMode} disabled={config.cards.length >= MAX_OVERLAY_CARDS}
                    onChange={(event) => {
                      const selected = event.currentTarget.value;
                      const mode = selected === "pause" ? selected : OVERLAY_MODES.find((choice) => choice === selected);
                      if (mode) setAddMode(mode);
                    }}>
                    {OVERLAY_MODES.map((mode) => <option key={mode} value={mode}>{t(modeLabels[mode])}</option>)}
                    <option value="pause">{t("overlay.editor.pause")}</option>
                  </select>
                </label>
                <button ref={addButtonRef} className={styles.smallButton} type="button" onClick={addCard}
                  disabled={config.cards.length >= MAX_OVERLAY_CARDS}>{t("overlay.editor.addCard")}</button>
              </div>
              <div className={styles.footerCue}>
                <span>{t("overlay.editor.alwaysLast")} · <code>TARKOVSTATS.ONLINE</code></span>
                <NumberField label={t("overlay.editor.duration")} ariaLabel={t("overlay.editor.durationFor", { card: "TARKOVSTATS.ONLINE" })}
                  value={config.brandDurationSeconds} min={MIN_OVERLAY_BRAND_SECONDS} max={MAX_OVERLAY_EXTENDED_SECONDS}
                  update={(brandDurationSeconds) => change({ ...config, brandDurationSeconds })} />
              </div>
            </div>

            <div className={styles.panel}>
              <div className={styles.previewHeader}>
                <h3 className={styles.panelTitle}>{t("overlay.editor.appearance")}</h3>
                <a className={[styles.link, styles.previewJump].join(" ")} href="#obs-live-preview">{t("overlay.editor.previewJump")}</a>
                <button className={styles.smallButton} type="button" onClick={() => updateAppearance(DEFAULT_OVERLAY_CONFIG.appearance)}>
                  {t("overlay.editor.resetAppearance")}
                </button>
              </div>
              <div className={styles.appearance}>
                {colorFields.map((field) => (
                  <label key={field} className={styles.field}>
                    <span>{t(colorLabels[field])}</span>
                    <span className={styles.colorControl}>
                      <input type="color" value={config.appearance[field]}
                        onChange={(event) => updateAppearance({ [field]: event.currentTarget.value })} />
                      <code aria-hidden="true">{config.appearance[field]}</code>
                    </span>
                  </label>
                ))}
                <NumberField label={t("overlay.editor.backgroundOpacity")} value={config.appearance.opacity} min={0} max={100}
                  update={(opacity) => updateAppearance({ opacity })} />
                <NumberField label={t("overlay.editor.radius")} value={config.appearance.radius} min={0} max={32}
                  update={(radius) => updateAppearance({ radius })} />
                <NumberField label={t("overlay.editor.scale")} value={config.appearance.scale} min={75} max={125}
                  update={(scale) => updateAppearance({ scale })} />
                <label className={styles.field}>
                  <span>{t("overlay.editor.font")}</span>
                  <select value={config.appearance.font}
                    onChange={(event) => {
                      const font = fonts.find((option) => option === event.currentTarget.value);
                      if (font) updateAppearance({ font });
                    }}>
                    {fonts.map((font) => <option key={font} value={font}>{t(fontLabels[font])}</option>)}
                  </select>
                </label>
                <label className={styles.field}>
                  <span>{t("overlay.editor.preset")}</span>
                  <select value={config.appearance.preset}
                    onChange={(event) => {
                      const preset = OVERLAY_PRESETS.find((option) => option === event.currentTarget.value);
                      if (preset) updateAppearance({ preset });
                    }}>
                    {OVERLAY_PRESETS.map((preset) => <option key={preset} value={preset}>{t(presetLabels[preset])}</option>)}
                  </select>
                </label>
                <label className={styles.field}>
                  <span>{t("overlay.editor.language")}</span>
                  <select value={config.locale} onChange={(event) => change({ ...config, locale: event.currentTarget.value === "ru" ? "ru" : "en" })}>
                    <option value="en">{t("overlay.editor.english")}</option>
                    <option value="ru">{t("overlay.editor.russian")}</option>
                  </select>
                </label>
              </div>
            </div>
          </div>

          <div className={styles.monitor}>
            <div className={[styles.panel, styles.previewPanel].join(" ")} id="obs-live-preview">
              <div className={styles.previewHeader}>
                <h3 className={styles.panelTitle}>{t("overlay.editor.preview")}</h3>
                <button className={styles.smallButton} type="button"
                  onClick={() => setReplay((value) => value + 1)}>{t("overlay.editor.replay")}</button>
              </div>
              <div className={styles.preview}>
                <ObsOverlayPreview key={replay} config={config} liveReference={liveReference} />
              </div>
              <p className={styles.help}>{t(liveReference ? "overlay.editor.publicReferenceHint" : "overlay.editor.dataHint")}</p>
            </div>
            <div className={styles.panel}>
              <h3 className={styles.panelTitle}>{t("overlay.editor.connection")}</h3>
              <label className={styles.field}>
                <span>{t("overlay.editor.url")}</span>
                <input ref={inputRef} className={styles.url} spellCheck={false} readOnly value={url}
                  onFocus={(event) => event.currentTarget.select()} />
              </label>
              <div className={styles.headingActions}>
                <button className={styles.copy} type="button" disabled={!url} onClick={copyLink}>
                  {t("overlay.editor.copy")}
                </button>
                {canShare && <a className={styles.link} href={path} target="_blank" rel="noopener noreferrer">{t("overlay.editor.open")}</a>}
              </div>
              <p className={styles.help}>{t("overlay.editor.obsHint")}</p>
              <p className={styles.help}>{t("overlay.editor.storageHint")}</p>
              <p className={styles.status} aria-live="polite">
                {status === "copied" ? t("overlay.editor.copied") : status === "select" ? t("overlay.editor.select") : status === "unsaved" ? t("overlay.editor.unsaved") : null}
              </p>
            </div>
          </div>
        </div>
      ) : null}
    </section>
  );
}
