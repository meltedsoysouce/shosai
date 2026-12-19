//! Shared CLI helpers: exit codes, error envelopes, Vault/path resolution, and config caching.

#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use shosai_core::config::ResolvedConfig;
use shosai_core::path::VaultRelPath;
use shosai_core::time::Now;
use shosai_store::error::StoreError;
use shosai_store::vault::{discover_vault_root, load_config_for_dir, resolve_target_paths};

/// Exit code `0`: normal success.
pub(crate) const EXIT_OK: u8 = 0;
/// Exit code `1`: lint errors, `fmt --check` diff, or zero visible `search` matches.
pub(crate) const EXIT_CHECK_FAILED: u8 = 1;
/// Exit code `2`: config error, missing vault root, invalid CLI arg, or I/O / conflict error.
pub(crate) const EXIT_CONFIG_OR_IO: u8 = 2;
/// Exit code `3`: `read` blocked because the target note is non-current.
pub(crate) const EXIT_VISIBILITY_BLOCKED: u8 = 3;

/// Outcome of a CLI command ready to print at the entrypoint boundary.
#[derive(Debug, Clone)]
pub(crate) struct CommandOutput {
    /// Process exit code (`0`..=`3`).
    pub(crate) exit_code: u8,
    /// Content written to stdout.
    pub(crate) stdout: String,
    /// Content written to stderr.
    pub(crate) stderr: String,
}

impl CommandOutput {
    /// Successful command writing to stdout (`exit 0`).
    #[must_use]
    pub(crate) const fn ok(stdout: String) -> Self {
        Self {
            exit_code: EXIT_OK,
            stdout,
            stderr: String::new(),
        }
    }

    /// Command with explicit exit code, stdout, and stderr.
    #[must_use]
    pub(crate) const fn with_streams(exit_code: u8, stdout: String, stderr: String) -> Self {
        Self {
            exit_code,
            stdout,
            stderr,
        }
    }
}

/// Structured CLI error mapped to exit codes and optional JSON error payloads.
#[derive(Debug, Clone)]
pub(crate) struct CliError {
    /// Process exit code (typically `2`, or `3` for visibility-blocked `read`).
    pub(crate) exit_code: u8,
    /// Stable machine-readable error code.
    pub(crate) code: &'static str,
    /// Human-readable diagnostic message.
    pub(crate) message: String,
    /// Optional successor path for visibility-blocked deprecated notes (spec §5.2 `read`).
    pub(crate) superseded_by: Option<String>,
}

impl CliError {
    /// Constructs an argument/usage error (exit code `2`).
    #[must_use]
    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_CONFIG_OR_IO,
            code: "invalid_argument",
            message: message.into(),
            superseded_by: None,
        }
    }

    /// Constructs a generic error with explicit exit code and machine-readable code.
    #[must_use]
    pub(crate) fn with_code(exit_code: u8, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            code,
            message: message.into(),
            superseded_by: None,
        }
    }

    /// Constructs a `read` visibility-blocked error (exit code `3`).
    #[must_use]
    pub(crate) fn visibility_blocked(
        message: impl Into<String>,
        superseded_by: Option<String>,
    ) -> Self {
        Self {
            exit_code: EXIT_VISIBILITY_BLOCKED,
            code: "visibility_blocked",
            message: message.into(),
            superseded_by,
        }
    }

    /// Maps a [`StoreError`] into a [`CliError`] with exit code `2`.
    #[must_use]
    pub(crate) fn from_store(err: &StoreError) -> Self {
        let code = match err {
            StoreError::VaultRootNotFound { .. } => "vault_root_not_found",
            StoreError::OutsideVault { .. } => "outside_vault",
            StoreError::NonUtf8Path { .. } => "non_utf8_path",
            StoreError::AlreadyExists { .. } => "already_exists",
            StoreError::ConcurrentModification { .. } => "concurrent_modification",
            StoreError::InvalidSearchPattern { .. } => "invalid_search_pattern",
            StoreError::Path(_) => "invalid_path",
            StoreError::Config(_) => "config_error",
            StoreError::Io { .. } => "io_error",
        };
        Self {
            exit_code: EXIT_CONFIG_OR_IO,
            code,
            message: err.to_string(),
            superseded_by: None,
        }
    }
}

/// Shared execution context passed from `main` to every command handler.
#[derive(Debug, Clone)]
pub(crate) struct AppContext {
    /// Current working directory resolved once at CLI startup.
    pub(crate) cwd: Utf8PathBuf,
    /// Optional `--vault <DIR>` flag.
    pub(crate) vault: Option<Utf8PathBuf>,
    /// Injected or current UTC second-precision timestamp.
    pub(crate) now: Now,
    /// Whether `--json` output mode is active.
    pub(crate) json: bool,
}

/// Resolves `--now <RFC3339>` or reads system UTC time once at the CLI boundary.
///
/// # Errors
/// Returns [`CliError`] (exit `2`) if `--now` is malformed.
pub(crate) fn resolve_now(now_arg: Option<&str>) -> Result<Now, CliError> {
    match now_arg {
        Some(raw) => Now::parse_rfc3339(raw)
            .map_err(|err| CliError::usage(format!("invalid --now value: {err}"))),
        None => Ok(Now::from_timestamp(jiff::Timestamp::now())),
    }
}

/// Reads the process current working directory as UTF-8.
///
/// # Errors
/// Returns [`CliError`] if `cwd` cannot be read or is non-UTF-8.
pub(crate) fn current_dir_utf8() -> Result<Utf8PathBuf, CliError> {
    let cwd = std::env::current_dir()
        .map_err(|err| CliError::usage(format!("failed to read current directory: {err}")))?;
    Utf8PathBuf::from_path_buf(cwd).map_err(|non_utf8| {
        CliError::usage(format!(
            "current directory is not valid UTF-8: {}",
            non_utf8.to_string_lossy()
        ))
    })
}

/// Converts a possibly relative path to an absolute path rooted at `base`.
#[must_use]
pub(crate) fn absolutize(base: &Utf8Path, path: &Utf8Path) -> Utf8PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    }
}

/// Discovers the Vault root from `--vault` (if provided) or a search start path (or `cwd`).
///
/// # Errors
/// Returns [`CliError`] (exit `2`) if no Vault root is found or a config fails to parse.
pub(crate) fn discover_vault(
    ctx: &AppContext,
    fallback_target: Option<&Utf8Path>,
) -> Result<Utf8PathBuf, CliError> {
    let start = if let Some(vault_arg) = &ctx.vault {
        absolutize(&ctx.cwd, vault_arg)
    } else if let Some(target) = fallback_target {
        absolutize(&ctx.cwd, target)
    } else {
        ctx.cwd.clone()
    };
    discover_vault_root(&start).map_err(|err| CliError::from_store(&err))
}

/// Resolves a CLI target path against `vault_root`.
///
/// When `--vault` was specified, relative paths are resolved against `vault_root`;
/// otherwise they are resolved against `ctx.cwd`.
///
/// # Errors
/// Returns [`CliError`] (exit `2`) if the path resolves outside `vault_root`.
pub(crate) fn resolve_cli_target(
    ctx: &AppContext,
    vault_root: &Utf8Path,
    target: &Utf8Path,
) -> Result<(VaultRelPath, VaultRelPath), CliError> {
    let abs = if target.is_absolute() {
        target.to_owned()
    } else if ctx.vault.is_some() {
        vault_root.join(target)
    } else {
        ctx.cwd.join(target)
    };
    resolve_target_paths(vault_root, &abs).map_err(|err| CliError::from_store(&err))
}

/// Resolves a vault-relative note path where the `.md` suffix may be omitted
/// (spec §5.2 `new` and `read`).
///
/// # Errors
/// Returns [`CliError`] (exit `2`) if the path is invalid, empty, or escapes the vault.
pub(crate) fn resolve_note_rel_path(
    ctx: &AppContext,
    vault_root: &Utf8Path,
    raw_arg: &Utf8Path,
) -> Result<VaultRelPath, CliError> {
    let raw_str = raw_arg.as_str();
    if raw_str.trim().is_empty() {
        return Err(CliError::usage("note path must not be empty"));
    }

    let with_ext = if Utf8Path::new(raw_str).extension() == Some("md") {
        raw_arg.to_owned()
    } else {
        Utf8PathBuf::from(format!("{raw_str}.md"))
    };

    let (rel, _) = resolve_cli_target(ctx, vault_root, &with_ext)?;
    if rel.is_root() {
        return Err(CliError::usage("note path must point to a Markdown file"));
    }
    Ok(rel)
}

/// Resolves an optional scope directory for commands like `list`, `search`, and `inspect fields`.
///
/// Returns `None` when no `[dir]` was passed (meaning the entire vault).
///
/// # Errors
/// Returns [`CliError`] (exit `2`) if the directory escapes the vault.
pub(crate) fn resolve_optional_dir_scope(
    ctx: &AppContext,
    vault_root: &Utf8Path,
    dir_opt: Option<&Utf8Path>,
) -> Result<Option<VaultRelPath>, CliError> {
    match dir_opt {
        None => Ok(None),
        Some(dir) => {
            let (rel, _) = resolve_cli_target(ctx, vault_root, dir)?;
            if rel.is_root() {
                Ok(None)
            } else {
                Ok(Some(rel))
            }
        }
    }
}

/// Reads a UTF-8 file from disk, mapping errors cleanly to [`CliError`].
///
/// # Errors
/// Returns [`CliError`] (exit `2`) on I/O failure or invalid UTF-8.
pub(crate) fn read_utf8_file(path: &Utf8Path) -> Result<(Vec<u8>, String), CliError> {
    let bytes = fs::read(path).map_err(|source| {
        CliError::from_store(&StoreError::Io {
            path: path.to_owned(),
            source,
        })
    })?;
    let text = String::from_utf8(bytes.clone()).map_err(|err| {
        CliError::with_code(
            EXIT_CONFIG_OR_IO,
            "invalid_utf8",
            format!("file {path} is not valid UTF-8: {err}"),
        )
    })?;
    Ok((bytes, text))
}

/// Directory-keyed cache of resolved [`ResolvedConfig`] instances for fast vault scans.
#[derive(Debug, Default)]
pub(crate) struct ConfigCache {
    by_dir: HashMap<VaultRelPath, ResolvedConfig>,
}

impl ConfigCache {
    /// Creates an empty cache.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Loads or returns the cached [`ResolvedConfig`] for `config_dir`.
    ///
    /// # Errors
    /// Returns [`CliError`] (exit `2`) if loading or cascading fails.
    pub(crate) fn get_or_load(
        &mut self,
        vault_root: &Utf8Path,
        config_dir: &VaultRelPath,
    ) -> Result<&ResolvedConfig, CliError> {
        if !self.by_dir.contains_key(config_dir) {
            let loaded = load_config_for_dir(vault_root, config_dir)
                .map_err(|err| CliError::from_store(&err))?;
            self.by_dir.insert(config_dir.clone(), loaded);
        }
        self.by_dir
            .get(config_dir)
            .ok_or_else(|| CliError::usage("failed to read cached config"))
    }
}

/// Pretty-prints any serializable value as JSON terminated with `\n`.
///
/// # Errors
/// Returns [`CliError`] if JSON serialization fails.
pub(crate) fn serialize_json<T: Serialize>(value: &T) -> Result<String, CliError> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|err| CliError::usage(format!("failed to serialize JSON output: {err}")))?;
    text.push('\n');
    Ok(text)
}
