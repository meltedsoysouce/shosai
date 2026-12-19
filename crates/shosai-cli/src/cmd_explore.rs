//! Handlers for `list`, `read`, and `search` (Phase 3–4).

#![allow(dead_code)]

use camino::Utf8PathBuf;
use shosai_core::visibility::VisibilityOptions;

use crate::common::{AppContext, CliError, CommandOutput};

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

/// Executes `shosai list`.
///
/// # Errors
/// Returns [`CliError`] on config, path, or I/O failure.
pub(crate) fn run_list(_ctx: &AppContext, _args: &ListArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai list` is not yet wired"))
}

/// Executes `shosai read`.
///
/// # Errors
/// Returns [`CliError`] (exit `3` when blocked by visibility, `2` on missing section/path/config).
pub(crate) fn run_read(_ctx: &AppContext, _args: &ReadArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai read` is not yet wired"))
}

/// Executes `shosai search`.
///
/// # Errors
/// Returns [`CliError`] on invalid pattern, config, path, or I/O failure.
pub(crate) fn run_search(_ctx: &AppContext, _args: &SearchArgs) -> Result<CommandOutput, CliError> {
    Err(CliError::usage("`shosai search` is not yet wired"))
}
