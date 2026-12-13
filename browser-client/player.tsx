import { createRoot } from "react-dom/client";
import RegularPlayer from "@/components/RegularPlayer";
import SeasonalPlayer from "@/components/SeasonalPlayer";
import ModeUnavailable from "@/components/ModeUnavailable";
import { FavoritesProvider } from "@/lib/favorites/context";
import { LanguageProvider } from "@/lib/i18n/context";
import type { Dict } from "@/lib/i18n/dictionary";
import { PLAYER_LEVELS_V2026_07_22 } from "@/lib/player-level-table";
import type { RegularProfileOverview } from "@/lib/regular-profile-overview";
import { cumulativeLevelBands } from "@/lib/seasonal/ui";
import "@/components/profile.css";
import "@/components/arena-profile.css";

type Initial =
  | { mode: "regular" | "pve" | "arena"; aid: string; initialOverview?: RegularProfileOverview }
  | { mode: "seasonal"; aid: string; cycleId: string | null };

const levels = cumulativeLevelBands(PLAYER_LEVELS_V2026_07_22);

function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  const route = document.getElementById("rust-player-initial")?.textContent;
  if (!encoded || !route) return;
  const messages: Dict = JSON.parse(encoded);
  const initial: Initial = JSON.parse(route);
  const player = initial.mode === "seasonal"
    ? initial.cycleId == null
      ? <ModeUnavailable seasonal />
      : <SeasonalPlayer aid={Number(initial.aid)} cycleId={initial.cycleId} levelBands={levels} />
    : <RegularPlayer aid={initial.aid} mode={initial.mode} initialOverview={initial.initialOverview} />;
  createRoot(container).render(
    <LanguageProvider initialLang={lang} messages={messages}>
      <FavoritesProvider>{player}</FavoritesProvider>
    </LanguageProvider>
  );
}

const container = document.getElementById("rust-player-client");
if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
