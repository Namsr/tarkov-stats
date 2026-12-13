import { createRoot } from "react-dom/client";
import { useBrowserQuery } from "./location-query";
import ComparePage from "@/components/ComparePage";
import { FavoritesProvider } from "@/lib/favorites/context";
import { LanguageProvider } from "@/lib/i18n/context";
import type { Dict } from "@/lib/i18n/dictionary";

function Client({ seasonalCycleId }: { seasonalCycleId: string | null }) {
  const [searchParams, replace] = useBrowserQuery("replace");
  return <ComparePage seasonalCycleId={seasonalCycleId} searchParams={searchParams} replace={replace} />;
}

function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  if (!encoded) return;
  const messages: Dict = JSON.parse(encoded);
  const seasonalCycleId = container.dataset.seasonalCycleId || null;
  createRoot(container).render(
    <LanguageProvider initialLang={lang} messages={messages}>
      <FavoritesProvider><Client seasonalCycleId={seasonalCycleId} /></FavoritesProvider>
    </LanguageProvider>
  );
}

const container = document.getElementById("rust-compare-client");
if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
