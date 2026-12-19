//! Handlers for `new`, `lint`, `fmt`, `renew`, and `inspect fields` (Phase 2).

#![allow(dead_code)]

use camino::Utf8PathBuf;

use crate::common::{AppContext, CliError, CommandOutput};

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

/// Executes `shosai new`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_new(_ctx: &AppContext, _args: &NewArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai new` is not yet wired"))
}

/// Executes `shosai lint`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_lint(_ctx: &AppContext, _args: &LintArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai lint` is not yet wired"))
}

/// Executes `shosai fmt`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_fmt(_ctx: &AppContext, _args: &FmtArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai fmt` is not yet wired"))
}

/// Executes `shosai renew`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_renew(_ctx: &AppContext, _args: &RenewArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai renew` is not yet wired"))
}

/// Executes `shosai inspect fields`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_inspect_fields(
    _ctx: &AppContext,
    _args: &InspectFieldsArgs,
) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai inspect fields` is not yet wired"))
}
