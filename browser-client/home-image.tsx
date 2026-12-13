import type { ComponentProps } from "react";
import { HOME_HERO_WIDTHS } from "./home-hero.mjs";

type BrowserImageProps = Omit<ComponentProps<"img">, "src"> & {
  src: string;
  unoptimized?: boolean;
  fill?: boolean;
  preload?: boolean;
};

function heroSource(width: number) {
  return new URL(`./hero-${width}.webp`, import.meta.url).href;
}

export default function HomeImage({ src, unoptimized, fill, preload, alt, style, loading, ...props }: BrowserImageProps) {
  if (src === "/home/tarkov-key-art.webp") {
    const srcSet = HOME_HERO_WIDTHS.map(width => `${heroSource(width)} ${width}w`).join(", ");
    const fillStyle = fill ? { position: "absolute", inset: 0, width: "100%", height: "100%" } as const : undefined;
    // eslint-disable-next-line @next/next/no-img-element -- prepared images, no Next image server
    return <img {...props} src={heroSource(1280)} srcSet={srcSet} alt={alt ?? ""}
      style={{ ...fillStyle, ...style }} loading={loading} fetchPriority={preload ? "high" : props.fetchPriority} />;
  }
  const local = /^\/(?![\/\\])/.test(src);
  if (!local) {
    if (unoptimized) return null;
    let source: URL;
    try { source = new URL(src); } catch { return null; }
    if (source.origin !== "https://assets.tarkov.dev" || source.username || source.password) return null;
  }
  // Existing on-origin portraits stay unoptimized, remote achievement artwork
  // is a lazy browser fetch to the same host allowed by the Next image config.
  // eslint-disable-next-line @next/next/no-img-element -- no Next image server
  return <img {...props} src={src} alt={alt ?? ""} style={style} loading={loading ?? "lazy"}
    referrerPolicy={local ? props.referrerPolicy : "no-referrer"} />;
}
