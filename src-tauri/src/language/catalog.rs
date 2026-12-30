use icu_locale::{Locale, LocaleExpander};
use serde::{Deserialize, Deserializer, Serialize};
use std::{collections::BTreeMap, sync::LazyLock};

type Catalog = BTreeMap<String, String>;
static CATALOGS: LazyLock<BTreeMap<String, Catalog>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/languages.json")))
        .expect("catalogs validated by build.rs")
});

/// Only built-in choices or keys from the embedded catalogs can be persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct UiLanguage(&'static str);

impl Default for UiLanguage {
    fn default() -> Self {
        Self::ENGLISH
    }
}

impl<'de> Deserialize<'de> for UiLanguage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = String::deserialize(deserializer)?;
        Ok(Self::parse(&code).unwrap_or_default())
    }
}

impl UiLanguage {
    pub(super) const SYSTEM: Self = Self("system");
    pub(super) const ENGLISH: Self = Self("en");

    pub(super) fn parse(code: &str) -> Option<Self> {
        match code {
            "system" => Some(Self::SYSTEM),
            "en" => Some(Self::ENGLISH),
            _ => CATALOGS.get_key_value(code).map(|(key, _)| Self(key)),
        }
    }

    pub(super) fn resolve(self, system_language: &str) -> Self {
        if self != Self::SYSTEM {
            return self;
        }
        Self::parse(system_language)
            .filter(|lang| *lang != Self::SYSTEM)
            .unwrap_or_default()
    }

    pub(crate) fn code(self) -> &'static str {
        self.0
    }

    pub(crate) fn text(self, source: &'static str) -> &'static str {
        CATALOGS
            .get(self.0)
            .and_then(|catalog| catalog.get(source))
            .filter(|message| !message.is_empty())
            .map_or(source, String::as_str)
    }

    fn lookup(tag: &str) -> Option<Self> {
        Self::parse(tag)
            .filter(|lang| *lang != Self::SYSTEM)
            .or_else(|| {
                CATALOGS.iter().find_map(|(code, messages)| {
                    messages
                        .get("$aliases")?
                        .split_whitespace()
                        .any(|alias| alias == tag)
                        .then_some(Self(code))
                })
            })
    }

    // Mirror Intl.Locale in src/i18n/locale.ts, including the inferred script.
    fn for_locale(locale: &str, lookup: impl Fn(&str) -> Option<Self>) -> Option<Self> {
        let mut id = locale.replace('_', "-").parse::<Locale>().ok()?.id;
        if let Some(found) = lookup(&id.to_string()) {
            return Some(found);
        }
        let expander = LocaleExpander::new_common();
        expander.maximize(&mut id);
        if let Some(found) = lookup(&id.to_string()) {
            return Some(found);
        }
        if let Some(region) = id.region {
            let tag = format!("{}-{region}", id.language);
            if let Some(found) = lookup(&tag) {
                let mut regional = id.clone();
                regional.script = None;
                expander.maximize(&mut regional);
                if regional.script == id.script {
                    return Some(found);
                }
            }
        }
        if let Some(script) = id.script {
            if let Some(found) = lookup(&format!("{}-{script}", id.language)) {
                return Some(found);
            }
        }
        // Only a real language file is a catch-all for its regional variants.
        lookup(id.language.as_str()).filter(|lang| lang.code() == id.language.as_str())
    }

    pub(crate) fn for_browser(header: &str) -> Self {
        let mut best = Self::ENGLISH;
        let mut quality = 0.0;
        for item in header.split(',') {
            let mut parts = item.split(';');
            let tag = parts.next().unwrap().trim();
            let weight = parts.next().map_or(1.0, |q| {
                q.trim()
                    .strip_prefix("q=")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.0)
            });
            if weight > quality && weight <= 1.0 {
                if let Some(found) = Self::for_locale(tag, Self::lookup) {
                    best = found;
                    quality = weight;
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_translation_file_is_selectable_and_round_trips() {
        for entry in std::fs::read_dir("../src/i18n").unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let code = path.file_stem().unwrap().to_str().unwrap();
            let language = UiLanguage::parse(code).unwrap();
            assert_eq!(UiLanguage::SYSTEM.resolve(code), language);
            assert_eq!(UiLanguage::for_browser(code), language);
            let saved = serde_json::to_string(&language).unwrap();
            assert_eq!(saved, format!(r#""{code}""#));
            assert_eq!(
                serde_json::from_str::<UiLanguage>(&saved).unwrap(),
                language
            );
            let messages: Catalog = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            for key in ["Quit", "Settings", "Authorization received"] {
                let value = messages.get(key).filter(|s| !s.is_empty());
                assert_eq!(language.text(key), value.map_or(key, String::as_str));
            }
        }
    }

    #[test]
    fn unknown_codes_cannot_be_selected_or_used_as_menu_languages() {
        assert_eq!(UiLanguage::parse("../missing"), None);
        assert_eq!(UiLanguage::SYSTEM.resolve("system"), UiLanguage::ENGLISH);
        assert_eq!(UiLanguage::SYSTEM.resolve("missing"), UiLanguage::ENGLISH);
        assert_eq!(UiLanguage::ENGLISH.resolve("zh-CN"), UiLanguage::ENGLISH);
        assert_eq!(UiLanguage::ENGLISH.text("Quit"), "Quit");
        let chinese = UiLanguage::parse("zh-CN").unwrap();
        assert_eq!(chinese.resolve("en").text("Quit"), "退出");
        assert_eq!(chinese.text("Missing key"), "Missing key");
    }

    #[test]
    fn callback_matches_regions_without_changing_the_requested_script() {
        let languages = ["fr", "fr-CA", "pt-BR", "zh-CN", "zh-Hant"];
        let lookup = |tag: &str| {
            languages
                .into_iter()
                .find(|&code| code == tag)
                .map(UiLanguage)
        };
        for (tag, expected) in [
            ("fr-Latn-CA", "fr-CA"),
            ("fr-CA-u-nu-latn", "fr-CA"),
            ("fr-BE", "fr"),
            ("pt-Latn-BR", "pt-BR"),
            ("zh-Hant-CN", "zh-Hant"),
            ("zh-TW", "zh-Hant"),
        ] {
            assert_eq!(
                UiLanguage::for_locale(tag, lookup).unwrap().code(),
                expected,
                "{tag}"
            );
        }
        assert!(UiLanguage::for_locale("pt-PT", lookup).is_none());
    }

    #[test]
    fn callback_uses_the_highest_ranked_supported_browser_language() {
        for header in [
            "ZH_cn",
            "zh-CN, en",
            "en;q=0.3,zh-CN;q=0.8",
            "missing,zh-CN;q=0.7,en;q=0.5",
        ] {
            assert_eq!(UiLanguage::for_browser(header).code(), "zh-CN", "{header}");
        }
        for header in ["", "en,zh-CN", "zh-CN;q=0", "zh-CN;q=bad", "*"] {
            assert_eq!(UiLanguage::for_browser(header).code(), "en", "{header}");
        }
        for header in ["zh-Hant", "zh-TW", "zh-HK"] {
            assert_ne!(UiLanguage::for_browser(header).code(), "zh-CN");
        }
    }
}
