import type { ComponentProps } from "react";

// The reused leaderboard's links are all strings and disable prefetch anyway.
export default function PlainLink(props: ComponentProps<"a"> & { prefetch?: false }) {
  const anchor = { ...props };
  delete anchor.prefetch;
  return <a {...anchor} />;
}
