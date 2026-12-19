//! Vault root discovery, cascading `shosai.toml` loading, and `shosai init` execution.

use std::fs;
use std::path::{Component, Path, PathBuf};

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use shosai_core::config::{
    CONFIG_FILE_NAME, ConfigError, ConfigLayer, RawConfig, ResolvedConfig, resolve_config,
};
use shosai_core::init::{default_root_index_md, default_root_log_md, default_shosai_toml};
use shosai_core::path::VaultRelPath;
use shosai_core::time::Now;

use crate::atomic::write_new_file_atomic;
use crate::error::StoreError;

/// Summary returned by [`init_vault`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitReport {
    /// Canonical path to the initialized vault root directory.
    pub vault_root: Utf8PathBuf,
    /// Vault-relative file paths created by `init`.
    pub created: Vec<VaultRelPath>,
    /// Vault-relative file paths left untouched because they already existed.
    pub skipped: Vec<VaultRelPath>,
}

/// Initializes a new Vault (or adds `shosai.toml` to an existing directory).
///
/// Refuses to overwrite an existing `shosai.toml`. When `config_only` is `false`,
/// creates root `index.md` and `log.md` only if they do not already exist.
///
/// # Errors
/// Returns [`StoreError::AlreadyExists`] if `shosai.toml` already exists in `dir`,
/// or [`StoreError::Io`] on filesystem failure.
pub fn init_vault(dir: &Utf8Path, config_only: bool, now: Now) -> Result<InitReport, StoreError> {
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|source| StoreError::Io {
            path: dir.to_owned(),
            source,
        })?;
    }

    let canonical_dir = canonicalize_utf8(dir)?;
    let config_path = canonical_dir.join(CONFIG_FILE_NAME);
    if config_path.exists() {
        return Err(StoreError::AlreadyExists { path: config_path });
    }

    let mut created = Vec::new();
    let mut skipped = Vec::new();

    write_new_file_atomic(&config_path, default_shosai_toml().as_bytes())?;
    created.push(VaultRelPath::parse(CONFIG_FILE_NAME)?);

    if !config_only {
        let title = canonical_dir.file_name().unwrap_or("Vault");

        let index_path = canonical_dir.join("index.md");
        let index_rel = VaultRelPath::parse("index.md")?;
        if index_path.exists() {
            skipped.push(index_rel);
        } else {
            let content = default_root_index_md(title);
            write_new_file_atomic(&index_path, content.as_bytes())?;
            created.push(index_rel);
        }

        let log_path = canonical_dir.join("log.md");
        let log_rel = VaultRelPath::parse("log.md")?;
        if log_path.exists() {
            skipped.push(log_rel);
        } else {
            let content = default_root_log_md(now);
            write_new_file_atomic(&log_path, content.as_bytes())?;
            created.push(log_rel);
        }
    }

    Ok(InitReport {
        vault_root: canonical_dir,
        created,
        skipped,
    })
}

/// Discovers the nearest ancestor directory containing a `shosai.toml` with `[vault] root = true`.
///
/// If `start` points to a file or a not-yet-existing path, traversal begins from its
/// nearest existing ancestor directory.
///
/// # Errors
/// Returns [`StoreError::VaultRootNotFound`] if no ancestor declares `[vault] root = true`,
/// [`StoreError::Config`] if an encountered `shosai.toml` fails to parse, or [`StoreError::Io`].
pub fn discover_vault_root(start: &Utf8Path) -> Result<Utf8PathBuf, StoreError> {
    let search_dir = nearest_existing_dir(start)?;

    for dir in search_dir.ancestors() {
        let candidate = dir.join(CONFIG_FILE_NAME);
        if candidate.is_file() {
            let content = fs::read_to_string(&candidate).map_err(|source| StoreError::Io {
                path: candidate.clone(),
                source,
            })?;
            let raw = RawConfig::parse_str(&content, candidate.as_str())?;
            if raw.is_vault_root() {
                return Ok(dir.to_owned());
            }
        }
    }

    Err(StoreError::VaultRootNotFound {
        start: start.to_owned(),
    })
}

/// Resolves an arbitrary target path (existing or not) relative to `vault_root` and
/// returns `(target_rel_path, config_dir_rel_path)`.
///
/// If `target` is an existing file (or a non-existent path ending in `.md`),
/// `config_dir_rel_path` is its parent directory; otherwise it is `target_rel_path` itself.
///
/// # Errors
/// Returns [`StoreError::OutsideVault`] if `target` resolves outside `vault_root`.
pub fn resolve_target_paths(
    vault_root: &Utf8Path,
    target: &Utf8Path,
) -> Result<(VaultRelPath, VaultRelPath), StoreError> {
    let canonical_root = canonicalize_utf8(vault_root)?;
    let normalized_target = normalize_absolute_utf8(target)?;

    let Ok(rel_os) = normalized_target.strip_prefix(&canonical_root) else {
        return Err(StoreError::OutsideVault {
            vault_root: canonical_root,
            target: normalized_target,
        });
    };

    let rel_posix = rel_os.as_str().replace('\\', "/");
    let target_rel = VaultRelPath::parse(&rel_posix)?;

    let treat_as_file = if normalized_target.exists() {
        normalized_target.is_file()
    } else {
        target_rel
            .file_name()
            .is_some_and(|name| Utf8Path::new(name).extension() == Some("md"))
    };

    let config_dir = if treat_as_file {
        target_rel.parent().unwrap_or_else(VaultRelPath::root)
    } else {
        target_rel.clone()
    };

    Ok((target_rel, config_dir))
}

/// Loads and cascades all `shosai.toml` files along the path from `vault_root` down to
/// `target_dir` (shallow to deep).
///
/// Enforces spec §2.1: if a subdirectory `shosai.toml` along the path declares
/// `[vault] root = true` and is not excluded by its effective parent `[exclude].paths`,
/// returns [`ConfigError::NestedVaultRoot`].
///
/// # Errors
/// Returns [`StoreError::VaultRootNotFound`], [`StoreError::Config`], or [`StoreError::Io`].
pub fn load_config_for_dir(
    vault_root: &Utf8Path,
    target_dir: &VaultRelPath,
) -> Result<ResolvedConfig, StoreError> {
    let canonical_root = canonicalize_utf8(vault_root)?;
    let mut layers: Vec<ConfigLayer> = Vec::new();
    let mut current_resolved: Option<ResolvedConfig> = None;

    for dir in target_dir.ancestors_from_root() {
        let config_rel = dir.join(CONFIG_FILE_NAME)?;
        let config_fs = if dir.is_root() {
            canonical_root.join(CONFIG_FILE_NAME)
        } else {
            canonical_root.join(dir.as_str()).join(CONFIG_FILE_NAME)
        };

        if !config_fs.is_file() {
            if dir.is_root() {
                return Err(StoreError::VaultRootNotFound {
                    start: canonical_root,
                });
            }
            continue;
        }

        let content = fs::read_to_string(&config_fs).map_err(|source| StoreError::Io {
            path: config_fs.clone(),
            source,
        })?;
        let raw = RawConfig::parse_str(&content, config_rel.as_str())?;

        if !dir.is_root() && raw.is_vault_root() {
            let is_excluded_by_parent = current_resolved.as_ref().is_some_and(|parent_cfg| {
                parent_cfg.is_excluded(&dir) || parent_cfg.is_excluded(&config_rel)
            });
            if is_excluded_by_parent {
                // Spec §2.1: an excluded nested vault root is not treated as an error;
                // stop descending into the excluded sub-vault's config chain.
                break;
            }
            return Err(StoreError::Config(ConfigError::NestedVaultRoot {
                source_path: config_rel.as_str().to_owned(),
            }));
        }

        layers.push(ConfigLayer {
            source: config_rel,
            config: raw,
        });
        current_resolved = Some(resolve_config(&layers)?);
    }

    current_resolved.ok_or(StoreError::VaultRootNotFound {
        start: canonical_root,
    })
}

fn nearest_existing_dir(path: &Utf8Path) -> Result<Utf8PathBuf, StoreError> {
    let mut cursor = path.to_owned();
    loop {
        if cursor.exists() {
            let dir = if cursor.is_dir() {
                cursor
            } else {
                cursor
                    .parent()
                    .map_or_else(|| Utf8PathBuf::from("."), ToOwned::to_owned)
            };
            return canonicalize_utf8(&dir);
        }
        let Some(parent) = cursor.parent() else {
            return Err(StoreError::VaultRootNotFound {
                start: path.to_owned(),
            });
        };
        if parent == cursor || parent.as_str().is_empty() {
            return canonicalize_utf8(Utf8Path::new("."));
        }
        cursor = parent.to_owned();
    }
}

fn canonicalize_utf8(path: &Utf8Path) -> Result<Utf8PathBuf, StoreError> {
    let canonical = fs::canonicalize(path.as_std_path()).map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;
    path_buf_to_utf8(canonical)
}

/// Normalizes an absolute path even when trailing segments do not exist yet.
fn normalize_absolute_utf8(path: &Utf8Path) -> Result<Utf8PathBuf, StoreError> {
    let lexical = lexical_normalize(path.as_std_path());
    let mut existing = lexical.as_path();
    let mut remainder: Vec<&std::ffi::OsStr> = Vec::new();

    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        remainder.push(name);
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent;
    }

    let mut base = if existing.exists() {
        fs::canonicalize(existing).map_err(|source| StoreError::Io {
            path: path.to_owned(),
            source,
        })?
    } else {
        lexical.clone()
    };

    for seg in remainder.into_iter().rev() {
        base.push(seg);
    }

    path_buf_to_utf8(base)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_buf_to_utf8(path: PathBuf) -> Result<Utf8PathBuf, StoreError> {
    Utf8PathBuf::from_path_buf(path).map_err(|non_utf8| StoreError::NonUtf8Path {
        path: non_utf8.to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn init_creates_files_and_refuses_second_run() {
        let tmp = TempDir::new().unwrap();
        let vault_dir = Utf8PathBuf::try_from(tmp.path().join("my-vault")).unwrap();
        let now = Now::parse_rfc3339("2026-12-19T12:00:00Z").unwrap();

        let report = init_vault(&vault_dir, false, now).unwrap();
        assert_eq!(report.created.len(), 3);
        assert_eq!(report.skipped.len(), 0);
        assert!(vault_dir.join("shosai.toml").is_file());
        assert!(vault_dir.join("index.md").is_file());
        assert!(vault_dir.join("log.md").is_file());

        let second = init_vault(&vault_dir, false, now);
        assert!(matches!(second, Err(StoreError::AlreadyExists { .. })));
    }

    #[test]
    fn init_preserves_existing_index_and_supports_config_only() {
        let tmp = TempDir::new().unwrap();
        let dir = Utf8PathBuf::try_from(tmp.path().to_path_buf()).unwrap();
        let now = Now::parse_rfc3339("2026-12-19T12:00:00Z").unwrap();

        fs::write(dir.join("index.md"), "custom index").unwrap();
        let report = init_vault(&dir, false, now).unwrap();
        assert_eq!(report.created.len(), 2);
        assert_eq!(
            report.skipped,
            vec![VaultRelPath::parse("index.md").unwrap()]
        );
        assert_eq!(
            fs::read_to_string(dir.join("index.md")).unwrap(),
            "custom index"
        );

        let tmp2 = TempDir::new().unwrap();
        let dir2 = Utf8PathBuf::try_from(tmp2.path().to_path_buf()).unwrap();
        let report2 = init_vault(&dir2, true, now).unwrap();
        assert_eq!(
            report2.created,
            vec![VaultRelPath::parse("shosai.toml").unwrap()]
        );
        assert!(!dir2.join("index.md").exists());
        assert!(!dir2.join("log.md").exists());
    }

    #[test]
    fn discovers_root_across_sub_configs_and_enforces_nested_root_rule() {
        let tmp = TempDir::new().unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().to_path_buf()).unwrap();
        let deep = root.join("projects/shosai");
        fs::create_dir_all(&deep).unwrap();

        fs::write(root.join("shosai.toml"), "[vault]\nroot = true\n").unwrap();
        fs::write(
            root.join("projects/shosai.toml"),
            "[freshness]\nttl = \"14d\"\n",
        )
        .unwrap();

        let found = discover_vault_root(&deep).unwrap();
        assert_eq!(found, canonicalize_utf8(&root).unwrap());

        let resolved =
            load_config_for_dir(&found, &VaultRelPath::parse("projects/shosai").unwrap()).unwrap();
        assert_eq!(resolved.freshness.ttl.value.as_str(), "14d");
        assert_eq!(
            resolved.freshness.ttl.source.as_str(),
            "projects/shosai.toml"
        );

        // Nested root = true in unexcluded subdirectory must fail
        fs::write(deep.join("shosai.toml"), "[vault]\nroot = true\n").unwrap();
        let err = load_config_for_dir(&found, &VaultRelPath::parse("projects/shosai").unwrap());
        assert!(matches!(
            err,
            Err(StoreError::Config(ConfigError::NestedVaultRoot { .. }))
        ));

        // Excluding that subdirectory permits the nested root
        fs::write(
            root.join("shosai.toml"),
            "[vault]\nroot = true\n[exclude]\npaths = [\"projects/shosai/**\", \"projects/shosai\"]\n",
        )
        .unwrap();
        let ok =
            load_config_for_dir(&found, &VaultRelPath::parse("projects/shosai").unwrap()).unwrap();
        assert_eq!(ok.layers.len(), 2);
    }
}
