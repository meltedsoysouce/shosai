//! Pure template generators for `shosai init`.

use crate::time::Now;

/// Returns the default initial `shosai.toml` content (spec §3.2).
///
/// Matches the OKF minimal configuration with commented examples for common
/// vault customizations (`stale_after`, `unknown_fields`, `search`).
#[must_use]
pub const fn default_shosai_toml() -> &'static str {
    r#"# Shosai (書斎) Vault configuration
# This file marks the Vault root. Subdirectories may place their own `shosai.toml`
# (without `root = true`) to override settings for that subtree.

[vault]
root = true

[exclude]
paths = []

[lint]
# Unknown frontmatter keys: "allow" | "warn" | "error"
unknown_fields = "allow"
okf_conformance = true
allow_okf_standard_fields = true

[freshness]
# Default validity duration for `shosai new` and `shosai renew`
ttl = "30d"
# Grace period from first `shosai lint --fix` when `created_at` is absent
fallback_ttl = "0d"

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = true

# --- Frontmatter field schema (OKF minimal defaults) ---
[frontmatter.fields.type]
type = "string"
required = "warn"
default = "Note"

[frontmatter.fields.title]
type = "string"
required = "off"

[frontmatter.fields.description]
type = "string"
required = "off"

[frontmatter.fields.status]
type = "enum"
values = ["draft", "stable", "deprecated"]
required = "off"

[frontmatter.fields.stale_after]
type = "datetime"
required = "off"

# Example: require freshness and warn on empty descriptions
# [frontmatter.fields.description]
# required = "warn"
# default = ""
#
# [frontmatter.fields.stale_after]
# required = "error"
"#
}

/// Renders the initial OKF v0.3 root `index.md`.
#[must_use]
pub fn default_root_index_md(title: &str) -> String {
    let escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "---\nokf_version: \"0.3\"\ntitle: \"{escaped}\"\ndescription: \"OKF v0.3 knowledge bundle managed by Shosai.\"\n---\n\n# {title}\n"
    )
}

/// Renders the initial OKF v0.3 root `log.md` (no frontmatter, `YYYY-MM-DD` H2 heading).
#[must_use]
pub fn default_root_log_md(now: Now) -> String {
    let date = now.format_utc_date();
    format!(
        "# Directory Update Log\n\n## {date}\n* **Initialization**: Initialized OKF v0.3 Vault with `shosai init`.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigLayer, RawConfig, resolve_config};
    use crate::path::VaultRelPath;

    #[test]
    fn default_shosai_toml_parses_and_resolves_cleanly() {
        let raw = RawConfig::parse_str(default_shosai_toml(), "shosai.toml").unwrap();
        assert!(raw.is_vault_root());
        let resolved = resolve_config(&[ConfigLayer {
            source: VaultRelPath::parse("shosai.toml").unwrap(),
            config: raw,
        }])
        .unwrap();
        assert_eq!(resolved.freshness.ttl.value.as_str(), "30d");
    }

    #[test]
    fn default_root_files_follow_okf_conventions() {
        let idx = default_root_index_md("My Vault");
        assert!(idx.starts_with("---\nokf_version: \"0.3\"\n"));
        assert!(idx.contains("# My Vault\n"));

        let now = Now::parse_rfc3339("2026-12-19T12:00:00Z").unwrap();
        let log = default_root_log_md(now);
        assert!(!log.starts_with("---"));
        assert!(log.contains("## 2026-12-19\n"));
    }
}
