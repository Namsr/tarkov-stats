use crate::{data::ArenaInitial, i18n::Lang, shell::SiteShell, view::ArenaDashboard};
use leptos::prelude::*;

// Leptos queues its island loader with requestIdleCallback and no timeout.
// Background or busy pages can otherwise keep the server HTML forever without
// starting the browser widgets. Bound only the bootstrap's next idle request;
// immediately restore the browser scheduler for all later page tasks.
#[cfg(feature = "ssr")]
const BOUND_ISLAND_IDLE: &str = r#"
{
    const schedule = window.requestIdleCallback;
    if (typeof schedule === "function") {
        const bounded = (callback, options) => {
            window.requestIdleCallback = schedule;
            return schedule.call(window, callback, { ...options, timeout: options?.timeout ?? 500 });
        };
        window.requestIdleCallback = bounded;
        document.addEventListener("DOMContentLoaded", () => {
            if (window.requestIdleCallback === bounded) window.requestIdleCallback = schedule;
        }, { once: true });
    }
}
"#;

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

#[cfg(feature = "ssr")]
pub fn document(initial: ArenaInitial, lang: Lang, package: String) -> impl IntoView {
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
                <script type="module" nonce=leptos::nonce::use_nonce()>{BOUND_ISLAND_IDLE}</script>
                <HydrationScripts options islands=true/>
            </head>
            <body class="min-h-full flex flex-col bg-[var(--background)] text-[var(--foreground)]">
                <ArenaApp initial lang/>
                <script id="rust-ui-messages" type="application/json" inner_html=crate::i18n::document_messages(lang)></script>
            </body>
        </html>
    }
}
