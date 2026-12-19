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
    let parent = parent_dir(path);
    if !parent.exists() {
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

/// Atomically writes `new_content` to `path` only if its current on-disk bytes
/// still match `expected_original` (spec §6.3 TOCTOU conflict detection).
///
/// Reads the current file bytes immediately before writing. If the file has
/// been modified externally, returns [`StoreError::ConcurrentModification`]
/// without modifying `path` on disk. Otherwise writes `new_content` atomically
/// via a same-directory temporary file and `persist`.
///
/// # Errors
/// Returns [`StoreError::ConcurrentModification`] if the on-disk bytes differ
/// from `expected_original`, or [`StoreError::Io`] on filesystem failure.
pub fn write_file_atomic_if_unchanged(
    path: &Utf8Path,
    expected_original: &[u8],
    new_content: &[u8],
) -> Result<(), StoreError> {
    let current = fs::read(path).map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;

    if current != expected_original {
        return Err(StoreError::ConcurrentModification {
            path: path.to_owned(),
        });
    }

    write_file_atomic(path, new_content)
}

fn parent_dir(path: &Utf8Path) -> &Utf8Path {
    match path.parent() {
        Some(dir) if !dir.as_str().is_empty() => dir,
        _ => Utf8Path::new("."),
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use camino::Utf8PathBuf;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn write_file_atomic_if_unchanged_updates_when_bytes_match() {
        let tmp = TempDir::new().unwrap();
        let file = Utf8PathBuf::try_from(tmp.path().join("note.md")).unwrap();
        fs::write(&file, b"original content\n").unwrap();

        write_file_atomic_if_unchanged(&file, b"original content\n", b"updated content\n").unwrap();

        assert_eq!(fs::read(&file).unwrap(), b"updated content\n");
    }

    #[test]
    fn write_file_atomic_if_unchanged_detects_concurrent_modification_and_preserves_disk() {
        let tmp = TempDir::new().unwrap();
        let file = Utf8PathBuf::try_from(tmp.path().join("note.md")).unwrap();
        fs::write(&file, b"v1 initial\n").unwrap();

        // Simulate external concurrent edit (e.g. Obsidian Sync) after initial read.
        fs::write(&file, b"v2 external edit\n").unwrap();

        let err = write_file_atomic_if_unchanged(&file, b"v1 initial\n", b"v3 stale write\n")
            .unwrap_err();
        assert!(
            matches!(err, StoreError::ConcurrentModification { ref path } if path == &file),
            "expected ConcurrentModification for {file}, got {err:?}"
        );
        assert!(err.to_string().contains(file.as_str()));

        // Disk content from the concurrent writer must remain completely untouched.
        assert_eq!(fs::read(&file).unwrap(), b"v2 external edit\n");

        // No stray temporary files should be left in the directory.
        let entries: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn write_file_atomic_if_unchanged_errors_when_file_missing() {
        let tmp = TempDir::new().unwrap();
        let missing = Utf8PathBuf::try_from(tmp.path().join("missing.md")).unwrap();

        let err = write_file_atomic_if_unchanged(&missing, b"old", b"new").unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::Io { ref path, ref source }
                    if path == &missing && source.kind() == ErrorKind::NotFound
            ),
            "expected Io(NotFound) for {missing}, got {err:?}"
        );
    }

    #[test]
    fn write_new_file_atomic_creates_parents_and_refuses_overwrite() {
        let tmp = TempDir::new().unwrap();
        let file = Utf8PathBuf::try_from(tmp.path().join("nested/dir/new.md")).unwrap();

        write_new_file_atomic(&file, b"hello\n").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"hello\n");

        let err = write_new_file_atomic(&file, b"overwrite\n").unwrap_err();
        assert!(matches!(err, StoreError::AlreadyExists { .. }));
        assert_eq!(fs::read(&file).unwrap(), b"hello\n");
    }
}
