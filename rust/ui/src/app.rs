use crate::{data::ArenaInitial, i18n::Lang, shell::SiteShell, view::ArenaDashboard};
use leptos::prelude::*;

#[island]
pub fn ArenaApp(initial: ArenaInitial, lang: Lang) -> impl IntoView {
    let language = RwSignal::new(lang);
    let query = initial.state.params.query();
    let return_to = if query.is_empty() {
        "/population/arena".into()
    } else {
        format!("/population/arena?{query}")
    };
    view! {<SiteShell lang=language return_to><ArenaDashboard initial lang=language/></SiteShell>}
}

#[island]
pub fn AboutApp(
    lang: Lang,
    return_to: String,
    contact: String,
    contact_label: String,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {<SiteShell lang=language return_to><crate::about::About lang=language contact contact_label/></SiteShell>}
}

#[cfg(feature = "ssr")]
pub fn document(initial: ArenaInitial, lang: Lang, package: String) -> impl IntoView {
    page_document(lang, package, true, view! { <ArenaApp initial lang/> })
}

#[cfg(feature = "ssr")]
pub fn about_document(
    lang: Lang,
    package: String,
    return_to: String,
    contact: String,
) -> impl IntoView {
    // Send only the localized label, never the address from the legacy dictionary.
    let contact_label = lang
        .t("about.contact.email")
        .split_once(':')
        .map_or_else(String::new, |(label, _)| label.into());
    page_document(
        lang,
        package,
        false,
        view! { <AboutApp lang return_to contact contact_label/> },
    )
}

#[island]
pub fn NotFoundApp(lang: Lang) -> impl IntoView {
    let language = RwSignal::new(lang);
    let return_to = "/".to_owned();
    view! {
        <SiteShell lang=language return_to>
            <main class="page-frame">
                <p class="page-kicker">"404"</p>
                <h1 class="page-title">{move || language.get().t("notFound.title")}</h1>
                <p class="mt-5 max-w-2xl text-[var(--muted)]">{move || language.get().t("notFound.description")}</p>
                <a href="/" class="mt-6 inline-block text-[var(--accent)] hover:underline">{move || language.get().t("common.back")}</a>
            </main>
        </SiteShell>
    }
}

#[cfg(feature = "ssr")]
pub fn not_found_document(lang: Lang, package: String) -> impl IntoView {
    page_document(lang, package, false, view! {<NotFoundApp lang/>})
}

#[cfg(feature = "ssr")]
fn page_document(
    lang: Lang,
    package: String,
    with_legacy_contact: bool,
    body: impl IntoView,
) -> impl IntoView {
    let options = LeptosOptions::builder()
        .output_name("tarkov_ui")
        .site_pkg_dir(package.clone())
        .build();
    view! {
        <!DOCTYPE html>
        <html lang=lang.as_str() class="h-full antialiased">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <title>{lang.t("meta.title")}</title>
                <meta name="description" content=lang.t("meta.description")/>
                <link rel="icon" href="/favicon.ico"/>
                <link rel="icon" type="image/svg+xml" sizes="any" href="/icon.svg"/>
                <link rel="stylesheet" href=format!("/{package}/tarkov_ui.css")/>
                <HydrationScripts options islands=true/>
            </head>
            <body class="min-h-full flex flex-col bg-[var(--background)] text-[var(--foreground)]">
                {body}
                <script id="rust-ui-messages" type="application/json" inner_html=crate::i18n::document_messages(lang, with_legacy_contact)></script>
            </body>
        </html>
    }
}
