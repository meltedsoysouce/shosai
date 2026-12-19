//! Atomic file write helpers (same-directory tempfile + rename).

use std::fs;
use std::io::Write;

use camino::Utf8Path;
use tempfile::NamedTempFile;

use crate::error::StoreError;

/// Atomically creates a brand-new file at `path`, failing if it already exists.
///
/// Creates missing parent directories automatically, writes into a temporary file
/// in the same parent directory, and atomically links it into place with `persist_noclobber`.
///
/// # Errors
/// Returns [`StoreError::AlreadyExists`] if `path` already exists, or [`StoreError::Io`] on I/O failure.
pub fn write_new_file_atomic(path: &Utf8Path, content: &[u8]) -> Result<(), StoreError> {
    if path.exists() {
        return Err(StoreError::AlreadyExists {
            path: path.to_owned(),
        });
    }

    let parent = path.parent().unwrap_or_else(|| Utf8Path::new("."));
    if !parent.as_str().is_empty() && !parent.exists() {
        fs::create_dir_all(parent).map_err(|source| StoreError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| StoreError::Io {
        path: parent.to_owned(),
        source,
    })?;
    tmp.write_all(content).map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;
    tmp.flush().map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;

    tmp.persist_noclobber(path).map_err(|err| {
        if err.error.kind() == std::io::ErrorKind::AlreadyExists {
            StoreError::AlreadyExists {
                path: path.to_owned(),
            }
        } else {
            StoreError::Io {
                path: path.to_owned(),
                source: err.error,
            }
        }
    })?;

    Ok(())
}

/// Atomically writes `content` to `path` via a same-directory temporary file and rename.
///
/// # Errors
/// Returns [`StoreError::Io`] on filesystem failure.
pub fn write_file_atomic(path: &Utf8Path, content: &[u8]) -> Result<(), StoreError> {
    let parent = path.parent().unwrap_or_else(|| Utf8Path::new("."));
    if !parent.as_str().is_empty() && !parent.exists() {
        fs::create_dir_all(parent).map_err(|source| StoreError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| StoreError::Io {
        path: parent.to_owned(),
        source,
    })?;
    tmp.write_all(content).map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;
    tmp.flush().map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;

    tmp.persist(path).map_err(|err| StoreError::Io {
        path: path.to_owned(),
        source: err.error,
    })?;

    Ok(())
}
