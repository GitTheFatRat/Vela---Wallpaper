use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::config::Language;
use crate::error::VelaError;

const DEFAULT_EN_TOML: &str = include_str!("../../../locales/en.toml");
const DEFAULT_VI_TOML: &str = include_str!("../../../locales/vi.toml");

#[derive(Debug, Clone)]
pub struct Catalog {
    language: Language,
    entries: BTreeMap<String, String>,
    fallback: BTreeMap<String, String>,
}

impl Catalog {
    /// Loads the built-in catalog for `language`, keeping English as the fallback table.
    pub fn load_default(language: Language) -> Result<Self, VelaError> {
        let fallback = parse_locale_toml(DEFAULT_EN_TOML)?;
        let entries = match language {
            Language::En => fallback.clone(),
            Language::Vi => parse_locale_toml(DEFAULT_VI_TOML)?,
        };
        Ok(Self {
            language,
            entries,
            fallback,
        })
    }

    /// Loads a catalog from an override TOML string with built-in English fallback.
    pub fn from_toml_str(language: Language, raw: &str) -> Result<Self, VelaError> {
        let fallback = parse_locale_toml(DEFAULT_EN_TOML)?;
        let entries = parse_locale_toml(raw)?;
        Ok(Self {
            language,
            entries,
            fallback,
        })
    }

    /// Loads a catalog override from disk with built-in English fallback.
    pub fn from_file(language: Language, path: &Path) -> Result<Self, VelaError> {
        let raw = fs::read_to_string(path).map_err(|source| VelaError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(language, &raw)
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// Looks up `key` in the active language, falling back to English, then the raw key.
    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        if let Some(value) = self.entries.get(key) {
            return value.as_str();
        }
        if let Some(value) = self.fallback.get(key) {
            if self.language != Language::En {
                tracing::warn!(?self.language, key, "missing translation key; falling back to en");
            }
            return value.as_str();
        }
        tracing::warn!(?self.language, key, "unknown translation key");
        key
    }

    /// Looks up `key` and replaces `{name}` placeholders using `args`.
    pub fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut rendered = self.t(key).to_string();
        for (name, value) in args {
            let token = format!("{{{name}}}");
            rendered = rendered.replace(&token, value);
        }
        rendered
    }
}

fn parse_locale_toml(raw: &str) -> Result<BTreeMap<String, String>, VelaError> {
    toml::from_str(raw).map_err(|source| VelaError::LocaleParse {
        source: Box::new(source),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn default_en_and_vi_catalogs_have_key_parity() {
        let en = Catalog::load_default(Language::En).unwrap();
        let vi = Catalog::load_default(Language::Vi).unwrap();

        let en_keys: BTreeSet<_> = en.entries.keys().cloned().collect();
        let vi_keys: BTreeSet<_> = vi.entries.keys().cloned().collect();
        assert_eq!(en_keys, vi_keys);
        assert!(!en_keys.is_empty());
    }

    #[test]
    fn falls_back_to_english_then_key() {
        let catalog =
            Catalog::from_toml_str(Language::Vi, "\"nav.library\" = \"Thu vien\"").unwrap();

        assert_eq!(catalog.t("nav.library"), "Thu vien");
        assert_eq!(catalog.t("tray.quit"), "Quit");
        assert_eq!(catalog.t("does.not.exist"), "does.not.exist");
    }

    #[test]
    fn replaces_named_placeholders() {
        let en = Catalog::load_default(Language::En).unwrap();
        let msg = en.t_args(
            "error.backend_init_failed",
            &[("backend", "DX12"), ("fallback", "Vulkan")],
        );
        assert_eq!(msg, "Failed to initialize DX12. Switched to Vulkan.");
    }
}
