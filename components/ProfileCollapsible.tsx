"use client";

import { useEffect, useLayoutEffect, useRef } from "react";
import type { ReactNode } from "react";

export default function ProfileCollapsible({
  id,
  expanded,
  className,
  children,
  previewRows,
  rowSelector,
}: {
  id: string;
  expanded: boolean;
  className: string;
  children: ReactNode;
  previewRows?: number;
  rowSelector?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const node = ref.current;
    const content = contentRef.current;
    if (!node || !content) return;
    const updateHeight = () => {
      const height = content.scrollHeight;
      node.style.setProperty("--profile-collapsible-height", `${height}px`);
      if (previewRows == null || !rowSelector) return;
      const rows = [...content.querySelectorAll<HTMLElement>(rowSelector)].filter((row) => row.getClientRects().length > 0);
      const top = content.getBoundingClientRect().top;
      const positions = [...new Set(rows.map((row) => Math.round(row.getBoundingClientRect().top - top)))];
      const tailTop = positions[previewRows];
      const tail = rows.find((row) => Math.round(row.getBoundingClientRect().top - top) === tailTop);
      node.dataset.canCollapse = String(tail != null);
      const previewHeight = tail ? tailTop + Math.min(80, tail.getBoundingClientRect().height * .85) : height;
      node.style.setProperty("--profile-collapsible-collapsed-height", `${previewHeight}px`);
      for (const row of rows) {
        const position = Math.round(row.getBoundingClientRect().top - top);
        const hidden = !expanded && tailTop != null && position >= tailTop;
        row.inert = hidden;
        if (hidden) row.setAttribute("aria-hidden", "true");
        else row.removeAttribute("aria-hidden");
        row.classList.toggle("profile-collapsible__preview-tail", !expanded && position === tailTop);
      }
    };
    updateHeight();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(updateHeight);
    observer.observe(content);
    return () => observer.disconnect();
  }, [children, expanded, previewRows, rowSelector]);

  return (
    <div
      ref={ref}
      id={id}
      className={`profile-collapsible__content ${className} ${expanded ? "is-expanded" : "is-collapsed"}`}
    >
      <div ref={contentRef} className="profile-collapsible__inner">
        {children}
      </div>
    </div>
  );
}

export function ProfileCollapseToggle({ expanded, controls, label, onToggle }: {
  expanded: boolean; controls: string; label: string; onToggle: () => void;
}) {
  const button = useRef<HTMLButtonElement>(null);
  const previous = useRef<{top:number;height:number} | null>(null);
  useLayoutEffect(() => {
    const before = previous.current;
    previous.current = null;
    const toggle = button.current;
    const content = document.getElementById(controls);
    if (expanded || !before || !toggle || !content) return;
    const target = content.getBoundingClientRect().height;
    const anchor = () => {
      const delta = toggle.getBoundingClientRect().top - before.top;
      if (Math.abs(delta) >= .5) window.scrollBy({top:delta, behavior:"instant"});
    };
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches || before.height <= target) {
      anchor();
      return;
    }
    // Move the list and the viewport in the same frame. Limit travel so a long
    // table doesn't race through hundreds of rows in a fraction of a second.
    const distance = Math.min(before.height - target, window.innerHeight * .35);
    const start = performance.now();
    let frame = 0;
    let follow = true;
    const events = new AbortController();
    for (const event of ["wheel","touchstart","pointerdown","keydown"]) {
      window.addEventListener(event,() => { follow = false; },{signal:events.signal,passive:true});
    }
    const finish = () => {
      events.abort();
      cancelAnimationFrame(frame);
      content.style.removeProperty("max-height");
    };
    const animate = (now:number) => {
      const t = Math.min(1, Math.max(0, (now-start)/360));
      if (t < 1) {
        content.style.maxHeight = (target + distance * (1-t)**3) + "px";
        frame = requestAnimationFrame(animate);
      } else finish();
      if (follow) anchor();
    };
    animate(start);
    return finish;
  }, [expanded,controls]);
  return <button ref={button} type="button" className="profile-collapsible__toggle" aria-expanded={expanded} aria-controls={controls} onClick={event => {
    const content = document.getElementById(controls);
    if (expanded && content) previous.current = {
      top:event.currentTarget.getBoundingClientRect().top,
      height:content.getBoundingClientRect().height,
    };
    onToggle();
  }}><span>{label}</span><span aria-hidden="true">{expanded ? "↑" : "↓"}</span></button>;
}
