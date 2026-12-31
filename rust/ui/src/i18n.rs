use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[cfg(not(target_arch = "wasm32"))]
type Messages = HashMap<String, HashMap<String, String>>;
#[cfg(not(target_arch = "wasm32"))]
static MESSAGES: std::sync::LazyLock<Messages> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../lib/i18n/messages.json"))
        .expect("checked shared UI dictionary")
});

#[cfg(target_arch = "wasm32")]
static BROWSER_MESSAGES: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();

#[cfg(all(target_arch = "wasm32", feature = "hydrate"))]
pub(crate) fn install_messages(source: &str) -> bool {
    match serde_json::from_str(source) {
        Ok(messages) => BROWSER_MESSAGES.set(messages).is_ok(),
        Err(_) => false,
    }
}

// Every unaudited document keeps its existing full public dictionary. Arena
// retains its legacy dictionary contract; no other page receives the old email.
#[cfg(feature = "ssr")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DocumentMessages {
    Public,
    Arena,
    About,
    Leaderboard,
    DesktopApp,
}

#[cfg(feature = "ssr")]
impl DocumentMessages {
    fn includes(self, key: &str) -> bool {
        if key == "about.contact.email" {
            return self == Self::Arena;
        }
        if matches!(self, Self::Public | Self::Arena) {
            return true;
        }
        // SiteShell includes a lazy React SearchBar and an interactive FAQ.
        let family = key.split_once('.').map(|(name, _)| name);
        if matches!(
            family,
            Some("nav" | "footer" | "common" | "auth" | "theme" | "faq" | "search")
        ) || key.starts_with("fav.mode.")
            || matches!(key, "home.search" | "home.allModes")
        {
            return true;
        }
        match self {
            Self::DesktopApp => false, // Only the shared shell hydrates.
            Self::About => family == Some("about"),
            // Preview metric labels and rating notes are also supplied by the
            // Rust API. Keep their families, not just literals in the TSX.
            Self::Leaderboard => {
                matches!(family, Some("leaderboard" | "arena" | "metric" | "player"))
                    || key.starts_with("seasonal.metric.")
                    || matches!(
                        key,
                        "axis.admin.unlinked"
                            | "home.openProfile"
                            | "profile.portrait"
                            | "profile.portraitUnavailable"
                    )
            }
            _ => unreachable!(),
        }
    }
}

#[cfg(feature = "ssr")]
pub(crate) fn document_messages(lang: Lang, set: DocumentMessages) -> &'static str {
    use std::{collections::BTreeMap, sync::OnceLock};

    static CACHE: [[OnceLock<String>; 5]; 2] = [const { [const { OnceLock::new() }; 5] }; 2];
    CACHE[lang as usize][set as usize].get_or_init(|| {
        let entries: BTreeMap<_, _> = MESSAGES["en"]
            .iter()
            .chain(&MESSAGES[lang.as_str()])
            .filter(|(key, _)| set.includes(key))
            .collect();
        // Keep JSON text inside the script element even if a translation contains HTML.
        serde_json::to_string(&entries)
            .expect("string dictionary is serializable")
            .replace('<', "\\u003c")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    En,
    Ru,
}
impl Lang {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ru => "ru",
        }
    }
    pub fn t(self, key: &str) -> String {
        #[cfg(not(target_arch = "wasm32"))]
        let message = MESSAGES
            .get(self.as_str())
            .and_then(|entries| entries.get(key))
            .or_else(|| MESSAGES.get("en").and_then(|entries| entries.get(key)));
        #[cfg(target_arch = "wasm32")]
        let message = BROWSER_MESSAGES.get().and_then(|entries| entries.get(key));
        message.cloned().unwrap_or_else(|| key.into())
    }
    pub fn text(self, key: &str, vars: &[(&str, String)]) -> String {
        let text = self.t(key);
        let mut output = String::new();
        let mut rest = text.as_str();
        while let Some(start) = rest.find('{') {
            output.push_str(&rest[..start]);
            let tail = &rest[start + 1..];
            if let Some(end) = tail.find('}') {
                let key = &tail[..end];
                let valid = !key.is_empty()
                    && key
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_');
                if let Some((_, value)) = vars.iter().find(|(name, _)| valid && *name == key) {
                    output.push_str(value);
                } else {
                    output.push_str(&rest[start..start + end + 2]);
                }
                rest = &tail[end + 1..];
            } else {
                output.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
        output.push_str(rest);
        output
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_languages_and_fallbacks() {
        assert_eq!(MESSAGES["en"].len(), MESSAGES["ru"].len());
        assert_eq!(Lang::En.t("meta.title"), "Tarkov Stats Comparator");
        assert!(Lang::Ru.t("meta.title").contains("Tarkov Stats"));
        let missing_key = "unknown.key";
        assert_eq!(Lang::En.t(missing_key), missing_key);
        assert!(
            Lang::En
                .text("average.basedOn", &[("n", "42".into())])
                .contains("42")
        );
    }
}
