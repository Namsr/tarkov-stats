"use client";

import { useEffect, useRef, type ReactNode } from "react";

export default function CompactDetails({
  summary,
  children,
  className = "",
  floating = false,
}: {
  summary: string;
  children: ReactNode;
  className?: string;
  floating?: boolean;
}) {
  const ref = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const node = ref.current;
    if (!floating || !node) return;
    function dismiss(event: Event) {
      if (node?.open && event.target instanceof Node && !node.contains(event.target)) node.open = false;
    }
    document.addEventListener("pointerdown", dismiss);
    document.addEventListener("focusin", dismiss);
    return () => {
      document.removeEventListener("pointerdown", dismiss);
      document.removeEventListener("focusin", dismiss);
    };
  }, [floating]);
  return (
    <details ref={ref} className={`compact-details ${className}`} onChange={event => {
      if (floating && event.target instanceof HTMLSelectElement) {
        event.currentTarget.open = false;
        event.currentTarget.querySelector("summary")?.focus({preventScroll:true});
      }
    }} onKeyDown={event => {
      if (floating && event.key === "Escape" && event.currentTarget.open) {
        event.currentTarget.open = false;
        event.currentTarget.querySelector("summary")?.focus({preventScroll:true});
      }
    }}>
      <summary>{summary}</summary>
      <div className="compact-details__body">{children}</div>
    </details>
  );
}
