//! Vault directory traversal, exclusion filtering, and OKF reserved file classification.

use std::fs;
use std::io::ErrorKind;

use camino::{Utf8Path, Utf8PathBuf};
use shosai_core::config::{
    CONFIG_FILE_NAME, ConfigError, ConfigLayer, RawConfig, ResolvedConfig, resolve_config,
};
use shosai_core::path::VaultRelPath;

use crate::error::StoreError;

/// Classification of a scanned Markdown file inside a Vault (spec §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileRole {
    /// Regular Concept / note Markdown file (including subdirectory `log.md`).
    Note,
    /// OKF reserved root index file (`index.md` at vault root).
    RootIndex,
    /// OKF reserved subdirectory index file (`**/index.md`).
    SubIndex,
    /// OKF reserved root log file (`log.md` at vault root).
    RootLog,
}

/// Metadata for a single Markdown file discovered during vault traversal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// Normalized vault-relative POSIX path.
    pub rel_path: VaultRelPath,
    /// Canonical absolute path on the local filesystem.
    pub abs_path: Utf8PathBuf,
    /// OKF reserved-file or note classification.
    pub role: FileRole,
    /// Vault-relative directory whose cascaded `shosai.toml` governs this file.
    pub config_dir: VaultRelPath,
}

/// Result of scanning a vault or a scoped subtree within a vault.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultScan {
    /// Discovered Markdown files sorted deterministically by `rel_path`.
    pub files: Vec<ScannedFile>,
}

/// Traverses `vault_root` (or the file/directory subtree at `scope_rel`), enforcing
/// spec §2.1 & §2.2 rules for hidden paths, symlinks, cascading `shosai.toml`,
/// `[exclude].paths`, lowercase `.md` filtering, and OKF reserved file classification.
///
/// # Errors
/// Returns [`StoreError::VaultRootNotFound`] if `vault_root` lacks a root `shosai.toml`,
/// [`StoreError::Config`] on invalid `shosai.toml` or unexcluded nested `root = true`,
/// [`StoreError::NonUtf8Path`] on non-UTF-8 paths, [`StoreError::Path`] on invalid
/// relative path segments, or [`StoreError::Io`] on filesystem errors (including
/// [`ErrorKind::NotFound`] when `scope_rel` does not exist).
pub fn scan_vault(
    vault_root: &Utf8Path,
    scope_rel: Option<&VaultRelPath>,
) -> Result<VaultScan, StoreError> {
    let canonical_root = canonicalize_utf8(vault_root)?;
    let (mut layers, mut active_config) = load_root_config(&canonical_root)?;
    let mut files = Vec::new();

    match scope_rel {
        None => {
            walk_dir(
                &canonical_root,
                &VaultRelPath::root(),
                &mut layers,
                &active_config,
                &mut files,
            )?;
        }
        Some(rel) if rel.is_root() => {
            walk_dir(
                &canonical_root,
                &VaultRelPath::root(),
                &mut layers,
                &active_config,
                &mut files,
            )?;
        }
        Some(rel) => {
            // Walk every prefix with `symlink_metadata` so symlinks are never followed
            // and missing scoped paths return `StoreError::Io` (`NotFound`).
            let mut target_meta = None;
            for prefix in rel.ancestors_from_root().into_iter().skip(1) {
                let prefix_abs = join_abs(&canonical_root, &prefix);
                let meta = fs::symlink_metadata(&prefix_abs).map_err(|source| StoreError::Io {
                    path: prefix_abs,
                    source,
                })?;
                if meta.file_type().is_symlink() {
                    return Ok(VaultScan::default());
                }
                target_meta = Some(meta);
            }

            let Some(meta) = target_meta else {
                return Ok(VaultScan::default());
            };

            if has_hidden_segment(rel) {
                return Ok(VaultScan::default());
            }

            if !meta.is_dir() && !meta.is_file() {
                return Ok(VaultScan::default());
            }

            let dir_to_cascade = if meta.is_dir() {
                rel.clone()
            } else {
                rel.parent().unwrap_or_else(VaultRelPath::root)
            };

            for anc_dir in dir_to_cascade.ancestors_from_root().into_iter().skip(1) {
                if active_config.is_excluded(&anc_dir) {
                    return Ok(VaultScan::default());
                }
                let anc_abs = join_abs(&canonical_root, &anc_dir);
                if let Some(next_cfg) =
                    try_push_subdir_config(&anc_abs, &anc_dir, &mut layers, &active_config)?
                {
                    active_config = next_cfg;
                }
            }

            if meta.is_dir() {
                walk_dir(
                    &canonical_root,
                    rel,
                    &mut layers,
                    &active_config,
                    &mut files,
                )?;
            } else if !active_config.is_excluded(rel)
                && rel.file_name().is_some_and(is_lowercase_markdown)
            {
                files.push(ScannedFile {
                    rel_path: rel.clone(),
                    abs_path: join_abs(&canonical_root, rel),
                    role: classify_file(rel),
                    config_dir: dir_to_cascade,
                });
            }
        }
    }

    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(VaultScan { files })
}

/// Scans `vault_root` (or `scope_rel`) and returns only regular notes
/// ([`FileRole::Note`]), sorted deterministically by `rel_path`.
///
/// # Errors
/// Propagates any [`StoreError`] returned by [`scan_vault`].
pub fn scan_notes(
    vault_root: &Utf8Path,
    scope_rel: Option<&VaultRelPath>,
) -> Result<Vec<ScannedFile>, StoreError> {
    let scan = scan_vault(vault_root, scope_rel)?;
    Ok(scan
        .files
        .into_iter()
        .filter(|file| file.role == FileRole::Note)
        .collect())
}

fn load_root_config(
    canonical_root: &Utf8Path,
) -> Result<(Vec<ConfigLayer>, ResolvedConfig), StoreError> {
    let config_rel = VaultRelPath::parse(CONFIG_FILE_NAME)?;
    let config_abs = canonical_root.join(CONFIG_FILE_NAME);

    let meta = match fs::symlink_metadata(&config_abs) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(StoreError::VaultRootNotFound {
                start: canonical_root.to_owned(),
            });
        }
        Err(source) => {
            return Err(StoreError::Io {
                path: config_abs,
                source,
            });
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(StoreError::VaultRootNotFound {
            start: canonical_root.to_owned(),
        });
    }

    let content = fs::read_to_string(&config_abs).map_err(|source| StoreError::Io {
        path: config_abs,
        source,
    })?;
    let raw = RawConfig::parse_str(&content, config_rel.as_str())?;
    let layers = vec![ConfigLayer {
        source: config_rel,
        config: raw,
    }];
    let resolved = resolve_config(&layers)?;
    Ok((layers, resolved))
}

fn try_push_subdir_config(
    dir_abs: &Utf8Path,
    dir_rel: &VaultRelPath,
    layers: &mut Vec<ConfigLayer>,
    parent_resolved: &ResolvedConfig,
) -> Result<Option<ResolvedConfig>, StoreError> {
    let config_abs = dir_abs.join(CONFIG_FILE_NAME);
    let meta = match fs::symlink_metadata(&config_abs) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreError::Io {
                path: config_abs,
                source,
            });
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(None);
    }

    let config_rel = dir_rel.join(CONFIG_FILE_NAME)?;
    if parent_resolved.is_excluded(&config_rel) {
        // Spec §2.1: a `shosai.toml` (including one with `root = true`) inside an
        // excluded subtree is ignored rather than raising an error.
        return Ok(None);
    }

    let content = fs::read_to_string(&config_abs).map_err(|source| StoreError::Io {
        path: config_abs,
        source,
    })?;
    let raw = RawConfig::parse_str(&content, config_rel.as_str())?;

    if raw.is_vault_root() {
        return Err(StoreError::Config(ConfigError::NestedVaultRoot {
            source_path: config_rel.as_str().to_owned(),
        }));
    }

    layers.push(ConfigLayer {
        source: config_rel,
        config: raw,
    });
    let resolved = resolve_config(layers)?;
    Ok(Some(resolved))
}

fn walk_dir(
    canonical_root: &Utf8Path,
    dir_rel: &VaultRelPath,
    layers: &mut Vec<ConfigLayer>,
    active_config: &ResolvedConfig,
    files: &mut Vec<ScannedFile>,
) -> Result<(), StoreError> {
    let dir_abs = join_abs(canonical_root, dir_rel);
    let read_dir = fs::read_dir(&dir_abs).map_err(|source| StoreError::Io {
        path: dir_abs.clone(),
        source,
    })?;

    let mut entries: Vec<(String, Utf8PathBuf)> = Vec::new();
    for entry_res in read_dir {
        let entry = entry_res.map_err(|source| StoreError::Io {
            path: dir_abs.clone(),
            source,
        })?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| StoreError::NonUtf8Path {
                path: entry.path().to_string_lossy().into_owned(),
            })?;
        let entry_abs = dir_abs.join(&name);
        entries.push((name, entry_abs));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, entry_abs) in entries {
        if is_hidden_name(&name) {
            continue;
        }

        let meta = fs::symlink_metadata(&entry_abs).map_err(|source| StoreError::Io {
            path: entry_abs.clone(),
            source,
        })?;
        if meta.file_type().is_symlink() {
            continue;
        }

        let child_rel = dir_rel.join(&name)?;
        if active_config.is_excluded(&child_rel) {
            continue;
        }

        if meta.is_dir() {
            let child_cfg = try_push_subdir_config(&entry_abs, &child_rel, layers, active_config)?;
            let effective = child_cfg.as_ref().unwrap_or(active_config);
            walk_dir(canonical_root, &child_rel, layers, effective, files)?;
            if child_cfg.is_some() {
                layers.pop();
            }
        } else if meta.is_file() && is_lowercase_markdown(&name) {
            files.push(ScannedFile {
                role: classify_file(&child_rel),
                rel_path: child_rel,
                abs_path: entry_abs,
                config_dir: dir_rel.clone(),
            });
        }
    }

    Ok(())
}

fn classify_file(rel_path: &VaultRelPath) -> FileRole {
    match rel_path.as_str() {
        "index.md" => FileRole::RootIndex,
        "log.md" => FileRole::RootLog,
        _ => match rel_path.file_name() {
            Some("index.md") => FileRole::SubIndex,
            _ => FileRole::Note,
        },
    }
}

fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.')
}

fn has_hidden_segment(rel: &VaultRelPath) -> bool {
    !rel.is_root() && rel.as_str().split('/').any(is_hidden_name)
}

fn is_lowercase_markdown(name: &str) -> bool {
    Utf8Path::new(name).extension() == Some("md")
}

fn join_abs(canonical_root: &Utf8Path, rel: &VaultRelPath) -> Utf8PathBuf {
    if rel.is_root() {
        canonical_root.to_owned()
    } else {
        canonical_root.join(rel.as_str())
    }
}

fn canonicalize_utf8(path: &Utf8Path) -> Result<Utf8PathBuf, StoreError> {
    let canonical = fs::canonicalize(path.as_std_path()).map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })?;
    Utf8PathBuf::from_path_buf(canonical).map_err(|non_utf8| StoreError::NonUtf8Path {
        path: non_utf8.to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use tempfile::TempDir;

    use super::*;

    fn write_file(root: &Utf8Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    fn setup_vault(root_toml: &str) -> (TempDir, Utf8PathBuf) {
        let tmp = TempDir::new().unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().to_path_buf()).unwrap();
        write_file(&root, "shosai.toml", root_toml);
        (tmp, root)
    }

    fn rel_paths(files: &[ScannedFile]) -> Vec<&str> {
        files.iter().map(|f| f.rel_path.as_str()).collect()
    }

    #[test]
    fn skips_hidden_dirs_and_files() {
        let (_tmp, root) = setup_vault("[vault]\nroot = true\n");
        write_file(&root, ".obsidian/workspace.md", "# hidden");
        write_file(&root, ".git/note.md", "# hidden");
        write_file(&root, ".maintenance/cleanup.md", "# hidden");
        write_file(&root, ".hidden-dir/shosai.toml", "[vault]\nroot = true\n");
        write_file(&root, ".hidden.md", "# hidden");
        write_file(&root, "notes/.secret.md", "# hidden");
        write_file(&root, "notes/visible.md", "# visible");
        write_file(&root, "root.md", "# root");

        let scan = scan_vault(&root, None).unwrap();
        assert_eq!(rel_paths(&scan.files), vec!["notes/visible.md", "root.md"]);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_without_following() {
        use std::os::unix::fs::symlink;

        let (_tmp, root) = setup_vault("[vault]\nroot = true\n");
        let outside = TempDir::new().unwrap();
        let outside_root = Utf8PathBuf::try_from(outside.path().to_path_buf()).unwrap();
        write_file(&outside_root, "escaped.md", "# outside");
        write_file(&outside_root, "shosai.toml", "[vault]\nroot = true\n");

        write_file(&root, "real.md", "# real");
        fs::create_dir_all(root.join("sub")).unwrap();
        write_file(&root, "sub/ok.md", "# ok");

        // File symlink, directory symlink, broken symlink, and symlinked shosai.toml.
        symlink(outside_root.join("escaped.md"), root.join("linked.md")).unwrap();
        symlink(&outside_root, root.join("linked_dir")).unwrap();
        symlink(
            outside_root.join("does-not-exist.md"),
            root.join("broken.md"),
        )
        .unwrap();
        symlink(
            outside_root.join("shosai.toml"),
            root.join("sub/shosai.toml"),
        )
        .unwrap();

        let scan = scan_vault(&root, None).unwrap();
        assert_eq!(rel_paths(&scan.files), vec!["real.md", "sub/ok.md"]);

        // Scoped scans targeting symlinks or paths beneath symlink dirs must also skip cleanly.
        let scoped_file =
            scan_vault(&root, Some(&VaultRelPath::parse("linked.md").unwrap())).unwrap();
        assert_eq!(rel_paths(&scoped_file.files), Vec::<&str>::new());

        let scoped_dir =
            scan_vault(&root, Some(&VaultRelPath::parse("linked_dir").unwrap())).unwrap();
        assert_eq!(rel_paths(&scoped_dir.files), Vec::<&str>::new());

        let scoped_inside_dir = scan_vault(
            &root,
            Some(&VaultRelPath::parse("linked_dir/escaped.md").unwrap()),
        )
        .unwrap();
        assert_eq!(rel_paths(&scoped_inside_dir.files), Vec::<&str>::new());
    }

    #[test]
    fn cascades_and_replaces_exclude_paths() {
        let (_tmp, root) = setup_vault(
            r#"
[vault]
root = true

[exclude]
paths = ["templates/**", "inbox/README.md", "ignored_dir", "sub/from_root.md", "**/draft.md"]
"#,
        );

        write_file(&root, "templates/daily.md", "# template");
        write_file(&root, "templates/nested/deep.md", "# template");
        write_file(&root, "inbox/README.md", "# excluded exact");
        write_file(&root, "inbox/keep.md", "# keep");
        write_file(&root, "ignored_dir/note.md", "# excluded dir");
        write_file(&root, "draft.md", "# excluded root draft");

        // `inherited/` has a shosai.toml without [exclude], so it inherits root's exclude.paths.
        write_file(
            &root,
            "inherited/shosai.toml",
            "[freshness]\nttl = \"7d\"\n",
        );
        write_file(&root, "inherited/draft.md", "# inherited exclude");
        write_file(&root, "inherited/keep.md", "# keep");

        // `sub/` replaces [exclude].paths, so `sub/from_root.md` and `sub/draft.md` become included
        // while `sub/local_skip/**` is excluded relative to `sub/`.
        write_file(
            &root,
            "sub/shosai.toml",
            "[exclude]\npaths = [\"local_skip/**\"]\n",
        );
        write_file(&root, "sub/from_root.md", "# unexcluded by replacement");
        write_file(&root, "sub/draft.md", "# unexcluded by replacement");
        write_file(&root, "sub/local_skip/a.md", "# excluded by sub");
        write_file(&root, "sub/keep.md", "# keep");

        let scan = scan_vault(&root, None).unwrap();
        assert_eq!(
            rel_paths(&scan.files),
            vec![
                "inbox/keep.md",
                "inherited/keep.md",
                "sub/draft.md",
                "sub/from_root.md",
                "sub/keep.md",
            ]
        );
    }

    #[test]
    fn nested_vault_root_errors_unless_excluded() {
        let (_tmp, root) = setup_vault("[vault]\nroot = true\n");
        write_file(&root, "note.md", "# root note");
        write_file(&root, "subvault/shosai.toml", "[vault]\nroot = true\n");
        write_file(&root, "subvault/inner.md", "# inner");

        // Unexcluded nested vault root must fail with ConfigError::NestedVaultRoot.
        let err = scan_vault(&root, None).unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::Config(ConfigError::NestedVaultRoot { ref source_path })
                    if source_path == "subvault/shosai.toml"
            ),
            "expected NestedVaultRoot, got {err:?}"
        );

        // Excluding via glob `subvault/**` suppresses the error and skips the subtree.
        write_file(
            &root,
            "shosai.toml",
            "[vault]\nroot = true\n[exclude]\npaths = [\"subvault/**\"]\n",
        );
        let scan_glob = scan_vault(&root, None).unwrap();
        assert_eq!(rel_paths(&scan_glob.files), vec!["note.md"]);

        // Excluding via directory path `subvault` also suppresses the error and skips the subtree.
        write_file(
            &root,
            "shosai.toml",
            "[vault]\nroot = true\n[exclude]\npaths = [\"subvault\"]\n",
        );
        let scan_dir = scan_vault(&root, None).unwrap();
        assert_eq!(rel_paths(&scan_dir.files), vec!["note.md"]);
    }

    #[test]
    fn classifies_reserved_files_and_filters_notes() {
        let (_tmp, root) = setup_vault("[vault]\nroot = true\n");
        write_file(&root, "index.md", "# root index");
        write_file(&root, "log.md", "# root log");
        write_file(&root, "zeta.md", "# root note");
        write_file(&root, "projects/index.md", "# sub index");
        write_file(&root, "projects/log.md", "# sub log is a note");
        write_file(&root, "projects/alpha.md", "# sub note");
        write_file(&root, "projects/deep/index.md", "# deep sub index");

        let canonical_root = canonicalize_utf8(&root).unwrap();
        let scan = scan_vault(&root, None).unwrap();

        let expected: Vec<(&str, FileRole, &str)> = vec![
            ("index.md", FileRole::RootIndex, ""),
            ("log.md", FileRole::RootLog, ""),
            ("projects/alpha.md", FileRole::Note, "projects"),
            (
                "projects/deep/index.md",
                FileRole::SubIndex,
                "projects/deep",
            ),
            ("projects/index.md", FileRole::SubIndex, "projects"),
            ("projects/log.md", FileRole::Note, "projects"),
            ("zeta.md", FileRole::Note, ""),
        ];

        let actual: Vec<(&str, FileRole, &str)> = scan
            .files
            .iter()
            .map(|f| (f.rel_path.as_str(), f.role, f.config_dir.as_str()))
            .collect();
        assert_eq!(actual, expected);

        for file in &scan.files {
            assert_eq!(file.abs_path, canonical_root.join(file.rel_path.as_str()));
        }

        let notes = scan_notes(&root, None).unwrap();
        assert_eq!(
            rel_paths(&notes),
            vec!["projects/alpha.md", "projects/log.md", "zeta.md"]
        );
    }

    #[test]
    fn ignores_non_lowercase_md_and_other_extensions() {
        let (_tmp, root) = setup_vault("[vault]\nroot = true\n");
        write_file(&root, "UPPER.MD", "# upper");
        write_file(&root, "Mixed.Md", "# mixed");
        write_file(&root, "notes/ALSO_UPPER.MD", "# upper");
        write_file(&root, "notes/readme.txt", "text");
        write_file(&root, "notes/data.json", "{}");
        write_file(&root, "notes/noext", "no ext");
        write_file(&root, "notes/valid.md", "# ok");
        write_file(&root, "notes/multi.dot.md", "# ok");

        let scan = scan_vault(&root, None).unwrap();
        assert_eq!(
            rel_paths(&scan.files),
            vec!["notes/multi.dot.md", "notes/valid.md"]
        );
    }

    #[test]
    fn scoped_scan_supports_single_file_subdir_exclusions_and_not_found() {
        let (_tmp, root) = setup_vault(
            r#"
[vault]
root = true

[exclude]
paths = ["templates/**", "projects/skip_from_root.md"]
"#,
        );
        write_file(&root, "index.md", "# root index");
        write_file(&root, "root_note.md", "# root note");
        write_file(&root, "README.txt", "plain");
        write_file(&root, ".hidden.md", "# hidden");
        write_file(&root, "templates/shosai.toml", "[vault]\nroot = true\n");
        write_file(&root, "templates/tpl.md", "# tpl");

        // Subdir replaces root exclude.paths so `skip_from_root.md` is included when cascaded.
        write_file(
            &root,
            "projects/shosai.toml",
            "[exclude]\npaths = [\"local_excluded.md\"]\n",
        );
        write_file(&root, "projects/index.md", "# sub index");
        write_file(&root, "projects/skip_from_root.md", "# unexcluded");
        write_file(&root, "projects/local_excluded.md", "# excluded");
        write_file(&root, "projects/sub/note.md", "# deep");

        // Subdirectory scope
        let sub_scan = scan_vault(&root, Some(&VaultRelPath::parse("projects").unwrap())).unwrap();
        assert_eq!(
            rel_paths(&sub_scan.files),
            vec![
                "projects/index.md",
                "projects/skip_from_root.md",
                "projects/sub/note.md",
            ]
        );

        let sub_notes = scan_notes(&root, Some(&VaultRelPath::parse("projects").unwrap())).unwrap();
        assert_eq!(
            rel_paths(&sub_notes),
            vec!["projects/skip_from_root.md", "projects/sub/note.md"]
        );

        // Single file scope (regular note unexcluded by cascaded config)
        let single = scan_vault(
            &root,
            Some(&VaultRelPath::parse("projects/skip_from_root.md").unwrap()),
        )
        .unwrap();
        assert_eq!(single.files.len(), 1);
        assert_eq!(
            single.files[0].rel_path.as_str(),
            "projects/skip_from_root.md"
        );
        assert_eq!(single.files[0].role, FileRole::Note);
        assert_eq!(single.files[0].config_dir.as_str(), "projects");

        // Single file scope (reserved file)
        let root_idx = scan_vault(&root, Some(&VaultRelPath::parse("index.md").unwrap())).unwrap();
        assert_eq!(root_idx.files.len(), 1);
        assert_eq!(root_idx.files[0].role, FileRole::RootIndex);
        assert_eq!(
            rel_paths(&scan_notes(&root, Some(&VaultRelPath::parse("index.md").unwrap())).unwrap()),
            Vec::<&str>::new()
        );

        // Single file scope excluded by subdir config
        let excluded_file = scan_vault(
            &root,
            Some(&VaultRelPath::parse("projects/local_excluded.md").unwrap()),
        )
        .unwrap();
        assert_eq!(rel_paths(&excluded_file.files), Vec::<&str>::new());

        // Excluded subtree with nested root = true returns empty without error
        let excluded_dir =
            scan_vault(&root, Some(&VaultRelPath::parse("templates").unwrap())).unwrap();
        assert_eq!(rel_paths(&excluded_dir.files), Vec::<&str>::new());
        let excluded_inner = scan_vault(
            &root,
            Some(&VaultRelPath::parse("templates/tpl.md").unwrap()),
        )
        .unwrap();
        assert_eq!(rel_paths(&excluded_inner.files), Vec::<&str>::new());

        // Hidden file and non-.md file return empty
        assert_eq!(
            rel_paths(
                &scan_vault(&root, Some(&VaultRelPath::parse(".hidden.md").unwrap()))
                    .unwrap()
                    .files
            ),
            Vec::<&str>::new()
        );
        assert_eq!(
            rel_paths(
                &scan_vault(&root, Some(&VaultRelPath::parse("README.txt").unwrap()))
                    .unwrap()
                    .files
            ),
            Vec::<&str>::new()
        );

        // Root scope equals full scan
        assert_eq!(
            scan_vault(&root, Some(&VaultRelPath::root())).unwrap(),
            scan_vault(&root, None).unwrap()
        );

        // Non-existent scope returns StoreError::Io(NotFound)
        let err = scan_vault(
            &root,
            Some(&VaultRelPath::parse("projects/missing.md").unwrap()),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::Io { ref source, .. } if source.kind() == ErrorKind::NotFound
            ),
            "expected Io(NotFound), got {err:?}"
        );
    }
}
