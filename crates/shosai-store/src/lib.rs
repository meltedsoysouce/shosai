//! Filesystem boundary layer for Shosai (`shosai-store`).

pub mod atomic;
pub mod error;
pub mod scan;
pub mod search;
pub mod vault;

/// Re-exported core crate version for workspace linkage verification.
#[must_use]
pub const fn core_version() -> &'static str {
    shosai_core::version()
}
