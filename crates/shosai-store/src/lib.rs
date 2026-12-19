//! Filesystem boundary layer for Shosai (`shosai-store`).

/// Re-exported core crate version for workspace linkage verification.
#[must_use]
pub const fn core_version() -> &'static str {
    shosai_core::version()
}
