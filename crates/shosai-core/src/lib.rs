//! Pure domain layer for Shosai (`shosai-core`).
//!
//! No filesystem I/O, OS path types, or direct system clock access is permitted in this crate.

pub mod config;
pub mod fix;
pub mod frontmatter;
pub mod init;
pub mod lint;
pub mod markdown;
pub mod path;
pub mod time;
pub mod visibility;

/// Crate version string.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert_ne!(version(), "");
    }
}
