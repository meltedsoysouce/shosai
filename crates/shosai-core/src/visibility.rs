//! Current-information visibility gating (`list`/`read`/`search`) and `inspect fields` aggregation.
//!
//! Implements spec §4.6 (visibility evaluation) and §5.2 #9 (`inspect fields`).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::config::{RequiredLevel, ResolvedConfig};
use crate::frontmatter::{
    FrontmatterDoc, FrontmatterState, ParsedNote, YamlValue, is_okf_standard_field,
};
use crate::path::VaultRelPath;
use crate::time::{Now, parse_rfc3339_timestamp};

/// Visibility override flags shared by `list`, `read`, and `search` (spec §4.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VisibilityOptions {
    /// Include notes whose `stale_after` has elapsed or whose freshness is unknown.
    pub include_stale: bool,
    /// Include notes with `status: deprecated`.
    pub include_deprecated: bool,
    /// Bypass all visibility gates (including missing/malformed frontmatter and inactive status).
    pub all: bool,
}

/// Computed freshness state of a note relative to `now` and its effective config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FreshnessState {
    /// Valid `stale_after` strictly in the future (`now < stale_after`).
    Fresh,
    /// Valid `stale_after` reached or passed (`now >= stale_after`).
    Stale,
    /// `stale_after` is omitted and not required (`required == off`).
    Evergreen,
    /// Frontmatter missing/invalid, `stale_after` malformed/non-string, or required `stale_after` missing.
    Unknown,
}

/// Reason why a note is hidden from default current-information views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HiddenReason {
    /// Frontmatter block failed YAML 1.2 parsing (`OKF001`).
    MalformedFrontmatter,
    /// Note has no frontmatter block (`OKF004`).
    MissingFrontmatter,
    /// Note has `status: deprecated`.
    Deprecated {
        /// Optional successor path from `superseded_by`.
        superseded_by: Option<String>,
    },
    /// Note has missing/null/empty `status` while `search.allow_missing_status = false`.
    MissingStatus,
    /// Note has a `status` not listed in `search.active_statuses` (or a non-string `status`).
    InactiveStatus {
        /// Observed status string (or type tag for non-string values).
        status: String,
    },
    /// Freshness cannot be determined (missing required `stale_after` or invalid `stale_after` value).
    UnknownFreshness,
    /// Note has reached or passed its `stale_after` timestamp.
    Stale {
        /// Raw `stale_after` string recorded on the note.
        stale_after: String,
    },
}

/// Outcome of evaluating whether a note should be visible under the given [`VisibilityOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisibilityDecision {
    /// Note passed visibility gating (possibly via explicit override flags).
    Visible {
        /// Computed freshness state.
        freshness: FreshnessState,
        /// Non-empty when one or more gates were bypassed via override flags.
        warnings: Vec<String>,
    },
    /// Note is blocked from default current-information views.
    Hidden {
        /// All unsatisfied visibility gates in spec §4.6 evaluation order.
        reasons: Vec<HiddenReason>,
        /// Computed freshness state.
        freshness: FreshnessState,
        /// Successor path if the note is deprecated and declares `superseded_by`.
        superseded_by: Option<String>,
    },
}

impl VisibilityDecision {
    /// Returns `true` if this decision allows displaying the note.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        matches!(self, Self::Visible { .. })
    }

    /// Returns the computed [`FreshnessState`] regardless of visibility.
    #[must_use]
    pub const fn freshness(&self) -> FreshnessState {
        match self {
            Self::Visible { freshness, .. } | Self::Hidden { freshness, .. } => *freshness,
        }
    }

    /// Returns the `superseded_by` target if the note is hidden and deprecated with a successor.
    #[must_use]
    pub fn superseded_by(&self) -> Option<&str> {
        match self {
            Self::Visible { .. } => None,
            Self::Hidden { superseded_by, .. } => superseded_by.as_deref(),
        }
    }

    /// Returns override warnings for visible notes (empty slice when hidden or clean).
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        match self {
            Self::Visible { warnings, .. } => warnings.as_slice(),
            Self::Hidden { .. } => &[],
        }
    }
}

/// Evaluates current-information visibility for a parsed note following spec §4.6 strictly in order:
///
/// 1. Malformed / missing frontmatter (overridden only by `opts.all`).
/// 2. Deprecation (`status == "deprecated"`, overridden by `opts.include_deprecated || opts.all`).
/// 3. Status eligibility when not deprecated (`allow_missing_status` / `active_statuses`,
///    overridden only by `opts.all`).
/// 4. Freshness (`stale_after` vs `now` and `required` policy, overridden by
///    `opts.include_stale || opts.all`).
#[must_use]
pub fn evaluate_visibility(
    note: &ParsedNote,
    config: &ResolvedConfig,
    now: Now,
    opts: VisibilityOptions,
) -> VisibilityDecision {
    // 1. Frontmatter presence & validity.
    let doc = match &note.frontmatter {
        FrontmatterState::Invalid(_) => {
            if opts.all {
                return VisibilityDecision::Visible {
                    freshness: FreshnessState::Unknown,
                    warnings: vec!["malformed frontmatter".to_owned()],
                };
            }
            return VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::MalformedFrontmatter],
                freshness: FreshnessState::Unknown,
                superseded_by: None,
            };
        }
        FrontmatterState::Missing => {
            if opts.all {
                return VisibilityDecision::Visible {
                    freshness: FreshnessState::Unknown,
                    warnings: vec!["missing frontmatter".to_owned()],
                };
            }
            return VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::MissingFrontmatter],
                freshness: FreshnessState::Unknown,
                superseded_by: None,
            };
        }
        FrontmatterState::Valid(doc) => doc,
    };

    let mut reasons = Vec::new();
    let mut warnings = Vec::new();

    // 2. Deprecation & 3. Status eligibility.
    let superseded_by = evaluate_status(doc, config, opts, &mut reasons, &mut warnings);

    // 4. Freshness.
    let freshness = evaluate_freshness(doc, config, now, opts, &mut reasons, &mut warnings);

    if reasons.is_empty() {
        VisibilityDecision::Visible {
            freshness,
            warnings,
        }
    } else {
        VisibilityDecision::Hidden {
            reasons,
            freshness,
            superseded_by,
        }
    }
}

fn evaluate_status(
    doc: &FrontmatterDoc,
    config: &ResolvedConfig,
    opts: VisibilityOptions,
    reasons: &mut Vec<HiddenReason>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    match doc.entries.get("status").map(|entry| &entry.value) {
        None | Some(YamlValue::Null) => {
            if !config.search.allow_missing_status.value {
                if opts.all {
                    warnings.push("missing status".to_owned());
                } else {
                    reasons.push(HiddenReason::MissingStatus);
                }
            }
            None
        }
        Some(YamlValue::String(s)) if s.is_empty() => {
            if !config.search.allow_missing_status.value {
                if opts.all {
                    warnings.push("missing status".to_owned());
                } else {
                    reasons.push(HiddenReason::MissingStatus);
                }
            }
            None
        }
        Some(YamlValue::String(s)) if s == "deprecated" => {
            let superseded_by = extract_superseded_by(doc);
            if opts.include_deprecated || opts.all {
                let msg = match &superseded_by {
                    Some(target) => format!("deprecated (superseded_by: {target})"),
                    None => "deprecated".to_owned(),
                };
                warnings.push(msg);
            } else {
                reasons.push(HiddenReason::Deprecated {
                    superseded_by: superseded_by.clone(),
                });
            }
            superseded_by
        }
        Some(YamlValue::String(s)) => {
            let is_active = config
                .search
                .active_statuses
                .value
                .iter()
                .any(|active| active == s);
            if !is_active {
                if opts.all {
                    warnings.push(format!("inactive status: {s}"));
                } else {
                    reasons.push(HiddenReason::InactiveStatus { status: s.clone() });
                }
            }
            None
        }
        Some(other) => {
            let tag = format!("<{}>", other.yaml_type_name());
            if opts.all {
                warnings.push(format!("inactive status: {tag}"));
            } else {
                reasons.push(HiddenReason::InactiveStatus { status: tag });
            }
            None
        }
    }
}

fn evaluate_freshness(
    doc: &FrontmatterDoc,
    config: &ResolvedConfig,
    now: Now,
    opts: VisibilityOptions,
    reasons: &mut Vec<HiddenReason>,
    warnings: &mut Vec<String>,
) -> FreshnessState {
    let stale_after_required = config
        .frontmatter
        .fields
        .get("stale_after")
        .is_some_and(|field| field.required.value != RequiredLevel::Off);

    match doc.entries.get("stale_after").map(|entry| &entry.value) {
        None | Some(YamlValue::Null) => {
            handle_missing_stale_after(stale_after_required, opts, reasons, warnings)
        }
        Some(YamlValue::String(s)) if s.is_empty() => {
            handle_missing_stale_after(stale_after_required, opts, reasons, warnings)
        }
        Some(YamlValue::String(raw)) => {
            if let Ok(stale_ts) = parse_rfc3339_timestamp(raw) {
                if now.as_timestamp() >= stale_ts {
                    if opts.include_stale || opts.all {
                        warnings.push(format!("stale (stale_after: {raw})"));
                    } else {
                        reasons.push(HiddenReason::Stale {
                            stale_after: raw.clone(),
                        });
                    }
                    FreshnessState::Stale
                } else {
                    FreshnessState::Fresh
                }
            } else {
                if opts.include_stale || opts.all {
                    warnings.push(format!("unknown freshness (invalid stale_after: {raw})"));
                } else {
                    reasons.push(HiddenReason::UnknownFreshness);
                }
                FreshnessState::Unknown
            }
        }
        Some(other) => {
            if opts.include_stale || opts.all {
                warnings.push(format!(
                    "unknown freshness (non-string stale_after: {})",
                    other.yaml_type_name()
                ));
            } else {
                reasons.push(HiddenReason::UnknownFreshness);
            }
            FreshnessState::Unknown
        }
    }
}

fn handle_missing_stale_after(
    stale_after_required: bool,
    opts: VisibilityOptions,
    reasons: &mut Vec<HiddenReason>,
    warnings: &mut Vec<String>,
) -> FreshnessState {
    if stale_after_required {
        if opts.include_stale || opts.all {
            warnings.push("unknown freshness (missing required stale_after)".to_owned());
        } else {
            reasons.push(HiddenReason::UnknownFreshness);
        }
        FreshnessState::Unknown
    } else {
        FreshnessState::Evergreen
    }
}

fn extract_superseded_by(doc: &FrontmatterDoc) -> Option<String> {
    match doc.entries.get("superseded_by").map(|entry| &entry.value) {
        Some(YamlValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// Formats override warnings as a leading banner line for `shosai read`.
///
/// Returns `None` when `warnings` is empty; otherwise returns
/// `Some("# [WARNING: ...]\n")`.
#[must_use]
pub fn format_warning_banner(warnings: &[String]) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    Some(format!("# [WARNING: {}]\n", warnings.join("; ")))
}

/// Classification of a frontmatter key relative to `shosai.toml` and OKF v0.3 (spec §5.2 #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldDefinitionStatus {
    /// Declared in `[frontmatter.fields.<name>]` in at least one observed note's effective config.
    Defined,
    /// Not declared in `[frontmatter.fields]`, but one of the 15 OKF v0.3 standard keys.
    OkfStandard,
    /// Neither declared in `[frontmatter.fields]` nor an OKF v0.3 standard key.
    Undefined,
}

impl FieldDefinitionStatus {
    const fn precedence(self) -> u8 {
        match self {
            Self::Undefined => 0,
            Self::OkfStandard => 1,
            Self::Defined => 2,
        }
    }

    const fn merge(self, other: Self) -> Self {
        if other.precedence() > self.precedence() {
            other
        } else {
            self
        }
    }
}

/// A single observed occurrence of a top-level frontmatter key in a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldOccurrence {
    /// Vault-relative path to the note.
    pub path: VaultRelPath,
    /// 1-indexed line number of the key in the note file.
    pub line: usize,
    /// Canonical YAML type name (`null`, `boolean`, `integer`, `float`, `string`, `array`, `object`).
    pub yaml_type: String,
    /// `true` if the value is YAML `null` or empty string `""`.
    pub is_empty_or_null: bool,
}

/// Aggregated statistics for a single top-level frontmatter key (`shosai inspect fields`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldStats {
    /// Top-level YAML key name.
    pub name: String,
    /// Highest-precedence definition status observed across notes.
    pub definition_status: FieldDefinitionStatus,
    /// Total number of notes containing this key.
    pub total_count: usize,
    /// Counts broken down by canonical YAML type name.
    pub type_counts: BTreeMap<String, usize>,
    /// Number of occurrences whose value is `null` or `""`.
    pub empty_or_null_count: usize,
    /// Per-file occurrences sorted by `path` ascending.
    pub occurrences: Vec<FieldOccurrence>,
}

#[derive(Debug)]
struct FieldAccumulator {
    definition_status: FieldDefinitionStatus,
    total_count: usize,
    type_counts: BTreeMap<String, usize>,
    empty_or_null_count: usize,
    occurrences: Vec<FieldOccurrence>,
}

/// Streaming aggregator for `shosai inspect fields` (spec §5.2 #9).
#[derive(Debug, Default)]
pub struct FieldInspector {
    fields: BTreeMap<String, FieldAccumulator>,
}

impl FieldInspector {
    /// Creates an empty [`FieldInspector`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Observes a single note's top-level frontmatter keys under its effective [`ResolvedConfig`].
    ///
    /// Notes with `Missing` or `Invalid` frontmatter are safely ignored.
    pub fn observe_note(
        &mut self,
        path: &VaultRelPath,
        note: &ParsedNote,
        config: &ResolvedConfig,
    ) {
        let FrontmatterState::Valid(doc) = &note.frontmatter else {
            return;
        };

        for (key, entry) in &doc.entries {
            let status = classify_field(key, config);
            let yaml_type = entry.value.yaml_type_name().to_owned();
            let is_empty_or_null = is_empty_or_null_value(&entry.value);

            let acc = self
                .fields
                .entry(key.clone())
                .or_insert_with(|| FieldAccumulator {
                    definition_status: status,
                    total_count: 0,
                    type_counts: BTreeMap::new(),
                    empty_or_null_count: 0,
                    occurrences: Vec::new(),
                });

            acc.definition_status = acc.definition_status.merge(status);
            acc.total_count += 1;
            *acc.type_counts.entry(yaml_type.clone()).or_insert(0) += 1;
            if is_empty_or_null {
                acc.empty_or_null_count += 1;
            }
            acc.occurrences.push(FieldOccurrence {
                path: path.clone(),
                line: entry.line,
                yaml_type,
                is_empty_or_null,
            });
        }
    }

    /// Finalizes aggregation and returns deterministic [`FieldStats`] sorted by
    /// `total_count` descending then `name` ascending, with each field's `occurrences`
    /// sorted by `path` ascending.
    #[must_use]
    pub fn finish(self) -> Vec<FieldStats> {
        let mut stats: Vec<FieldStats> = self
            .fields
            .into_iter()
            .map(|(name, mut acc)| {
                acc.occurrences
                    .sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));
                FieldStats {
                    name,
                    definition_status: acc.definition_status,
                    total_count: acc.total_count,
                    type_counts: acc.type_counts,
                    empty_or_null_count: acc.empty_or_null_count,
                    occurrences: acc.occurrences,
                }
            })
            .collect();

        stats.sort_by(|a, b| {
            b.total_count
                .cmp(&a.total_count)
                .then_with(|| a.name.cmp(&b.name))
        });

        stats
    }
}

fn classify_field(key: &str, config: &ResolvedConfig) -> FieldDefinitionStatus {
    if config.frontmatter.fields.contains_key(key) {
        FieldDefinitionStatus::Defined
    } else if is_okf_standard_field(key) {
        FieldDefinitionStatus::OkfStandard
    } else {
        FieldDefinitionStatus::Undefined
    }
}

fn is_empty_or_null_value(value: &YamlValue) -> bool {
    matches!(value, YamlValue::Null) || matches!(value, YamlValue::String(s) if s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigLayer, RawConfig, resolve_config};
    use crate::frontmatter::parse_note;

    fn now_utc() -> Now {
        Now::parse_rfc3339("2026-06-01T12:00:00Z").unwrap()
    }

    fn config_from_toml(toml_str: &str) -> ResolvedConfig {
        let raw = RawConfig::parse_str(toml_str, "shosai.toml").unwrap();
        resolve_config(&[ConfigLayer {
            source: VaultRelPath::parse("shosai.toml").unwrap(),
            config: raw,
        }])
        .unwrap()
    }

    fn default_config() -> ResolvedConfig {
        config_from_toml("[vault]\nroot = true\n")
    }

    fn strict_config() -> ResolvedConfig {
        config_from_toml(
            r#"
[vault]
root = true

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = false

[frontmatter.fields.stale_after]
required = "error"
"#,
        )
    }

    #[test]
    fn fresh_note_is_visible_with_no_warnings() {
        let cfg = strict_config();
        let note = parse_note(
            "---\ntype: Note\nstatus: stable\nstale_after: \"2026-06-01T12:00:01Z\"\n---\nBody\n",
        );

        let decision = evaluate_visibility(&note, &cfg, now_utc(), VisibilityOptions::default());
        assert_eq!(
            decision,
            VisibilityDecision::Visible {
                freshness: FreshnessState::Fresh,
                warnings: Vec::new(),
            }
        );
        assert!(decision.is_visible());
        assert_eq!(decision.freshness(), FreshnessState::Fresh);
        assert_eq!(decision.superseded_by(), None);
        assert_eq!(decision.warnings(), Vec::<String>::new());
    }

    #[test]
    fn stale_boundary_and_timezone_offset_and_override() {
        let cfg = default_config();
        // 2026-06-01T21:00:00+09:00 == 2026-06-01T12:00:00Z == now (exact boundary => stale)
        let exact_boundary = parse_note(
            "---\nstatus: draft\nstale_after: \"2026-06-01T21:00:00+09:00\"\n---\nBody\n",
        );

        let hidden = evaluate_visibility(
            &exact_boundary,
            &cfg,
            now_utc(),
            VisibilityOptions::default(),
        );
        assert!(!hidden.is_visible());
        assert_eq!(hidden.freshness(), FreshnessState::Stale);
        assert_eq!(hidden.superseded_by(), None);
        assert_eq!(hidden.warnings(), Vec::<String>::new());
        assert_eq!(
            hidden,
            VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::Stale {
                    stale_after: "2026-06-01T21:00:00+09:00".to_owned(),
                }],
                freshness: FreshnessState::Stale,
                superseded_by: None,
            }
        );

        // Overridden with include_stale
        let visible = evaluate_visibility(
            &exact_boundary,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: true,
                ..VisibilityOptions::default()
            },
        );
        assert!(visible.is_visible());
        assert_eq!(visible.freshness(), FreshnessState::Stale);
        assert_eq!(visible.warnings().len(), 1);
        assert!(visible.warnings()[0].contains("stale"));
        assert!(visible.warnings()[0].contains("2026-06-01T21:00:00+09:00"));

        // One second later in +09:00 => still fresh
        let one_sec_future = parse_note(
            "---\nstatus: draft\nstale_after: \"2026-06-01T21:00:01+09:00\"\n---\nBody\n",
        );
        let fresh = evaluate_visibility(
            &one_sec_future,
            &cfg,
            now_utc(),
            VisibilityOptions::default(),
        );
        assert!(fresh.is_visible());
        assert_eq!(fresh.freshness(), FreshnessState::Fresh);
    }

    #[test]
    fn evergreen_when_stale_after_optional_vs_unknown_when_required() {
        let optional_cfg = default_config();
        let warn_req_cfg = config_from_toml(
            "[vault]\nroot = true\n[frontmatter.fields.stale_after]\nrequired = \"warn\"\n",
        );
        let err_req_cfg = strict_config();

        for raw in [
            "---\nstatus: stable\n---\nBody\n",
            "---\nstatus: stable\nstale_after: null\n---\nBody\n",
            "---\nstatus: stable\nstale_after: \"\"\n---\nBody\n",
        ] {
            let note = parse_note(raw);

            // Optional stale_after => Evergreen and visible
            let evergreen = evaluate_visibility(
                &note,
                &optional_cfg,
                now_utc(),
                VisibilityOptions::default(),
            );
            assert_eq!(
                evergreen,
                VisibilityDecision::Visible {
                    freshness: FreshnessState::Evergreen,
                    warnings: Vec::new(),
                }
            );

            // Required (warn or error) => Unknown and hidden unless include_stale or all
            for req_cfg in [&warn_req_cfg, &err_req_cfg] {
                let hidden =
                    evaluate_visibility(&note, req_cfg, now_utc(), VisibilityOptions::default());
                assert_eq!(
                    hidden,
                    VisibilityDecision::Hidden {
                        reasons: vec![HiddenReason::UnknownFreshness],
                        freshness: FreshnessState::Unknown,
                        superseded_by: None,
                    }
                );

                // include_deprecated alone does NOT unlock UnknownFreshness
                let still_hidden = evaluate_visibility(
                    &note,
                    req_cfg,
                    now_utc(),
                    VisibilityOptions {
                        include_deprecated: true,
                        ..VisibilityOptions::default()
                    },
                );
                assert!(!still_hidden.is_visible());

                // include_stale unlocks UnknownFreshness with warning
                let unlocked = evaluate_visibility(
                    &note,
                    req_cfg,
                    now_utc(),
                    VisibilityOptions {
                        include_stale: true,
                        ..VisibilityOptions::default()
                    },
                );
                assert!(unlocked.is_visible());
                assert_eq!(unlocked.freshness(), FreshnessState::Unknown);
                assert_eq!(unlocked.warnings().len(), 1);
            }
        }
    }

    #[test]
    fn invalid_or_non_string_stale_after_is_unknown_even_when_optional() {
        let optional_cfg = default_config();

        for raw in [
            "---\nstatus: stable\nstale_after: \"2026-12-19\"\n---\n",
            "---\nstatus: stable\nstale_after: \"not-a-timestamp\"\n---\n",
            "---\nstatus: stable\nstale_after: 12345\n---\n",
            "---\nstatus: stable\nstale_after: true\n---\n",
        ] {
            let note = parse_note(raw);
            let hidden = evaluate_visibility(
                &note,
                &optional_cfg,
                now_utc(),
                VisibilityOptions::default(),
            );
            assert_eq!(
                hidden,
                VisibilityDecision::Hidden {
                    reasons: vec![HiddenReason::UnknownFreshness],
                    freshness: FreshnessState::Unknown,
                    superseded_by: None,
                }
            );

            let with_stale = evaluate_visibility(
                &note,
                &optional_cfg,
                now_utc(),
                VisibilityOptions {
                    include_stale: true,
                    ..VisibilityOptions::default()
                },
            );
            assert!(with_stale.is_visible());
            assert_eq!(with_stale.freshness(), FreshnessState::Unknown);
            assert_eq!(with_stale.warnings().len(), 1);
        }
    }

    #[test]
    fn allow_missing_status_true_vs_false() {
        let allow_cfg = default_config(); // allow_missing_status = true
        let deny_cfg =
            config_from_toml("[vault]\nroot = true\n[search]\nallow_missing_status = false\n");

        for raw in [
            "---\ntype: Note\n---\nBody\n",
            "---\ntype: Note\nstatus: null\n---\nBody\n",
            "---\ntype: Note\nstatus: \"\"\n---\nBody\n",
        ] {
            let note = parse_note(raw);

            let allowed =
                evaluate_visibility(&note, &allow_cfg, now_utc(), VisibilityOptions::default());
            assert!(allowed.is_visible());
            assert_eq!(allowed.freshness(), FreshnessState::Evergreen);
            assert_eq!(allowed.warnings(), Vec::<String>::new());

            let denied =
                evaluate_visibility(&note, &deny_cfg, now_utc(), VisibilityOptions::default());
            assert_eq!(
                denied,
                VisibilityDecision::Hidden {
                    reasons: vec![HiddenReason::MissingStatus],
                    freshness: FreshnessState::Evergreen,
                    superseded_by: None,
                }
            );

            // Neither include_stale nor include_deprecated unlocks MissingStatus
            let still_denied = evaluate_visibility(
                &note,
                &deny_cfg,
                now_utc(),
                VisibilityOptions {
                    include_stale: true,
                    include_deprecated: true,
                    all: false,
                },
            );
            assert!(!still_denied.is_visible());

            // --all unlocks MissingStatus with warning
            let with_all = evaluate_visibility(
                &note,
                &deny_cfg,
                now_utc(),
                VisibilityOptions {
                    all: true,
                    ..VisibilityOptions::default()
                },
            );
            assert!(with_all.is_visible());
            assert_eq!(with_all.warnings().len(), 1);
        }
    }

    #[test]
    fn active_statuses_filtering_and_non_string_status() {
        let cfg =
            config_from_toml("[vault]\nroot = true\n[search]\nactive_statuses = [\"stable\"]\n");

        let stable_note = parse_note("---\nstatus: stable\n---\n");
        assert!(
            evaluate_visibility(&stable_note, &cfg, now_utc(), VisibilityOptions::default())
                .is_visible()
        );

        let draft_note = parse_note("---\nstatus: draft\n---\n");
        let hidden_draft =
            evaluate_visibility(&draft_note, &cfg, now_utc(), VisibilityOptions::default());
        assert_eq!(
            hidden_draft,
            VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::InactiveStatus {
                    status: "draft".to_owned(),
                }],
                freshness: FreshnessState::Evergreen,
                superseded_by: None,
            }
        );

        // Neither include_stale nor include_deprecated unlocks inactive status
        assert!(
            !evaluate_visibility(
                &draft_note,
                &cfg,
                now_utc(),
                VisibilityOptions {
                    include_stale: true,
                    include_deprecated: true,
                    all: false,
                }
            )
            .is_visible()
        );

        // --all unlocks inactive status
        let draft_all = evaluate_visibility(
            &draft_note,
            &cfg,
            now_utc(),
            VisibilityOptions {
                all: true,
                ..VisibilityOptions::default()
            },
        );
        assert!(draft_all.is_visible());
        assert_eq!(draft_all.warnings(), &["inactive status: draft"]);

        // Non-string status (integer, boolean, array) -> hidden unless --all
        for (raw, expected_tag) in [
            ("---\nstatus: 42\n---\n", "<integer>"),
            ("---\nstatus: true\n---\n", "<boolean>"),
            ("---\nstatus: [stable]\n---\n", "<array>"),
        ] {
            let note = parse_note(raw);
            let hidden = evaluate_visibility(&note, &cfg, now_utc(), VisibilityOptions::default());
            assert_eq!(
                hidden,
                VisibilityDecision::Hidden {
                    reasons: vec![HiddenReason::InactiveStatus {
                        status: expected_tag.to_owned(),
                    }],
                    freshness: FreshnessState::Evergreen,
                    superseded_by: None,
                }
            );
            let with_all = evaluate_visibility(
                &note,
                &cfg,
                now_utc(),
                VisibilityOptions {
                    all: true,
                    ..VisibilityOptions::default()
                },
            );
            assert!(with_all.is_visible());
            assert_eq!(with_all.warnings().len(), 1);
        }
    }

    #[test]
    fn include_stale_and_include_deprecated_are_independent() {
        let cfg = strict_config();

        // Deprecated note with FUTURE stale_after (spec §4.6 critical example)
        let deprecated_fresh = parse_note(
            "---\nstatus: deprecated\nsuperseded_by: \"/projects/shosai/design.md\"\nstale_after: \"2027-03-19T00:00:00Z\"\n---\n",
        );

        // Default => Hidden (Deprecated), freshness Fresh, superseded_by propagated
        let default_res = evaluate_visibility(
            &deprecated_fresh,
            &cfg,
            now_utc(),
            VisibilityOptions::default(),
        );
        assert_eq!(
            default_res,
            VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::Deprecated {
                    superseded_by: Some("/projects/shosai/design.md".to_owned()),
                }],
                freshness: FreshnessState::Fresh,
                superseded_by: Some("/projects/shosai/design.md".to_owned()),
            }
        );
        assert_eq!(
            default_res.superseded_by(),
            Some("/projects/shosai/design.md")
        );

        // ONLY include_stale => MUST remain Hidden!
        let only_stale = evaluate_visibility(
            &deprecated_fresh,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: true,
                include_deprecated: false,
                all: false,
            },
        );
        assert!(!only_stale.is_visible());
        assert_eq!(only_stale, default_res);

        // include_deprecated => Visible with warning mentioning superseded_by
        let with_dep = evaluate_visibility(
            &deprecated_fresh,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: false,
                include_deprecated: true,
                all: false,
            },
        );
        assert!(with_dep.is_visible());
        assert_eq!(with_dep.freshness(), FreshnessState::Fresh);
        assert_eq!(with_dep.warnings().len(), 1);
        assert!(with_dep.warnings()[0].contains("deprecated"));
        assert!(with_dep.warnings()[0].contains("/projects/shosai/design.md"));

        // all => Visible with warning
        let with_all = evaluate_visibility(
            &deprecated_fresh,
            &cfg,
            now_utc(),
            VisibilityOptions {
                all: true,
                ..VisibilityOptions::default()
            },
        );
        assert_eq!(with_all, with_dep);

        // Conversely: active + stale note MUST remain Hidden when ONLY include_deprecated is set
        let active_stale =
            parse_note("---\nstatus: stable\nstale_after: \"2025-01-01T00:00:00Z\"\n---\n");
        let only_dep = evaluate_visibility(
            &active_stale,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: false,
                include_deprecated: true,
                all: false,
            },
        );
        assert!(!only_dep.is_visible());
        assert_eq!(
            only_dep,
            VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::Stale {
                    stale_after: "2025-01-01T00:00:00Z".to_owned(),
                }],
                freshness: FreshnessState::Stale,
                superseded_by: None,
            }
        );
    }

    #[test]
    fn combined_deprecated_and_stale_requires_both_flags_or_all() {
        let cfg = strict_config();
        let note = parse_note(
            "---\nstatus: deprecated\nsuperseded_by: \"/new.md\"\nstale_after: \"2025-01-01T00:00:00Z\"\n---\n",
        );

        // Default => Hidden with BOTH reasons
        let default_res = evaluate_visibility(&note, &cfg, now_utc(), VisibilityOptions::default());
        assert_eq!(
            default_res,
            VisibilityDecision::Hidden {
                reasons: vec![
                    HiddenReason::Deprecated {
                        superseded_by: Some("/new.md".to_owned()),
                    },
                    HiddenReason::Stale {
                        stale_after: "2025-01-01T00:00:00Z".to_owned(),
                    },
                ],
                freshness: FreshnessState::Stale,
                superseded_by: Some("/new.md".to_owned()),
            }
        );

        // Only include_stale => still Hidden (Deprecated)
        let stale_only = evaluate_visibility(
            &note,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: true,
                include_deprecated: false,
                all: false,
            },
        );
        assert_eq!(
            stale_only,
            VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::Deprecated {
                    superseded_by: Some("/new.md".to_owned()),
                }],
                freshness: FreshnessState::Stale,
                superseded_by: Some("/new.md".to_owned()),
            }
        );

        // Only include_deprecated => still Hidden (Stale)
        let dep_only = evaluate_visibility(
            &note,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: false,
                include_deprecated: true,
                all: false,
            },
        );
        assert_eq!(
            dep_only,
            VisibilityDecision::Hidden {
                reasons: vec![HiddenReason::Stale {
                    stale_after: "2025-01-01T00:00:00Z".to_owned(),
                }],
                freshness: FreshnessState::Stale,
                superseded_by: Some("/new.md".to_owned()),
            }
        );

        // Both include_deprecated && include_stale => Visible with both warnings
        let both = evaluate_visibility(
            &note,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_stale: true,
                include_deprecated: true,
                all: false,
            },
        );
        assert!(both.is_visible());
        assert_eq!(both.freshness(), FreshnessState::Stale);
        assert_eq!(both.warnings().len(), 2);
        assert!(both.warnings()[0].contains("deprecated"));
        assert!(both.warnings()[0].contains("/new.md"));
        assert!(both.warnings()[1].contains("stale"));

        // all => Visible with both warnings
        let all_res = evaluate_visibility(
            &note,
            &cfg,
            now_utc(),
            VisibilityOptions {
                all: true,
                ..VisibilityOptions::default()
            },
        );
        assert_eq!(all_res, both);
    }

    #[test]
    fn superseded_by_edge_cases() {
        let cfg = default_config();

        // Deprecated without superseded_by
        let dep_no_target = parse_note("---\nstatus: deprecated\n---\n");
        let hidden = evaluate_visibility(
            &dep_no_target,
            &cfg,
            now_utc(),
            VisibilityOptions::default(),
        );
        assert_eq!(hidden.superseded_by(), None);
        let vis = evaluate_visibility(
            &dep_no_target,
            &cfg,
            now_utc(),
            VisibilityOptions {
                include_deprecated: true,
                ..VisibilityOptions::default()
            },
        );
        assert_eq!(vis.warnings(), &["deprecated"]);

        // Deprecated with empty / whitespace / non-string superseded_by => treated as None
        for raw in [
            "---\nstatus: deprecated\nsuperseded_by: \"\"\n---\n",
            "---\nstatus: deprecated\nsuperseded_by: \"   \"\n---\n",
            "---\nstatus: deprecated\nsuperseded_by: null\n---\n",
            "---\nstatus: deprecated\nsuperseded_by: 123\n---\n",
        ] {
            let note = parse_note(raw);
            let res = evaluate_visibility(&note, &cfg, now_utc(), VisibilityOptions::default());
            assert_eq!(res.superseded_by(), None);
        }

        // Non-deprecated stale note that happens to have superseded_by => not propagated as deprecation successor
        let active_stale_with_sup = parse_note(
            "---\nstatus: stable\nsuperseded_by: \"/other.md\"\nstale_after: \"2025-01-01T00:00:00Z\"\n---\n",
        );
        let res = evaluate_visibility(
            &active_stale_with_sup,
            &cfg,
            now_utc(),
            VisibilityOptions::default(),
        );
        assert_eq!(res.superseded_by(), None);
    }

    #[test]
    fn malformed_and_missing_frontmatter_require_all() {
        let cfg = default_config();

        let missing = parse_note("# Handwritten note without frontmatter\n");
        let malformed = parse_note("---\ntype: [broken\n---\nBody\n");
        let dup_key = parse_note("---\ntitle: a\ntitle: b\n---\nBody\n");

        let both_non_all = VisibilityOptions {
            include_stale: true,
            include_deprecated: true,
            all: false,
        };
        let all_opts = VisibilityOptions {
            all: true,
            ..VisibilityOptions::default()
        };

        // Missing frontmatter
        for opts in [VisibilityOptions::default(), both_non_all] {
            let res = evaluate_visibility(&missing, &cfg, now_utc(), opts);
            assert_eq!(
                res,
                VisibilityDecision::Hidden {
                    reasons: vec![HiddenReason::MissingFrontmatter],
                    freshness: FreshnessState::Unknown,
                    superseded_by: None,
                }
            );
        }
        let missing_all = evaluate_visibility(&missing, &cfg, now_utc(), all_opts);
        assert!(missing_all.is_visible());
        assert_eq!(missing_all.freshness(), FreshnessState::Unknown);
        assert_eq!(missing_all.warnings().len(), 1);

        // Malformed frontmatter (syntax error & duplicate key)
        for bad in [&malformed, &dup_key] {
            for opts in [VisibilityOptions::default(), both_non_all] {
                let res = evaluate_visibility(bad, &cfg, now_utc(), opts);
                assert_eq!(
                    res,
                    VisibilityDecision::Hidden {
                        reasons: vec![HiddenReason::MalformedFrontmatter],
                        freshness: FreshnessState::Unknown,
                        superseded_by: None,
                    }
                );
            }
            let bad_all = evaluate_visibility(bad, &cfg, now_utc(), all_opts);
            assert!(bad_all.is_visible());
            assert_eq!(bad_all.freshness(), FreshnessState::Unknown);
            assert_eq!(bad_all.warnings().len(), 1);
        }
    }

    #[test]
    fn format_warning_banner_handles_empty_single_and_multiple() {
        assert_eq!(format_warning_banner(&[]), None);

        let single = vec!["stale (stale_after: 2025-01-01T00:00:00Z)".to_owned()];
        assert_eq!(
            format_warning_banner(&single),
            Some("# [WARNING: stale (stale_after: 2025-01-01T00:00:00Z)]\n".to_owned())
        );

        let multi = vec![
            "deprecated (superseded_by: /new.md)".to_owned(),
            "stale (stale_after: 2025-01-01T00:00:00Z)".to_owned(),
        ];
        assert_eq!(
            format_warning_banner(&multi),
            Some(
                "# [WARNING: deprecated (superseded_by: /new.md); stale (stale_after: 2025-01-01T00:00:00Z)]\n"
                    .to_owned()
            )
        );
    }

    #[test]
    fn serde_json_shapes_match_spec() {
        assert_eq!(
            serde_json::to_value(FreshnessState::Fresh).unwrap(),
            serde_json::json!("fresh")
        );
        assert_eq!(
            serde_json::to_value(FreshnessState::Stale).unwrap(),
            serde_json::json!("stale")
        );
        assert_eq!(
            serde_json::to_value(FreshnessState::Evergreen).unwrap(),
            serde_json::json!("evergreen")
        );
        assert_eq!(
            serde_json::to_value(FreshnessState::Unknown).unwrap(),
            serde_json::json!("unknown")
        );

        assert_eq!(
            serde_json::to_value(HiddenReason::Deprecated {
                superseded_by: Some("/new.md".to_owned()),
            })
            .unwrap(),
            serde_json::json!({
                "kind": "deprecated",
                "superseded_by": "/new.md"
            })
        );
        assert_eq!(
            serde_json::to_value(HiddenReason::MalformedFrontmatter).unwrap(),
            serde_json::json!({ "kind": "malformed_frontmatter" })
        );
        assert_eq!(
            serde_json::to_value(HiddenReason::Stale {
                stale_after: "2026-01-01T00:00:00Z".to_owned(),
            })
            .unwrap(),
            serde_json::json!({
                "kind": "stale",
                "stale_after": "2026-01-01T00:00:00Z"
            })
        );

        assert_eq!(
            serde_json::to_value(FieldDefinitionStatus::Defined).unwrap(),
            serde_json::json!("defined")
        );
        assert_eq!(
            serde_json::to_value(FieldDefinitionStatus::OkfStandard).unwrap(),
            serde_json::json!("okf_standard")
        );
        assert_eq!(
            serde_json::to_value(FieldDefinitionStatus::Undefined).unwrap(),
            serde_json::json!("undefined")
        );
    }

    fn inspect_fixture_configs() -> (ResolvedConfig, ResolvedConfig) {
        let root_cfg = default_config();
        // Subdirectory config defines `tags` (normally OkfStandard) and `owner` (normally Undefined)
        let sub_cfg = resolve_config(&[
            ConfigLayer {
                source: VaultRelPath::parse("shosai.toml").unwrap(),
                config: RawConfig::parse_str("[vault]\nroot = true\n", "shosai.toml").unwrap(),
            },
            ConfigLayer {
                source: VaultRelPath::parse("projects/shosai.toml").unwrap(),
                config: RawConfig::parse_str(
                    r#"
[frontmatter.fields.tags]
type = "array"
item_type = "string"

[frontmatter.fields.owner]
type = "string"
"#,
                    "projects/shosai.toml",
                )
                .unwrap(),
            },
        ])
        .unwrap();
        (root_cfg, sub_cfg)
    }

    #[test]
    fn field_inspector_sorts_deterministically_and_merges_definition_precedence() {
        let (root_cfg, sub_cfg) = inspect_fixture_configs();

        let note_z = parse_note(
            "---\n# comment\ntype: Note\ndescription: \"\"\ntags:\n  - rust\nowner: alice\ncustom: 42\nsources: []\n---\nBody\n",
        );
        let note_a = parse_note(
            "---\ntype: 123\ndescription: null\ntags: single-string\nowner: \"\"\ncustom: true\ngenerated:\n  by: tool\n---\nBody\n",
        );
        let missing_fm = parse_note("# No frontmatter\n");
        let broken_fm = parse_note("---\ntype: [broken\n---\n");

        let mut inspector = FieldInspector::new();
        // Deliberately observe in reverse path order to test occurrence path sorting
        inspector.observe_note(
            &VaultRelPath::parse("z_root.md").unwrap(),
            &note_z,
            &root_cfg,
        );
        inspector.observe_note(
            &VaultRelPath::parse("projects/a_sub.md").unwrap(),
            &note_a,
            &sub_cfg,
        );
        inspector.observe_note(
            &VaultRelPath::parse("missing.md").unwrap(),
            &missing_fm,
            &root_cfg,
        );
        inspector.observe_note(
            &VaultRelPath::parse("broken.md").unwrap(),
            &broken_fm,
            &root_cfg,
        );

        let stats = inspector.finish();

        // Check deterministic sort order: count=2 keys sorted alphabetically, then count=1 keys sorted alphabetically
        let summary: Vec<(&str, usize, FieldDefinitionStatus)> = stats
            .iter()
            .map(|s| (s.name.as_str(), s.total_count, s.definition_status))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("custom", 2, FieldDefinitionStatus::Undefined),
                ("description", 2, FieldDefinitionStatus::Defined),
                ("owner", 2, FieldDefinitionStatus::Defined),
                ("tags", 2, FieldDefinitionStatus::Defined),
                ("type", 2, FieldDefinitionStatus::Defined),
                ("generated", 1, FieldDefinitionStatus::OkfStandard),
                ("sources", 1, FieldDefinitionStatus::OkfStandard),
            ]
        );
    }

    #[test]
    fn field_inspector_tracks_mixed_types_nulls_empty_strings_and_exact_lines() {
        let (root_cfg, sub_cfg) = inspect_fixture_configs();

        let note_z = parse_note(
            "---\n# comment\ntype: Note\ndescription: \"\"\ntags:\n  - rust\nowner: alice\ncustom: 42\nsources: []\n---\nBody\n",
        );
        let note_a = parse_note(
            "---\ntype: 123\ndescription: null\ntags: single-string\nowner: \"\"\ncustom: true\ngenerated:\n  by: tool\n---\nBody\n",
        );

        let mut inspector = FieldInspector::new();
        inspector.observe_note(
            &VaultRelPath::parse("z_root.md").unwrap(),
            &note_z,
            &root_cfg,
        );
        inspector.observe_note(
            &VaultRelPath::parse("projects/a_sub.md").unwrap(),
            &note_a,
            &sub_cfg,
        );

        let stats = inspector.finish();
        let by_name: BTreeMap<&str, &FieldStats> =
            stats.iter().map(|s| (s.name.as_str(), s)).collect();

        // `type`: mixed string + integer, 0 empty/null, sorted occurrences with exact lines
        let type_stats = by_name["type"];
        assert_eq!(type_stats.empty_or_null_count, 0);
        assert_eq!(type_stats.type_counts["string"], 1);
        assert_eq!(type_stats.type_counts["integer"], 1);
        assert_eq!(
            type_stats.occurrences,
            vec![
                FieldOccurrence {
                    path: VaultRelPath::parse("projects/a_sub.md").unwrap(),
                    line: 2,
                    yaml_type: "integer".to_owned(),
                    is_empty_or_null: false,
                },
                FieldOccurrence {
                    path: VaultRelPath::parse("z_root.md").unwrap(),
                    line: 3, // line 1 is `---`, line 2 is `# comment`, line 3 is `type: Note`
                    yaml_type: "string".to_owned(),
                    is_empty_or_null: false,
                },
            ]
        );

        // `description`: 1 empty string + 1 null => empty_or_null_count = 2
        let desc_stats = by_name["description"];
        assert_eq!(desc_stats.empty_or_null_count, 2);
        assert_eq!(desc_stats.type_counts["string"], 1);
        assert_eq!(desc_stats.type_counts["null"], 1);
        assert!(desc_stats.occurrences.iter().all(|o| o.is_empty_or_null));
        assert_eq!(desc_stats.occurrences[0].line, 3); // projects/a_sub.md
        assert_eq!(desc_stats.occurrences[1].line, 4); // z_root.md

        // `owner`: empty string in sub, non-empty in root
        let owner_stats = by_name["owner"];
        assert_eq!(owner_stats.empty_or_null_count, 1);
        assert_eq!(owner_stats.occurrences[0].line, 5); // projects/a_sub.md (`owner: ""`)
        assert!(owner_stats.occurrences[0].is_empty_or_null);
        assert_eq!(owner_stats.occurrences[1].line, 7); // z_root.md (`owner: alice`)
        assert!(!owner_stats.occurrences[1].is_empty_or_null);

        // `tags`: mixed array + string; `custom`: mixed integer + boolean
        assert_eq!(by_name["tags"].type_counts["array"], 1);
        assert_eq!(by_name["tags"].type_counts["string"], 1);
        assert_eq!(by_name["custom"].type_counts["integer"], 1);
        assert_eq!(by_name["custom"].type_counts["boolean"], 1);

        // `sources`: empty array `[]` is NOT counted as empty_or_null
        let sources_stats = by_name["sources"];
        assert_eq!(sources_stats.type_counts["array"], 1);
        assert_eq!(sources_stats.empty_or_null_count, 0);
        assert!(!sources_stats.occurrences[0].is_empty_or_null);

        // `generated`: object type, OkfStandard, line 7
        let gen_stats = by_name["generated"];
        assert_eq!(gen_stats.type_counts["object"], 1);
        assert_eq!(gen_stats.empty_or_null_count, 0);
        assert_eq!(gen_stats.occurrences[0].line, 7);
    }
}
