//! Error types for the filesystem boundary layer (`shosai-store`).

use camino::Utf8PathBuf;
use shosai_core::config::ConfigError;
use shosai_core::path::PathError;
use thiserror::Error;

/// Errors returned by `shosai-store` operations.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Vault root (`shosai.toml` with `[vault] root = true`) could not be located.
    #[error("vault root not found searching upwards from {start}")]
    VaultRootNotFound {
        /// Starting directory or path searched from.
        start: Utf8PathBuf,
    },

    /// Target path resolves outside the discovered vault root.
    #[error("path {target} is outside vault root {vault_root}")]
    OutsideVault {
        /// Discovered vault root.
        vault_root: Utf8PathBuf,
        /// Target path that escaped the vault.
        target: Utf8PathBuf,
    },

    /// Path is not valid UTF-8.
    #[error("path is not valid UTF-8: {path}")]
    NonUtf8Path {
        /// Lossy representation of the non-UTF-8 path.
        path: String,
    },

    /// Attempted to create a file that already exists.
    #[error("file already exists (refusing to overwrite): {path}")]
    AlreadyExists {
        /// Conflicting file path.
        path: Utf8PathBuf,
    },

    /// Target file was modified externally between read and write (TOCTOU conflict).
    #[error("file was modified concurrently since it was read: {path}")]
    ConcurrentModification {
        /// File path whose on-disk contents changed before writing.
        path: Utf8PathBuf,
    },

    /// Invalid search regex pattern.
    #[error("invalid search pattern {pattern:?}: {reason}")]
    InvalidSearchPattern {
        /// Pattern string provided by the user.
        pattern: String,
        /// Underlying regex error detail.
        reason: String,
    },

    /// Domain path normalization error.
    #[error(transparent)]
    Path(#[from] PathError),

    /// Configuration parse or validation error.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// Underlying filesystem I/O error.
    #[error("I/O error on {path}: {source}")]
    Io {
        /// Associated filesystem path.
        path: Utf8PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}
