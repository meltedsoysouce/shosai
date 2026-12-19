//! Three-axis note and reserved-file linter (`OKF0xx`, `SHS1xx`, `SHS2xx`).
//!
//! Implements spec §4.1–§4.4:
//! - OKF v0.3 conformance (`OKF001`–`OKF005`)
//! - Vault-specific schema validation (`SHS101`–`SHS103`)
//! - Freshness evaluation (`SHS201`)

use std::fmt;

use serde::Serialize;

use crate::config::{
    FieldConfig, FieldType, ItemType, RequiredLevel, ResolvedConfig, UnknownFieldsPolicy,
};
use crate::frontmatter::{
    FrontmatterDoc, FrontmatterEntry, FrontmatterState, ParsedNote, YamlValue,
    is_okf_standard_field, parse_note,
};
use crate::markdown::extract_log_h2_headings;
use crate::path::VaultRelPath;
use crate::time::{Now, parse_rfc3339_timestamp, parse_strict_date};

/// Independent diagnostic axis (spec §1, §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticAxis {
    /// OKF v0.3 conformance (`OKF0xx`).
    Okf,
    /// Vault-specific schema check (`SHS1xx`).
    Vault,
    /// Freshness / staleness evaluation (`SHS2xx`).
    Freshness,
}

impl fmt::Display for DiagnosticAxis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Okf => "okf",
            Self::Vault => "vault",
            Self::Freshness => "freshness",
        };
        f.write_str(s)
    }
}

/// Severity level of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Blocking validation failure.
    Error,
    /// Non-blocking warning.
    Warn,
    /// Informational signal (e.g. `SHS201` stale note).
    Info,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
        };
        f.write_str(s)
    }
}

/// Structured lint diagnostic matching the `--json` output schema (spec §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Stable diagnostic code (`OKF001`–`OKF005`, `SHS101`–`SHS103`, `SHS201`).
    pub code: String,
    /// Independent evaluation axis.
    pub axis: DiagnosticAxis,
    /// Diagnostic severity.
    pub severity: Severity,
    /// Vault-relative path of the inspected file.
    pub path: VaultRelPath,
    /// Top-level frontmatter field name, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// 1-indexed line number in the file, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Human-readable explanation.
    pub message: String,
    /// Whether this diagnostic was automatically fixed during `lint --fix`.
    pub fixed: bool,
}

/// Classification of OKF reserved files checked by [`lint_reserved_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReservedKind {
    /// Vault root `index.md` (must contain frontmatter with non-empty string `okf_version`).
    RootIndex,
    /// Subdirectory `index.md` (must not contain frontmatter).
    SubIndex,
    /// Vault root `log.md` (must not contain frontmatter; H2 headings must be `YYYY-MM-DD`).
    RootLog,
}

/// Runs the 3-axis linter against a parsed regular note.
#[must_use]
pub fn lint_note(
    path: &VaultRelPath,
    note: &ParsedNote,
    config: &ResolvedConfig,
    now: Now,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    if note.had_utf8_bom {
        diagnostics.push(Diagnostic {
            code: "OKF005".to_owned(),
            axis: DiagnosticAxis::Okf,
            severity: Severity::Warn,
            path: path.clone(),
            field: None,
            line: Some(1),
            message: "file starts with a leading UTF-8 BOM".to_owned(),
            fixed: false,
        });
    }

    match &note.frontmatter {
        FrontmatterState::Invalid(err) => {
            diagnostics.push(Diagnostic {
                code: "OKF001".to_owned(),
                axis: DiagnosticAxis::Okf,
                severity: Severity::Error,
                path: path.clone(),
                field: None,
                line: err.line,
                message: err.message.clone(),
                fixed: false,
            });
            return diagnostics;
        }
        FrontmatterState::Missing => {
            if config.lint.okf_conformance.value {
                diagnostics.push(Diagnostic {
                    code: "OKF004".to_owned(),
                    axis: DiagnosticAxis::Okf,
                    severity: Severity::Warn,
                    path: path.clone(),
                    field: None,
                    line: Some(1),
                    message: "note is missing YAML frontmatter".to_owned(),
                    fixed: false,
                });
            }
            for (name, field_cfg) in &config.frontmatter.fields {
                if let Some(severity) = required_level_to_severity(field_cfg.required.value) {
                    diagnostics.push(Diagnostic {
                        code: "SHS101".to_owned(),
                        axis: DiagnosticAxis::Vault,
                        severity,
                        path: path.clone(),
                        field: Some(name.clone()),
                        line: None,
                        message: format!("required field '{name}' is missing"),
                        fixed: false,
                    });
                }
            }
            return diagnostics;
        }
        FrontmatterState::Valid(doc) => {
            if config.lint.okf_conformance.value {
                check_okf_standard_fields(path, doc, &mut diagnostics);
            }
            check_required_and_types(path, doc, config, &mut diagnostics);
            check_unknown_fields(path, doc, config, &mut diagnostics);
            check_freshness(path, doc, now, &mut diagnostics);
        }
    }

    diagnostics
}

/// Validates OKF reserved files (`index.md` at root/subdirectories and root `log.md`, spec §4.4).
#[must_use]
pub fn lint_reserved_file(
    path: &VaultRelPath,
    kind: ReservedKind,
    raw: &str,
    config: &ResolvedConfig,
) -> Vec<Diagnostic> {
    if !config.lint.okf_conformance.value {
        return Vec::new();
    }

    let parsed = parse_note(raw);
    let mut diagnostics = Vec::new();

    match kind {
        ReservedKind::RootIndex => match &parsed.frontmatter {
            FrontmatterState::Missing => {
                diagnostics.push(okf002(
                    path,
                    None,
                    Some(1),
                    "root index.md must have YAML frontmatter containing 'okf_version'".to_owned(),
                ));
            }
            FrontmatterState::Invalid(err) => {
                diagnostics.push(okf002(
                    path,
                    None,
                    err.line,
                    format!("root index.md has invalid frontmatter: {}", err.message),
                ));
            }
            FrontmatterState::Valid(doc) => {
                let valid_version = doc.entries.get("okf_version").is_some_and(
                    |entry| matches!(&entry.value, YamlValue::String(s) if !s.trim().is_empty()),
                );
                if !valid_version {
                    let line = doc
                        .entries
                        .get("okf_version")
                        .map_or(Some(1), |entry| Some(entry.line));
                    diagnostics.push(okf002(
                        path,
                        Some("okf_version".to_owned()),
                        line,
                        "root index.md must declare a non-empty string 'okf_version'".to_owned(),
                    ));
                }
            }
        },
        ReservedKind::SubIndex => {
            if !matches!(parsed.frontmatter, FrontmatterState::Missing) {
                diagnostics.push(okf002(
                    path,
                    None,
                    Some(1),
                    "subdirectory index.md must not have YAML frontmatter".to_owned(),
                ));
            }
        }
        ReservedKind::RootLog => {
            if !matches!(parsed.frontmatter, FrontmatterState::Missing) {
                diagnostics.push(okf002(
                    path,
                    None,
                    Some(1),
                    "root log.md must not have YAML frontmatter".to_owned(),
                ));
            }
            let line_offset = parsed.body_start_line.saturating_sub(1);
            for heading in extract_log_h2_headings(&parsed.body) {
                if !heading.is_valid_date {
                    diagnostics.push(okf002(
                        path,
                        None,
                        Some(heading.line + line_offset),
                        format!(
                            "log.md H2 heading '{}' is not a valid YYYY-MM-DD date",
                            heading.text
                        ),
                    ));
                }
            }
        }
    }

    diagnostics
}

const fn required_level_to_severity(level: RequiredLevel) -> Option<Severity> {
    match level {
        RequiredLevel::Error => Some(Severity::Error),
        RequiredLevel::Warn => Some(Severity::Warn),
        RequiredLevel::Off => None,
    }
}

fn okf002(
    path: &VaultRelPath,
    field: Option<String>,
    line: Option<usize>,
    message: String,
) -> Diagnostic {
    Diagnostic {
        code: "OKF002".to_owned(),
        axis: DiagnosticAxis::Okf,
        severity: Severity::Error,
        path: path.clone(),
        field,
        line,
        message,
        fixed: false,
    }
}

fn okf003(path: &VaultRelPath, field: &str, line: usize, message: String) -> Diagnostic {
    Diagnostic {
        code: "OKF003".to_owned(),
        axis: DiagnosticAxis::Okf,
        severity: Severity::Error,
        path: path.clone(),
        field: Some(field.to_owned()),
        line: Some(line),
        message,
        fixed: false,
    }
}

fn check_okf_standard_fields(
    path: &VaultRelPath,
    doc: &FrontmatterDoc,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if let Some(entry) = doc.entries.get("stale_after")
        && !matches!(entry.value, YamlValue::Null)
    {
        let is_valid =
            matches!(&entry.value, YamlValue::String(s) if parse_rfc3339_timestamp(s).is_ok());
        if !is_valid {
            diagnostics.push(okf003(
                path,
                "stale_after",
                entry.line,
                "OKF field 'stale_after' must be a valid RFC 3339 datetime string with timezone offset"
                    .to_owned(),
            ));
        }
    }

    if let Some(entry) = doc.entries.get("generated")
        && !matches!(entry.value, YamlValue::Null)
    {
        check_generated_field(path, entry, diagnostics);
    }

    if let Some(entry) = doc.entries.get("verified")
        && !matches!(entry.value, YamlValue::Null)
    {
        check_verified_field(path, entry, diagnostics);
    }

    if let Some(entry) = doc.entries.get("sources")
        && !matches!(entry.value, YamlValue::Null)
    {
        check_sources_field(path, entry, diagnostics);
    }

    if let Some(entry) = doc.entries.get("superseded_by")
        && !matches!(entry.value, YamlValue::Null)
    {
        check_superseded_by_field(path, entry, diagnostics);
    }
}

fn check_generated_field(
    path: &VaultRelPath,
    entry: &FrontmatterEntry,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let valid = match &entry.value {
        YamlValue::Mapping(map) => map
            .get("by")
            .is_some_and(|v| matches!(v, YamlValue::String(s) if !s.trim().is_empty())),
        _ => false,
    };
    if !valid {
        diagnostics.push(okf003(
            path,
            "generated",
            entry.line,
            "OKF field 'generated' must be a mapping with a non-empty string 'by'".to_owned(),
        ));
    }
}

fn check_verified_mapping(
    path: &VaultRelPath,
    line: usize,
    label: &str,
    map: &indexmap::IndexMap<String, YamlValue>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let has_by = map
        .get("by")
        .is_some_and(|v| matches!(v, YamlValue::String(s) if !s.trim().is_empty()));
    let has_at = map
        .get("at")
        .is_some_and(|v| matches!(v, YamlValue::String(s) if parse_rfc3339_timestamp(s).is_ok()));
    if !has_by {
        diagnostics.push(okf003(
            path,
            "verified",
            line,
            format!("OKF field '{label}' is missing a non-empty string 'by'"),
        ));
    }
    if !has_at {
        diagnostics.push(okf003(
            path,
            "verified",
            line,
            format!("OKF field '{label}' must have an RFC 3339 datetime string 'at'"),
        ));
    }
}

fn check_verified_field(
    path: &VaultRelPath,
    entry: &FrontmatterEntry,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match &entry.value {
        YamlValue::Mapping(map) => {
            check_verified_mapping(path, entry.line, "verified", map, diagnostics);
        }
        YamlValue::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                if let YamlValue::Mapping(map) = item {
                    check_verified_mapping(
                        path,
                        entry.line,
                        &format!("verified[{idx}]"),
                        map,
                        diagnostics,
                    );
                } else {
                    diagnostics.push(okf003(
                        path,
                        "verified",
                        entry.line,
                        format!("OKF field 'verified[{idx}]' must be a mapping with 'by' and 'at'"),
                    ));
                }
            }
        }
        _ => {
            diagnostics.push(okf003(
                path,
                "verified",
                entry.line,
                "OKF field 'verified' must be a mapping or an array of mappings with 'by' and 'at'"
                    .to_owned(),
            ));
        }
    }
}

fn check_sources_field(
    path: &VaultRelPath,
    entry: &FrontmatterEntry,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let YamlValue::Array(items) = &entry.value else {
        diagnostics.push(okf003(
            path,
            "sources",
            entry.line,
            "OKF field 'sources' must be an array of mappings with 'resource'".to_owned(),
        ));
        return;
    };

    for (idx, item) in items.iter().enumerate() {
        let valid = match item {
            YamlValue::Mapping(map) => map
                .get("resource")
                .is_some_and(|v| matches!(v, YamlValue::String(s) if !s.trim().is_empty())),
            _ => false,
        };
        if !valid {
            diagnostics.push(okf003(
                path,
                "sources",
                entry.line,
                format!("OKF field 'sources[{idx}]' must be a mapping with a non-empty string 'resource'"),
            ));
        }
    }
}

fn check_superseded_by_field(
    path: &VaultRelPath,
    entry: &FrontmatterEntry,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let YamlValue::String(target) = &entry.value else {
        diagnostics.push(okf003(
            path,
            "superseded_by",
            entry.line,
            "OKF field 'superseded_by' must be a string path".to_owned(),
        ));
        return;
    };

    if target_escapes_vault(path, target) {
        diagnostics.push(okf003(
            path,
            "superseded_by",
            entry.line,
            format!("OKF field 'superseded_by' path '{target}' traverses outside the vault root"),
        ));
    }
}

fn target_escapes_vault(note_path: &VaultRelPath, target: &str) -> bool {
    let (mut depth, rest) = if let Some(stripped) = target.strip_prefix('/') {
        (0_usize, stripped)
    } else {
        let parent_depth = note_path.parent().map_or(0, |parent| {
            if parent.is_root() {
                0
            } else {
                parent.as_str().split('/').count()
            }
        });
        (parent_depth, target)
    };

    for segment in rest.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            _ => {
                depth += 1;
            }
        }
    }

    false
}

fn check_required_and_types(
    path: &VaultRelPath,
    doc: &FrontmatterDoc,
    config: &ResolvedConfig,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (name, field_cfg) in &config.frontmatter.fields {
        let entry = doc.entries.get(name);

        if let Some(severity) = required_level_to_severity(field_cfg.required.value) {
            match entry {
                None => {
                    diagnostics.push(Diagnostic {
                        code: "SHS101".to_owned(),
                        axis: DiagnosticAxis::Vault,
                        severity,
                        path: path.clone(),
                        field: Some(name.clone()),
                        line: None,
                        message: format!("required field '{name}' is missing"),
                        fixed: false,
                    });
                }
                Some(e) if matches!(e.value, YamlValue::Null) => {
                    diagnostics.push(Diagnostic {
                        code: "SHS101".to_owned(),
                        axis: DiagnosticAxis::Vault,
                        severity,
                        path: path.clone(),
                        field: Some(name.clone()),
                        line: Some(e.line),
                        message: format!("required field '{name}' is null"),
                        fixed: false,
                    });
                }
                Some(e) if matches!(&e.value, YamlValue::String(s) if s.is_empty()) => {
                    diagnostics.push(Diagnostic {
                        code: "SHS101".to_owned(),
                        axis: DiagnosticAxis::Vault,
                        severity,
                        path: path.clone(),
                        field: Some(name.clone()),
                        line: Some(e.line),
                        message: format!("required field '{name}' is empty"),
                        fixed: false,
                    });
                }
                Some(_) => {}
            }
        }

        if let Some(e) = entry
            && !matches!(e.value, YamlValue::Null)
        {
            check_field_type(path, name, e, field_cfg, diagnostics);
        }
    }
}

fn check_field_type(
    path: &VaultRelPath,
    name: &str,
    entry: &FrontmatterEntry,
    field_cfg: &FieldConfig,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let ftype = field_cfg.field_type.value;
    let allowed_values = field_cfg.values.as_ref().map(|v| v.value.as_slice());

    if ftype == FieldType::Array {
        match &entry.value {
            YamlValue::Array(items) => {
                if let Some(tracked_item_type) = &field_cfg.item_type {
                    let item_type = tracked_item_type.value;
                    for (idx, item) in items.iter().enumerate() {
                        if let Some(reason) = validate_array_item(item, item_type, allowed_values) {
                            diagnostics.push(shs102(
                                path,
                                name,
                                entry.line,
                                format!("field '{name}[{idx}]': {reason}"),
                            ));
                        }
                    }
                }
            }
            other => {
                diagnostics.push(shs102(
                    path,
                    name,
                    entry.line,
                    format!(
                        "field '{name}' expects array, found {}",
                        other.yaml_type_name()
                    ),
                ));
            }
        }
        return;
    }

    if let Some(reason) = validate_scalar_value(&entry.value, ftype, allowed_values) {
        diagnostics.push(shs102(
            path,
            name,
            entry.line,
            format!("field '{name}': {reason}"),
        ));
    }
}

fn validate_scalar_value(
    value: &YamlValue,
    field_type: FieldType,
    allowed_values: Option<&[String]>,
) -> Option<String> {
    let item_type = match field_type {
        FieldType::String => ItemType::String,
        FieldType::Integer => ItemType::Integer,
        FieldType::Float => ItemType::Float,
        FieldType::Boolean => ItemType::Boolean,
        FieldType::Date => ItemType::Date,
        FieldType::Datetime => ItemType::Datetime,
        FieldType::Enum => ItemType::Enum,
        FieldType::Array => return None,
    };
    validate_array_item(value, item_type, allowed_values)
}

fn validate_array_item(
    item: &YamlValue,
    item_type: ItemType,
    allowed_values: Option<&[String]>,
) -> Option<String> {
    match item_type {
        ItemType::String => {
            if matches!(item, YamlValue::String(_)) {
                None
            } else {
                Some(format!("expected string, found {}", item.yaml_type_name()))
            }
        }
        ItemType::Integer => {
            if matches!(item, YamlValue::Integer(_)) {
                None
            } else {
                Some(format!("expected integer, found {}", item.yaml_type_name()))
            }
        }
        ItemType::Float => {
            if matches!(item, YamlValue::Float(_) | YamlValue::Integer(_)) {
                None
            } else {
                Some(format!("expected float, found {}", item.yaml_type_name()))
            }
        }
        ItemType::Boolean => {
            if matches!(item, YamlValue::Bool(_)) {
                None
            } else {
                Some(format!("expected boolean, found {}", item.yaml_type_name()))
            }
        }
        ItemType::Date => match item {
            YamlValue::String(s) if parse_strict_date(s).is_ok() => None,
            YamlValue::String(s) => Some(format!("expected YYYY-MM-DD date, found '{s}'")),
            other => Some(format!(
                "expected YYYY-MM-DD date string, found {}",
                other.yaml_type_name()
            )),
        },
        ItemType::Datetime => match item {
            YamlValue::String(s) if parse_rfc3339_timestamp(s).is_ok() => None,
            YamlValue::String(s) => Some(format!(
                "expected RFC 3339 datetime with offset, found '{s}'"
            )),
            other => Some(format!(
                "expected RFC 3339 datetime string, found {}",
                other.yaml_type_name()
            )),
        },
        ItemType::Enum => match item {
            YamlValue::String(s) => {
                let ok = allowed_values.is_some_and(|vals| vals.iter().any(|a| a == s));
                if ok {
                    None
                } else {
                    let allowed_display = allowed_values.map_or_else(String::new, |v| v.join(", "));
                    Some(format!(
                        "invalid enum value '{s}' (allowed: [{allowed_display}])"
                    ))
                }
            }
            other => Some(format!(
                "expected enum string, found {}",
                other.yaml_type_name()
            )),
        },
    }
}

fn shs102(path: &VaultRelPath, field: &str, line: usize, message: String) -> Diagnostic {
    Diagnostic {
        code: "SHS102".to_owned(),
        axis: DiagnosticAxis::Vault,
        severity: Severity::Error,
        path: path.clone(),
        field: Some(field.to_owned()),
        line: Some(line),
        message,
        fixed: false,
    }
}

fn check_unknown_fields(
    path: &VaultRelPath,
    doc: &FrontmatterDoc,
    config: &ResolvedConfig,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let severity = match config.lint.unknown_fields.value {
        UnknownFieldsPolicy::Allow => return,
        UnknownFieldsPolicy::Warn => Severity::Warn,
        UnknownFieldsPolicy::Error => Severity::Error,
    };

    let allow_okf = config.lint.allow_okf_standard_fields.value;
    for (key, entry) in &doc.entries {
        if config.frontmatter.fields.contains_key(key) {
            continue;
        }
        if allow_okf && is_okf_standard_field(key) {
            continue;
        }
        diagnostics.push(Diagnostic {
            code: "SHS103".to_owned(),
            axis: DiagnosticAxis::Vault,
            severity,
            path: path.clone(),
            field: Some(key.clone()),
            line: Some(entry.line),
            message: format!("unknown frontmatter field '{key}'"),
            fixed: false,
        });
    }
}

fn check_freshness(
    path: &VaultRelPath,
    doc: &FrontmatterDoc,
    now: Now,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let is_deprecated = doc
        .entries
        .get("status")
        .is_some_and(|e| matches!(&e.value, YamlValue::String(s) if s == "deprecated"));
    if is_deprecated {
        return;
    }

    if let Some(entry) = doc.entries.get("stale_after")
        && let YamlValue::String(raw_ts) = &entry.value
        && let Ok(stale_ts) = parse_rfc3339_timestamp(raw_ts)
        && now.as_timestamp() >= stale_ts
    {
        diagnostics.push(Diagnostic {
            code: "SHS201".to_owned(),
            axis: DiagnosticAxis::Freshness,
            severity: Severity::Info,
            path: path.clone(),
            field: Some("stale_after".to_owned()),
            line: Some(entry.line),
            message: format!(
                "note is stale (stale_after={raw_ts}, now={})",
                now.format_rfc3339_utc()
            ),
            fixed: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigLayer, RawConfig, resolve_config};

    fn resolve_toml(toml_str: &str) -> ResolvedConfig {
        let raw = RawConfig::parse_str(toml_str, "shosai.toml").unwrap();
        let layer = ConfigLayer {
            source: VaultRelPath::parse("shosai.toml").unwrap(),
            config: raw,
        };
        resolve_config(&[layer]).unwrap()
    }

    fn basement_config() -> ResolvedConfig {
        resolve_toml(
            r#"
[vault]
root = true

[lint]
unknown_fields = "warn"
okf_conformance = true
allow_okf_standard_fields = true

[freshness]
ttl = "30d"
fallback_ttl = "0d"

[frontmatter.fields.type]
type = "string"
required = "error"
default = "Note"

[frontmatter.fields.status]
type = "enum"
values = ["draft", "stable", "deprecated"]
required = "warn"
default = "draft"

[frontmatter.fields.title]
type = "string"
required = "error"

[frontmatter.fields.description]
type = "string"
required = "warn"
default = ""

[frontmatter.fields.created_at]
type = "datetime"
required = "warn"

[frontmatter.fields.stale_after]
type = "datetime"
required = "error"

[frontmatter.fields.tags]
type = "array"
item_type = "string"
required = "off"
"#,
        )
    }

    fn now_utc() -> Now {
        Now::parse_rfc3339("2026-03-19T12:00:00Z").unwrap()
    }

    #[test]
    fn emits_okf005_on_utf8_bom_and_okf001_on_invalid_yaml_without_schema_guessing() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/broken.md").unwrap();
        let raw = "\u{FEFF}---\ntitle: [unclosed\n---\n# Broken\n";
        let note = parse_note(raw);
        let diags = lint_note(&path, &note, &cfg, now_utc());

        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].code, "OKF005");
        assert_eq!(diags[0].axis, DiagnosticAxis::Okf);
        assert_eq!(diags[0].severity, Severity::Warn);
        assert_eq!(diags[0].line, Some(1));

        assert_eq!(diags[1].code, "OKF001");
        assert_eq!(diags[1].axis, DiagnosticAxis::Okf);
        assert_eq!(diags[1].severity, Severity::Error);
        assert!(!diags.iter().any(|d| d.code.starts_with("SHS")));
    }

    #[test]
    fn missing_frontmatter_emits_okf004_and_shs101_for_required_fields() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/handwritten.md").unwrap();
        let note = parse_note("# Hand-written note\n\nBody text.\n");
        let diags = lint_note(&path, &note, &cfg, now_utc());

        assert!(
            diags
                .iter()
                .any(|d| d.code == "OKF004" && d.severity == Severity::Warn)
        );
        let shs101_fields: Vec<(&str, Severity)> = diags
            .iter()
            .filter(|d| d.code == "SHS101")
            .map(|d| (d.field.as_deref().unwrap(), d.severity))
            .collect();
        assert_eq!(
            shs101_fields,
            vec![
                ("type", Severity::Error),
                ("title", Severity::Error),
                ("description", Severity::Warn),
                ("status", Severity::Warn),
                ("stale_after", Severity::Error),
                ("created_at", Severity::Warn),
            ]
        );
    }

    #[test]
    fn validates_all_field_types_strictly_without_implicit_coercion() {
        let cfg = resolve_toml(
            r#"
[vault]
root = true

[lint]
okf_conformance = false

[frontmatter.fields.s]
type = "string"
[frontmatter.fields.i]
type = "integer"
[frontmatter.fields.f_int]
type = "float"
[frontmatter.fields.f_flt]
type = "float"
[frontmatter.fields.b]
type = "boolean"
[frontmatter.fields.d]
type = "date"
[frontmatter.fields.dt]
type = "datetime"
[frontmatter.fields.e]
type = "enum"
values = ["alpha", "beta"]
[frontmatter.fields.arr_enum]
type = "array"
item_type = "enum"
values = ["x", "y"]
"#,
        );
        let path = VaultRelPath::parse("types.md").unwrap();
        let good = r#"---
type: Note
s: ""
i: 42
f_int: 10
f_flt: 3.14
b: true
d: "2026-03-19"
dt: "2026-03-19T09:00:00+09:00"
e: alpha
arr_enum:
  - x
  - y
---
"#;
        let good_diags = lint_note(&path, &parse_note(good), &cfg, now_utc());
        assert!(
            good_diags.is_empty(),
            "unexpected diagnostics: {good_diags:?}"
        );

        let bad = r#"---
s: 123
i: "42"
f_int: "10"
f_flt: false
b: "yes"
d: "2026-02-29"
dt: "2026-03-19"
e: gamma
arr_enum:
  - x
  - z
  - 99
---
"#;
        let bad_diags = lint_note(&path, &parse_note(bad), &cfg, now_utc());
        let bad_fields: Vec<&str> = bad_diags
            .iter()
            .filter(|d| d.code == "SHS102" && d.severity == Severity::Error)
            .map(|d| d.field.as_deref().unwrap())
            .collect();
        assert_eq!(
            bad_fields,
            vec![
                "s", "i", "f_int", "f_flt", "b", "d", "dt", "e", "arr_enum", "arr_enum"
            ]
        );
    }

    #[test]
    fn basement_date_only_created_vs_date_only_stale_after_and_empty_description() {
        let cfg = resolve_toml(
            r#"
[vault]
root = true

[lint]
unknown_fields = "warn"

[frontmatter.fields.type]
type = "string"
required = "error"

[frontmatter.fields.title]
type = "string"
required = "error"

[frontmatter.fields.description]
type = "string"
required = "warn"
default = ""

[frontmatter.fields.created]
type = "date"
required = "off"

[frontmatter.fields.stale_after]
type = "datetime"
required = "error"
"#,
        );
        let path = VaultRelPath::parse("basement/sample.md").unwrap();
        let raw = r#"---
type: Note
title: Sample
description: ""
created: "2026-03-19"
stale_after: "2026-04-18"
---
"#;
        let diags = lint_note(&path, &parse_note(raw), &cfg, now_utc());

        // `created` date-only is valid -> no diagnostics for `created`.
        assert!(!diags.iter().any(|d| d.field.as_deref() == Some("created")));
        // `description: ""` -> SHS101 warn, NOT SHS102 error.
        assert!(diags.iter().any(|d| d.code == "SHS101"
            && d.field.as_deref() == Some("description")
            && d.severity == Severity::Warn));
        assert!(
            !diags
                .iter()
                .any(|d| d.code == "SHS102" && d.field.as_deref() == Some("description"))
        );
        // `stale_after` date-only -> SHS102 error (and OKF003 error since okf_conformance=true).
        assert!(diags.iter().any(|d| d.code == "SHS102"
            && d.field.as_deref() == Some("stale_after")
            && d.severity == Severity::Error));
        assert!(diags.iter().any(|d| d.code == "OKF003"
            && d.field.as_deref() == Some("stale_after")
            && d.severity == Severity::Error));
    }

    #[test]
    fn okf003_checks_generated_verified_single_and_array_sources_and_superseded_by() {
        let cfg = resolve_toml("[vault]\nroot = true\n");
        let path = VaultRelPath::parse("projects/shosai/old.md").unwrap();

        // Single mapping `verified` (private-kb real-world format) is accepted.
        let valid_single_verified = r#"---
type: Note
generated:
  by: claude-code
verified:
  by: metal
  at: "2026-03-19T10:00:00+09:00"
sources:
  - resource: /projects/shosai/design.md
superseded_by: "../../projects/shosai/new.md"
---
"#;
        let diags_single = lint_note(&path, &parse_note(valid_single_verified), &cfg, now_utc());
        assert!(diags_single.is_empty(), "unexpected: {diags_single:?}");

        // Array `verified` (spec §4.4 format) is also accepted.
        let valid_array_verified = r#"---
type: Note
verified:
  - by: metal
    at: "2026-03-19T00:00:00Z"
  - by: reviewer
    at: "2026-03-19T01:00:00Z"
superseded_by: "/projects/shosai/new.md"
---
"#;
        let diags_array = lint_note(&path, &parse_note(valid_array_verified), &cfg, now_utc());
        assert!(diags_array.is_empty(), "unexpected: {diags_array:?}");

        // Invalid OKF fields trigger OKF003.
        let invalid = r#"---
type: Note
generated:
  by: ""
verified:
  - by: metal
    at: "2026-03-19"
sources:
  - title: missing resource
superseded_by: "../../../outside.md"
---
"#;
        let bad_diags = lint_note(&path, &parse_note(invalid), &cfg, now_utc());
        let okf003_fields: Vec<&str> = bad_diags
            .iter()
            .filter(|d| d.code == "OKF003" && d.severity == Severity::Error)
            .map(|d| d.field.as_deref().unwrap())
            .collect();
        assert_eq!(
            okf003_fields,
            vec!["generated", "verified", "sources", "superseded_by"]
        );

        // Leading `/` with `..` also escapes vault root.
        let root_escape = "---\ntype: Note\nsuperseded_by: \"/../etc/passwd\"\n---\n";
        let escape_diags = lint_note(&path, &parse_note(root_escape), &cfg, now_utc());
        assert!(
            escape_diags
                .iter()
                .any(|d| d.code == "OKF003" && d.field.as_deref() == Some("superseded_by"))
        );
    }

    #[test]
    fn shs103_respects_unknown_fields_policy_and_allow_okf_standard_fields() {
        let cfg_allow_okf = resolve_toml(
            r#"
[vault]
root = true
[lint]
unknown_fields = "warn"
allow_okf_standard_fields = true
"#,
        );
        let cfg_strict = resolve_toml(
            r#"
[vault]
root = true
[lint]
unknown_fields = "error"
allow_okf_standard_fields = false
"#,
        );
        let path = VaultRelPath::parse("note.md").unwrap();
        let raw = "---\ntype: Note\nsources: []\ncustom_key: hello\n---\n";
        let parsed = parse_note(raw);

        let d1 = lint_note(&path, &parsed, &cfg_allow_okf, now_utc());
        let f1: Vec<(&str, Severity)> = d1
            .iter()
            .filter(|d| d.code == "SHS103")
            .map(|d| (d.field.as_deref().unwrap(), d.severity))
            .collect();
        assert_eq!(f1, vec![("custom_key", Severity::Warn)]);

        let d2 = lint_note(&path, &parsed, &cfg_strict, now_utc());
        let f2: Vec<(&str, Severity)> = d2
            .iter()
            .filter(|d| d.code == "SHS103")
            .map(|d| (d.field.as_deref().unwrap(), d.severity))
            .collect();
        assert_eq!(
            f2,
            vec![
                ("sources", Severity::Error),
                ("custom_key", Severity::Error)
            ]
        );
    }

    #[test]
    fn shs201_freshness_skips_deprecated_and_fires_at_or_after_stale_after() {
        let cfg = resolve_toml("[vault]\nroot = true\n");
        let path = VaultRelPath::parse("note.md").unwrap();
        let now = Now::parse_rfc3339("2026-03-19T12:00:00Z").unwrap();

        // Deprecated + past deadline -> NO SHS201
        let deprecated_past = r#"---
type: Note
status: deprecated
stale_after: "2026-01-01T00:00:00Z"
---
"#;
        assert!(
            !lint_note(&path, &parse_note(deprecated_past), &cfg, now)
                .iter()
                .any(|d| d.code == "SHS201")
        );

        // Deprecated + before deadline -> NO SHS201
        let deprecated_future = r#"---
type: Note
status: deprecated
stale_after: "2027-01-01T00:00:00Z"
---
"#;
        assert!(
            !lint_note(&path, &parse_note(deprecated_future), &cfg, now)
                .iter()
                .any(|d| d.code == "SHS201")
        );

        // Active + exact deadline (`now == stale_after`) -> SHS201 Info
        let exact = r#"---
type: Note
status: stable
stale_after: "2026-03-19T21:00:00+09:00"
---
"#;
        let diags = lint_note(&path, &parse_note(exact), &cfg, now);
        assert!(diags.iter().any(|d| {
            d.code == "SHS201"
                && d.axis == DiagnosticAxis::Freshness
                && d.severity == Severity::Info
        }));

        // Active + future deadline -> NO SHS201
        let future = r#"---
type: Note
status: draft
stale_after: "2026-03-19T12:00:01Z"
---
"#;
        assert!(
            !lint_note(&path, &parse_note(future), &cfg, now)
                .iter()
                .any(|d| d.code == "SHS201")
        );
    }

    #[test]
    fn lint_reserved_files_checks_root_index_sub_index_and_root_log() {
        let cfg = resolve_toml("[vault]\nroot = true\n");
        let cfg_off = resolve_toml("[vault]\nroot = true\n[lint]\nokf_conformance = false\n");

        // Root index valid
        let root_idx = VaultRelPath::parse("index.md").unwrap();
        assert_eq!(
            lint_reserved_file(
                &root_idx,
                ReservedKind::RootIndex,
                "---\nokf_version: \"0.3\"\n---\n# Index\n",
                &cfg,
            ),
            Vec::new()
        );

        // Root index missing frontmatter / missing okf_version / empty okf_version
        for bad in [
            "# No frontmatter\n",
            "---\ntitle: Index\n---\n",
            "---\nokf_version: \"\"\n---\n",
            "---\nokf_version: [broken\n---\n",
        ] {
            let d = lint_reserved_file(&root_idx, ReservedKind::RootIndex, bad, &cfg);
            assert_eq!(d.len(), 1);
            assert_eq!(d[0].code, "OKF002");
            assert_eq!(d[0].severity, Severity::Error);
        }

        // Sub index: must NOT have frontmatter
        let sub_idx = VaultRelPath::parse("projects/index.md").unwrap();
        assert_eq!(
            lint_reserved_file(&sub_idx, ReservedKind::SubIndex, "# Projects\n", &cfg),
            Vec::new()
        );
        let sub_bad = lint_reserved_file(
            &sub_idx,
            ReservedKind::SubIndex,
            "---\ntitle: Projects\n---\n# Projects\n",
            &cfg,
        );
        assert_eq!(sub_bad.len(), 1);
        assert_eq!(sub_bad[0].code, "OKF002");

        // Root log: must NOT have frontmatter, H2 headings must be valid YYYY-MM-DD
        let log_path = VaultRelPath::parse("log.md").unwrap();
        assert_eq!(
            lint_reserved_file(
                &log_path,
                ReservedKind::RootLog,
                "# Log\n\n## 2026-03-19\n\nDid work.\n",
                &cfg,
            ),
            Vec::new()
        );

        let log_bad = lint_reserved_file(
            &log_path,
            ReservedKind::RootLog,
            "---\ntitle: Log\n---\n# Log\n\n## 2026-03-19\n\n## Weekly Notes\n\n## 2026-02-29\n",
            &cfg,
        );
        assert_eq!(log_bad.len(), 3);
        assert!(
            log_bad
                .iter()
                .all(|d| d.code == "OKF002" && d.severity == Severity::Error)
        );
        assert_eq!(log_bad[0].line, Some(1));
        assert_eq!(log_bad[1].line, Some(8));
        assert_eq!(log_bad[2].line, Some(10));

        // Disabled when okf_conformance = false
        assert_eq!(
            lint_reserved_file(&root_idx, ReservedKind::RootIndex, "# No FM\n", &cfg_off),
            Vec::new()
        );
    }

    #[test]
    fn diagnostic_serializes_to_stable_json_schema() {
        let diag_with_opt = Diagnostic {
            code: "SHS101".to_owned(),
            axis: DiagnosticAxis::Vault,
            severity: Severity::Warn,
            path: VaultRelPath::parse("notes/sample.md").unwrap(),
            field: Some("description".to_owned()),
            line: Some(4),
            message: "required field 'description' is empty".to_owned(),
            fixed: false,
        };
        let val = serde_json::to_value(&diag_with_opt).unwrap();
        assert_eq!(val["code"], "SHS101");
        assert_eq!(val["axis"], "vault");
        assert_eq!(val["severity"], "warn");
        assert_eq!(val["path"], "notes/sample.md");
        assert_eq!(val["field"], "description");
        assert_eq!(val["line"], 4);
        assert_eq!(val["fixed"], false);

        let diag_without_opt = Diagnostic {
            code: "OKF004".to_owned(),
            axis: DiagnosticAxis::Okf,
            severity: Severity::Warn,
            path: VaultRelPath::parse("notes/sample.md").unwrap(),
            field: None,
            line: None,
            message: "note is missing YAML frontmatter".to_owned(),
            fixed: true,
        };
        let obj = serde_json::to_value(&diag_without_opt).unwrap();
        assert!(obj.get("field").is_none());
        assert!(obj.get("line").is_none());
        assert_eq!(obj["fixed"], true);
    }
}
