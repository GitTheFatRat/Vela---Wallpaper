use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{Config, HardwareTier};
use crate::error::VelaError;

pub const MAX_REPORT_LOG_LINES: usize = 100;

/// Computes total file size in bytes inside `dir` recursively.
pub fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total = total.saturating_add(dir_size_bytes(&path));
        } else if let Ok(meta) = fs::metadata(&path) {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Safely deletes all files and subdirectories inside `dir` while keeping `dir` itself intact.
pub fn clear_dir_contents(dir: &Path) -> Result<(usize, u64), VelaError> {
    if !dir.exists() {
        return Ok((0, 0));
    }
    let root = fs::canonicalize(dir).map_err(|source| VelaError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;

    for entry in fs::read_dir(&root).map_err(|source| VelaError::Io {
        path: root.clone(),
        source,
    })? {
        let entry = entry.map_err(|source| VelaError::Io {
            path: root.clone(),
            source,
        })?;
        let raw_path = entry.path();
        let Ok(canonical) = fs::canonicalize(&raw_path) else {
            continue;
        };
        if !canonical.starts_with(&root) || canonical == root {
            continue;
        }
        if canonical.is_dir() {
            let sub_bytes = dir_size_bytes(&canonical);
            fs::remove_dir_all(&canonical).map_err(|source| VelaError::Io {
                path: canonical,
                source,
            })?;
            freed_bytes = freed_bytes.saturating_add(sub_bytes);
            removed_files += 1;
        } else if canonical.is_file() {
            let size = fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
            fs::remove_file(&canonical).map_err(|source| VelaError::Io {
                path: canonical,
                source,
            })?;
            freed_bytes = freed_bytes.saturating_add(size);
            removed_files += 1;
        }
    }
    Ok((removed_files, freed_bytes))
}

/// Replaces personal home prefixes, username, URL credentials, query tokens, and bearer tokens.
pub fn redact_personal_paths(input: &str, username_hint: Option<&str>) -> String {
    let hint = username_hint.map(str::trim).filter(|u| u.len() >= 2);
    let mut out = redact_windows_drive_users(input, '\\', hint);
    out = redact_windows_drive_users(&out, '/', hint);
    out = redact_prefix_segment(&out, "/home/", '/');

    if let Some(user) = hint {
        let escaped_win = format!(r"\{user}\");
        out = replace_unicode_case_insensitive(&out, &escaped_win, r"\<USER>\");
        let escaped_unix = format!("/{user}/");
        out = replace_unicode_case_insensitive(&out, &escaped_unix, "/<USER>/");
        let win_end = format!(r"\{user}");
        out = replace_unicode_case_insensitive_boundary(&out, &win_end, r"\<USER>");
        let unix_end = format!("/{user}");
        out = replace_unicode_case_insensitive_boundary(&out, &unix_end, "/<USER>");
    }
    redact_secrets_and_urls(&out)
}

/// Strips control characters (preventing CR/LF log injection) and caps UTF-8 length safely.
pub fn sanitize_single_line_log(input: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_bytes));
    let mut prev_space = true;
    for ch in input.chars() {
        let normalized = if ch.is_control() || ch == '\t' {
            ' '
        } else {
            ch
        };
        if normalized == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if out.len() + normalized.len_utf8() > max_bytes {
            break;
        }
        out.push(normalized);
    }
    out.trim_end().to_string()
}

fn redact_secrets_and_urls(text: &str) -> String {
    let mut out = redact_url_userinfo(text);
    out = redact_query_secrets(&out);
    redact_bearer_tokens(&out)
}

fn redact_url_userinfo(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("://") {
        let auth_start = cursor + rel + 3;
        out.push_str(&text[cursor..auth_start]);
        let rest = &text[auth_start..];
        let end_auth = rest
            .find(|c: char| {
                matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | ']') || c.is_whitespace()
            })
            .unwrap_or(rest.len());
        let authority = &rest[..end_auth];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("<REDACTED>@");
            cursor = auth_start + at_pos + 1;
        } else {
            cursor = auth_start;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_query_secrets(text: &str) -> String {
    const KEYS: [&str; 11] = [
        "access_token=",
        "api_key=",
        "apikey=",
        "signature=",
        "password=",
        "token=",
        "secret=",
        "auth=",
        "pass=",
        "sig=",
        "key=",
    ];
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while cursor < text.len() {
        let rest_lower = &lower[cursor..];
        let mut matched: Option<(usize, usize)> = None;
        for key in KEYS {
            if let Some(rel) = rest_lower.find(key) {
                let abs = cursor + rel;
                let prev = text[..abs].chars().next_back();
                if matches!(prev, Some('?' | '&' | ';'))
                    && matched.is_none_or(|(best, _)| abs < best)
                {
                    matched = Some((abs, key.len()));
                }
            }
        }
        let Some((pos, key_len)) = matched else {
            out.push_str(&text[cursor..]);
            break;
        };
        let val_start = pos + key_len;
        out.push_str(&text[cursor..val_start]);
        out.push_str("<REDACTED>");
        let val_end = text[val_start..]
            .find(|c: char| {
                matches!(c, '&' | '#' | '"' | '\'' | ')' | ']' | '>' | ',') || c.is_whitespace()
            })
            .map(|off| val_start + off)
            .unwrap_or(text.len());
        cursor = val_end;
    }
    out
}

fn redact_bearer_tokens(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = "bearer ";
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(needle) {
        let pos = cursor + rel;
        let prev = text[..pos].chars().next_back();
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.push_str(&text[cursor..pos + needle.len()]);
            cursor = pos + needle.len();
            continue;
        }
        let val_start = pos + needle.len();
        out.push_str(&text[cursor..val_start]);
        out.push_str("<REDACTED>");
        let val_end = text[val_start..]
            .find(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | ']') || c.is_whitespace())
            .map(|off| val_start + off)
            .unwrap_or(text.len());
        cursor = val_end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn match_unicode_ci_prefix_len(text: &str, pattern: &str) -> Option<usize> {
    let pat_chars: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    if pat_chars.is_empty() {
        return None;
    }
    let mut pi = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        for lc in ch.to_lowercase() {
            if pi >= pat_chars.len() || lc != pat_chars[pi] {
                return None;
            }
            pi += 1;
        }
        if pi == pat_chars.len() {
            return Some(byte_idx + ch.len_utf8());
        }
    }
    None
}

fn replace_unicode_case_insensitive_boundary(
    text: &str,
    pattern: &str,
    replacement: &str,
) -> String {
    let indices: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < indices.len() {
        let byte_start = indices[i].0;
        if let Some(len) = match_unicode_ci_prefix_len(&text[byte_start..], pattern) {
            let end_byte = byte_start + len;
            let next_char = text[end_byte..].chars().next();
            let at_boundary = matches!(
                next_char,
                None | Some('\\' | '/' | '"' | '\'' | ',' | ';' | ')' | ']')
            ) || next_char.is_some_and(char::is_whitespace);
            if at_boundary {
                out.push_str(replacement);
                i = indices
                    .iter()
                    .position(|(b, _)| *b >= end_byte)
                    .unwrap_or(indices.len());
                continue;
            }
        }
        out.push(indices[i].1);
        i += 1;
    }
    out
}

fn redact_windows_drive_users(text: &str, sep: char, username_hint: Option<&str>) -> String {
    let needle = if sep == '\\' { r":\users\" } else { ":/users/" };
    let lower = text.to_ascii_lowercase();
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find(needle) {
        let colon_pos = cursor + rel;
        if colon_pos == 0 || !text.as_bytes()[colon_pos - 1].is_ascii_alphabetic() {
            result.push_str(&text[cursor..colon_pos + needle.len()]);
            cursor = colon_pos + needle.len();
            continue;
        }
        let drive_pos = colon_pos - 1;
        let prefix_end = colon_pos + needle.len();
        result.push_str(&text[cursor..drive_pos]);
        result.push_str(&text[drive_pos..prefix_end]);
        result.push_str("<USER>");
        let rest = &text[prefix_end..];
        cursor = if let Some(hint_len) =
            username_hint.and_then(|h| match_unicode_ci_prefix_len(rest, h))
        {
            prefix_end + hint_len
        } else {
            match rest.find(sep) {
                Some(off) => prefix_end + off,
                None => rest
                    .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                    .map(|off| prefix_end + off)
                    .unwrap_or(text.len()),
            }
        };
    }
    result.push_str(&text[cursor..]);
    result
}

fn redact_prefix_segment(text: &str, needle_lower: &str, sep: char) -> String {
    let lower = text.to_ascii_lowercase();
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;

    while let Some(rel_pos) = lower[cursor..].find(needle_lower) {
        let start = cursor + rel_pos;
        result.push_str(&text[cursor..start]);
        result.push_str(&text[start..start + needle_lower.len()]);
        result.push_str("<USER>");

        let after_prefix = start + needle_lower.len();
        cursor = match text[after_prefix..].find(sep) {
            Some(off) => after_prefix + off,
            None => text[after_prefix..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .map(|off| after_prefix + off)
                .unwrap_or(text.len()),
        };
    }
    result.push_str(&text[cursor..]);
    result
}

fn replace_unicode_case_insensitive(text: &str, pattern: &str, replacement: &str) -> String {
    let pat_chars: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    if pat_chars.is_empty() {
        return text.to_string();
    }
    let indices: Vec<(usize, char)> = text.char_indices().collect();
    let mut result = String::with_capacity(text.len());
    let mut i = 0;
    while i < indices.len() {
        let mut matched_end = None;
        let mut pi = 0;
        let mut j = i;
        while pi < pat_chars.len() && j < indices.len() {
            let mut lc = indices[j].1.to_lowercase();
            let mut ok = true;
            for ch in &mut lc {
                if pi >= pat_chars.len() || ch != pat_chars[pi] {
                    ok = false;
                    break;
                }
                pi += 1;
            }
            if !ok {
                break;
            }
            j += 1;
            if pi == pat_chars.len() {
                matched_end = Some(j);
                break;
            }
        }
        if let Some(end_idx) = matched_end {
            result.push_str(replacement);
            i = end_idx;
        } else {
            result.push(indices[i].1);
            i += 1;
        }
    }
    result
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemReport {
    pub adapter_name: String,
    pub driver_info: String,
    pub backend: String,
    pub os_info: String,
    pub tier: HardwareTier,
    pub config: Config,
    pub recent_logs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SystemReportInput<'a> {
    pub adapter_name: &'a str,
    pub driver_info: &'a str,
    pub backend: &'a str,
    pub os_info: &'a str,
    pub tier: HardwareTier,
    pub config: &'a Config,
    pub log_lines: &'a [String],
    pub username_hint: Option<&'a str>,
}

/// Builds an anonymized System Report keeping at most the last 100 redacted log lines.
pub fn build_system_report(input: SystemReportInput<'_>) -> SystemReport {
    let start = input.log_lines.len().saturating_sub(MAX_REPORT_LOG_LINES);
    let recent_logs = input.log_lines[start..]
        .iter()
        .map(|line| {
            sanitize_single_line_log(&redact_personal_paths(line, input.username_hint), 4096)
        })
        .collect();

    let mut clean_cfg = input.config.clone();
    clean_cfg.storage.addons_dir =
        redact_personal_paths(&clean_cfg.storage.addons_dir, input.username_hint);
    clean_cfg.storage.cache_dir =
        redact_personal_paths(&clean_cfg.storage.cache_dir, input.username_hint);
    clean_cfg.graphics.gpu_preference =
        redact_personal_paths(&clean_cfg.graphics.gpu_preference, input.username_hint);
    for entry in &mut clean_cfg.performance.process_blacklist {
        *entry = redact_personal_paths(entry, input.username_hint);
    }

    SystemReport {
        adapter_name: input.adapter_name.to_string(),
        driver_info: input.driver_info.to_string(),
        backend: input.backend.to_string(),
        os_info: input.os_info.to_string(),
        tier: input.tier,
        config: clean_cfg,
        recent_logs,
    }
}

impl SystemReport {
    pub fn to_json_pretty(&self) -> Result<String, VelaError> {
        serde_json::to_string_pretty(self).map_err(|source| VelaError::IpcJson { source })
    }

    pub fn to_text(&self) -> String {
        let mut lines = vec![
            format!("Adapter: {}", self.adapter_name),
            format!("Driver: {}", self.driver_info),
            format!("Backend: {}", self.backend),
            format!("OS: {}", self.os_info),
            format!("Tier: {:?}", self.tier),
            format!("Logs ({}):", self.recent_logs.len()),
        ];
        for log in &self.recent_logs {
            lines.push(format!("  {log}"));
        }
        lines.join("\n")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

/// Parses `"1.2.3"` or `"v1.2.3"` into `SemVer`.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
    })
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub html_url: String,
}

/// Extracts `tag_name` and `html_url` from a GitHub Releases API JSON response (no network call).
pub fn parse_github_release_json(json_str: &str) -> Result<ReleaseInfo, VelaError> {
    let value: serde_json::Value =
        serde_json::from_str(json_str).map_err(|source| VelaError::IpcJson { source })?;
    let tag_name = value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "release JSON missing tag_name".to_string(),
        })?;
    let html_url = value
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();

    Ok(ReleaseInfo {
        tag_name: tag_name.to_string(),
        html_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_windows_and_linux_personal_paths() {
        let win = r"Failed reading C:\Users\Alice\AppData\Local\Vela\config.toml";
        let redacted = redact_personal_paths(win, Some("Alice"));
        assert!(!redacted.contains("Alice"));
        assert!(redacted.contains(r"C:\Users\<USER>\AppData\Local\Vela\config.toml"));

        let win_lower = r"Error at c:\users\bob\Videos\clip.mp4";
        assert!(!redact_personal_paths(win_lower, None).contains("bob"));

        let linux = "/home/charlie/.config/vela/config.toml";
        assert_eq!(
            redact_personal_paths(linux, None),
            "/home/<USER>/.config/vela/config.toml"
        );
    }

    #[test]
    fn builds_report_capped_to_last_100_redacted_lines_and_json_round_trips() {
        let logs: Vec<String> = (0..130)
            .map(|i| format!(r"line {i} C:\Users\TestUser\file.log"))
            .collect();
        let cfg = Config::default();
        let report = build_system_report(SystemReportInput {
            adapter_name: "RTX 3060",
            driver_info: "560.94",
            backend: "dx12",
            os_info: "Windows 10",
            tier: HardwareTier::Medium,
            config: &cfg,
            log_lines: &logs,
            username_hint: Some("TestUser"),
        });

        assert_eq!(report.recent_logs.len(), 100);
        assert!(report.recent_logs[0].starts_with("line 30 "));
        assert!(report.recent_logs.iter().all(|l| !l.contains("TestUser")));

        let json = report.to_json_pretty().unwrap();
        let parsed: SystemReport = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, report);
        assert!(report.to_text().contains("RTX 3060"));
    }

    #[test]
    fn parses_semver_and_github_release_json() {
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(!is_newer_version("1.0.0", "v1.0.0"));
        assert!(!is_newer_version("1.2.0", "1.1.9"));
        assert!(!is_newer_version("bad", "1.0.0"));

        let json =
            r#"{"tag_name":"v0.2.1","html_url":"https://github.com/org/vela/releases/tag/v0.2.1"}"#;
        let info = parse_github_release_json(json).unwrap();
        assert_eq!(info.tag_name, "v0.2.1");
        assert!(info.html_url.contains("v0.2.1"));
    }

    #[test]
    fn measures_and_clears_cache_dir_safely() {
        let dir = std::env::temp_dir().join(format!("vela_cache_clear_{}", std::process::id()));
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.bin"), vec![1u8; 256]).unwrap();
        fs::write(dir.join("sub/b.bin"), vec![2u8; 128]).unwrap();

        assert_eq!(dir_size_bytes(&dir), 384);
        let (removed, freed) = clear_dir_contents(&dir).unwrap();
        assert_eq!(removed, 2);
        assert_eq!(freed, 384);
        assert_eq!(dir_size_bytes(&dir), 0);
        assert!(dir.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }
}
