//! `shosai.toml` schema, cascading resolution, validation, and provenance tracking.

use std::collections::HashSet;
use std::fmt;

use globset::{Glob, GlobSet, GlobSetBuilder};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::path::VaultRelPath;
use crate::time::{
    DurationSpec, TimeError, format_utc_seconds, parse_rfc3339_timestamp, parse_strict_date,
};

/// Standard configuration file name.
pub const CONFIG_FILE_NAME: &str = "shosai.toml";

/// Errors returned while parsing, merging, or validating `shosai.toml` configurations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// Failed to parse TOML syntax or encountered an unknown key / type mismatch.
    #[error("failed to parse config {source_path}: {message}")]
    Parse {
        /// Vault-relative path (or label) of the config file.
        source_path: String,
        /// Parser error detail.
        message: String,
    },

    /// No configuration layers were provided.
    #[error(
        "no shosai.toml layers provided; root shosai.toml with [vault] root = true is required"
    )]
    EmptyLayers,

    /// Root configuration does not set `[vault] root = true`.
    #[error("root config {source_path} must declare `[vault] root = true`")]
    MissingVaultRoot {
        /// Path of the root config file.
        source_path: String,
    },

    /// A subdirectory configuration declared `[vault] root = true`.
    #[error("nested `[vault] root = true` is not allowed in subdirectory config {source_path}")]
    NestedVaultRoot {
        /// Path of the offending subdirectory config file.
        source_path: String,
    },

    /// Invalid glob pattern inside `[exclude].paths`.
    #[error("invalid exclude glob pattern {pattern:?} in {source_path}: {reason}")]
    InvalidExcludePattern {
        /// Path of the config file defining the pattern.
        source_path: String,
        /// The offending glob pattern.
        pattern: String,
        /// Underlying glob error reason.
        reason: String,
    },

    /// Invalid duration in `[freshness]`.
    #[error("invalid freshness.{key} in {source_path}: {err}")]
    InvalidDuration {
        /// Path of the config file.
        source_path: String,
        /// Setting key name (`ttl` or `fallback_ttl`).
        key: &'static str,
        /// Underlying time error.
        err: TimeError,
    },

    /// A newly introduced field definition omitted `type`.
    #[error("frontmatter field {field:?} in {source_path} is missing required `type` property")]
    MissingFieldType {
        /// Field name.
        field: String,
        /// Config file path.
        source_path: String,
    },

    /// `values` was required (for `enum` or `array` of `enum`) but missing or empty.
    #[error(
        "frontmatter field {field:?} requires a non-empty `values` list (defined in {source_path})"
    )]
    MissingEnumValues {
        /// Field name.
        field: String,
        /// Config source of the field `type` or `item_type`.
        source_path: String,
    },

    /// `values` contained duplicate entries.
    #[error("frontmatter field {field:?} has duplicate enum value {duplicate:?} in {source_path}")]
    DuplicateEnumValue {
        /// Field name.
        field: String,
        /// Duplicate value.
        duplicate: String,
        /// Config source of `values`.
        source_path: String,
    },

    /// `values` was specified on a non-enum field.
    #[error(
        "frontmatter field {field:?} cannot specify `values` for its resolved type (set in {source_path})"
    )]
    UnexpectedEnumValues {
        /// Field name.
        field: String,
        /// Config source of `values`.
        source_path: String,
    },

    /// `item_type` was specified on a non-array field.
    #[error(
        "frontmatter field {field:?} cannot specify `item_type` when type is not `array` (set in {source_path})"
    )]
    UnexpectedItemType {
        /// Field name.
        field: String,
        /// Config source of `item_type`.
        source_path: String,
    },

    /// `default` value does not conform to the resolved field type or enum values.
    #[error(
        "invalid default value for frontmatter field {field:?} (set in {source_path}): {reason}"
    )]
    InvalidFieldDefault {
        /// Field name.
        field: String,
        /// Config source of `default`.
        source_path: String,
        /// Validation failure explanation.
        reason: String,
    },
}

/// Origin of an effective configuration setting for `config explain`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConfigSource {
    /// Engine built-in default value (`<built-in>`).
    BuiltIn,
    /// Value defined in a specific `shosai.toml` file (vault-relative path).
    File(VaultRelPath),
}

impl ConfigSource {
    /// Returns the vault-relative directory containing this config file, or `None` for built-ins.
    #[must_use]
    pub fn dir(&self) -> Option<VaultRelPath> {
        match self {
            Self::BuiltIn => None,
            Self::File(path) => path.parent(),
        }
    }

    /// Returns the display string (`"<built-in>"` or vault-relative path).
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::BuiltIn => "<built-in>",
            Self::File(path) => path.as_str(),
        }
    }
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ConfigSource {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// A resolved configuration value paired with its provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tracked<T> {
    /// Effective value.
    pub value: T,
    /// Source that provided this value.
    pub source: ConfigSource,
}

impl<T> Tracked<T> {
    /// Creates a tracked built-in value.
    #[must_use]
    pub const fn built_in(value: T) -> Self {
        Self {
            value,
            source: ConfigSource::BuiltIn,
        }
    }

    /// Creates a tracked value originating from a `shosai.toml` file.
    #[must_use]
    pub const fn file(value: T, path: VaultRelPath) -> Self {
        Self {
            value,
            source: ConfigSource::File(path),
        }
    }
}

/// Policy for handling frontmatter keys not declared in `[frontmatter.fields]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnknownFieldsPolicy {
    /// Permit unknown fields silently.
    Allow,
    /// Emit a warning (`SHS103`).
    Warn,
    /// Emit an error (`SHS103`).
    Error,
}

impl fmt::Display for UnknownFieldsPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Allow => "allow",
            Self::Warn => "warn",
            Self::Error => "error",
        };
        f.write_str(s)
    }
}

/// Requirement severity for a frontmatter field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RequiredLevel {
    /// Missing or empty value produces an error (`SHS101`).
    Error,
    /// Missing or empty value produces a warning (`SHS101`).
    Warn,
    /// Field is optional.
    Off,
}

impl fmt::Display for RequiredLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Off => "off",
        };
        f.write_str(s)
    }
}

/// Supported frontmatter field types (spec §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    /// UTF-8 string.
    String,
    /// 64-bit signed integer.
    Integer,
    /// Floating-point number (accepts integer or float).
    Float,
    /// Boolean (`true` / `false`).
    Boolean,
    /// Strict `YYYY-MM-DD` date string.
    Date,
    /// RFC 3339 datetime string with timezone offset.
    Datetime,
    /// String constrained to `values`.
    Enum,
    /// YAML sequence (flat list of scalars).
    Array,
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Float => "float",
            Self::Boolean => "boolean",
            Self::Date => "date",
            Self::Datetime => "datetime",
            Self::Enum => "enum",
            Self::Array => "array",
        };
        f.write_str(s)
    }
}

/// Supported scalar element types for `type = "array"` (`item_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemType {
    /// String element.
    String,
    /// Integer element.
    Integer,
    /// Float (or integer) element.
    Float,
    /// Boolean element.
    Boolean,
    /// Strict `YYYY-MM-DD` date element.
    Date,
    /// RFC 3339 datetime element.
    Datetime,
    /// String element constrained to `values`.
    Enum,
}

impl fmt::Display for ItemType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Float => "float",
            Self::Boolean => "boolean",
            Self::Date => "date",
            Self::Datetime => "datetime",
            Self::Enum => "enum",
        };
        f.write_str(s)
    }
}

/// Validated scalar value allowed inside an array default.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum DefaultScalar {
    /// String (also used for validated `date`, `datetime`, and `enum` values).
    String(String),
    /// 64-bit signed integer.
    Integer(i64),
    /// Floating-point number.
    Float(f64),
    /// Boolean value.
    Boolean(bool),
}

impl fmt::Display for DefaultScalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(s) => write!(f, "{s:?}"),
            Self::Integer(i) => write!(f, "{i}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Boolean(b) => write!(f, "{b}"),
        }
    }
}

/// Validated default value for a frontmatter field.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum DefaultValue {
    /// String value.
    String(String),
    /// Integer value.
    Integer(i64),
    /// Float value.
    Float(f64),
    /// Boolean value.
    Boolean(bool),
    /// Validated `YYYY-MM-DD` date string.
    Date(String),
    /// Validated UTC RFC 3339 datetime string (`YYYY-MM-DDTHH:MM:SSZ`).
    Datetime(String),
    /// Validated flat scalar array.
    Array(Vec<DefaultScalar>),
}

impl fmt::Display for DefaultValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(s) | Self::Date(s) | Self::Datetime(s) => write!(f, "{s:?}"),
            Self::Integer(i) => write!(f, "{i}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Boolean(b) => write!(f, "{b}"),
            Self::Array(items) => {
                f.write_str("[")?;
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
        }
    }
}

/// Raw deserialized representation of a single `shosai.toml` file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawConfig {
    /// `[vault]` section.
    pub vault: Option<RawVaultSection>,
    /// `[exclude]` section.
    pub exclude: Option<RawExcludeSection>,
    /// `[lint]` section.
    pub lint: Option<RawLintSection>,
    /// `[freshness]` section.
    pub freshness: Option<RawFreshnessSection>,
    /// `[search]` section.
    pub search: Option<RawSearchSection>,
    /// `[frontmatter]` section.
    pub frontmatter: Option<RawFrontmatterSection>,
}

impl RawConfig {
    /// Parses a `shosai.toml` string with strict unknown-field rejection.
    ///
    /// # Errors
    /// Returns [`ConfigError::Parse`] if TOML syntax is invalid or contains unknown keys / wrong types.
    pub fn parse_str(toml_str: &str, source_label: &str) -> Result<Self, ConfigError> {
        toml::from_str(toml_str).map_err(|err| ConfigError::Parse {
            source_path: source_label.to_owned(),
            message: err.to_string(),
        })
    }

    /// Returns `true` if this config declares `[vault] root = true`.
    #[must_use]
    pub fn is_vault_root(&self) -> bool {
        self.vault.as_ref().and_then(|v| v.root).unwrap_or(false)
    }
}

/// Raw `[vault]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawVaultSection {
    /// Marks this directory as the vault root when `true`.
    pub root: Option<bool>,
}

/// Raw `[exclude]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawExcludeSection {
    /// Glob patterns relative to the directory containing this `shosai.toml`.
    pub paths: Option<Vec<String>>,
}

/// Raw `[lint]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawLintSection {
    /// Handling of unknown frontmatter fields.
    pub unknown_fields: Option<UnknownFieldsPolicy>,
    /// Whether OKF v0.3 conformance checks are enabled.
    pub okf_conformance: Option<bool>,
    /// Whether OKF v0.3 standard keys are treated as known for `unknown_fields`.
    pub allow_okf_standard_fields: Option<bool>,
}

/// Raw `[freshness]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawFreshnessSection {
    /// Default TTL duration string (e.g. `"30d"`).
    pub ttl: Option<String>,
    /// Fallback TTL when fixing notes without `created_at` (e.g. `"0d"`).
    pub fallback_ttl: Option<String>,
}

/// Raw `[search]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawSearchSection {
    /// Status values considered active/current by default.
    pub active_statuses: Option<Vec<String>>,
    /// Whether notes missing `status` are visible by default.
    pub allow_missing_status: Option<bool>,
}

/// Raw `[frontmatter]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawFrontmatterSection {
    /// Ordered map of top-level frontmatter field definitions.
    pub fields: Option<IndexMap<String, RawFieldConfig>>,
}

/// Raw `[frontmatter.fields.<name>]` definition.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawFieldConfig {
    /// Field data type (may be omitted when partially overriding an inherited field).
    #[serde(rename = "type")]
    pub field_type: Option<FieldType>,
    /// Required check level.
    pub required: Option<RequiredLevel>,
    /// Default value (validated against the final resolved type).
    pub default: Option<toml::Value>,
    /// Enum allowed values.
    pub values: Option<Vec<String>>,
    /// Array element scalar type.
    pub item_type: Option<ItemType>,
}

/// A parsed configuration layer paired with its vault-relative path.
#[derive(Debug, Clone)]
pub struct ConfigLayer {
    /// Vault-relative path to this `shosai.toml` (e.g. `"shosai.toml"` or `"projects/shosai.toml"`).
    pub source: VaultRelPath,
    /// Parsed raw config contents.
    pub config: RawConfig,
}

/// Resolved `[exclude]` section.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExcludeConfig {
    /// Glob patterns evaluated relative to `paths.source.dir()`.
    pub paths: Tracked<Vec<String>>,
}

/// Resolved `[lint]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LintConfig {
    /// Handling of unknown frontmatter keys.
    pub unknown_fields: Tracked<UnknownFieldsPolicy>,
    /// Whether OKF v0.3 conformance checks are enabled.
    pub okf_conformance: Tracked<bool>,
    /// Whether OKF v0.3 standard keys are exempt from `unknown_fields`.
    pub allow_okf_standard_fields: Tracked<bool>,
}

/// Resolved `[freshness]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FreshnessConfig {
    /// Default validity duration for `new` / `renew` / `created_at` backfill.
    pub ttl: Tracked<DurationSpec>,
    /// Fallback validity duration from first fix when `created_at` is absent.
    pub fallback_ttl: Tracked<DurationSpec>,
}

/// Resolved `[search]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchConfig {
    /// Status values considered active by default.
    pub active_statuses: Tracked<Vec<String>>,
    /// Whether notes without `status` are visible by default.
    pub allow_missing_status: Tracked<bool>,
}

/// Resolved `[frontmatter.fields.<name>]` definition with per-property provenance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldConfig {
    /// Resolved field type.
    #[serde(rename = "type")]
    pub field_type: Tracked<FieldType>,
    /// Resolved required check level.
    pub required: Tracked<RequiredLevel>,
    /// Optional default value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Tracked<DefaultValue>>,
    /// Optional enum allowed values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Tracked<Vec<String>>>,
    /// Optional array item type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_type: Option<Tracked<ItemType>>,
}

/// Resolved `[frontmatter]` section.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrontmatterConfig {
    /// Field definitions preserving inheritance and declaration order.
    pub fields: IndexMap<String, FieldConfig>,
}

/// Fully cascaded and validated effective configuration for a target directory.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedConfig {
    /// Vault-relative paths of `shosai.toml` layers applied, shallow to deep.
    pub layers: Vec<VaultRelPath>,
    /// Effective `[exclude]` settings.
    pub exclude: ExcludeConfig,
    /// Effective `[lint]` settings.
    pub lint: LintConfig,
    /// Effective `[freshness]` settings.
    pub freshness: FreshnessConfig,
    /// Effective `[search]` settings.
    pub search: SearchConfig,
    /// Effective `[frontmatter]` settings.
    pub frontmatter: FrontmatterConfig,
    #[serde(skip)]
    exclude_matcher: GlobSet,
}

impl ResolvedConfig {
    /// Checks whether a vault-relative path matches the effective `[exclude].paths` patterns.
    ///
    /// Patterns are evaluated relative to the directory containing the `shosai.toml`
    /// that defined the effective `exclude.paths` list (spec §2.2 & §3.3).
    #[must_use]
    pub fn is_excluded(&self, candidate: &VaultRelPath) -> bool {
        if self.exclude.paths.value.is_empty() {
            return false;
        }
        let base_dir = self
            .exclude
            .paths
            .source
            .dir()
            .unwrap_or_else(VaultRelPath::root);
        let Some(rel) = candidate.strip_prefix_dir(&base_dir) else {
            return false;
        };
        if rel.is_empty() {
            return false;
        }
        self.exclude_matcher.is_match(rel)
    }
}

/// Internal working field state while cascading layers before final type validation.
struct WorkingField {
    field_type: Tracked<FieldType>,
    required: Tracked<RequiredLevel>,
    raw_default: Option<Tracked<toml::Value>>,
    values: Option<Tracked<Vec<String>>>,
    item_type: Option<Tracked<ItemType>>,
}

/// Resolves a shallow-to-deep sequence of `shosai.toml` layers starting from the
/// built-in OKF minimal defaults (spec §3.2 & §3.3).
///
/// # Errors
/// Returns [`ConfigError`] if root validation fails, nested `root = true` is detected,
/// any duration/glob is invalid, or any merged field definition fails schema validation.
pub fn resolve_config(layers: &[ConfigLayer]) -> Result<ResolvedConfig, ConfigError> {
    let Some(root_layer) = layers.first() else {
        return Err(ConfigError::EmptyLayers);
    };

    if !root_layer.config.is_vault_root() {
        return Err(ConfigError::MissingVaultRoot {
            source_path: root_layer.source.as_str().to_owned(),
        });
    }

    for sub in &layers[1..] {
        if sub.config.is_vault_root() {
            return Err(ConfigError::NestedVaultRoot {
                source_path: sub.source.as_str().to_owned(),
            });
        }
    }

    let mut acc = ConfigAccumulator::built_in();
    let mut applied_layers = Vec::with_capacity(layers.len());

    for layer in layers {
        applied_layers.push(layer.source.clone());
        acc.apply_layer(layer)?;
    }

    acc.finalize(applied_layers)
}

struct ConfigAccumulator {
    exclude_paths: Tracked<Vec<String>>,
    lint_unknown_fields: Tracked<UnknownFieldsPolicy>,
    lint_okf_conformance: Tracked<bool>,
    lint_allow_okf_standard: Tracked<bool>,
    freshness_ttl: Tracked<DurationSpec>,
    freshness_fallback_ttl: Tracked<DurationSpec>,
    search_active_statuses: Tracked<Vec<String>>,
    search_allow_missing_status: Tracked<bool>,
    working_fields: IndexMap<String, WorkingField>,
}

impl ConfigAccumulator {
    fn built_in() -> Self {
        Self {
            exclude_paths: Tracked::built_in(Vec::new()),
            lint_unknown_fields: Tracked::built_in(UnknownFieldsPolicy::Allow),
            lint_okf_conformance: Tracked::built_in(true),
            lint_allow_okf_standard: Tracked::built_in(true),
            freshness_ttl: Tracked::built_in(DurationSpec::from_known("30d", 30 * 86_400)),
            freshness_fallback_ttl: Tracked::built_in(DurationSpec::from_known("0d", 0)),
            search_active_statuses: Tracked::built_in(vec![
                "draft".to_owned(),
                "stable".to_owned(),
            ]),
            search_allow_missing_status: Tracked::built_in(true),
            working_fields: built_in_fields(),
        }
    }

    fn apply_layer(&mut self, layer: &ConfigLayer) -> Result<(), ConfigError> {
        let src = &layer.source;

        if let Some(exclude) = &layer.config.exclude
            && let Some(paths) = &exclude.paths
        {
            // Validate patterns immediately so invalid parent globs cannot be silently hidden.
            let _ = compile_exclude_globs(paths, src.as_str())?;
            self.exclude_paths = Tracked::file(paths.clone(), src.clone());
        }

        if let Some(lint) = &layer.config.lint {
            if let Some(policy) = lint.unknown_fields {
                self.lint_unknown_fields = Tracked::file(policy, src.clone());
            }
            if let Some(okf) = lint.okf_conformance {
                self.lint_okf_conformance = Tracked::file(okf, src.clone());
            }
            if let Some(allow_std) = lint.allow_okf_standard_fields {
                self.lint_allow_okf_standard = Tracked::file(allow_std, src.clone());
            }
        }

        if let Some(freshness) = &layer.config.freshness {
            if let Some(raw_ttl) = &freshness.ttl {
                let parsed =
                    DurationSpec::parse(raw_ttl).map_err(|err| ConfigError::InvalidDuration {
                        source_path: src.as_str().to_owned(),
                        key: "ttl",
                        err,
                    })?;
                self.freshness_ttl = Tracked::file(parsed, src.clone());
            }
            if let Some(raw_fallback) = &freshness.fallback_ttl {
                let parsed = DurationSpec::parse(raw_fallback).map_err(|err| {
                    ConfigError::InvalidDuration {
                        source_path: src.as_str().to_owned(),
                        key: "fallback_ttl",
                        err,
                    }
                })?;
                self.freshness_fallback_ttl = Tracked::file(parsed, src.clone());
            }
        }

        if let Some(search) = &layer.config.search {
            if let Some(statuses) = &search.active_statuses {
                self.search_active_statuses = Tracked::file(statuses.clone(), src.clone());
            }
            if let Some(allow_missing) = search.allow_missing_status {
                self.search_allow_missing_status = Tracked::file(allow_missing, src.clone());
            }
        }

        if let Some(frontmatter) = &layer.config.frontmatter
            && let Some(fields) = &frontmatter.fields
        {
            merge_fields(&mut self.working_fields, fields, src)?;
        }

        Ok(())
    }

    fn finalize(self, layers: Vec<VaultRelPath>) -> Result<ResolvedConfig, ConfigError> {
        let exclude_matcher = compile_exclude_globs(
            &self.exclude_paths.value,
            self.exclude_paths.source.as_str(),
        )?;
        let resolved_fields = finalize_fields(self.working_fields)?;

        Ok(ResolvedConfig {
            layers,
            exclude: ExcludeConfig {
                paths: self.exclude_paths,
            },
            lint: LintConfig {
                unknown_fields: self.lint_unknown_fields,
                okf_conformance: self.lint_okf_conformance,
                allow_okf_standard_fields: self.lint_allow_okf_standard,
            },
            freshness: FreshnessConfig {
                ttl: self.freshness_ttl,
                fallback_ttl: self.freshness_fallback_ttl,
            },
            search: SearchConfig {
                active_statuses: self.search_active_statuses,
                allow_missing_status: self.search_allow_missing_status,
            },
            frontmatter: FrontmatterConfig {
                fields: resolved_fields,
            },
            exclude_matcher,
        })
    }
}

fn built_in_fields() -> IndexMap<String, WorkingField> {
    let mut fields = IndexMap::new();
    fields.insert(
        "type".to_owned(),
        WorkingField {
            field_type: Tracked::built_in(FieldType::String),
            required: Tracked::built_in(RequiredLevel::Warn),
            raw_default: Some(Tracked::built_in(toml::Value::String("Note".to_owned()))),
            values: None,
            item_type: None,
        },
    );
    fields.insert(
        "title".to_owned(),
        WorkingField {
            field_type: Tracked::built_in(FieldType::String),
            required: Tracked::built_in(RequiredLevel::Off),
            raw_default: None,
            values: None,
            item_type: None,
        },
    );
    fields.insert(
        "description".to_owned(),
        WorkingField {
            field_type: Tracked::built_in(FieldType::String),
            required: Tracked::built_in(RequiredLevel::Off),
            raw_default: None,
            values: None,
            item_type: None,
        },
    );
    fields.insert(
        "status".to_owned(),
        WorkingField {
            field_type: Tracked::built_in(FieldType::Enum),
            required: Tracked::built_in(RequiredLevel::Off),
            raw_default: None,
            values: Some(Tracked::built_in(vec![
                "draft".to_owned(),
                "stable".to_owned(),
                "deprecated".to_owned(),
            ])),
            item_type: None,
        },
    );
    fields.insert(
        "stale_after".to_owned(),
        WorkingField {
            field_type: Tracked::built_in(FieldType::Datetime),
            required: Tracked::built_in(RequiredLevel::Off),
            raw_default: None,
            values: None,
            item_type: None,
        },
    );
    fields
}

fn merge_fields(
    working: &mut IndexMap<String, WorkingField>,
    incoming: &IndexMap<String, RawFieldConfig>,
    src: &VaultRelPath,
) -> Result<(), ConfigError> {
    for (name, raw) in incoming {
        if let Some(existing) = working.get_mut(name) {
            if let Some(new_type) = raw.field_type {
                if existing.field_type.value != new_type {
                    // Spec §3.3: when a child changes `type`, clear inherited
                    // `default` / `values` / `item_type` and only take what the child sets.
                    existing.raw_default = None;
                    existing.values = None;
                    existing.item_type = None;
                }
                existing.field_type = Tracked::file(new_type, src.clone());
            }
            if let Some(req) = raw.required {
                existing.required = Tracked::file(req, src.clone());
            }
            if let Some(vals) = &raw.values {
                existing.values = Some(Tracked::file(vals.clone(), src.clone()));
            }
            if let Some(item_type) = raw.item_type {
                existing.item_type = Some(Tracked::file(item_type, src.clone()));
            }
            if let Some(def) = &raw.default {
                existing.raw_default = Some(Tracked::file(def.clone(), src.clone()));
            }
        } else {
            let Some(field_type) = raw.field_type else {
                return Err(ConfigError::MissingFieldType {
                    field: name.clone(),
                    source_path: src.as_str().to_owned(),
                });
            };
            let required = raw.required.map_or_else(
                || Tracked::built_in(RequiredLevel::Off),
                |r| Tracked::file(r, src.clone()),
            );
            working.insert(
                name.clone(),
                WorkingField {
                    field_type: Tracked::file(field_type, src.clone()),
                    required,
                    raw_default: raw
                        .default
                        .as_ref()
                        .map(|d| Tracked::file(d.clone(), src.clone())),
                    values: raw
                        .values
                        .as_ref()
                        .map(|v| Tracked::file(v.clone(), src.clone())),
                    item_type: raw.item_type.map(|it| Tracked::file(it, src.clone())),
                },
            );
        }
    }
    Ok(())
}

fn finalize_fields(
    working: IndexMap<String, WorkingField>,
) -> Result<IndexMap<String, FieldConfig>, ConfigError> {
    let mut resolved = IndexMap::with_capacity(working.len());

    for (name, field) in working {
        let ftype = field.field_type.value;
        let item_type = field.item_type.as_ref().map(|t| t.value);

        // Validate `item_type` applicability.
        if ftype != FieldType::Array
            && let Some(it) = &field.item_type
        {
            return Err(ConfigError::UnexpectedItemType {
                field: name,
                source_path: it.source.as_str().to_owned(),
            });
        }

        // Validate `values` applicability and contents.
        let requires_values = ftype == FieldType::Enum
            || (ftype == FieldType::Array && item_type == Some(ItemType::Enum));
        if requires_values {
            let Some(vals) = &field.values else {
                let origin = field
                    .item_type
                    .as_ref()
                    .map_or_else(|| field.field_type.source.as_str(), |it| it.source.as_str());
                return Err(ConfigError::MissingEnumValues {
                    field: name,
                    source_path: origin.to_owned(),
                });
            };
            if vals.value.is_empty() {
                return Err(ConfigError::MissingEnumValues {
                    field: name,
                    source_path: vals.source.as_str().to_owned(),
                });
            }
            let mut seen = HashSet::with_capacity(vals.value.len());
            for v in &vals.value {
                if !seen.insert(v.as_str()) {
                    return Err(ConfigError::DuplicateEnumValue {
                        field: name,
                        duplicate: v.clone(),
                        source_path: vals.source.as_str().to_owned(),
                    });
                }
            }
        } else if let Some(vals) = &field.values {
            return Err(ConfigError::UnexpectedEnumValues {
                field: name,
                source_path: vals.source.as_str().to_owned(),
            });
        }

        let allowed_values = field.values.as_ref().map(|v| v.value.as_slice());

        let validated_default = match field.raw_default {
            Some(raw_def) => {
                let converted = validate_default_value(
                    &name,
                    &raw_def.value,
                    ftype,
                    item_type,
                    allowed_values,
                    raw_def.source.as_str(),
                )?;
                Some(Tracked {
                    value: converted,
                    source: raw_def.source,
                })
            }
            None => None,
        };

        resolved.insert(
            name,
            FieldConfig {
                field_type: field.field_type,
                required: field.required,
                default: validated_default,
                values: field.values,
                item_type: field.item_type,
            },
        );
    }

    Ok(resolved)
}

fn validate_default_value(
    field: &str,
    raw: &toml::Value,
    field_type: FieldType,
    item_type: Option<ItemType>,
    allowed_values: Option<&[String]>,
    source_path: &str,
) -> Result<DefaultValue, ConfigError> {
    let err = |reason: String| ConfigError::InvalidFieldDefault {
        field: field.to_owned(),
        source_path: source_path.to_owned(),
        reason,
    };

    match field_type {
        FieldType::String => match raw {
            toml::Value::String(s) => Ok(DefaultValue::String(s.clone())),
            other => Err(err(format!("expected string, got {}", other.type_str()))),
        },
        FieldType::Integer => match raw {
            toml::Value::Integer(i) => Ok(DefaultValue::Integer(*i)),
            other => Err(err(format!("expected integer, got {}", other.type_str()))),
        },
        FieldType::Float => match raw {
            toml::Value::Float(v) => Ok(DefaultValue::Float(*v)),
            #[expect(
                clippy::cast_precision_loss,
                reason = "Spec §4.2 accepts integer literals for float fields."
            )]
            toml::Value::Integer(i) => Ok(DefaultValue::Float(*i as f64)),
            other => Err(err(format!("expected float, got {}", other.type_str()))),
        },
        FieldType::Boolean => match raw {
            toml::Value::Boolean(b) => Ok(DefaultValue::Boolean(*b)),
            other => Err(err(format!("expected boolean, got {}", other.type_str()))),
        },
        FieldType::Date => match raw {
            toml::Value::String(s) => {
                parse_strict_date(s).map_err(|e| err(e.to_string()))?;
                Ok(DefaultValue::Date(s.clone()))
            }
            other => Err(err(format!(
                "expected YYYY-MM-DD string, got {}",
                other.type_str()
            ))),
        },
        FieldType::Datetime => match raw {
            toml::Value::String(s) => {
                let ts = parse_rfc3339_timestamp(s).map_err(|e| err(e.to_string()))?;
                Ok(DefaultValue::Datetime(format_utc_seconds(ts)))
            }
            other => Err(err(format!(
                "expected RFC 3339 datetime string, got {}",
                other.type_str()
            ))),
        },
        FieldType::Enum => match raw {
            toml::Value::String(s) => {
                if allowed_values.is_some_and(|vals| vals.iter().any(|v| v == s)) {
                    Ok(DefaultValue::String(s.clone()))
                } else {
                    Err(err(format!("value {s:?} is not in allowed enum values")))
                }
            }
            other => Err(err(format!(
                "expected enum string, got {}",
                other.type_str()
            ))),
        },
        FieldType::Array => match raw {
            toml::Value::Array(items) => {
                let mut converted = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let scalar = validate_array_item(
                        field,
                        idx,
                        item,
                        item_type,
                        allowed_values,
                        source_path,
                    )?;
                    converted.push(scalar);
                }
                Ok(DefaultValue::Array(converted))
            }
            other => Err(err(format!("expected array, got {}", other.type_str()))),
        },
    }
}

fn validate_array_item(
    field: &str,
    index: usize,
    raw: &toml::Value,
    item_type: Option<ItemType>,
    allowed_values: Option<&[String]>,
    source_path: &str,
) -> Result<DefaultScalar, ConfigError> {
    let err = |reason: String| ConfigError::InvalidFieldDefault {
        field: field.to_owned(),
        source_path: source_path.to_owned(),
        reason: format!("array element [{index}]: {reason}"),
    };

    match item_type {
        None => match raw {
            toml::Value::String(s) => Ok(DefaultScalar::String(s.clone())),
            toml::Value::Integer(i) => Ok(DefaultScalar::Integer(*i)),
            toml::Value::Float(v) => Ok(DefaultScalar::Float(*v)),
            toml::Value::Boolean(b) => Ok(DefaultScalar::Boolean(*b)),
            other => Err(err(format!(
                "expected scalar value, got {}",
                other.type_str()
            ))),
        },
        Some(ItemType::String) => match raw {
            toml::Value::String(s) => Ok(DefaultScalar::String(s.clone())),
            other => Err(err(format!("expected string, got {}", other.type_str()))),
        },
        Some(ItemType::Integer) => match raw {
            toml::Value::Integer(i) => Ok(DefaultScalar::Integer(*i)),
            other => Err(err(format!("expected integer, got {}", other.type_str()))),
        },
        Some(ItemType::Float) => match raw {
            toml::Value::Float(v) => Ok(DefaultScalar::Float(*v)),
            #[expect(
                clippy::cast_precision_loss,
                reason = "Spec §4.2 accepts integer literals for float fields."
            )]
            toml::Value::Integer(i) => Ok(DefaultScalar::Float(*i as f64)),
            other => Err(err(format!("expected float, got {}", other.type_str()))),
        },
        Some(ItemType::Boolean) => match raw {
            toml::Value::Boolean(b) => Ok(DefaultScalar::Boolean(*b)),
            other => Err(err(format!("expected boolean, got {}", other.type_str()))),
        },
        Some(ItemType::Date) => match raw {
            toml::Value::String(s) => {
                parse_strict_date(s).map_err(|e| err(e.to_string()))?;
                Ok(DefaultScalar::String(s.clone()))
            }
            other => Err(err(format!(
                "expected YYYY-MM-DD string, got {}",
                other.type_str()
            ))),
        },
        Some(ItemType::Datetime) => match raw {
            toml::Value::String(s) => {
                let ts = parse_rfc3339_timestamp(s).map_err(|e| err(e.to_string()))?;
                Ok(DefaultScalar::String(format_utc_seconds(ts)))
            }
            other => Err(err(format!(
                "expected RFC 3339 datetime string, got {}",
                other.type_str()
            ))),
        },
        Some(ItemType::Enum) => match raw {
            toml::Value::String(s) => {
                if allowed_values.is_some_and(|vals| vals.iter().any(|v| v == s)) {
                    Ok(DefaultScalar::String(s.clone()))
                } else {
                    Err(err(format!("value {s:?} is not in allowed enum values")))
                }
            }
            other => Err(err(format!(
                "expected enum string, got {}",
                other.type_str()
            ))),
        },
    }
}

fn compile_exclude_globs(patterns: &[String], source_path: &str) -> Result<GlobSet, ConfigError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        if pattern.trim().is_empty() {
            return Err(ConfigError::InvalidExcludePattern {
                source_path: source_path.to_owned(),
                pattern: pattern.clone(),
                reason: "glob pattern must not be empty".to_owned(),
            });
        }
        let glob = Glob::new(pattern).map_err(|err| ConfigError::InvalidExcludePattern {
            source_path: source_path.to_owned(),
            pattern: pattern.clone(),
            reason: err.to_string(),
        })?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|err| ConfigError::InvalidExcludePattern {
            source_path: source_path.to_owned(),
            pattern: patterns.join(", "),
            reason: err.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(path: &str, toml_str: &str) -> ConfigLayer {
        let rel = VaultRelPath::parse(path).unwrap();
        let cfg = RawConfig::parse_str(toml_str, path).unwrap();
        ConfigLayer {
            source: rel,
            config: cfg,
        }
    }

    #[test]
    fn minimal_root_uses_builtin_defaults() {
        let resolved = resolve_config(&[layer("shosai.toml", "[vault]\nroot = true\n")]).unwrap();

        assert_eq!(
            resolved.lint.unknown_fields.value,
            UnknownFieldsPolicy::Allow
        );
        assert_eq!(resolved.lint.unknown_fields.source, ConfigSource::BuiltIn);
        assert!(resolved.lint.okf_conformance.value);
        assert!(resolved.lint.allow_okf_standard_fields.value);
        assert_eq!(resolved.freshness.ttl.value.as_str(), "30d");
        assert_eq!(resolved.freshness.fallback_ttl.value.as_str(), "0d");
        assert_eq!(
            resolved.search.active_statuses.value,
            vec!["draft".to_owned(), "stable".to_owned()]
        );
        assert!(resolved.search.allow_missing_status.value);

        let keys: Vec<&str> = resolved
            .frontmatter
            .fields
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec!["type", "title", "description", "status", "stale_after"]
        );

        let type_field = &resolved.frontmatter.fields["type"];
        assert_eq!(type_field.field_type.value, FieldType::String);
        assert_eq!(type_field.required.value, RequiredLevel::Warn);
        assert_eq!(
            type_field.default.as_ref().unwrap().value,
            DefaultValue::String("Note".to_owned())
        );
    }

    #[test]
    fn cascades_three_levels_with_provenance_and_array_replacement() {
        let root = layer(
            "shosai.toml",
            r#"
[vault]
root = true

[exclude]
paths = ["templates/**", "inbox/README.md"]

[lint]
unknown_fields = "warn"

[freshness]
ttl = "90d"
fallback_ttl = "7d"

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = false

[frontmatter.fields.type]
type = "string"
required = "error"
default = "Note"

[frontmatter.fields.status]
required = "warn"
default = "draft"

[frontmatter.fields.owner]
type = "string"
required = "warn"
"#,
        );

        let mid = layer(
            "projects/shosai.toml",
            r#"
[freshness]
ttl = "30d"

[frontmatter.fields.owner]
required = "error"

[frontmatter.fields.priority]
type = "enum"
values = ["low", "high"]
default = "low"
"#,
        );

        let leaf = layer(
            "projects/shosai/shosai.toml",
            r#"
[exclude]
paths = ["drafts/**"]

[search]
active_statuses = ["stable"]

[frontmatter.fields.priority]
type = "integer"
default = 1

[frontmatter.fields.tags]
type = "array"
item_type = "string"
default = ["shosai"]
"#,
        );

        let resolved = resolve_config(&[root, mid, leaf]).unwrap();

        // Scalar cascade & provenance
        assert_eq!(
            resolved.lint.unknown_fields.value,
            UnknownFieldsPolicy::Warn
        );
        assert_eq!(resolved.lint.unknown_fields.source.as_str(), "shosai.toml");
        assert_eq!(resolved.freshness.ttl.value.as_str(), "30d");
        assert_eq!(
            resolved.freshness.ttl.source.as_str(),
            "projects/shosai.toml"
        );
        assert_eq!(resolved.freshness.fallback_ttl.value.as_str(), "7d");
        assert_eq!(
            resolved.freshness.fallback_ttl.source.as_str(),
            "shosai.toml"
        );

        // Array replacement (not merged)
        assert_eq!(resolved.exclude.paths.value, vec!["drafts/**".to_owned()]);
        assert_eq!(
            resolved.exclude.paths.source.as_str(),
            "projects/shosai/shosai.toml"
        );
        assert_eq!(
            resolved.search.active_statuses.value,
            vec!["stable".to_owned()]
        );
        assert_eq!(
            resolved.search.active_statuses.source.as_str(),
            "projects/shosai/shosai.toml"
        );
        assert!(!resolved.search.allow_missing_status.value);
        assert_eq!(
            resolved.search.allow_missing_status.source.as_str(),
            "shosai.toml"
        );

        // Field declaration order: built-in -> root additions -> mid additions -> leaf additions
        let field_names: Vec<&str> = resolved
            .frontmatter
            .fields
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            field_names,
            vec![
                "type",
                "title",
                "description",
                "status",
                "stale_after",
                "owner",
                "priority",
                "tags"
            ]
        );

        // Partial override of inherited field preserves type & values provenance
        let status = &resolved.frontmatter.fields["status"];
        assert_eq!(status.field_type.source, ConfigSource::BuiltIn);
        assert_eq!(
            status.values.as_ref().unwrap().source,
            ConfigSource::BuiltIn
        );
        assert_eq!(status.required.value, RequiredLevel::Warn);
        assert_eq!(status.required.source.as_str(), "shosai.toml");
        assert_eq!(
            status.default.as_ref().unwrap().value,
            DefaultValue::String("draft".to_owned())
        );

        let owner = &resolved.frontmatter.fields["owner"];
        assert_eq!(owner.field_type.source.as_str(), "shosai.toml");
        assert_eq!(owner.required.value, RequiredLevel::Error);
        assert_eq!(owner.required.source.as_str(), "projects/shosai.toml");

        // Type change in leaf clears inherited enum `values` and accepts new integer `default`
        let priority = &resolved.frontmatter.fields["priority"];
        assert_eq!(priority.field_type.value, FieldType::Integer);
        assert_eq!(
            priority.field_type.source.as_str(),
            "projects/shosai/shosai.toml"
        );
        assert!(priority.values.is_none());
        assert_eq!(
            priority.default.as_ref().unwrap().value,
            DefaultValue::Integer(1)
        );

        // Exclude evaluation relative to `projects/shosai`
        assert!(
            resolved.is_excluded(&VaultRelPath::parse("projects/shosai/drafts/wip.md").unwrap())
        );
        assert!(!resolved.is_excluded(&VaultRelPath::parse("templates/a.md").unwrap()));
    }

    #[test]
    fn rejects_unknown_keys_and_nested_root_and_invalid_defaults() {
        let unknown = RawConfig::parse_str("[vault]\nroot = true\nextra = 1\n", "shosai.toml");
        assert!(matches!(unknown, Err(ConfigError::Parse { .. })));

        // Nested root = true
        let nested_err = resolve_config(&[
            layer("shosai.toml", "[vault]\nroot = true\n"),
            layer("sub/shosai.toml", "[vault]\nroot = true\n"),
        ]);
        assert!(matches!(
            nested_err,
            Err(ConfigError::NestedVaultRoot { .. })
        ));

        // Enum values replaced by child invalidates inherited default
        let stale_default_err = resolve_config(&[
            layer(
                "shosai.toml",
                "[vault]\nroot = true\n[frontmatter.fields.status]\ndefault = \"draft\"\n",
            ),
            layer(
                "sub/shosai.toml",
                "[frontmatter.fields.status]\nvalues = [\"active\", \"archived\"]\n",
            ),
        ]);
        assert!(matches!(
            stale_default_err,
            Err(ConfigError::InvalidFieldDefault { .. })
        ));

        // New field missing `type`
        let missing_type_err = resolve_config(&[layer(
            "shosai.toml",
            "[vault]\nroot = true\n[frontmatter.fields.custom]\nrequired = \"warn\"\n",
        )]);
        assert!(matches!(
            missing_type_err,
            Err(ConfigError::MissingFieldType { .. })
        ));

        // Datetime default with offset normalizes to UTC seconds
        let dt_ok = resolve_config(&[layer(
            "shosai.toml",
            "[vault]\nroot = true\n[frontmatter.fields.created_at]\ntype = \"datetime\"\ndefault = \"2026-12-19T09:00:00+09:00\"\n",
        )])
        .unwrap();
        assert_eq!(
            dt_ok.frontmatter.fields["created_at"]
                .default
                .as_ref()
                .unwrap()
                .value,
            DefaultValue::Datetime("2026-12-19T00:00:00Z".to_owned())
        );
    }
}
