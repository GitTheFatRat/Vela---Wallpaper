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

    /// Looks up `key` and replaces `{name}` placeholders in a single pass using `args`.
    pub fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        render_placeholders(self.t(key), args)
    }
}

fn render_placeholders(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push('{');
            rest = after_open;
            continue;
        };
        let name = &after_open[..close];
        if let Some((_, value)) = args.iter().find(|(k, _)| *k == name) {
            out.push_str(value);
        } else {
            out.push('{');
            out.push_str(name);
            out.push('}');
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_locale_toml(raw: &str) -> Result<BTreeMap<String, String>, VelaError> {
    toml::from_str(crate::config::strip_utf8_bom(raw)).map_err(|source| VelaError::LocaleParse {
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

    #[test]
    fn sl_r19_locale_bom_single_pass_t_args_and_parity() {
        let bom_raw = "\u{FEFF}\"nav.library\" = \"Thu vien BOM\"";
        let cat = Catalog::from_toml_str(Language::Vi, bom_raw).unwrap();
        assert_eq!(cat.t("nav.library"), "Thu vien BOM");
        assert_eq!(cat.t("tray.quit"), "Quit");
        assert_eq!(cat.t("missing.raw.key"), "missing.raw.key");

        // Single-pass substitution must not re-expand placeholder tokens inside user values.
        let injected = cat.t_args(
            "error.backend_init_failed",
            &[("backend", "{fallback}"), ("fallback", "Warp")],
        );
        assert_eq!(
            injected,
            "Failed to initialize {fallback}. Switched to Warp."
        );
        assert_eq!(
            render_placeholders("a={x} b={unknown} c={", &[("x", "1")]),
            "a=1 b={unknown} c={"
        );

        let en = Catalog::load_default(Language::En).unwrap();
        let vi = Catalog::load_default(Language::Vi).unwrap();
        let extract_ph = |s: &str| -> BTreeSet<String> {
            let mut set = BTreeSet::new();
            let mut rest = s;
            while let Some(open) = rest.find('{') {
                let after = &rest[open + 1..];
                let Some(close) = after.find('}') else { break };
                let name = &after[..close];
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    set.insert(name.to_string());
                }
                rest = &after[close + 1..];
            }
            set
        };
        for (k, ev) in &en.entries {
            let vv = vi.entries.get(k).expect("missing vi key");
            assert!(!ev.contains('!') && !vv.contains('!'), "bang in {k}");
            assert_eq!(
                extract_ph(ev),
                extract_ph(vv),
                "placeholder mismatch in {k}"
            );
        }

        // R18 carryover verification: Windows reserved device names and dirty update repo slugs.
        for reserved in ["CON", "PRN", "AUX", "NUL", "COM1", "LPT1", "NUL.txt"] {
            assert!(
                crate::package::validate_relative_asset_path(reserved).is_err(),
                "reserved name must fail: {reserved}"
            );
        }
        for bad_repo in ["../a", "a/b?x=1", "a b/c", "https://github.com/a/b"] {
            assert!(
                crate::addons::validate_github_repo_slug(bad_repo).is_err(),
                "dirty update_repo must fail: {bad_repo}"
            );
        }
    }
}
