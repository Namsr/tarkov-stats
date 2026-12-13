import { createRoot } from "react-dom/client";
import CommunityHelper from "@/components/CommunityHelper";
import { LanguageProvider } from "@/lib/i18n/context";
import { messagesFor } from "@/lib/i18n/dictionary";

const container = document.getElementById("rust-community-client");
if (container) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const seasonalEnabled = container.dataset.seasonalHelper === "true";
  const reviewEnabled = container.dataset.communityReview === "true";
  if (seasonalEnabled || reviewEnabled) {
    createRoot(container).render(
      <LanguageProvider initialLang={lang} messages={messagesFor(lang)}>
        <CommunityHelper seasonalEnabled={seasonalEnabled} reviewEnabled={reviewEnabled} defaultExpanded />
      </LanguageProvider>,
    );
  }
}
