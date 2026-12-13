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
pub fn LeaderboardApp(lang: Lang, return_to: String, client_path: String) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {
        <SiteShell lang=language return_to>
            <div id="rust-leaderboard-client" data-after-rust-shell="true">
                <main class="page-frame leaderboard-page" aria-busy="true">
                    <h1 class="page-title mt-7">{move || language.get().t("leaderboard.title")}</h1>
                    <p role="status">{move || language.get().t("common.loading")}</p>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </SiteShell>
    }
}

#[cfg(feature = "ssr")]
pub fn leaderboard_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
) -> impl IntoView {
    page_document(
        lang,
        package,
        view! { <LeaderboardApp lang return_to client_path/> },
    )
}

#[cfg(feature = "ssr")]
pub fn document(initial: ArenaInitial, lang: Lang, package: String) -> impl IntoView {
    page_document(lang, package, view! {<ArenaApp initial lang/>})
}

#[cfg(feature = "ssr")]
fn page_document(lang: Lang, package: String, body: impl IntoView) -> impl IntoView {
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
                <script id="rust-ui-messages" type="application/json" inner_html=crate::i18n::document_messages(lang)></script>
            </body>
        </html>
    }
}
