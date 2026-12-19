//! Handlers for `list`, `read`, and `search` (Phase 3–4).

use std::fmt::Write as _;

use camino::Utf8PathBuf;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use shosai_core::frontmatter::{FrontmatterDoc, FrontmatterState, YamlValue, parse_note};
use shosai_core::markdown::extract_section;
use shosai_core::path::VaultRelPath;
use shosai_core::visibility::{
    FreshnessState, HiddenReason, VisibilityDecision, VisibilityOptions, evaluate_visibility,
    format_warning_banner,
};
use shosai_store::scan::scan_notes;
use shosai_store::search::{MatchLine, SearchMatcher, SearchQuery};
use shosai_store::vault::load_config_for_dir;

use crate::common::{
    AppContext, CliError, CommandOutput, ConfigCache, EXIT_CHECK_FAILED, EXIT_CONFIG_OR_IO,
    EXIT_OK, discover_vault, read_utf8_file, resolve_note_rel_path, resolve_optional_dir_scope,
    serialize_json,
};

/// Maximum number of skipped note paths rendered inline per skipped category in human output.
const MAX_HUMAN_SKIPPED_PREVIEW: usize = 10;

/// Arguments for `shosai list`.
#[derive(Debug, Clone)]
pub(crate) struct ListArgs {
    /// Optional target directory (defaults to entire vault).
    pub(crate) dir: Option<Utf8PathBuf>,
    /// Visibility override flags (`--include-stale`, `--include-deprecated`, `--all`).
    pub(crate) visibility: VisibilityOptions,
}

/// Arguments for `shosai read`.
#[derive(Debug, Clone)]
pub(crate) struct ReadArgs {
    /// Vault-relative note path (`.md` optional).
    pub(crate) path: Utf8PathBuf,
    /// Optional ATX heading text to extract (`--section`).
    pub(crate) section: Option<String>,
    /// Visibility override flags (`--include-stale`, `--include-deprecated`, `--all`).
    pub(crate) visibility: VisibilityOptions,
}

/// Arguments for `shosai search`.
#[derive(Debug, Clone)]
pub(crate) struct SearchArgs {
    /// Regex or literal search pattern.
    pub(crate) pattern: String,
    /// Optional target directory (defaults to entire vault).
    pub(crate) dir: Option<Utf8PathBuf>,
    /// Case-insensitive matching (`-i`).
    pub(crate) ignore_case: bool,
    /// Fixed literal string matching (`-F`).
    pub(crate) fixed_strings: bool,
    /// Context lines before and after each match (`-C`).
    pub(crate) context: usize,
    /// Visibility override flags (`--include-stale`, `--include-deprecated`, `--all`).
    pub(crate) visibility: VisibilityOptions,
}

/// Wrapper serializing a parsed [`FrontmatterDoc`] as a full key-value JSON object,
/// or `{}` when frontmatter is missing/invalid (e.g. under `--all`).
#[derive(Debug)]
struct FrontmatterJson(Option<FrontmatterDoc>);

impl Serialize for FrontmatterJson {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match &self.0 {
            Some(doc) => doc.to_value_map().serialize(serializer),
            None => serializer.serialize_map(Some(0))?.end(),
        }
    }
}

#[derive(Debug, Serialize)]
struct ListEntry {
    path: VaultRelPath,
    title: Option<String>,
    description: Option<String>,
    #[serde(rename = "type")]
    note_type: Option<String>,
    status: Option<String>,
    stale_after: Option<String>,
    freshness: FreshnessState,
    warnings: Vec<String>,
    frontmatter: FrontmatterJson,
}

#[derive(Debug, Serialize)]
struct ReadJson<'a> {
    path: &'a VaultRelPath,
    freshness: FreshnessState,
    warnings: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    section: Option<&'a str>,
    frontmatter: FrontmatterJson,
    content: &'a str,
}

#[derive(Debug, Serialize)]
struct SearchQueryJson<'a> {
    pattern: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<&'a str>,
    ignore_case: bool,
    fixed_strings: bool,
    context: usize,
}

#[derive(Debug, Serialize)]
struct SearchHit {
    path: VaultRelPath,
    #[serde(rename = "type")]
    note_type: Option<String>,
    status: Option<String>,
    stale_after: Option<String>,
    freshness: FreshnessState,
    warnings: Vec<String>,
    matches: Vec<MatchLine>,
}

#[derive(Debug, Serialize)]
struct SkippedNote {
    path: VaultRelPath,
    reason: &'static str,
    reasons: Vec<HiddenReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<String>,
    unlock_flag: &'static str,
}

#[derive(Debug, Serialize)]
struct SearchRedirect {
    from: VaultRelPath,
    to: String,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
struct SearchJson<'a> {
    query: SearchQueryJson<'a>,
    hits: &'a [SearchHit],
    skipped: &'a [SkippedNote],
    redirects: &'a [SearchRedirect],
}

/// Executes `shosai list`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_list(ctx: &AppContext, args: &ListArgs) -> Result<CommandOutput, CliError> {
    let vault_root = discover_vault(ctx, args.dir.as_deref())?;
    let scope = resolve_optional_dir_scope(ctx, &vault_root, args.dir.as_deref())?;
    let scanned =
        scan_notes(&vault_root, scope.as_ref()).map_err(|err| CliError::from_store(&err))?;

    let mut config_cache = ConfigCache::new();
    let mut entries = Vec::new();

    for file in scanned {
        let cfg = config_cache.get_or_load(&vault_root, &file.config_dir)?;
        let (_bytes, text) = read_utf8_file(&file.abs_path)?;
        let parsed = parse_note(&text);
        let decision = evaluate_visibility(&parsed, cfg, ctx.now, args.visibility);

        let VisibilityDecision::Visible {
            freshness,
            warnings,
        } = decision
        else {
            continue;
        };

        let doc = frontmatter_doc(parsed.frontmatter);
        entries.push(ListEntry {
            path: file.rel_path,
            title: doc.as_ref().and_then(|d| extract_string_field(d, "title")),
            description: doc
                .as_ref()
                .and_then(|d| extract_string_field(d, "description")),
            note_type: doc.as_ref().and_then(|d| extract_string_field(d, "type")),
            status: doc.as_ref().and_then(|d| extract_string_field(d, "status")),
            stale_after: doc
                .as_ref()
                .and_then(|d| extract_string_field(d, "stale_after")),
            freshness,
            warnings,
            frontmatter: FrontmatterJson(doc),
        });
    }

    let out = if ctx.json {
        serialize_json(&entries)?
    } else {
        format_list_human(&entries)
    };
    Ok(CommandOutput::ok(out))
}

/// Executes `shosai read`.
///
/// # Errors
/// Returns [`CliError`] (exit `3` when blocked by visibility, `2` on missing section/path/config).
pub(crate) fn run_read(ctx: &AppContext, args: &ReadArgs) -> Result<CommandOutput, CliError> {
    let vault_root = discover_vault(ctx, Some(args.path.as_path()))?;
    let note_rel = resolve_note_rel_path(ctx, &vault_root, &args.path)?;
    let abs_path = vault_root.join(note_rel.as_str());
    let (_bytes, text) = read_utf8_file(&abs_path)?;

    let config_dir = note_rel.parent().unwrap_or_else(VaultRelPath::root);
    let cfg =
        load_config_for_dir(&vault_root, &config_dir).map_err(|err| CliError::from_store(&err))?;

    let parsed = parse_note(&text);
    let decision = evaluate_visibility(&parsed, &cfg, ctx.now, args.visibility);

    match decision {
        VisibilityDecision::Hidden {
            reasons,
            superseded_by,
            ..
        } => Err(CliError::visibility_blocked(
            format_hidden_summary(&note_rel, &reasons),
            superseded_by,
        )),
        VisibilityDecision::Visible {
            freshness,
            warnings,
        } => {
            let content = match &args.section {
                Some(heading) => extract_section(&parsed.body, heading).ok_or_else(|| {
                    CliError::with_code(
                        EXIT_CONFIG_OR_IO,
                        "section_not_found",
                        format!("section '{heading}' not found in '{note_rel}'"),
                    )
                })?,
                None => parsed.body,
            };

            let out = if ctx.json {
                let payload = ReadJson {
                    path: &note_rel,
                    freshness,
                    warnings: &warnings,
                    section: args.section.as_deref(),
                    frontmatter: FrontmatterJson(frontmatter_doc(parsed.frontmatter)),
                    content: &content,
                };
                serialize_json(&payload)?
            } else {
                let mut rendered = String::new();
                if let Some(banner) = format_warning_banner(&warnings) {
                    rendered.push_str(&banner);
                }
                rendered.push_str(&content);
                rendered
            };

            Ok(CommandOutput::ok(out))
        }
    }
}

/// Executes `shosai search`.
///
/// # Errors
/// Returns [`CliError`] on invalid pattern, config, path, or I/O failure.
pub(crate) fn run_search(ctx: &AppContext, args: &SearchArgs) -> Result<CommandOutput, CliError> {
    let query = SearchQuery {
        pattern: args.pattern.clone(),
        ignore_case: args.ignore_case,
        fixed_strings: args.fixed_strings,
        context_lines: args.context,
    };
    let matcher = SearchMatcher::compile(&query).map_err(|err| CliError::from_store(&err))?;

    let vault_root = discover_vault(ctx, args.dir.as_deref())?;
    let scope = resolve_optional_dir_scope(ctx, &vault_root, args.dir.as_deref())?;
    let scanned =
        scan_notes(&vault_root, scope.as_ref()).map_err(|err| CliError::from_store(&err))?;

    let mut config_cache = ConfigCache::new();
    let mut hits = Vec::new();
    let mut skipped = Vec::new();
    let mut redirects = Vec::new();

    for file in scanned {
        let cfg = config_cache.get_or_load(&vault_root, &file.config_dir)?;
        let (_bytes, text) = read_utf8_file(&file.abs_path)?;
        let parsed = parse_note(&text);
        let decision = evaluate_visibility(&parsed, cfg, ctx.now, args.visibility);

        match decision {
            VisibilityDecision::Visible {
                freshness,
                warnings,
            } => {
                let hit_lines = matcher
                    .search_body(&parsed.body, parsed.body_start_line)
                    .map_err(|err| CliError::from_store(&err))?;
                if !hit_lines.is_empty() {
                    let doc = frontmatter_doc(parsed.frontmatter);
                    hits.push(SearchHit {
                        path: file.rel_path,
                        note_type: doc.as_ref().and_then(|d| extract_string_field(d, "type")),
                        status: doc.as_ref().and_then(|d| extract_string_field(d, "status")),
                        stale_after: doc
                            .as_ref()
                            .and_then(|d| extract_string_field(d, "stale_after")),
                        freshness,
                        warnings,
                        matches: hit_lines,
                    });
                }
            }
            VisibilityDecision::Hidden {
                reasons,
                superseded_by,
                ..
            } => {
                if parsed.body.is_empty() {
                    continue;
                }
                let has_hit = matcher
                    .has_match(&parsed.body)
                    .map_err(|err| CliError::from_store(&err))?;
                if has_hit {
                    let reason = primary_skip_reason(&reasons);
                    let unlock_flag = unlock_flag_for_reasons(&reasons);
                    if let Some(target) = &superseded_by {
                        redirects.push(SearchRedirect {
                            from: file.rel_path.clone(),
                            to: target.clone(),
                            reason: "deprecated",
                        });
                    }
                    skipped.push(SkippedNote {
                        path: file.rel_path,
                        reason,
                        reasons,
                        superseded_by,
                        unlock_flag,
                    });
                }
            }
        }
    }

    let out = if ctx.json {
        let payload = SearchJson {
            query: SearchQueryJson {
                pattern: &args.pattern,
                dir: scope.as_ref().map(VaultRelPath::as_str),
                ignore_case: args.ignore_case,
                fixed_strings: args.fixed_strings,
                context: args.context,
            },
            hits: &hits,
            skipped: &skipped,
            redirects: &redirects,
        };
        serialize_json(&payload)?
    } else {
        format_search_human(&hits, &skipped)
    };

    let exit_code = if hits.is_empty() {
        EXIT_CHECK_FAILED
    } else {
        EXIT_OK
    };
    Ok(CommandOutput::with_streams(exit_code, out, String::new()))
}

fn frontmatter_doc(state: FrontmatterState) -> Option<FrontmatterDoc> {
    match state {
        FrontmatterState::Valid(doc) => Some(doc),
        FrontmatterState::Missing | FrontmatterState::Invalid(_) => None,
    }
}

fn extract_string_field(doc: &FrontmatterDoc, key: &str) -> Option<String> {
    match doc.entries.get(key).map(|entry| &entry.value) {
        Some(YamlValue::String(s)) => Some(s.clone()),
        _ => None,
    }
}

fn display_optional(value: Option<&str>) -> &str {
    match value {
        Some(s) if !s.is_empty() => s,
        _ => "-",
    }
}

fn format_list_human(entries: &[ListEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            entry.path,
            display_optional(entry.note_type.as_deref()),
            display_optional(entry.status.as_deref()),
            display_optional(entry.stale_after.as_deref()),
            display_optional(entry.title.as_deref()),
        );
    }
    out
}

fn format_hidden_summary(path: &VaultRelPath, reasons: &[HiddenReason]) -> String {
    let parts: Vec<String> = reasons
        .iter()
        .map(|reason| match reason {
            HiddenReason::MalformedFrontmatter => {
                "malformed frontmatter (pass --all to read)".to_owned()
            }
            HiddenReason::MissingFrontmatter => {
                "missing frontmatter (pass --all to read)".to_owned()
            }
            HiddenReason::Deprecated { .. } => {
                "status is deprecated (pass --include-deprecated or --all to read)".to_owned()
            }
            HiddenReason::MissingStatus => "missing status (pass --all to read)".to_owned(),
            HiddenReason::InactiveStatus { status } => {
                format!("inactive status '{status}' (pass --all to read)")
            }
            HiddenReason::UnknownFreshness => {
                "unknown freshness (pass --include-stale or --all to read)".to_owned()
            }
            HiddenReason::Stale { stale_after } => {
                format!("stale since {stale_after} (pass --include-stale or --all to read)")
            }
        })
        .collect();

    if parts.is_empty() {
        format!("note '{path}' is hidden by visibility policy")
    } else {
        format!("note '{path}' is hidden: {}", parts.join("; "))
    }
}

fn primary_skip_reason(reasons: &[HiddenReason]) -> &'static str {
    match reasons.first() {
        Some(HiddenReason::MalformedFrontmatter) => "malformed_frontmatter",
        Some(HiddenReason::MissingFrontmatter) => "missing_frontmatter",
        Some(HiddenReason::Deprecated { .. }) => "deprecated",
        Some(HiddenReason::MissingStatus) => "missing_status",
        Some(HiddenReason::InactiveStatus { .. }) => "inactive_status",
        Some(HiddenReason::UnknownFreshness) => "unknown_freshness",
        Some(HiddenReason::Stale { .. }) => "stale",
        None => "hidden",
    }
}

fn unlock_flag_for_reasons(reasons: &[HiddenReason]) -> &'static str {
    let mut needs_deprecated = false;
    let mut needs_stale = false;

    for reason in reasons {
        match reason {
            HiddenReason::MalformedFrontmatter
            | HiddenReason::MissingFrontmatter
            | HiddenReason::MissingStatus
            | HiddenReason::InactiveStatus { .. } => return "--all",
            HiddenReason::Deprecated { .. } => needs_deprecated = true,
            HiddenReason::Stale { .. } | HiddenReason::UnknownFreshness => needs_stale = true,
        }
    }

    match (needs_deprecated, needs_stale) {
        (true, true) => "--include-deprecated --include-stale",
        (true, false) => "--include-deprecated",
        (false, true) => "--include-stale",
        (false, false) => "--all",
    }
}

fn format_search_human(hits: &[SearchHit], skipped: &[SkippedNote]) -> String {
    let mut out = String::new();

    for hit in hits {
        let mut attrs = Vec::new();
        if let Some(note_type) = hit.note_type.as_deref().filter(|s| !s.is_empty()) {
            attrs.push(format!("type={note_type}"));
        }
        if let Some(status) = hit.status.as_deref().filter(|s| !s.is_empty()) {
            attrs.push(format!("status={status}"));
        }
        if let Some(stale_after) = hit.stale_after.as_deref().filter(|s| !s.is_empty()) {
            attrs.push(format!("stale_after={stale_after}"));
        }

        if attrs.is_empty() {
            let _ = writeln!(out, "{}", hit.path);
        } else {
            let _ = writeln!(out, "{} [{}]", hit.path, attrs.join(" | "));
        }

        for line in &hit.matches {
            let sep = if line.is_context { '-' } else { ':' };
            let _ = writeln!(out, "  {}{sep} {}", line.line_number, line.text);
        }
    }

    if !skipped.is_empty() {
        if !hits.is_empty() {
            out.push_str("---\n");
        }
        format_skipped_summary(&mut out, skipped);
    }

    out
}

fn format_skipped_summary(out: &mut String, skipped: &[SkippedNote]) {
    let mut groups: Vec<(&'static str, &'static str, Vec<&SkippedNote>)> = Vec::new();

    for note in skipped {
        if let Some(group) = groups
            .iter_mut()
            .find(|(reason, flag, _)| *reason == note.reason && *flag == note.unlock_flag)
        {
            group.2.push(note);
        } else {
            groups.push((note.reason, note.unlock_flag, vec![note]));
        }
    }

    for (reason, unlock_flag, items) in groups {
        let count = items.len();
        let noun = if count == 1 { "note" } else { "notes" };
        let label = reason.replace('_', " ");

        let mut detail_parts: Vec<String> = items
            .iter()
            .take(MAX_HUMAN_SKIPPED_PREVIEW)
            .map(|item| match &item.superseded_by {
                Some(target) => format!("\"{}\" -> \"{target}\"", item.path),
                None => format!("\"{}\"", item.path),
            })
            .collect();

        if count > MAX_HUMAN_SKIPPED_PREVIEW {
            detail_parts.push(format!("+{} more", count - MAX_HUMAN_SKIPPED_PREVIEW));
        }

        let _ = writeln!(
            out,
            "skipped: {count} {label} {noun} matched ({}; pass {unlock_flag} to view)",
            detail_parts.join(", ")
        );
    }
}
