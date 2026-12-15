use crate::{about::LINK, i18n::Lang};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CommunityFeatures {
    pub seasonal: bool,
    pub review: bool,
    pub client_path: Option<String>,
}

#[component]
pub fn Community(lang: RwSignal<Lang>, features: CommunityFeatures) -> impl IntoView {
    view! {
        <main class="page-frame project-page">
            <header class="project-page__hero">
                <p class="page-kicker">{move || lang.get().t("community.kicker")}</p>
                <h1 class="page-title">{move || lang.get().t("community.title")}</h1>
                <p class="project-page__lead">{move || lang.get().t("community.intro")}</p>
            </header>
            {match features.client_path {
                Some(path) => view! {
                    <div id="rust-community-client" data-after-rust-shell="true"
                        data-seasonal-helper=features.seasonal.to_string()
                        data-community-review=features.review.to_string()></div>
                    <script type="module" src=path></script>
                }.into_any(),
                None => view! {
                    <section class="coming-soon data-panel">
                        <span class="coming-soon__status">{move || lang.get().t("community.soon")}</span>
                        <h2 class="section-heading">{move || lang.get().t("community.soonTitle")}</h2>
                        <p>{move || lang.get().t("community.soonDescription")}</p>
                    </section>
                }.into_any(),
            }}
            <section class="community-links data-panel" aria-labelledby="community-links">
                <div>
                    <p class="section-kicker">{move || lang.get().t("community.linksKicker")}</p>
                    <h2 id="community-links" class="section-heading">{move || lang.get().t("community.linksTitle")}</h2>
                    <p>{move || lang.get().t("community.linksDescription")}</p>
                </div>
                <div class="project-cta__actions">
                    <a class="tactical-button" href=LINK.discord.as_str() target="_blank" rel="noopener noreferrer">{"Discord"}</a>
                    <a class="ghost-button" href=LINK.github.as_str() target="_blank" rel="noopener noreferrer">{"GitHub"}</a>
                    <a class="ghost-button" href="/support">{move || lang.get().t("nav.support")}</a>
                </div>
            </section>
        </main>
    }
}
