import type { ComponentProps } from "react";
import { isPrimaryClick } from "@/lib/active-link";

type PlayerLinkProps = ComponentProps<"a"> & {
  prefetch?: boolean;
  scroll?: boolean;
  onNavigate?: () => void;
};

export default function PlayerLink({ prefetch, scroll, onNavigate, onClick, ...anchor }: PlayerLinkProps) {
  // Document routes use a real anchor, not fetch/Next-prefetch navigation.
  void prefetch;
  void scroll;
  return <a {...anchor} onClick={(event) => {
    onClick?.(event);
    if (!event.defaultPrevented && isPrimaryClick(event) && (!anchor.target || anchor.target === "_self") && !anchor.download) {
      onNavigate?.();
    }
  }} />;
}
