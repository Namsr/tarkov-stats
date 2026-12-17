use crate::i18n::Lang;
use leptos::prelude::*;
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Deserialize)]
pub(crate) struct ProjectLinks {
    pub github: String,
    pub discord: String,
    pub twitch: String,
}

pub(crate) static LINK: LazyLock<ProjectLinks> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../lib/project-links.json"))
        .expect("checked public project links")
});

#[component]
pub fn About(lang: RwSignal<Lang>, contact: String, contact_label: String) -> impl IntoView {
    let email_href = format!("mailto:{contact}");
    let contacts = [
        ("GitHub", LINK.github.as_str(), "about.contact.github"),
        ("Discord", LINK.discord.as_str(), "about.contact.discord"),
        ("Twitch", LINK.twitch.as_str(), "about.contact.twitch"),
    ]
    .into_iter()
    .map(move |(name, href, detail)| {
        let external = !href.starts_with("mailto:");
        view! {
            <a class="contact-card data-panel" href=href
                target=external.then_some("_blank") rel=external.then_some("noopener noreferrer")>
                <strong>{name}</strong><span>{move || lang.get().t(detail)}</span>
                <span aria-hidden="true">{"↗"}</span>
            </a>
        }
    })
    .collect_view();
    view! {
        <main class="page-frame project-page">
            <header class="project-page__hero">
                <p class="page-kicker">{move || lang.get().t("about.kicker")}</p>
                <h1 class="page-title">{move || lang.get().t("about.title")}</h1>
                <p class="project-page__lead">{move || lang.get().t("about.intro")}</p>
            </header>
            <section class="project-copy data-panel" aria-labelledby="about-project">
                <h2 id="about-project" class="section-heading">{move || lang.get().t("about.projectTitle")}</h2>
                <p>{move || lang.get().t("about.mission")}</p>
                <p>{move || lang.get().t("about.source")}</p>
                <p>{move || lang.get().t("about.openSource")}</p>
                <p>{move || lang.get().t("about.independence")}</p>
            </section>
            <section aria-labelledby="about-contacts">
                <p class="section-kicker">{move || lang.get().t("about.contactsKicker")}</p>
                <h2 id="about-contacts" class="section-heading project-section-title">{move || lang.get().t("about.contactsTitle")}</h2>
                <div class="contact-grid">
                    {contacts}
                    <a class="contact-card data-panel" href=email_href>
                        <strong>{"Email"}</strong>
                        <span>{if contact_label.is_empty() { contact } else { format!("{contact_label}: {contact}") }}</span>
                        <span aria-hidden="true">{"↗"}</span>
                    </a>
                </div>
            </section>
            <div class="project-cta data-panel">
                <div>
                    <p class="section-kicker">{move || lang.get().t("about.helpKicker")}</p>
                    <h2 class="section-heading">{move || lang.get().t("about.helpTitle")}</h2>
                </div>
                <div class="project-cta__actions">
                    <a class="tactical-button" href="/support">{move || lang.get().t("about.supportCta")}</a>
                    <a class="ghost-button" href="/community">{move || lang.get().t("about.communityCta")}</a>
                </div>
            </div>
        </main>
    }
}
