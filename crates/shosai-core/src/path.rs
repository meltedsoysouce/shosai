//! Normalized vault-relative POSIX paths (`VaultRelPath`).

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned when constructing or manipulating a [`VaultRelPath`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PathError {
    /// Path contains a Windows-style backslash.
    #[error("vault-relative path must not contain backslashes: {0:?}")]
    ContainsBackslash(String),

    /// Path is absolute (starts with `/`).
    #[error("vault-relative path must not be absolute: {0:?}")]
    Absolute(String),

    /// Path contains an empty segment (e.g. `a//b`).
    #[error("vault-relative path contains empty segment: {0:?}")]
    EmptySegment(String),

    /// Path contains `.` or `..` traversal segments.
    #[error("vault-relative path must not contain '.' or '..' segments: {0:?}")]
    RelativeSegment(String),

    /// Path contains a NUL byte.
    #[error("vault-relative path must not contain NUL bytes")]
    ContainsNul,
}

/// A normalized, vault-relative POSIX path using `/` separators.
///
/// The vault root itself is represented by the empty string `""` ([`VaultRelPath::root`]).
/// Non-root paths never start or end with `/`, never contain `\`, and never contain
/// `.`, `..`, or empty segments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VaultRelPath(String);

impl VaultRelPath {
    /// Returns the vault root path (`""`).
    #[must_use]
    pub const fn root() -> Self {
        Self(String::new())
    }

    /// Parses and validates a vault-relative path.
    ///
    /// Empty string `""` and `"."` both normalize to [`VaultRelPath::root`].
    /// Trailing `/` on a non-root path is trimmed if there are no empty inner segments.
    ///
    /// # Errors
    /// Returns [`PathError`] if the path is absolute, contains backslashes,
    /// contains NUL bytes, or contains `.` / `..` / empty segments.
    pub fn parse(input: &str) -> Result<Self, PathError> {
        if input.contains('\0') {
            return Err(PathError::ContainsNul);
        }
        if input.contains('\\') {
            return Err(PathError::ContainsBackslash(input.to_owned()));
        }
        if input.starts_with('/') {
            return Err(PathError::Absolute(input.to_owned()));
        }
        if input.is_empty() || input == "." {
            return Ok(Self::root());
        }

        let trimmed = input.strip_suffix('/').unwrap_or(input);
        if trimmed.is_empty() {
            return Err(PathError::Absolute(input.to_owned()));
        }

        for segment in trimmed.split('/') {
            if segment.is_empty() {
                return Err(PathError::EmptySegment(input.to_owned()));
            }
            if segment == "." || segment == ".." {
                return Err(PathError::RelativeSegment(input.to_owned()));
            }
        }

        Ok(Self(trimmed.to_owned()))
    }

    /// Returns `true` if this path represents the vault root.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the underlying POSIX path string (`""` for root).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns a human-friendly display form (`"."` for root, otherwise the relative path).
    #[must_use]
    pub fn display_or_dot(&self) -> &str {
        if self.0.is_empty() { "." } else { &self.0 }
    }

    /// Joins a relative path segment (or multi-segment relative path) onto this path.
    ///
    /// # Errors
    /// Returns [`PathError`] if `rel` is not a valid relative path.
    pub fn join(&self, rel: &str) -> Result<Self, PathError> {
        let child = Self::parse(rel)?;
        if self.is_root() {
            return Ok(child);
        }
        if child.is_root() {
            return Ok(self.clone());
        }
        Ok(Self(format!("{}/{}", self.0, child.0)))
    }

    /// Returns the parent directory path, or `None` if this is the vault root.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        if self.is_root() {
            return None;
        }
        match self.0.rsplit_once('/') {
            Some((dir, _)) => Some(Self(dir.to_owned())),
            None => Some(Self::root()),
        }
    }

    /// Returns the final path component, or `None` for the vault root.
    #[must_use]
    pub fn file_name(&self) -> Option<&str> {
        if self.is_root() {
            return None;
        }
        match self.0.rsplit_once('/') {
            Some((_, name)) => Some(name),
            None => Some(&self.0),
        }
    }

    /// Returns every ancestor directory from the vault root down to `self`, inclusive,
    /// in shallow-to-deep order.
    #[must_use]
    pub fn ancestors_from_root(&self) -> Vec<Self> {
        let mut chain = vec![Self::root()];
        if self.is_root() {
            return chain;
        }
        let mut current = String::new();
        for segment in self.0.split('/') {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(segment);
            chain.push(Self(current.clone()));
        }
        chain
    }

    /// Strips a base directory prefix and returns the path relative to `base_dir`.
    ///
    /// Returns `None` if `self` is not inside `base_dir`.
    #[must_use]
    pub fn strip_prefix_dir<'a>(&'a self, base_dir: &Self) -> Option<&'a str> {
        if base_dir.is_root() {
            return Some(&self.0);
        }
        if self.0 == base_dir.0 {
            return Some("");
        }
        self.0
            .strip_prefix(&base_dir.0)
            .and_then(|rest| rest.strip_prefix('/'))
    }
}

impl fmt::Display for VaultRelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for VaultRelPath {
    type Error = PathError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<VaultRelPath> for String {
    fn from(value: VaultRelPath) -> Self {
        value.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_root_and_nested_paths() {
        assert_eq!(VaultRelPath::parse("").unwrap(), VaultRelPath::root());
        assert_eq!(VaultRelPath::parse(".").unwrap(), VaultRelPath::root());

        let nested = VaultRelPath::parse("projects/shosai/").unwrap();
        assert_eq!(nested.as_str(), "projects/shosai");
        assert_eq!(nested.file_name(), Some("shosai"));
        assert_eq!(
            nested.parent().unwrap(),
            VaultRelPath::parse("projects").unwrap()
        );
        assert_eq!(
            nested.ancestors_from_root(),
            vec![
                VaultRelPath::root(),
                VaultRelPath::parse("projects").unwrap(),
                VaultRelPath::parse("projects/shosai").unwrap(),
            ]
        );
    }

    #[test]
    fn rejects_invalid_paths() {
        assert!(matches!(
            VaultRelPath::parse("/abs/path"),
            Err(PathError::Absolute(_))
        ));
        assert!(matches!(
            VaultRelPath::parse("a\\b"),
            Err(PathError::ContainsBackslash(_))
        ));
        assert!(matches!(
            VaultRelPath::parse("a/../b"),
            Err(PathError::RelativeSegment(_))
        ));
        assert!(matches!(
            VaultRelPath::parse("a//b"),
            Err(PathError::EmptySegment(_))
        ));
    }

    #[test]
    fn strips_prefix_dir() {
        let base = VaultRelPath::parse("projects").unwrap();
        let target = VaultRelPath::parse("projects/shosai/spec.md").unwrap();
        let sibling = VaultRelPath::parse("projects2/a.md").unwrap();

        assert_eq!(target.strip_prefix_dir(&base), Some("shosai/spec.md"));
        assert_eq!(base.strip_prefix_dir(&base), Some(""));
        assert_eq!(sibling.strip_prefix_dir(&base), None);
        assert_eq!(
            target.strip_prefix_dir(&VaultRelPath::root()),
            Some("projects/shosai/spec.md")
        );
    }
}
