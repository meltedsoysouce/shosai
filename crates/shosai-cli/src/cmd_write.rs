//! Handlers for `new`, `lint`, `fmt`, `renew`, and `inspect fields` (Phase 2).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use shosai_core::fix::{NewNoteRequest, build_new_note, fix_note, fmt_note, renew_note};
use shosai_core::frontmatter::parse_note;
use shosai_core::lint::{Diagnostic, ReservedKind, Severity, lint_note, lint_reserved_file};
use shosai_core::path::VaultRelPath;
use shosai_core::time::DurationSpec;
use shosai_core::visibility::{FieldDefinitionStatus, FieldInspector, FieldOccurrence, FieldStats};
use shosai_store::atomic::{write_file_atomic_if_unchanged, write_new_file_atomic};
use shosai_store::error::StoreError;
use shosai_store::scan::{FileRole, ScannedFile, scan_notes, scan_vault};
use shosai_store::vault::load_config_for_dir;

use crate::common::{
    AppContext, CliError, CommandOutput, ConfigCache, EXIT_CHECK_FAILED, EXIT_CONFIG_OR_IO,
    EXIT_OK, absolutize, discover_vault, read_utf8_file, resolve_cli_target, resolve_note_rel_path,
    resolve_optional_dir_scope, serialize_json,
};

/// Arguments for `shosai new`.
#[derive(Debug, Clone)]
pub(crate) struct NewArgs {
    /// Vault-relative path (`.md` optional).
    pub(crate) path: Utf8PathBuf,
    /// Optional explicit `--title`.
    pub(crate) title: Option<String>,
    /// Optional explicit `--type`.
    pub(crate) note_type: Option<String>,
    /// Repeated `--field KEY=VALUE` pairs.
    pub(crate) fields: Vec<String>,
    /// Optional `--body-file <path>`.
    pub(crate) body_file: Option<Utf8PathBuf>,
}

/// Arguments for `shosai lint`.
#[derive(Debug, Clone)]
pub(crate) struct LintArgs {
    /// Optional target files or directories (defaults to entire vault).
    pub(crate) paths: Vec<Utf8PathBuf>,
    /// Apply deterministic safe fixes (`--fix`).
    pub(crate) fix: bool,
    /// Trigger exit code `1` on `SHS201` stale diagnostics (`--fail-on-stale`).
    pub(crate) fail_on_stale: bool,
}

/// Arguments for `shosai fmt`.
#[derive(Debug, Clone)]
pub(crate) struct FmtArgs {
    /// Optional target files or directories (defaults to entire vault).
    pub(crate) paths: Vec<Utf8PathBuf>,
    /// Do not write files; exit `1` if any file would change (`--check`).
    pub(crate) check: bool,
}

/// Arguments for `shosai renew`.
#[derive(Debug, Clone)]
pub(crate) struct RenewArgs {
    /// One or more note files or directories to renew.
    pub(crate) paths: Vec<Utf8PathBuf>,
    /// Optional `--ttl <duration>` overriding configured `[freshness].ttl`.
    pub(crate) ttl: Option<String>,
}

/// Arguments for `shosai inspect fields`.
#[derive(Debug, Clone)]
pub(crate) struct InspectFieldsArgs {
    /// Optional target directory (defaults to entire vault).
    pub(crate) dir: Option<Utf8PathBuf>,
    /// Include per-occurrence file paths and line numbers (`--verbose`).
    pub(crate) verbose: bool,
}

#[derive(Debug, Serialize)]
struct NewJsonOutput<'a> {
    ok: bool,
    path: &'a VaultRelPath,
    diagnostics: &'a [Diagnostic],
}

#[derive(Debug, Serialize)]
struct LintSummary {
    files_checked: usize,
    files_fixed: usize,
    errors: usize,
    warnings: usize,
    stale: usize,
}

#[derive(Debug, Serialize)]
struct LintJsonOutput {
    ok: bool,
    summary: LintSummary,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Serialize)]
struct FmtJsonOutput {
    ok: bool,
    checked: usize,
    changed: Vec<VaultRelPath>,
}

#[derive(Debug, Serialize)]
struct RenewedNoteOutput {
    path: VaultRelPath,
    stale_after: String,
    changed: bool,
}

#[derive(Debug, Serialize)]
struct RenewJsonOutput {
    ok: bool,
    renewed: Vec<RenewedNoteOutput>,
}

#[derive(Debug, Serialize)]
struct InspectFieldJson<'a> {
    name: &'a str,
    definition_status: FieldDefinitionStatus,
    total_count: usize,
    type_counts: &'a BTreeMap<String, usize>,
    empty_or_null_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    occurrences: Option<&'a [FieldOccurrence]>,
}

#[derive(Debug, Serialize)]
struct InspectFieldsJsonOutput<'a> {
    notes_scanned: usize,
    fields: Vec<InspectFieldJson<'a>>,
}

/// Executes `shosai new`.
///
/// # Errors
/// Returns [`CliError`] on config, path, argument, duplicate file, or I/O failure.
pub(crate) fn run_new(ctx: &AppContext, args: &NewArgs) -> Result<CommandOutput, CliError> {
    let vault_root = discover_vault(ctx, Some(&args.path))?;
    let note_rel = resolve_note_rel_path(ctx, &vault_root, &args.path)?;
    let target_abs = vault_root.join(note_rel.as_str());

    if target_abs.exists() {
        return Err(CliError::from_store(&StoreError::AlreadyExists {
            path: target_abs,
        }));
    }

    if is_reserved_note_path(&note_rel) {
        return Err(CliError::usage(format!(
            "cannot create OKF reserved file via `shosai new`: {note_rel}"
        )));
    }

    let parsed_fields = parse_field_args(&args.fields)?;

    let body = match &args.body_file {
        Some(body_path) => {
            let abs_body = absolutize(&ctx.cwd, body_path);
            let (_bytes, text) = read_utf8_file(&abs_body)?;
            text
        }
        None => String::new(),
    };

    let config_dir = note_rel.parent().unwrap_or_else(VaultRelPath::root);
    let config =
        load_config_for_dir(&vault_root, &config_dir).map_err(|err| CliError::from_store(&err))?;

    let req = NewNoteRequest {
        path: &note_rel,
        title: args.title.as_deref(),
        note_type: args.note_type.as_deref(),
        fields: &parsed_fields,
        body: &body,
    };
    let outcome = build_new_note(&req, &config, ctx.now);

    if !outcome.ok {
        let out = if ctx.json {
            serialize_json(&NewJsonOutput {
                ok: false,
                path: &note_rel,
                diagnostics: &outcome.diagnostics,
            })?
        } else {
            format_new_human(false, &note_rel, &outcome.diagnostics)
        };
        return Ok(CommandOutput::with_streams(
            EXIT_CHECK_FAILED,
            out,
            String::new(),
        ));
    }

    let Some(rendered) = outcome.rendered.as_deref() else {
        return Err(CliError::usage(
            "internal error: `build_new_note` returned ok without rendered content",
        ));
    };

    write_new_file_atomic(&target_abs, rendered.as_bytes())
        .map_err(|err| CliError::from_store(&err))?;

    let out = if ctx.json {
        serialize_json(&NewJsonOutput {
            ok: true,
            path: &note_rel,
            diagnostics: &outcome.diagnostics,
        })?
    } else {
        format_new_human(true, &note_rel, &outcome.diagnostics)
    };
    Ok(CommandOutput::ok(out))
}

/// Executes `shosai lint`.
///
/// # Errors
/// Returns [`CliError`] on config, path, TOCTOU conflict, or I/O failure.
pub(crate) fn run_lint(ctx: &AppContext, args: &LintArgs) -> Result<CommandOutput, CliError> {
    let vault_root = discover_vault(ctx, args.paths.first().map(Utf8PathBuf::as_path))?;
    let files = collect_scanned_files(ctx, &vault_root, &args.paths, false)?;

    let mut config_cache = ConfigCache::new();
    let mut diagnostics = Vec::new();
    let mut files_fixed = 0usize;

    for file in &files {
        let cfg = config_cache.get_or_load(&vault_root, &file.config_dir)?;
        let (orig_bytes, raw_text) = read_utf8_file(&file.abs_path)?;

        let file_diags = match file.role {
            FileRole::RootIndex => {
                lint_reserved_file(&file.rel_path, ReservedKind::RootIndex, &raw_text, cfg)
            }
            FileRole::SubIndex => {
                lint_reserved_file(&file.rel_path, ReservedKind::SubIndex, &raw_text, cfg)
            }
            FileRole::RootLog => {
                lint_reserved_file(&file.rel_path, ReservedKind::RootLog, &raw_text, cfg)
            }
            FileRole::Note => {
                if args.fix {
                    let outcome = fix_note(&file.rel_path, &raw_text, cfg, ctx.now);
                    if outcome.changed
                        && let Some(updated) = outcome.updated_content.as_deref()
                    {
                        write_file_atomic_if_unchanged(
                            &file.abs_path,
                            &orig_bytes,
                            updated.as_bytes(),
                        )
                        .map_err(|err| CliError::from_store(&err))?;
                        files_fixed += 1;
                    }
                    outcome.diagnostics
                } else {
                    let parsed = parse_note(&raw_text);
                    lint_note(&file.rel_path, &parsed, cfg, ctx.now)
                }
            }
        };

        diagnostics.extend(file_diags);
    }

    let errors = diagnostics
        .iter()
        .filter(|d| !d.fixed && d.severity == Severity::Error)
        .count();
    let warnings = diagnostics
        .iter()
        .filter(|d| !d.fixed && d.severity == Severity::Warn)
        .count();
    let stale = diagnostics
        .iter()
        .filter(|d| !d.fixed && d.code == "SHS201")
        .count();

    let failed = errors > 0 || (args.fail_on_stale && stale > 0);
    let exit_code = if failed { EXIT_CHECK_FAILED } else { EXIT_OK };

    let summary = LintSummary {
        files_checked: files.len(),
        files_fixed,
        errors,
        warnings,
        stale,
    };

    let out = if ctx.json {
        serialize_json(&LintJsonOutput {
            ok: exit_code == EXIT_OK,
            summary,
            diagnostics,
        })?
    } else {
        format_lint_human(&summary, &diagnostics)
    };

    Ok(CommandOutput::with_streams(exit_code, out, String::new()))
}

/// Executes `shosai fmt`.
///
/// # Errors
/// Returns [`CliError`] on config, path, TOCTOU conflict, or I/O failure.
pub(crate) fn run_fmt(ctx: &AppContext, args: &FmtArgs) -> Result<CommandOutput, CliError> {
    let vault_root = discover_vault(ctx, args.paths.first().map(Utf8PathBuf::as_path))?;
    let files = collect_scanned_files(ctx, &vault_root, &args.paths, true)?;

    let mut config_cache = ConfigCache::new();
    let mut changed_paths = Vec::new();

    for file in &files {
        let cfg = config_cache.get_or_load(&vault_root, &file.config_dir)?;
        let (orig_bytes, raw_text) = read_utf8_file(&file.abs_path)?;
        let outcome = fmt_note(&raw_text, cfg);

        if outcome.changed {
            changed_paths.push(file.rel_path.clone());
            if !args.check
                && let Some(updated) = outcome.updated_content.as_deref()
            {
                write_file_atomic_if_unchanged(&file.abs_path, &orig_bytes, updated.as_bytes())
                    .map_err(|err| CliError::from_store(&err))?;
            }
        }
    }

    let ok = !args.check || changed_paths.is_empty();
    let exit_code = if ok { EXIT_OK } else { EXIT_CHECK_FAILED };

    let out = if ctx.json {
        serialize_json(&FmtJsonOutput {
            ok,
            checked: files.len(),
            changed: changed_paths,
        })?
    } else {
        format_fmt_human(args.check, files.len(), &changed_paths)
    };

    Ok(CommandOutput::with_streams(exit_code, out, String::new()))
}

/// Executes `shosai renew`.
///
/// # Errors
/// Returns [`CliError`] on invalid TTL, missing/empty target, malformed YAML, TOCTOU conflict, or I/O failure.
pub(crate) fn run_renew(ctx: &AppContext, args: &RenewArgs) -> Result<CommandOutput, CliError> {
    let ttl_override = match args.ttl.as_deref() {
        Some(raw) => Some(
            DurationSpec::parse(raw)
                .map_err(|err| CliError::usage(format!("invalid --ttl value: {err}")))?,
        ),
        None => None,
    };

    let vault_root = discover_vault(ctx, args.paths.first().map(Utf8PathBuf::as_path))?;
    let files = collect_renew_notes(ctx, &vault_root, &args.paths)?;

    let mut config_cache = ConfigCache::new();
    let mut pending = Vec::with_capacity(files.len());

    for file in files {
        let cfg = config_cache.get_or_load(&vault_root, &file.config_dir)?;
        let (orig_bytes, raw_text) = read_utf8_file(&file.abs_path)?;
        let outcome = renew_note(&raw_text, cfg, ctx.now, ttl_override.as_ref());

        if let Some(err_msg) = outcome.error {
            return Err(CliError::with_code(
                EXIT_CONFIG_OR_IO,
                "renew_failed",
                format!("failed to renew {}: {err_msg}", file.rel_path),
            ));
        }

        pending.push((file, orig_bytes, outcome));
    }

    let mut renewed = Vec::with_capacity(pending.len());
    for (file, orig_bytes, outcome) in pending {
        if outcome.changed
            && let Some(updated) = outcome.updated_content.as_deref()
        {
            write_file_atomic_if_unchanged(&file.abs_path, &orig_bytes, updated.as_bytes())
                .map_err(|err| CliError::from_store(&err))?;
        }

        let stale_after = outcome.new_stale_after.unwrap_or_default();
        renewed.push(RenewedNoteOutput {
            path: file.rel_path,
            stale_after,
            changed: outcome.changed,
        });
    }

    let out = if ctx.json {
        serialize_json(&RenewJsonOutput { ok: true, renewed })?
    } else {
        format_renew_human(&renewed)
    };

    Ok(CommandOutput::ok(out))
}

/// Executes `shosai inspect fields`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_inspect_fields(
    ctx: &AppContext,
    args: &InspectFieldsArgs,
) -> Result<CommandOutput, CliError> {
    let vault_root = discover_vault(ctx, args.dir.as_deref())?;
    let scope = resolve_optional_dir_scope(ctx, &vault_root, args.dir.as_deref())?;
    let notes =
        scan_notes(&vault_root, scope.as_ref()).map_err(|err| CliError::from_store(&err))?;

    let mut inspector = FieldInspector::new();
    let mut config_cache = ConfigCache::new();

    for file in &notes {
        let cfg = config_cache.get_or_load(&vault_root, &file.config_dir)?;
        let (_bytes, raw_text) = read_utf8_file(&file.abs_path)?;
        let parsed = parse_note(&raw_text);
        inspector.observe_note(&file.rel_path, &parsed, cfg);
    }

    let stats = inspector.finish();

    let out = if ctx.json {
        let fields: Vec<InspectFieldJson<'_>> = stats
            .iter()
            .map(|stat| InspectFieldJson {
                name: &stat.name,
                definition_status: stat.definition_status,
                total_count: stat.total_count,
                type_counts: &stat.type_counts,
                empty_or_null_count: stat.empty_or_null_count,
                occurrences: args.verbose.then_some(stat.occurrences.as_slice()),
            })
            .collect();
        serialize_json(&InspectFieldsJsonOutput {
            notes_scanned: notes.len(),
            fields,
        })?
    } else {
        format_inspect_fields_human(notes.len(), &stats, args.verbose)
    };

    Ok(CommandOutput::ok(out))
}

fn is_reserved_note_path(rel: &VaultRelPath) -> bool {
    matches!(rel.as_str(), "index.md" | "log.md") || rel.file_name() == Some("index.md")
}

fn parse_field_args(raw_fields: &[String]) -> Result<Vec<(String, String)>, CliError> {
    let mut parsed = Vec::with_capacity(raw_fields.len());
    for raw in raw_fields {
        let Some((key, value)) = raw.split_once('=') else {
            return Err(CliError::usage(format!(
                "invalid --field value {raw:?}: expected KEY=VALUE"
            )));
        };
        let key_trimmed = key.trim();
        if key_trimmed.is_empty() {
            return Err(CliError::usage(format!(
                "invalid --field value {raw:?}: key must not be empty"
            )));
        }
        parsed.push((key_trimmed.to_owned(), value.to_owned()));
    }
    Ok(parsed)
}

fn collect_scanned_files(
    ctx: &AppContext,
    vault_root: &Utf8Path,
    paths: &[Utf8PathBuf],
    notes_only: bool,
) -> Result<Vec<ScannedFile>, CliError> {
    if paths.is_empty() {
        return if notes_only {
            scan_notes(vault_root, None).map_err(|err| CliError::from_store(&err))
        } else {
            scan_vault(vault_root, None)
                .map(|scan| scan.files)
                .map_err(|err| CliError::from_store(&err))
        };
    }

    let mut by_path: BTreeMap<VaultRelPath, ScannedFile> = BTreeMap::new();
    for raw_path in paths {
        let (rel, _) = resolve_cli_target(ctx, vault_root, raw_path)?;
        let scope = (!rel.is_root()).then_some(&rel);
        let scanned = if notes_only {
            scan_notes(vault_root, scope).map_err(|err| CliError::from_store(&err))?
        } else {
            scan_vault(vault_root, scope)
                .map_err(|err| CliError::from_store(&err))?
                .files
        };
        for file in scanned {
            by_path.entry(file.rel_path.clone()).or_insert(file);
        }
    }

    Ok(by_path.into_values().collect())
}

fn collect_renew_notes(
    ctx: &AppContext,
    vault_root: &Utf8Path,
    paths: &[Utf8PathBuf],
) -> Result<Vec<ScannedFile>, CliError> {
    if paths.is_empty() {
        return Err(CliError::usage("at least one path is required for `renew`"));
    }

    let mut seen_scopes: BTreeSet<VaultRelPath> = BTreeSet::new();
    let mut by_path: BTreeMap<VaultRelPath, ScannedFile> = BTreeMap::new();

    for raw_path in paths {
        let target_rel = resolve_renew_single_target(ctx, vault_root, raw_path)?;
        if !seen_scopes.insert(target_rel.clone()) {
            continue;
        }
        let scope = (!target_rel.is_root()).then_some(&target_rel);
        let notes = scan_notes(vault_root, scope).map_err(|err| CliError::from_store(&err))?;
        if notes.is_empty() {
            return Err(CliError::usage(format!(
                "no regular notes found for renew path: {raw_path}"
            )));
        }
        for file in notes {
            by_path.entry(file.rel_path.clone()).or_insert(file);
        }
    }

    Ok(by_path.into_values().collect())
}

fn resolve_renew_single_target(
    ctx: &AppContext,
    vault_root: &Utf8Path,
    raw_path: &Utf8Path,
) -> Result<VaultRelPath, CliError> {
    let (rel, _) = resolve_cli_target(ctx, vault_root, raw_path)?;
    if rel.is_root() {
        return Ok(rel);
    }

    let abs = vault_root.join(rel.as_str());
    if fs::symlink_metadata(&abs).is_ok() {
        return Ok(rel);
    }

    if raw_path.extension() != Some("md") {
        let with_md = resolve_note_rel_path(ctx, vault_root, raw_path)?;
        let abs_md = vault_root.join(with_md.as_str());
        if fs::symlink_metadata(&abs_md).is_ok() {
            return Ok(with_md);
        }
    }

    Ok(rel)
}

fn format_diagnostic_line(out: &mut String, diag: &Diagnostic) {
    let _ = write!(out, "{}", diag.path);
    if let Some(line) = diag.line {
        let _ = write!(out, ":{line}");
    }
    let _ = write!(out, ": {} [{}]", diag.severity, diag.code);
    if let Some(field) = &diag.field {
        let _ = write!(out, " ({field})");
    }
    let _ = write!(out, " {}", diag.message);
    if diag.fixed {
        out.push_str(" [fixed]");
    }
    out.push('\n');
}

fn format_new_human(created: bool, path: &VaultRelPath, diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    if created {
        let _ = writeln!(out, "created: {path}");
    } else {
        let _ = writeln!(out, "refused: {path} (validation failed)");
    }
    for diag in diagnostics {
        format_diagnostic_line(&mut out, diag);
    }
    out
}

fn format_lint_human(summary: &LintSummary, diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    for diag in diagnostics {
        format_diagnostic_line(&mut out, diag);
    }
    let _ = writeln!(
        out,
        "Checked {} file(s) ({} fixed): {} error(s), {} warning(s), {} stale",
        summary.files_checked, summary.files_fixed, summary.errors, summary.warnings, summary.stale
    );
    out
}

fn format_fmt_human(check: bool, checked: usize, changed: &[VaultRelPath]) -> String {
    let mut out = String::new();
    for path in changed {
        let _ = writeln!(out, "{path}");
    }
    if check {
        if changed.is_empty() {
            let _ = writeln!(out, "All {checked} file(s) formatted.");
        } else {
            let _ = writeln!(
                out,
                "{} of {checked} file(s) need formatting.",
                changed.len()
            );
        }
    } else {
        let _ = writeln!(out, "Formatted {} of {checked} file(s).", changed.len());
    }
    out
}

fn format_renew_human(renewed: &[RenewedNoteOutput]) -> String {
    let mut out = String::new();
    for entry in renewed {
        let _ = writeln!(
            out,
            "renewed: {} -> stale_after={}",
            entry.path, entry.stale_after
        );
    }
    out
}

fn format_definition_status(status: FieldDefinitionStatus) -> &'static str {
    match status {
        FieldDefinitionStatus::Defined => "defined",
        FieldDefinitionStatus::OkfStandard => "okf_standard",
        FieldDefinitionStatus::Undefined => "undefined",
    }
}

fn format_inspect_fields_human(
    notes_scanned: usize,
    stats: &[FieldStats],
    verbose: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Scanned {notes_scanned} note(s), found {} field(s):",
        stats.len()
    );
    for stat in stats {
        let types = stat
            .type_counts
            .iter()
            .map(|(ty, count)| format!("{ty}={count}"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "  {} [{}] count={} empty_or_null={} types=[{}]",
            stat.name,
            format_definition_status(stat.definition_status),
            stat.total_count,
            stat.empty_or_null_count,
            types
        );
        if verbose {
            for occ in &stat.occurrences {
                let empty_tag = if occ.is_empty_or_null {
                    ", empty/null"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "    {}:{} ({}{empty_tag})",
                    occ.path, occ.line, occ.yaml_type
                );
            }
        }
    }
    out
}
