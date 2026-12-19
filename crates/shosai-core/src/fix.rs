//! Deterministic note creation (`new`), repair (`lint --fix`), formatting (`fmt`),
//! and freshness renewal (`renew`).
//!
//! Implements spec §4.5 and §5.2 (`new` / `lint --fix` / `fmt` / `renew`).

use std::collections::HashMap;

use indexmap::IndexMap;

use crate::config::{
    DefaultScalar, DefaultValue, FieldConfig, FieldType, ItemType, RequiredLevel, ResolvedConfig,
};
use crate::frontmatter::{FrontmatterState, YamlValue, parse_note, render_note};
use crate::lint::{Diagnostic, DiagnosticAxis, Severity, lint_note};
use crate::markdown::extract_first_h1;
use crate::path::VaultRelPath;
use crate::time::{DurationSpec, Now, format_utc_seconds, parse_rfc3339_timestamp};

/// Input parameters for creating a new note (`shosai new`).
#[derive(Debug, Clone, Copy)]
pub struct NewNoteRequest<'a> {
    /// Target vault-relative note path (e.g. `notes/my-idea.md`).
    pub path: &'a VaultRelPath,
    /// Optional explicit `--title` override.
    pub title: Option<&'a str>,
    /// Optional explicit `--type` override.
    pub note_type: Option<&'a str>,
    /// Explicit `--field KEY=VALUE` pairs in CLI order.
    pub fields: &'a [(String, String)],
    /// Initial Markdown body (e.g. from `--body-file` or empty).
    pub body: &'a str,
}

/// Result of in-memory note creation and pre-save lint validation.
#[derive(Debug, Clone)]
pub struct NewNoteOutcome {
    /// Rendered LF-normalized note contents when `ok == true`; `None` if any `Error` diagnostic fired.
    pub rendered: Option<String>,
    /// Diagnostics emitted by running [`lint_note`] against the rendered note.
    pub diagnostics: Vec<Diagnostic>,
    /// `true` when zero `Severity::Error` diagnostics were produced (warnings/info still allow creation).
    pub ok: bool,
}

/// Builds a new note according to spec §4.5 and validates it with [`lint_note`] before saving.
#[must_use]
pub fn build_new_note(
    req: &NewNoteRequest<'_>,
    config: &ResolvedConfig,
    now: Now,
) -> NewNoteOutcome {
    let mut cli_fields: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for (k, v) in req.fields {
        cli_fields.entry(k.as_str()).or_default().push(v.as_str());
    }

    let mut entries: IndexMap<String, YamlValue> = IndexMap::new();
    for (name, field_cfg) in &config.frontmatter.fields {
        if let Some(value) =
            resolve_new_defined_field(name, field_cfg, req, &cli_fields, config, now)
        {
            entries.insert(name.clone(), value);
        }
    }

    // Preserve explicit `--title` / `--type` even if those fields are not declared in config.
    if let Some(explicit_title) = req.title
        && !entries.contains_key("title")
    {
        entries.insert(
            "title".to_owned(),
            YamlValue::String(explicit_title.to_owned()),
        );
    }
    if let Some(explicit_type) = req.note_type
        && !entries.contains_key("type")
    {
        entries.insert(
            "type".to_owned(),
            YamlValue::String(explicit_type.to_owned()),
        );
    }

    // Preserve any extra `--field` keys so `lint_note` evaluates `unknown_fields` / OKF rules.
    for (key, raw_vals) in &cli_fields {
        if !entries.contains_key(*key) {
            entries.insert((*key).to_owned(), parse_cli_field_values(raw_vals, None));
        }
    }

    let rendered = render_note(&entries, config, req.body);
    let parsed = parse_note(&rendered);
    let diagnostics = lint_note(req.path, &parsed, config, now);
    let has_error = diagnostics.iter().any(|d| d.severity == Severity::Error);

    if has_error {
        NewNoteOutcome {
            rendered: None,
            diagnostics,
            ok: false,
        }
    } else {
        NewNoteOutcome {
            rendered: Some(rendered),
            diagnostics,
            ok: true,
        }
    }
}

fn resolve_new_defined_field(
    name: &str,
    field_cfg: &FieldConfig,
    req: &NewNoteRequest<'_>,
    cli_fields: &IndexMap<&str, Vec<&str>>,
    config: &ResolvedConfig,
    now: Now,
) -> Option<YamlValue> {
    match name {
        "title" => {
            if let Some(explicit_title) = req.title {
                Some(YamlValue::String(explicit_title.to_owned()))
            } else if let Some(raw_vals) = cli_fields.get("title") {
                Some(parse_cli_field_values(raw_vals, Some(field_cfg)))
            } else {
                let inferred =
                    extract_first_h1(req.body).unwrap_or_else(|| file_stem_title(req.path));
                Some(YamlValue::String(inferred))
            }
        }
        "type" => {
            if let Some(explicit_type) = req.note_type {
                Some(YamlValue::String(explicit_type.to_owned()))
            } else if let Some(raw_vals) = cli_fields.get("type") {
                Some(parse_cli_field_values(raw_vals, Some(field_cfg)))
            } else {
                field_cfg
                    .default
                    .as_ref()
                    .map(|def| default_value_to_yaml(&def.value))
            }
        }
        "created_at" => {
            if let Some(raw_vals) = cli_fields.get("created_at") {
                Some(parse_cli_field_values(raw_vals, Some(field_cfg)))
            } else {
                let stamp = if field_cfg.field_type.value == FieldType::Date {
                    now.format_utc_date()
                } else {
                    now.format_rfc3339_utc()
                };
                Some(YamlValue::String(stamp))
            }
        }
        "stale_after" => {
            if let Some(raw_vals) = cli_fields.get("stale_after") {
                Some(parse_cli_field_values(raw_vals, Some(field_cfg)))
            } else {
                let deadline = now
                    .add_duration(&config.freshness.ttl.value)
                    .map_or_else(|_| now.format_rfc3339_utc(), format_utc_seconds);
                Some(YamlValue::String(deadline))
            }
        }
        _ => {
            if let Some(raw_vals) = cli_fields.get(name) {
                Some(parse_cli_field_values(raw_vals, Some(field_cfg)))
            } else {
                field_cfg
                    .default
                    .as_ref()
                    .map(|def| default_value_to_yaml(&def.value))
            }
        }
    }
}

/// Result of running deterministic repair (`shosai lint --fix`) on a single note.
#[derive(Debug, Clone)]
pub struct FixOutcome {
    /// Updated LF-normalized note contents when `changed == true`.
    pub updated_content: Option<String>,
    /// Whether the output differs from the raw input.
    pub changed: bool,
    /// Combined list of fixed diagnostics (`fixed: true`) and remaining unfixed diagnostics (`fixed: false`).
    pub diagnostics: Vec<Diagnostic>,
}

/// Deterministically repairs a note according to spec §4.5.
///
/// Guarantees:
/// - Never modifies files with malformed YAML (`FrontmatterState::Invalid` / `OKF001`).
/// - Never overwrites existing invalid values (wrong type or out-of-enum) with defaults.
/// - Never extends an existing valid `stale_after` timestamp.
/// - Preserves all undefined and nested YAML fields losslessly.
/// - Strictly idempotent: running `fix_note` a second time on `updated_content` yields `changed == false`.
#[must_use]
pub fn fix_note(path: &VaultRelPath, raw: &str, config: &ResolvedConfig, now: Now) -> FixOutcome {
    let parsed = parse_note(raw);
    let initial_diags = lint_note(path, &parsed, config, now);

    let mut entries = match &parsed.frontmatter {
        FrontmatterState::Invalid(_) => {
            return FixOutcome {
                updated_content: None,
                changed: false,
                diagnostics: initial_diags,
            };
        }
        FrontmatterState::Missing => IndexMap::new(),
        FrontmatterState::Valid(doc) => doc.to_value_map(),
    };

    repair_title(&mut entries, path, &parsed.body, config);
    let valid_created_ts = repair_created_at(&mut entries, config);
    repair_stale_after(&mut entries, valid_created_ts, config, now);
    normalize_configured_datetimes(&mut entries, config);
    fill_configured_defaults(&mut entries, config);

    let rendered = render_note(&entries, config, &parsed.body);
    let changed = rendered != raw;
    if !changed {
        return FixOutcome {
            updated_content: None,
            changed: false,
            diagnostics: initial_diags,
        };
    }

    let after_parsed = parse_note(&rendered);
    let remaining_diags = lint_note(path, &after_parsed, config, now);
    let combined_diags = merge_fixed_and_remaining(initial_diags, remaining_diags);

    FixOutcome {
        updated_content: Some(rendered),
        changed: true,
        diagnostics: combined_diags,
    }
}

fn repair_title(
    entries: &mut IndexMap<String, YamlValue>,
    path: &VaultRelPath,
    body: &str,
    config: &ResolvedConfig,
) {
    if !config.frontmatter.fields.contains_key("title") {
        return;
    }
    let should_fill_title = match entries.get("title") {
        None | Some(YamlValue::Null) => true,
        Some(YamlValue::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    };
    if should_fill_title {
        let inferred = extract_first_h1(body).unwrap_or_else(|| file_stem_title(path));
        entries.insert("title".to_owned(), YamlValue::String(inferred));
    }
}

fn repair_created_at(
    entries: &mut IndexMap<String, YamlValue>,
    config: &ResolvedConfig,
) -> Option<jiff::Timestamp> {
    let created_is_date = config
        .frontmatter
        .fields
        .get("created_at")
        .is_some_and(|f| f.field_type.value == FieldType::Date);
    let valid_created_ts = if created_is_date {
        None
    } else if let Some(YamlValue::String(s)) = entries.get("created_at") {
        parse_rfc3339_timestamp(s).ok()
    } else {
        None
    };
    if let Some(ts) = valid_created_ts {
        entries.insert(
            "created_at".to_owned(),
            YamlValue::String(format_utc_seconds(ts)),
        );
    }
    valid_created_ts
}

fn repair_stale_after(
    entries: &mut IndexMap<String, YamlValue>,
    valid_created_ts: Option<jiff::Timestamp>,
    config: &ResolvedConfig,
    now: Now,
) {
    let stale_required = config
        .frontmatter
        .fields
        .get("stale_after")
        .is_some_and(|f| f.required.value != RequiredLevel::Off);

    match entries.get("stale_after") {
        Some(YamlValue::String(s)) if !s.trim().is_empty() => {
            if let Ok(ts) = parse_rfc3339_timestamp(s) {
                entries.insert(
                    "stale_after".to_owned(),
                    YamlValue::String(format_utc_seconds(ts)),
                );
            }
        }
        None | Some(YamlValue::Null | YamlValue::String(_)) => {
            if stale_required {
                let computed = if let Some(created_ts) = valid_created_ts {
                    Now::from_timestamp(created_ts)
                        .add_duration(&config.freshness.ttl.value)
                        .map_or_else(|_| format_utc_seconds(created_ts), format_utc_seconds)
                } else {
                    now.add_duration(&config.freshness.fallback_ttl.value)
                        .map_or_else(|_| now.format_rfc3339_utc(), format_utc_seconds)
                };
                entries.insert("stale_after".to_owned(), YamlValue::String(computed));
            }
        }
        Some(_) => {}
    }
}

fn fill_configured_defaults(entries: &mut IndexMap<String, YamlValue>, config: &ResolvedConfig) {
    for (name, field_cfg) in &config.frontmatter.fields {
        if matches!(name.as_str(), "title" | "created_at" | "stale_after") {
            continue;
        }
        let Some(def) = &field_cfg.default else {
            continue;
        };
        let should_fill = match entries.get(name) {
            None | Some(YamlValue::Null) => true,
            Some(YamlValue::String(s)) if s.is_empty() => is_non_empty_default(&def.value),
            Some(_) => false,
        };
        if should_fill {
            entries.insert(name.clone(), default_value_to_yaml(&def.value));
        }
    }
}

/// Result of canonical formatting (`shosai fmt`) on a single note.
#[derive(Debug, Clone)]
pub struct FmtOutcome {
    /// Formatted LF-normalized note contents when `changed == true`.
    pub updated_content: Option<String>,
    /// Whether the formatted output differs from the raw input.
    pub changed: bool,
    /// `true` when the file had missing or invalid frontmatter and was skipped untouched.
    pub skipped_invalid_or_missing: bool,
}

/// Formats frontmatter of a note with valid YAML 1.2 frontmatter without backfilling missing fields.
///
/// Normalizes valid RFC 3339 `datetime` fields (all configured `datetime` fields plus `stale_after`
/// and `created_at`) to UTC, strips any leading UTF-8 BOM, normalizes CRLF to LF, and re-serializes
/// YAML keys in canonical order.
#[must_use]
pub fn fmt_note(raw: &str, config: &ResolvedConfig) -> FmtOutcome {
    let parsed = parse_note(raw);
    let FrontmatterState::Valid(doc) = &parsed.frontmatter else {
        return FmtOutcome {
            updated_content: None,
            changed: false,
            skipped_invalid_or_missing: true,
        };
    };

    let mut entries = doc.to_value_map();
    normalize_configured_datetimes(&mut entries, config);

    // Ensure `stale_after` and `created_at` are normalized even when omitted from config,
    // unless explicitly configured as a non-datetime type.
    for key in ["stale_after", "created_at"] {
        let configured_non_datetime = config
            .frontmatter
            .fields
            .get(key)
            .is_some_and(|f| f.field_type.value != FieldType::Datetime);
        if !configured_non_datetime
            && let Some(YamlValue::String(s)) = entries.get(key)
            && let Ok(ts) = parse_rfc3339_timestamp(s)
        {
            entries.insert(key.to_owned(), YamlValue::String(format_utc_seconds(ts)));
        }
    }

    let rendered = render_note(&entries, config, &parsed.body);
    let changed = rendered != raw;

    FmtOutcome {
        updated_content: changed.then_some(rendered),
        changed,
        skipped_invalid_or_missing: false,
    }
}

/// Result of renewing a note's freshness deadline (`shosai renew`).
#[derive(Debug, Clone)]
pub struct RenewOutcome {
    /// Updated LF-normalized note contents when `changed == true`.
    pub updated_content: Option<String>,
    /// Whether the output differs from the raw input.
    pub changed: bool,
    /// Newly assigned UTC RFC 3339 `stale_after` timestamp, when renewal succeeded.
    pub new_stale_after: Option<String>,
    /// Error message when renewal was refused (e.g. malformed YAML or timestamp overflow).
    pub error: Option<String>,
}

/// Explicitly renews `stale_after` to `now + ttl` (UTC RFC 3339) while preserving all other fields and body.
///
/// Refuses files with malformed YAML (`FrontmatterState::Invalid`).
#[must_use]
pub fn renew_note(
    raw: &str,
    config: &ResolvedConfig,
    now: Now,
    ttl_override: Option<&DurationSpec>,
) -> RenewOutcome {
    let parsed = parse_note(raw);
    let mut entries = match &parsed.frontmatter {
        FrontmatterState::Invalid(err) => {
            return RenewOutcome {
                updated_content: None,
                changed: false,
                new_stale_after: None,
                error: Some(err.to_string()),
            };
        }
        FrontmatterState::Missing => IndexMap::new(),
        FrontmatterState::Valid(doc) => doc.to_value_map(),
    };

    let ttl = ttl_override.unwrap_or(&config.freshness.ttl.value);
    let new_ts = match now.add_duration(ttl) {
        Ok(ts) => ts,
        Err(err) => {
            return RenewOutcome {
                updated_content: None,
                changed: false,
                new_stale_after: None,
                error: Some(err.to_string()),
            };
        }
    };
    let new_stale_after = format_utc_seconds(new_ts);

    entries.insert(
        "stale_after".to_owned(),
        YamlValue::String(new_stale_after.clone()),
    );

    let rendered = render_note(&entries, config, &parsed.body);
    let changed = rendered != raw;

    RenewOutcome {
        updated_content: changed.then_some(rendered),
        changed,
        new_stale_after: Some(new_stale_after),
        error: None,
    }
}

fn normalize_configured_datetimes(
    entries: &mut IndexMap<String, YamlValue>,
    config: &ResolvedConfig,
) {
    for (name, field_cfg) in &config.frontmatter.fields {
        match field_cfg.field_type.value {
            FieldType::Datetime => {
                if let Some(YamlValue::String(s)) = entries.get(name)
                    && let Ok(ts) = parse_rfc3339_timestamp(s)
                {
                    entries.insert(name.clone(), YamlValue::String(format_utc_seconds(ts)));
                }
            }
            FieldType::Array
                if field_cfg
                    .item_type
                    .as_ref()
                    .is_some_and(|it| it.value == ItemType::Datetime) =>
            {
                if let Some(YamlValue::Array(items)) = entries.get_mut(name) {
                    for item in items {
                        if let YamlValue::String(s) = item
                            && let Ok(ts) = parse_rfc3339_timestamp(s)
                        {
                            *item = YamlValue::String(format_utc_seconds(ts));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn merge_fixed_and_remaining(
    initial: Vec<Diagnostic>,
    remaining: Vec<Diagnostic>,
) -> Vec<Diagnostic> {
    let mut rem_counts: HashMap<(String, DiagnosticAxis, Option<String>), usize> = HashMap::new();
    for diag in &remaining {
        let key = (diag.code.clone(), diag.axis, diag.field.clone());
        *rem_counts.entry(key).or_insert(0) += 1;
    }

    let mut combined = Vec::with_capacity(initial.len() + remaining.len());
    for mut diag in initial {
        let key = (diag.code.clone(), diag.axis, diag.field.clone());
        if let Some(count) = rem_counts.get_mut(&key)
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        diag.fixed = true;
        combined.push(diag);
    }

    combined.extend(remaining);
    combined
}

fn file_stem_title(path: &VaultRelPath) -> String {
    let name = path.file_name().unwrap_or(path.as_str());
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

fn default_scalar_to_yaml(scalar: &DefaultScalar) -> YamlValue {
    match scalar {
        DefaultScalar::String(s) => YamlValue::String(s.clone()),
        DefaultScalar::Integer(i) => YamlValue::Integer(*i),
        DefaultScalar::Float(f) => YamlValue::Float(*f),
        DefaultScalar::Boolean(b) => YamlValue::Bool(*b),
    }
}

fn default_value_to_yaml(default: &DefaultValue) -> YamlValue {
    match default {
        DefaultValue::String(s) | DefaultValue::Date(s) | DefaultValue::Datetime(s) => {
            YamlValue::String(s.clone())
        }
        DefaultValue::Integer(i) => YamlValue::Integer(*i),
        DefaultValue::Float(f) => YamlValue::Float(*f),
        DefaultValue::Boolean(b) => YamlValue::Bool(*b),
        DefaultValue::Array(items) => {
            YamlValue::Array(items.iter().map(default_scalar_to_yaml).collect())
        }
    }
}

fn is_non_empty_default(default: &DefaultValue) -> bool {
    !matches!(default, DefaultValue::String(s) if s.is_empty())
}

fn parse_cli_field_values(raw_vals: &[&str], field_cfg: Option<&FieldConfig>) -> YamlValue {
    let Some(cfg) = field_cfg else {
        let last = raw_vals.last().copied().unwrap_or_default();
        return YamlValue::String(last.to_owned());
    };

    if cfg.field_type.value == FieldType::Array {
        let item_type = cfg.item_type.as_ref().map(|t| t.value);
        let mut collected = Vec::new();
        for &raw in raw_vals {
            let trimmed = raw.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let probe = format!("---\nv: {trimmed}\n---\n");
                if let FrontmatterState::Valid(doc) = parse_note(&probe).frontmatter
                    && let Some(entry) = doc.entries.get("v")
                    && let YamlValue::Array(items) = &entry.value
                {
                    collected.extend(items.iter().cloned());
                    continue;
                }
            }
            if trimmed.is_empty() {
                if raw_vals.len() == 1 {
                    return YamlValue::String(raw.to_owned());
                }
                continue;
            }
            for part in trimmed.split(',') {
                let piece = part.trim();
                collected.push(parse_cli_item_value(piece, item_type));
            }
        }
        return YamlValue::Array(collected);
    }

    let raw = raw_vals.last().copied().unwrap_or_default();
    parse_cli_scalar_value(raw, cfg.field_type.value)
}

fn parse_cli_scalar_value(raw: &str, field_type: FieldType) -> YamlValue {
    match field_type {
        FieldType::String | FieldType::Enum | FieldType::Date | FieldType::Array => {
            YamlValue::String(raw.to_owned())
        }
        FieldType::Datetime => {
            if let Ok(ts) = parse_rfc3339_timestamp(raw) {
                YamlValue::String(format_utc_seconds(ts))
            } else {
                YamlValue::String(raw.to_owned())
            }
        }
        FieldType::Integer => raw
            .parse::<i64>()
            .map_or_else(|_| YamlValue::String(raw.to_owned()), YamlValue::Integer),
        FieldType::Float => {
            if let Ok(i) = raw.parse::<i64>() {
                YamlValue::Integer(i)
            } else if let Ok(f) = raw.parse::<f64>()
                && f.is_finite()
            {
                YamlValue::Float(f)
            } else {
                YamlValue::String(raw.to_owned())
            }
        }
        FieldType::Boolean => match raw {
            "true" => YamlValue::Bool(true),
            "false" => YamlValue::Bool(false),
            _ => YamlValue::String(raw.to_owned()),
        },
    }
}

fn parse_cli_item_value(raw: &str, item_type: Option<ItemType>) -> YamlValue {
    let Some(it) = item_type else {
        return YamlValue::String(raw.to_owned());
    };
    match it {
        ItemType::String | ItemType::Enum | ItemType::Date => YamlValue::String(raw.to_owned()),
        ItemType::Datetime => {
            if let Ok(ts) = parse_rfc3339_timestamp(raw) {
                YamlValue::String(format_utc_seconds(ts))
            } else {
                YamlValue::String(raw.to_owned())
            }
        }
        ItemType::Integer => raw
            .parse::<i64>()
            .map_or_else(|_| YamlValue::String(raw.to_owned()), YamlValue::Integer),
        ItemType::Float => {
            if let Ok(i) = raw.parse::<i64>() {
                YamlValue::Integer(i)
            } else if let Ok(f) = raw.parse::<f64>()
                && f.is_finite()
            {
                YamlValue::Float(f)
            } else {
                YamlValue::String(raw.to_owned())
            }
        }
        ItemType::Boolean => match raw {
            "true" => YamlValue::Bool(true),
            "false" => YamlValue::Bool(false),
            _ => YamlValue::String(raw.to_owned()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigLayer, RawConfig, resolve_config};
    use crate::frontmatter::FrontmatterDoc;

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

    fn expect_valid_doc(raw: &str) -> FrontmatterDoc {
        match parse_note(raw).frontmatter {
            FrontmatterState::Valid(doc) => Some(doc),
            FrontmatterState::Missing | FrontmatterState::Invalid(_) => None,
        }
        .expect("expected valid frontmatter")
    }

    fn now_utc() -> Now {
        Now::parse_rfc3339("2026-03-19T12:00:00Z").unwrap()
    }

    #[test]
    fn new_note_succeeds_with_empty_description_warn_and_populates_timestamps() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/my-idea.md").unwrap();
        let req = NewNoteRequest {
            path: &path,
            title: None,
            note_type: Some("Decision"),
            fields: &[("tags".to_owned(), "rust,okf".to_owned())],
            body: "\n# Architectural Decision\n\nBody text.\n",
        };

        let out = build_new_note(&req, &cfg, now_utc());
        assert!(out.ok, "diagnostics: {:?}", out.diagnostics);
        let rendered = out.rendered.expect("rendered note");

        // `description: ""` emits SHS101 warn but `new` still succeeds.
        assert!(out.diagnostics.iter().any(|d| {
            d.code == "SHS101"
                && d.field.as_deref() == Some("description")
                && d.severity == Severity::Warn
        }));
        assert!(
            !out.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error)
        );

        let doc = expect_valid_doc(&rendered);
        assert_eq!(
            doc.entries["type"].value,
            YamlValue::String("Decision".to_owned())
        );
        assert_eq!(
            doc.entries["status"].value,
            YamlValue::String("draft".to_owned())
        );
        assert_eq!(
            doc.entries["title"].value,
            YamlValue::String("Architectural Decision".to_owned())
        );
        assert_eq!(
            doc.entries["created_at"].value,
            YamlValue::String("2026-03-19T12:00:00Z".to_owned())
        );
        assert_eq!(
            doc.entries["stale_after"].value,
            YamlValue::String("2026-04-18T12:00:00Z".to_owned())
        );
        assert_eq!(
            doc.entries["tags"].value,
            YamlValue::Array(vec![
                YamlValue::String("rust".to_owned()),
                YamlValue::String("okf".to_owned()),
            ])
        );
    }

    #[test]
    fn new_note_uses_file_stem_fallback_and_rejects_errors() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/fallback-title.md").unwrap();

        // Fallback to filename stem when neither `--title` nor H1 exists.
        let ok_req = NewNoteRequest {
            path: &path,
            title: None,
            note_type: None,
            fields: &[],
            body: "\nPlain paragraph without H1.\n",
        };
        let ok_out = build_new_note(&ok_req, &cfg, now_utc());
        assert!(ok_out.ok);
        let doc = expect_valid_doc(ok_out.rendered.as_deref().unwrap());
        assert_eq!(
            doc.entries["title"].value,
            YamlValue::String("fallback-title".to_owned())
        );

        // Invalid enum value passed via `--field` causes `ok: false, rendered: None`.
        let bad_req = NewNoteRequest {
            path: &path,
            title: Some("Custom"),
            note_type: None,
            fields: &[("status".to_owned(), "invalid-status".to_owned())],
            body: "",
        };
        let bad_out = build_new_note(&bad_req, &cfg, now_utc());
        assert!(!bad_out.ok);
        assert!(bad_out.rendered.is_none());
        assert!(bad_out.diagnostics.iter().any(|d| {
            d.code == "SHS102"
                && d.field.as_deref() == Some("status")
                && d.severity == Severity::Error
        }));
    }

    #[test]
    fn fix_handwritten_frontmatterless_note_fills_h1_title_fallback_ttl_and_is_idempotent() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("inbox/handwritten.md").unwrap();
        let raw = "\u{FEFF}```markdown\r\n# Fake H1\r\n```\r\n\r\n# Real Hand-Written Title\r\n\r\nBody line.\r\n";

        let fix1 = fix_note(&path, raw, &cfg, now_utc());
        assert!(fix1.changed);
        let updated1 = fix1.updated_content.expect("updated content");
        assert!(!updated1.starts_with('\u{FEFF}'));
        assert!(!updated1.contains("\r\n"));

        let doc = expect_valid_doc(&updated1);
        assert_eq!(
            doc.entries["type"].value,
            YamlValue::String("Note".to_owned())
        );
        assert_eq!(
            doc.entries["status"].value,
            YamlValue::String("draft".to_owned())
        );
        assert_eq!(
            doc.entries["title"].value,
            YamlValue::String("Real Hand-Written Title".to_owned())
        );
        assert_eq!(
            doc.entries["description"].value,
            YamlValue::String(String::new())
        );
        // `created_at` is NEVER backfilled by `fix_note`.
        assert!(!doc.entries.contains_key("created_at"));
        // `stale_after` uses `now + fallback_ttl` (`0d`).
        assert_eq!(
            doc.entries["stale_after"].value,
            YamlValue::String("2026-03-19T12:00:00Z".to_owned())
        );

        // Fixed diagnostics are marked `fixed: true`; remaining (`SHS101` description/created_at, `SHS201` stale) are `fixed: false`.
        assert!(
            fix1.diagnostics
                .iter()
                .any(|d| d.code == "OKF005" && d.fixed)
        );
        assert!(
            fix1.diagnostics
                .iter()
                .any(|d| d.code == "OKF004" && d.fixed)
        );
        assert!(
            fix1.diagnostics
                .iter()
                .any(|d| { d.code == "SHS101" && d.field.as_deref() == Some("title") && d.fixed })
        );
        assert!(fix1.diagnostics.iter().any(|d| {
            d.code == "SHS101" && d.field.as_deref() == Some("stale_after") && d.fixed
        }));
        assert!(fix1.diagnostics.iter().any(|d| {
            d.code == "SHS101" && d.field.as_deref() == Some("description") && !d.fixed
        }));
        assert!(
            fix1.diagnostics
                .iter()
                .any(|d| d.code == "SHS201" && !d.fixed)
        );

        // 2nd run even at a later timestamp MUST be strictly idempotent (changed == false, stale_after untouched).
        let later = Now::parse_rfc3339("2026-04-01T00:00:00Z").unwrap();
        let fix2 = fix_note(&path, &updated1, &cfg, later);
        assert!(!fix2.changed);
        assert!(fix2.updated_content.is_none());
    }

    #[test]
    fn fix_backfills_stale_after_from_created_at_plus_ttl_and_normalizes_offsets_without_extending()
    {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/with-created.md").unwrap();
        let raw = r#"---
type: Note
status: stable
title: Offset Test
description: "Has offset created_at"
created_at: "2026-03-19T09:00:00+09:00"
---
# Offset Test
"#;

        let fix1 = fix_note(&path, raw, &cfg, now_utc());
        assert!(fix1.changed);
        let updated1 = fix1.updated_content.expect("updated");
        let doc = expect_valid_doc(&updated1);

        assert_eq!(
            doc.entries["created_at"].value,
            YamlValue::String("2026-03-19T00:00:00Z".to_owned())
        );
        // `created_at + 30d` = 2026-04-18T00:00:00Z
        assert_eq!(
            doc.entries["stale_after"].value,
            YamlValue::String("2026-04-18T00:00:00Z".to_owned())
        );

        // Even after expiry, running `fix_note` again NEVER extends `stale_after`.
        let expired_now = Now::parse_rfc3339("2026-05-01T00:00:00Z").unwrap();
        let fix2 = fix_note(&path, &updated1, &cfg, expired_now);
        assert!(!fix2.changed);
        assert!(fix2.updated_content.is_none());
    }

    #[test]
    fn fix_preserves_nested_okf_metadata_and_date_only_created_field() {
        let cfg = resolve_toml(
            r#"
[vault]
root = true

[lint]
unknown_fields = "warn"

[frontmatter.fields.type]
type = "string"
required = "error"
default = "Note"

[frontmatter.fields.title]
type = "string"
required = "error"

[frontmatter.fields.created]
type = "date"
required = "off"

[frontmatter.fields.stale_after]
type = "datetime"
required = "error"
"#,
        );
        let path = VaultRelPath::parse("projects/shosai/spec.md").unwrap();
        let raw = r#"---
stale_after: "2027-03-19T09:00:00+09:00"
created: "2026-03-19"
sources:
  - id: design
    resource: /projects/shosai/design.md
    title: "Design Doc"
generated:
  by: agent-v1
  nested:
    model: neon
verified:
  by: metal
  at: "2026-03-19T00:00:00Z"
custom_nested:
  a: 1
  b: [true, "x"]
---
# Nested Preservation Test
"#;

        let fix1 = fix_note(&path, raw, &cfg, now_utc());
        assert!(fix1.changed);
        let updated1 = fix1.updated_content.expect("updated");
        let doc1 = expect_valid_doc(&updated1);

        assert_eq!(
            doc1.entries["title"].value,
            YamlValue::String("Nested Preservation Test".to_owned())
        );
        assert_eq!(
            doc1.entries["created"].value,
            YamlValue::String("2026-03-19".to_owned())
        );
        assert_eq!(
            doc1.entries["stale_after"].value,
            YamlValue::String("2027-03-19T00:00:00Z".to_owned())
        );

        let orig_doc = expect_valid_doc(raw);
        assert_eq!(
            doc1.entries["sources"].value,
            orig_doc.entries["sources"].value
        );
        assert_eq!(
            doc1.entries["generated"].value,
            orig_doc.entries["generated"].value
        );
        assert_eq!(
            doc1.entries["verified"].value,
            orig_doc.entries["verified"].value
        );
        assert_eq!(
            doc1.entries["custom_nested"].value,
            orig_doc.entries["custom_nested"].value
        );

        // Idempotent on 2nd run
        let fix2 = fix_note(&path, &updated1, &cfg, now_utc());
        assert!(!fix2.changed);
    }

    #[test]
    fn partial_fix_applies_valid_repairs_without_overwriting_invalid_enum_or_date_only_stale_after()
    {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/partial.md").unwrap();
        let raw = r#"---
status: invalid_status
created_at: "2026-03-19T09:00:00+09:00"
stale_after: "2026-04-18"
---
# Recovered Title
"#;

        let out = fix_note(&path, raw, &cfg, now_utc());
        assert!(out.changed);
        let updated = out.updated_content.expect("updated");
        let doc = expect_valid_doc(&updated);

        // Valid fixes were applied:
        assert_eq!(
            doc.entries["type"].value,
            YamlValue::String("Note".to_owned())
        );
        assert_eq!(
            doc.entries["title"].value,
            YamlValue::String("Recovered Title".to_owned())
        );
        assert_eq!(
            doc.entries["created_at"].value,
            YamlValue::String("2026-03-19T00:00:00Z".to_owned())
        );

        // Invalid existing values were NOT overwritten:
        assert_eq!(
            doc.entries["status"].value,
            YamlValue::String("invalid_status".to_owned())
        );
        assert_eq!(
            doc.entries["stale_after"].value,
            YamlValue::String("2026-04-18".to_owned())
        );

        // Remaining unfixed errors are reported:
        assert!(out.diagnostics.iter().any(|d| {
            d.code == "SHS102"
                && d.field.as_deref() == Some("status")
                && d.severity == Severity::Error
                && !d.fixed
        }));
        assert!(out.diagnostics.iter().any(|d| {
            d.code == "SHS102"
                && d.field.as_deref() == Some("stale_after")
                && d.severity == Severity::Error
                && !d.fixed
        }));

        // 2nd run is idempotent even with remaining errors:
        let out2 = fix_note(&path, &updated, &cfg, now_utc());
        assert!(!out2.changed);
        assert!(out2.updated_content.is_none());
    }

    #[test]
    fn malformed_yaml_okf001_is_untouched_by_fix_fmt_and_renew() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/broken.md").unwrap();
        let raw = "---\ntitle: broken\ntitle: duplicate\n---\n# Broken\n";

        let fix_out = fix_note(&path, raw, &cfg, now_utc());
        assert!(!fix_out.changed);
        assert!(fix_out.updated_content.is_none());
        assert!(
            fix_out
                .diagnostics
                .iter()
                .any(|d| d.code == "OKF001" && !d.fixed)
        );

        let fmt_out = fmt_note(raw, &cfg);
        assert!(!fmt_out.changed);
        assert!(fmt_out.updated_content.is_none());
        assert!(fmt_out.skipped_invalid_or_missing);

        let renew_out = renew_note(raw, &cfg, now_utc(), None);
        assert!(!renew_out.changed);
        assert!(renew_out.updated_content.is_none());
        assert!(renew_out.new_stale_after.is_none());
        assert!(renew_out.error.is_some());
    }

    #[test]
    fn fmt_normalizes_timestamps_order_bom_crlf_without_backfilling_and_skips_missing() {
        let cfg = basement_config();

        // Missing frontmatter is skipped.
        let missing = fmt_note("# No frontmatter\n", &cfg);
        assert!(!missing.changed);
        assert!(missing.updated_content.is_none());
        assert!(missing.skipped_invalid_or_missing);

        // Valid frontmatter: normalizes offset timestamps, strips BOM & CRLF, reorders keys
        // (built-in `stale_after` precedes user-added `created_at`), and does NOT backfill missing `title`/`type`.
        let raw = "\u{FEFF}---\r\ncreated_at: \"2026-03-19T09:00:00+09:00\"\r\nstale_after: \"2026-04-18T09:00:00+09:00\"\r\n---\r\n# Body\r\n";
        let out = fmt_note(raw, &cfg);
        assert!(out.changed);
        assert!(!out.skipped_invalid_or_missing);
        let formatted = out.updated_content.expect("formatted");
        assert_eq!(
            formatted,
            "---\nstale_after: \"2026-04-18T00:00:00Z\"\ncreated_at: \"2026-03-19T00:00:00Z\"\n---\n# Body\n"
        );

        // 2nd fmt run is a no-op.
        let out2 = fmt_note(&formatted, &cfg);
        assert!(!out2.changed);
        assert!(out2.updated_content.is_none());
        assert!(!out2.skipped_invalid_or_missing);
    }

    #[test]
    fn renew_updates_stale_after_with_config_or_override_ttl_and_preserves_fields() {
        let cfg = basement_config();
        let raw = r#"---
type: Note
status: stable
title: Evergreen-ish
created_at: "2026-01-01T09:00:00+09:00"
stale_after: "2026-02-01T00:00:00Z"
sources:
  - resource: /ref.md
---
# Content
"#;

        let out = renew_note(raw, &cfg, now_utc(), None);
        assert!(out.error.is_none());
        assert!(out.changed);
        assert_eq!(out.new_stale_after.as_deref(), Some("2026-04-18T12:00:00Z"));
        let updated = out.updated_content.expect("updated");
        let doc = expect_valid_doc(&updated);
        assert_eq!(
            doc.entries["stale_after"].value,
            YamlValue::String("2026-04-18T12:00:00Z".to_owned())
        );
        // `created_at` and nested `sources` preserved untouched.
        assert_eq!(
            doc.entries["created_at"].value,
            YamlValue::String("2026-01-01T09:00:00+09:00".to_owned())
        );
        assert!(doc.entries.contains_key("sources"));

        // Explicit TTL override (`7d`).
        let ttl_7d = DurationSpec::parse("7d").unwrap();
        let out2 = renew_note(&updated, &cfg, now_utc(), Some(&ttl_7d));
        assert!(out2.error.is_none());
        assert!(out2.changed);
        assert_eq!(
            out2.new_stale_after.as_deref(),
            Some("2026-03-26T12:00:00Z")
        );

        // Renewing a frontmatter-less note inserts frontmatter with `stale_after` and preserves body.
        let bare = renew_note("# Bare Note\n\nBody.\n", &cfg, now_utc(), Some(&ttl_7d));
        assert!(bare.error.is_none());
        assert!(bare.changed);
        let bare_content = bare.updated_content.expect("bare updated");
        assert_eq!(
            bare_content,
            "---\nstale_after: \"2026-03-26T12:00:00Z\"\n---\n# Bare Note\n\nBody.\n"
        );
    }

    #[test]
    fn new_note_parses_typed_cli_fields_and_enforces_unknown_fields_policy() {
        let cfg = resolve_toml(
            r#"
[vault]
root = true

[lint]
unknown_fields = "error"

[frontmatter.fields.type]
type = "string"
required = "error"
default = "Note"

[frontmatter.fields.title]
type = "string"
required = "error"

[frontmatter.fields.priority]
type = "integer"

[frontmatter.fields.rating]
type = "float"

[frontmatter.fields.published]
type = "boolean"
"#,
        );
        let path = VaultRelPath::parse("notes/typed.md").unwrap();

        let ok_req = NewNoteRequest {
            path: &path,
            title: Some("Typed"),
            note_type: None,
            fields: &[
                ("priority".to_owned(), "3".to_owned()),
                ("rating".to_owned(), "4.5".to_owned()),
                ("published".to_owned(), "true".to_owned()),
            ],
            body: "",
        };
        let ok_out = build_new_note(&ok_req, &cfg, now_utc());
        assert!(
            ok_out.ok,
            "unexpected diagnostics: {:?}",
            ok_out.diagnostics
        );
        let doc = expect_valid_doc(ok_out.rendered.as_deref().unwrap());
        assert_eq!(doc.entries["priority"].value, YamlValue::Integer(3));
        assert_eq!(doc.entries["rating"].value, YamlValue::Float(4.5));
        assert_eq!(doc.entries["published"].value, YamlValue::Bool(true));

        // Invalid boolean `"yes"` and unknown field are caught by linter.
        let bad_req = NewNoteRequest {
            path: &path,
            title: Some("Bad"),
            note_type: None,
            fields: &[
                ("published".to_owned(), "yes".to_owned()),
                ("mystery".to_owned(), "x".to_owned()),
            ],
            body: "",
        };
        let bad_out = build_new_note(&bad_req, &cfg, now_utc());
        assert!(!bad_out.ok);
        assert!(bad_out.rendered.is_none());
        assert!(
            bad_out
                .diagnostics
                .iter()
                .any(|d| { d.code == "SHS102" && d.field.as_deref() == Some("published") })
        );
        assert!(
            bad_out
                .diagnostics
                .iter()
                .any(|d| { d.code == "SHS103" && d.field.as_deref() == Some("mystery") })
        );
    }

    #[test]
    fn fix_does_not_overwrite_wrong_type_title_and_fills_empty_string_with_non_empty_default() {
        let cfg = basement_config();
        let path = VaultRelPath::parse("notes/edge.md").unwrap();
        let raw = r#"---
type: ""
status: ""
title: 12345
description: ""
stale_after: null
---
# Heading Ignored Because Title Is Non-String
"#;
        let out = fix_note(&path, raw, &cfg, now_utc());
        assert!(out.changed);
        let updated = out.updated_content.expect("updated");
        let doc = expect_valid_doc(&updated);

        // Empty strings with non-empty defaults are filled:
        assert_eq!(
            doc.entries["type"].value,
            YamlValue::String("Note".to_owned())
        );
        assert_eq!(
            doc.entries["status"].value,
            YamlValue::String("draft".to_owned())
        );
        // `stale_after: null` with `required = "error"` is backfilled via `fallback_ttl`:
        assert_eq!(
            doc.entries["stale_after"].value,
            YamlValue::String("2026-03-19T12:00:00Z".to_owned())
        );
        // `title: 12345` is an existing invalid type -> NEVER overwritten!
        assert_eq!(doc.entries["title"].value, YamlValue::Integer(12345));
        assert!(
            out.diagnostics
                .iter()
                .any(|d| { d.code == "SHS102" && d.field.as_deref() == Some("title") && !d.fixed })
        );
    }
}
