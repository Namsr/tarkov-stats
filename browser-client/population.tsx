import { createRoot } from "react-dom/client";
import AveragePage from "@/components/AveragePage";
import ModeUnavailable from "@/components/ModeUnavailable";
import { FavoritesProvider } from "@/lib/favorites/context";
import { LanguageProvider } from "@/lib/i18n/context";
import type { Dict } from "@/lib/i18n/dictionary";
import { NativeRoutesProvider } from "@/lib/native-routes-context";
import { PLAYER_LEVELS_V2026_07_22 } from "@/lib/player-level-table";
import { cumulativeLevelBands } from "@/lib/seasonal/ui";

type Initial = {
  mode: "regular" | "pve" | "seasonal";
  cycleId?: string;
  seasonalCycleId?: string;
  levelBands?: boolean;
  nativeArena: boolean;
};

const levelBands = cumulativeLevelBands(PLAYER_LEVELS_V2026_07_22);

function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  const route = document.getElementById("rust-population-initial")?.textContent;
  if (!encoded || !route) return;
  const messages: Dict = JSON.parse(encoded);
  const initial: Initial = JSON.parse(route);
  const page = initial.mode === "seasonal" && !initial.cycleId
    ? <ModeUnavailable seasonal />
    : <AveragePage mode={initial.mode} cycleId={initial.cycleId} seasonalCycleId={initial.seasonalCycleId}
        levelBands={initial.levelBands ? levelBands : undefined} />;
  createRoot(container).render(
    <LanguageProvider initialLang={lang} messages={messages}>
      <NativeRoutesProvider arena={initial.nativeArena}>
        <FavoritesProvider>{page}</FavoritesProvider>
      </NativeRoutesProvider>
    </LanguageProvider>
  );
}

const container = document.getElementById("rust-population-client");
if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
