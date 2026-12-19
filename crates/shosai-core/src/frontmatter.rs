//! YAML 1.2 frontmatter extraction, lossless DOM parsing, and deterministic serialization.
//!
//! Implements spec §4.1–§4.5 using `saphyr-parser` and `saphyr` (YAML 1.2 Core Schema).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use indexmap::IndexMap;
use saphyr::Scalar;
use saphyr_parser::{Event, Parser, Span};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};

use crate::config::ResolvedConfig;
use crate::time::parse_strict_date;

/// Maximum number of YAML nodes that anchor alias expansion may materialize
/// (guards against billion-laughs payloads).
const ALIAS_NODE_BUDGET: usize = 100_000;

/// All 15 OKF v0.3 standard frontmatter keys (spec §4.3).
pub const OKF_STANDARD_FIELDS: &[&str] = &[
    "okf_version",
    "type",
    "title",
    "description",
    "tags",
    "status",
    "superseded_by",
    "stale_after",
    "generated",
    "verified",
    "sources",
    "parameters",
    "runtime",
    "computation",
    "usage_window",
];

/// Returns `true` if `key` is one of the 15 OKF v0.3 standard frontmatter keys.
#[must_use]
pub fn is_okf_standard_field(key: &str) -> bool {
    OKF_STANDARD_FIELDS.contains(&key)
}

/// Lossless YAML 1.2 value DOM preserving mapping key order.
#[derive(Debug, Clone, PartialEq)]
pub enum YamlValue {
    /// YAML null (`null`, `~`, or empty value).
    Null,
    /// YAML 1.2 boolean (`true` or `false`).
    Bool(bool),
    /// 64-bit signed integer.
    Integer(i64),
    /// 64-bit floating-point number.
    Float(f64),
    /// UTF-8 string scalar.
    String(String),
    /// YAML sequence.
    Array(Vec<YamlValue>),
    /// Ordered YAML mapping with string keys.
    Mapping(IndexMap<String, YamlValue>),
}

impl YamlValue {
    /// Returns the canonical Shosai type name for this YAML value.
    #[must_use]
    pub const fn yaml_type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "boolean",
            Self::Integer(_) => "integer",
            Self::Float(_) => "float",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Mapping(_) => "object",
        }
    }
}

impl Serialize for YamlValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Integer(i) => serializer.serialize_i64(*i),
            Self::Float(f) => serializer.serialize_f64(*f),
            Self::String(s) => serializer.serialize_str(s),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Mapping(map) => {
                let mut m = serializer.serialize_map(Some(map.len()))?;
                for (k, v) in map {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }
    }
}

/// A top-level frontmatter key-value entry paired with its 1-indexed file line number.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontmatterEntry {
    /// Parsed lossless YAML value.
    pub value: YamlValue,
    /// 1-indexed line number of this top-level key in the full note file.
    pub line: usize,
}

/// Parsed top-level frontmatter document preserving declaration order and line numbers.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontmatterDoc {
    /// Ordered top-level frontmatter entries.
    pub entries: IndexMap<String, FrontmatterEntry>,
}

impl FrontmatterDoc {
    /// Projects this document into an ordered map of key names to bare [`YamlValue`]s.
    #[must_use]
    pub fn to_value_map(&self) -> IndexMap<String, YamlValue> {
        self.entries
            .iter()
            .map(|(k, entry)| (k.clone(), entry.value.clone()))
            .collect()
    }
}

/// Classification of YAML frontmatter parse errors (`OKF001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontmatterErrorKind {
    /// Opening `---` line was found without a matching closing `---` line.
    UnclosedDelimiter,
    /// Invalid YAML 1.2 syntax, invalid core-schema tag, unknown alias, or multi-document block.
    SyntaxError,
    /// Frontmatter YAML root node is not a mapping.
    NotAMapping,
    /// A mapping (top-level or nested) contained a duplicate key.
    DuplicateKey {
        /// The duplicated key name.
        key: String,
    },
    /// A mapping (top-level or nested) contained a non-string key.
    NonStringKey,
}

/// Detailed frontmatter parse failure (`OKF001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterParseError {
    /// Structured error category.
    pub kind: FrontmatterErrorKind,
    /// 1-indexed line number in the full file where the error occurred, if known.
    pub line: Option<usize>,
    /// Human-readable diagnostic message.
    pub message: String,
}

impl fmt::Display for FrontmatterParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(f, "line {line}: {}", self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for FrontmatterParseError {}

/// Outcome of frontmatter extraction and parsing.
#[derive(Debug, Clone, PartialEq)]
pub enum FrontmatterState {
    /// Note does not begin with a `---` frontmatter block (`OKF004`).
    Missing,
    /// Frontmatter block parsed cleanly as a YAML 1.2 mapping.
    Valid(FrontmatterDoc),
    /// Frontmatter block is malformed (`OKF001`) and must not be mutated automatically.
    Invalid(FrontmatterParseError),
}

/// Result of parsing a Markdown note into metadata, body, and encoding diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedNote {
    /// `true` if the raw input began with a UTF-8 BOM (`\u{FEFF}`).
    pub had_utf8_bom: bool,
    /// `true` if the raw input contained any CRLF (`\r\n`) line endings.
    pub had_crlf: bool,
    /// Extracted and parsed frontmatter state.
    pub frontmatter: FrontmatterState,
    /// LF-normalized note body (everything after the closing `---\n`, or the full text when missing).
    pub body: String,
    /// 1-indexed line number in the original file where `body` begins.
    pub body_start_line: usize,
}

/// Parses a raw Markdown note into frontmatter state, LF-normalized body, and encoding flags.
#[must_use]
pub fn parse_note(raw: &str) -> ParsedNote {
    let (had_utf8_bom, without_bom) = match raw.strip_prefix('\u{FEFF}') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };

    let had_crlf = without_bom.contains("\r\n");
    let normalized: Cow<'_, str> = if had_crlf {
        Cow::Owned(without_bom.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(without_bom)
    };

    match split_frontmatter(&normalized) {
        FrontmatterSplit::Missing => ParsedNote {
            had_utf8_bom,
            had_crlf,
            frontmatter: FrontmatterState::Missing,
            body: normalized.into_owned(),
            body_start_line: 1,
        },
        FrontmatterSplit::Unclosed => ParsedNote {
            had_utf8_bom,
            had_crlf,
            frontmatter: FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::UnclosedDelimiter,
                line: Some(1),
                message: "unclosed frontmatter delimiter: missing closing `---`".to_owned(),
            }),
            body: String::new(),
            body_start_line: 1,
        },
        FrontmatterSplit::Block {
            yaml_block,
            body,
            body_start_line,
        } => {
            let frontmatter = match parse_yaml_frontmatter(yaml_block, 1) {
                Ok(doc) => FrontmatterState::Valid(doc),
                Err(err) => FrontmatterState::Invalid(err),
            };
            ParsedNote {
                had_utf8_bom,
                had_crlf,
                frontmatter,
                body: body.to_owned(),
                body_start_line,
            }
        }
    }
}

enum FrontmatterSplit<'a> {
    Missing,
    Unclosed,
    Block {
        yaml_block: &'a str,
        body: &'a str,
        body_start_line: usize,
    },
}

fn is_delimiter_line(line: &str) -> bool {
    line.strip_prefix("---")
        .is_some_and(|rest| rest.bytes().all(|b| b == b' ' || b == b'\t'))
}

fn split_frontmatter(normalized: &str) -> FrontmatterSplit<'_> {
    let first_newline = normalized.find('\n');
    let first_line = first_newline.map_or(normalized, |idx| &normalized[..idx]);

    if !is_delimiter_line(first_line) {
        return FrontmatterSplit::Missing;
    }

    let Some(first_nl_idx) = first_newline else {
        return FrontmatterSplit::Unclosed;
    };

    let yaml_start = first_nl_idx + 1;
    let mut cursor = yaml_start;
    let mut line_no: usize = 2;

    while cursor <= normalized.len() {
        if cursor == normalized.len() {
            return FrontmatterSplit::Unclosed;
        }
        let rest = &normalized[cursor..];
        let next_nl = rest.find('\n');
        let line = next_nl.map_or(rest, |offset| &rest[..offset]);

        if is_delimiter_line(line) {
            let yaml_block = &normalized[yaml_start..cursor];
            let body = next_nl.map_or("", |offset| &rest[offset + 1..]);
            return FrontmatterSplit::Block {
                yaml_block,
                body,
                body_start_line: line_no + 1,
            };
        }

        let Some(offset) = next_nl else {
            return FrontmatterSplit::Unclosed;
        };
        cursor += offset + 1;
        line_no += 1;
    }

    FrontmatterSplit::Unclosed
}

enum Container {
    Sequence {
        items: Vec<YamlValue>,
        anchor_id: usize,
    },
    TopMapping {
        entries: IndexMap<String, FrontmatterEntry>,
        pending_key: Option<(String, usize)>,
        anchor_id: usize,
    },
    NestedMapping {
        entries: IndexMap<String, YamlValue>,
        pending_key: Option<(String, usize)>,
        anchor_id: usize,
    },
}

enum RootNode {
    TopMapping(IndexMap<String, FrontmatterEntry>),
    Other { line: usize },
}

struct FrontmatterBuilder {
    line_offset: usize,
    stack: Vec<Container>,
    anchors: BTreeMap<usize, YamlValue>,
    alias_budget: usize,
    root: Option<RootNode>,
    document_count: usize,
}

impl FrontmatterBuilder {
    const fn new(line_offset: usize) -> Self {
        Self {
            line_offset,
            stack: Vec::new(),
            anchors: BTreeMap::new(),
            alias_budget: ALIAS_NODE_BUDGET,
            root: None,
            document_count: 0,
        }
    }

    fn file_line(&self, span: Span) -> usize {
        span.start.line() + self.line_offset
    }

    fn expecting_mapping_key(&self) -> bool {
        matches!(
            self.stack.last(),
            Some(
                Container::TopMapping {
                    pending_key: None,
                    ..
                } | Container::NestedMapping {
                    pending_key: None,
                    ..
                }
            )
        )
    }

    fn handle_event(&mut self, event: Event<'_>, span: Span) -> Result<(), FrontmatterParseError> {
        let line = self.file_line(span);
        match event {
            Event::Nothing | Event::StreamStart | Event::StreamEnd => Ok(()),
            Event::DocumentStart(_) => {
                if self.document_count > 0 {
                    return Err(FrontmatterParseError {
                        kind: FrontmatterErrorKind::SyntaxError,
                        line: Some(line),
                        message: "multiple YAML documents are not allowed in frontmatter"
                            .to_owned(),
                    });
                }
                Ok(())
            }
            Event::DocumentEnd => {
                self.document_count += 1;
                Ok(())
            }
            Event::SequenceStart(anchor_id, _tag) => {
                if self.expecting_mapping_key() {
                    return Err(non_string_key_error(line));
                }
                self.stack.push(Container::Sequence {
                    items: Vec::new(),
                    anchor_id,
                });
                Ok(())
            }
            Event::MappingStart(anchor_id, _tag) => {
                if self.expecting_mapping_key() {
                    return Err(non_string_key_error(line));
                }
                if self.stack.is_empty() && self.root.is_none() {
                    self.stack.push(Container::TopMapping {
                        entries: IndexMap::new(),
                        pending_key: None,
                        anchor_id,
                    });
                } else {
                    self.stack.push(Container::NestedMapping {
                        entries: IndexMap::new(),
                        pending_key: None,
                        anchor_id,
                    });
                }
                Ok(())
            }
            Event::SequenceEnd => self.finish_sequence(line),
            Event::MappingEnd => self.finish_mapping(line),
            Event::Scalar(raw_val, style, anchor_id, tag) => {
                let parsed = Scalar::parse_from_cow_and_metadata(raw_val, style, tag.as_ref())
                    .ok_or_else(|| FrontmatterParseError {
                        kind: FrontmatterErrorKind::SyntaxError,
                        line: Some(line),
                        message: "invalid YAML 1.2 scalar value for explicit tag".to_owned(),
                    })?;
                let val = scalar_to_yaml_value(parsed);
                if anchor_id > 0 {
                    self.anchors.insert(anchor_id, val.clone());
                }
                self.insert_value(val, line)
            }
            Event::Alias(anchor_id) => {
                let val = self.resolve_alias(anchor_id, line)?;
                self.insert_value(val, line)
            }
        }
    }

    fn finish_sequence(&mut self, line: usize) -> Result<(), FrontmatterParseError> {
        let Some(Container::Sequence { items, anchor_id }) = self.stack.pop() else {
            return Err(FrontmatterParseError {
                kind: FrontmatterErrorKind::SyntaxError,
                line: Some(line),
                message: "unexpected sequence end in YAML stream".to_owned(),
            });
        };
        let value = YamlValue::Array(items);
        if anchor_id > 0 {
            self.anchors.insert(anchor_id, value.clone());
        }
        self.insert_value(value, line)
    }

    fn finish_mapping(&mut self, line: usize) -> Result<(), FrontmatterParseError> {
        let Some(container) = self.stack.pop() else {
            return Err(FrontmatterParseError {
                kind: FrontmatterErrorKind::SyntaxError,
                line: Some(line),
                message: "unexpected mapping end in YAML stream".to_owned(),
            });
        };

        match container {
            Container::TopMapping {
                entries, anchor_id, ..
            } => {
                if anchor_id > 0 {
                    let projected = entries
                        .iter()
                        .map(|(k, e)| (k.clone(), e.value.clone()))
                        .collect();
                    self.anchors
                        .insert(anchor_id, YamlValue::Mapping(projected));
                }
                self.root = Some(RootNode::TopMapping(entries));
                Ok(())
            }
            Container::NestedMapping {
                entries, anchor_id, ..
            } => {
                let value = YamlValue::Mapping(entries);
                if anchor_id > 0 {
                    self.anchors.insert(anchor_id, value.clone());
                }
                self.insert_value(value, line)
            }
            Container::Sequence { .. } => Err(FrontmatterParseError {
                kind: FrontmatterErrorKind::SyntaxError,
                line: Some(line),
                message: "unexpected mapping end while closing sequence".to_owned(),
            }),
        }
    }

    fn insert_value(&mut self, value: YamlValue, line: usize) -> Result<(), FrontmatterParseError> {
        match self.stack.last_mut() {
            Some(Container::Sequence { items, .. }) => {
                items.push(value);
                Ok(())
            }
            Some(Container::TopMapping {
                entries,
                pending_key,
                ..
            }) => {
                if let Some((key, key_line)) = pending_key.take() {
                    entries.insert(
                        key,
                        FrontmatterEntry {
                            value,
                            line: key_line,
                        },
                    );
                    Ok(())
                } else {
                    let key = expect_string_key(value, line)?;
                    if entries.contains_key(&key) {
                        return Err(duplicate_key_error(key, line));
                    }
                    *pending_key = Some((key, line));
                    Ok(())
                }
            }
            Some(Container::NestedMapping {
                entries,
                pending_key,
                ..
            }) => {
                if let Some((key, _key_line)) = pending_key.take() {
                    entries.insert(key, value);
                    Ok(())
                } else {
                    let key = expect_string_key(value, line)?;
                    if entries.contains_key(&key) {
                        return Err(duplicate_key_error(key, line));
                    }
                    *pending_key = Some((key, line));
                    Ok(())
                }
            }
            None => {
                self.root = Some(RootNode::Other { line });
                Ok(())
            }
        }
    }

    fn resolve_alias(
        &mut self,
        anchor_id: usize,
        line: usize,
    ) -> Result<YamlValue, FrontmatterParseError> {
        let Some(target) = self.anchors.get(&anchor_id) else {
            return Err(FrontmatterParseError {
                kind: FrontmatterErrorKind::SyntaxError,
                line: Some(line),
                message: "reference to undefined YAML alias".to_owned(),
            });
        };
        let mut remaining = self.alias_budget;
        if !count_yaml_nodes(target, &mut remaining) {
            return Err(FrontmatterParseError {
                kind: FrontmatterErrorKind::SyntaxError,
                line: Some(line),
                message: "YAML alias expansion exceeded maximum node budget".to_owned(),
            });
        }
        self.alias_budget = remaining;
        Ok(target.clone())
    }

    fn finish(self) -> Result<FrontmatterDoc, FrontmatterParseError> {
        match self.root {
            None => Ok(FrontmatterDoc {
                entries: IndexMap::new(),
            }),
            Some(RootNode::TopMapping(entries)) => Ok(FrontmatterDoc { entries }),
            Some(RootNode::Other { line }) => Err(FrontmatterParseError {
                kind: FrontmatterErrorKind::NotAMapping,
                line: Some(line),
                message: "frontmatter root must be a YAML mapping".to_owned(),
            }),
        }
    }
}

fn parse_yaml_frontmatter(
    yaml_block: &str,
    line_offset: usize,
) -> Result<FrontmatterDoc, FrontmatterParseError> {
    let mut parser = Parser::new_from_str(yaml_block);
    let mut builder = FrontmatterBuilder::new(line_offset);

    while let Some(next) = parser.next_event() {
        let (event, span) = next.map_err(|err| FrontmatterParseError {
            kind: FrontmatterErrorKind::SyntaxError,
            line: Some(err.marker().line() + line_offset),
            message: err.info().to_owned(),
        })?;
        builder.handle_event(event, span)?;
    }

    builder.finish()
}

fn scalar_to_yaml_value(scalar: Scalar<'_>) -> YamlValue {
    match scalar {
        Scalar::Null => YamlValue::Null,
        Scalar::Boolean(b) => YamlValue::Bool(b),
        Scalar::Integer(i) => YamlValue::Integer(i),
        Scalar::FloatingPoint(f) => YamlValue::Float(f.into_inner()),
        Scalar::String(s) => YamlValue::String(s.into_owned()),
    }
}

fn expect_string_key(value: YamlValue, line: usize) -> Result<String, FrontmatterParseError> {
    match value {
        YamlValue::String(s) => Ok(s),
        _ => Err(non_string_key_error(line)),
    }
}

fn non_string_key_error(line: usize) -> FrontmatterParseError {
    FrontmatterParseError {
        kind: FrontmatterErrorKind::NonStringKey,
        line: Some(line),
        message: "YAML mapping keys must be strings".to_owned(),
    }
}

fn duplicate_key_error(key: String, line: usize) -> FrontmatterParseError {
    let message = format!("duplicate key {key:?} in YAML mapping");
    FrontmatterParseError {
        kind: FrontmatterErrorKind::DuplicateKey { key },
        line: Some(line),
        message,
    }
}

fn count_yaml_nodes(value: &YamlValue, budget: &mut usize) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    match value {
        YamlValue::Array(items) => {
            for item in items {
                if !count_yaml_nodes(item, budget) {
                    return false;
                }
            }
        }
        YamlValue::Mapping(map) => {
            for val in map.values() {
                if *budget == 0 {
                    return false;
                }
                *budget -= 1;
                if !count_yaml_nodes(val, budget) {
                    return false;
                }
            }
        }
        YamlValue::Null
        | YamlValue::Bool(_)
        | YamlValue::Integer(_)
        | YamlValue::Float(_)
        | YamlValue::String(_) => {}
    }
    true
}

/// Deterministically serializes top-level frontmatter entries into a YAML 1.2 block
/// wrapped in `---\n` ... `---\n` (spec §4.5).
///
/// Key ordering:
/// 1. Keys defined in `config.frontmatter.fields`, in config declaration order.
/// 2. Remaining OKF v0.3 standard keys, in their original `entries` order.
/// 3. All other undefined keys, in their original `entries` order.
#[must_use]
pub fn serialize_frontmatter(
    entries: &IndexMap<String, YamlValue>,
    config: &ResolvedConfig,
) -> String {
    let mut out = String::from("---\n");

    let ordered_keys = ordered_top_level_keys(entries, config);
    for key in ordered_keys {
        if let Some(value) = entries.get(key) {
            write_mapping_entry(&mut out, key, value, 0);
        }
    }

    out.push_str("---\n");
    out
}

/// Renders a complete LF-normalized Markdown note from frontmatter entries, resolved config,
/// and body text, preserving body contents and trailing newline.
#[must_use]
pub fn render_note(
    entries: &IndexMap<String, YamlValue>,
    config: &ResolvedConfig,
    body: &str,
) -> String {
    let fm = serialize_frontmatter(entries, config);
    let normalized_body: Cow<'_, str> = if body.contains("\r\n") {
        Cow::Owned(body.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(body)
    };
    let mut out = String::with_capacity(fm.len() + normalized_body.len());
    out.push_str(&fm);
    out.push_str(&normalized_body);
    out
}

fn ordered_top_level_keys<'a>(
    entries: &'a IndexMap<String, YamlValue>,
    config: &'a ResolvedConfig,
) -> Vec<&'a str> {
    let mut ordered = Vec::with_capacity(entries.len());

    // 1. Defined keys in `config.frontmatter.fields` order.
    for defined_key in config.frontmatter.fields.keys() {
        if let Some((entry_key, _)) = entries.get_key_value(defined_key) {
            ordered.push(entry_key.as_str());
        }
    }

    // 2. Undefined OKF standard keys in original `entries` order.
    for key in entries.keys() {
        if !config.frontmatter.fields.contains_key(key) && is_okf_standard_field(key) {
            ordered.push(key.as_str());
        }
    }

    // 3. Other undefined keys in original `entries` order.
    for key in entries.keys() {
        if !config.frontmatter.fields.contains_key(key) && !is_okf_standard_field(key) {
            ordered.push(key.as_str());
        }
    }

    ordered
}

fn write_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn write_mapping_entry(out: &mut String, key: &str, value: &YamlValue, indent: usize) {
    write_indent(out, indent);
    write_key(out, key);
    write_mapping_value(out, value, indent);
}

fn write_mapping_value(out: &mut String, value: &YamlValue, indent: usize) {
    match value {
        YamlValue::Array(items) if !items.is_empty() => {
            out.push_str(":\n");
            write_sequence_items(out, items, indent + 2);
        }
        YamlValue::Mapping(map) if !map.is_empty() => {
            out.push_str(":\n");
            for (k, v) in map {
                write_mapping_entry(out, k, v, indent + 2);
            }
        }
        _ => {
            out.push_str(": ");
            write_inline_value(out, value);
            out.push('\n');
        }
    }
}

fn write_sequence_items(out: &mut String, items: &[YamlValue], indent: usize) {
    for item in items {
        write_indent(out, indent);
        match item {
            YamlValue::Mapping(map) if !map.is_empty() => {
                out.push_str("- ");
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        write_indent(out, indent + 2);
                    }
                    write_key(out, k);
                    write_mapping_value(out, v, indent + 2);
                }
            }
            YamlValue::Array(nested) if !nested.is_empty() => {
                out.push_str("-\n");
                write_sequence_items(out, nested, indent + 2);
            }
            _ => {
                out.push_str("- ");
                write_inline_value(out, item);
                out.push('\n');
            }
        }
    }
}

fn write_inline_value(out: &mut String, value: &YamlValue) {
    match value {
        YamlValue::Null => out.push_str("null"),
        YamlValue::Bool(true) => out.push_str("true"),
        YamlValue::Bool(false) => out.push_str("false"),
        YamlValue::Integer(i) => {
            let _ = fmt::Write::write_fmt(out, format_args!("{i}"));
        }
        YamlValue::Float(f) => write_float(out, *f),
        YamlValue::String(s) => write_string(out, s),
        YamlValue::Array(_) => out.push_str("[]"),
        YamlValue::Mapping(_) => out.push_str("{}"),
    }
}

fn write_float(out: &mut String, value: f64) {
    if value.is_nan() {
        out.push_str(".nan");
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            out.push_str("-.inf");
        } else {
            out.push_str(".inf");
        }
    } else {
        let formatted = value.to_string();
        out.push_str(&formatted);
        if !formatted.contains('.') && !formatted.contains(['e', 'E']) {
            out.push_str(".0");
        }
    }
}

fn write_key(out: &mut String, key: &str) {
    write_string(out, key);
}

fn write_string(out: &mut String, s: &str) {
    if needs_quotes(s) {
        write_double_quoted(out, s);
    } else {
        out.push_str(s);
    }
}

fn needs_quotes(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }

    if s.starts_with(char::is_whitespace) || s.ends_with(char::is_whitespace) {
        return true;
    }

    if s.starts_with([
        '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@',
        '`', '~', '=', '<', '.', '+',
    ]) {
        return true;
    }

    if s.chars().any(is_quote_trigger_char) {
        return true;
    }

    if is_yaml_reserved_word(s) || parse_strict_date(s).is_ok() {
        return true;
    }

    // Guarantee that anything saphyr's YAML 1.2 Core Schema would parse as
    // non-string (int, float, bool, null) is always quoted.
    !matches!(Scalar::parse_from_cow(Cow::Borrowed(s)), Scalar::String(_))
}

const fn is_quote_trigger_char(c: char) -> bool {
    matches!(
        c,
        '\0'..='\x1f'
            | '\x7f'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | ':'
            | '#'
            | '{'
            | '}'
            | '['
            | ']'
            | ','
            | '"'
            | '\''
            | '\\'
            | '`'
            | '&'
            | '*'
            | '!'
            | '|'
            | '>'
            | '%'
            | '@'
            | '?'
    )
}

fn is_yaml_reserved_word(s: &str) -> bool {
    matches!(
        s,
        "null"
            | "Null"
            | "NULL"
            | "~"
            | "true"
            | "True"
            | "TRUE"
            | "false"
            | "False"
            | "FALSE"
            | "yes"
            | "Yes"
            | "YES"
            | "no"
            | "No"
            | "NO"
            | "on"
            | "On"
            | "ON"
            | "off"
            | "Off"
            | "OFF"
            | "y"
            | "Y"
            | "n"
            | "N"
    )
}

fn write_double_quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\0'..='\x1f' | '\x7f'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                let code = c as u32;
                let _ = fmt::Write::write_fmt(out, format_args!("\\u{code:04x}"));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigLayer, RawConfig, resolve_config};
    use crate::path::VaultRelPath;

    fn minimal_config() -> ResolvedConfig {
        let raw = RawConfig::parse_str("[vault]\nroot = true\n", "shosai.toml").unwrap();
        resolve_config(&[ConfigLayer {
            source: VaultRelPath::parse("shosai.toml").unwrap(),
            config: raw,
        }])
        .unwrap()
    }

    fn custom_config(toml_str: &str) -> ResolvedConfig {
        let raw = RawConfig::parse_str(toml_str, "shosai.toml").unwrap();
        resolve_config(&[ConfigLayer {
            source: VaultRelPath::parse("shosai.toml").unwrap(),
            config: raw,
        }])
        .unwrap()
    }

    fn expect_valid(state: FrontmatterState) -> FrontmatterDoc {
        match state {
            FrontmatterState::Valid(doc) => Ok(doc),
            other => Err(other),
        }
        .expect("expected FrontmatterState::Valid")
    }

    fn expect_invalid(state: FrontmatterState) -> FrontmatterParseError {
        match state {
            FrontmatterState::Invalid(err) => Ok(err),
            other => Err(other),
        }
        .expect("expected FrontmatterState::Invalid")
    }

    #[test]
    fn okf_standard_fields_has_all_15_keys() {
        assert_eq!(OKF_STANDARD_FIELDS.len(), 15);
        for key in [
            "okf_version",
            "type",
            "title",
            "description",
            "tags",
            "status",
            "superseded_by",
            "stale_after",
            "generated",
            "verified",
            "sources",
            "parameters",
            "runtime",
            "computation",
            "usage_window",
        ] {
            assert!(is_okf_standard_field(key), "missing OKF field {key}");
        }
        assert!(!is_okf_standard_field("created_at"));
        assert!(!is_okf_standard_field("custom_key"));
    }

    #[test]
    fn missing_frontmatter_and_horizontal_rule_distinction() {
        let note = parse_note("# Heading\n\nBody text.\n");
        assert!(!note.had_utf8_bom);
        assert!(!note.had_crlf);
        assert_eq!(note.frontmatter, FrontmatterState::Missing);
        assert_eq!(note.body, "# Heading\n\nBody text.\n");
        assert_eq!(note.body_start_line, 1);

        // Four dashes or dashes with text are NOT frontmatter delimiters.
        let hr = parse_note("----\nBody\n");
        assert_eq!(hr.frontmatter, FrontmatterState::Missing);
        assert_eq!(hr.body, "----\nBody\n");

        let empty_file = parse_note("");
        assert_eq!(empty_file.frontmatter, FrontmatterState::Missing);
        assert_eq!(empty_file.body, "");
        assert_eq!(empty_file.body_start_line, 1);
    }

    #[test]
    fn strips_bom_and_normalizes_crlf_with_accurate_line_numbers() {
        let raw = "\u{FEFF}---\r\ntype: Note\r\ntitle: \"Hello\"\r\n---\r\n\r\n# Hello\r\nBody\r\n";
        let note = parse_note(raw);

        assert!(note.had_utf8_bom);
        assert!(note.had_crlf);
        assert_eq!(note.body, "\n# Hello\nBody\n");
        assert_eq!(note.body_start_line, 5);

        let doc = expect_valid(note.frontmatter);
        assert_eq!(doc.entries["type"].line, 2);
        assert_eq!(
            doc.entries["type"].value,
            YamlValue::String("Note".to_owned())
        );
        assert_eq!(doc.entries["title"].line, 3);
        assert_eq!(
            doc.entries["title"].value,
            YamlValue::String("Hello".to_owned())
        );

        // BOM + CRLF without frontmatter
        let no_fm = parse_note("\u{FEFF}# Raw\r\nLine 2\r\n");
        assert!(no_fm.had_utf8_bom);
        assert!(no_fm.had_crlf);
        assert_eq!(no_fm.frontmatter, FrontmatterState::Missing);
        assert_eq!(no_fm.body, "# Raw\nLine 2\n");
        assert_eq!(no_fm.body_start_line, 1);
    }

    #[test]
    fn parses_empty_and_comment_only_frontmatter_as_valid_empty_doc() {
        let empty = parse_note("---\n---\n# Body\n");
        assert_eq!(empty.body, "# Body\n");
        assert_eq!(empty.body_start_line, 3);
        let doc = expect_valid(empty.frontmatter);
        assert!(doc.entries.is_empty());

        let comments_only = parse_note("---\n# just a comment\n\n---\nBody");
        assert_eq!(comments_only.body, "Body");
        assert_eq!(comments_only.body_start_line, 5);
        let doc2 = expect_valid(comments_only.frontmatter);
        assert!(doc2.entries.is_empty());

        let empty_eof = parse_note("---\n---");
        assert_eq!(empty_eof.body, "");
        assert_eq!(empty_eof.body_start_line, 3);
        assert!(matches!(empty_eof.frontmatter, FrontmatterState::Valid(_)));
    }

    #[test]
    fn tracks_accurate_line_numbers_across_comments_and_blank_lines() {
        let raw =
            "---\n# leading comment\n\ntype: Note\n# middle comment\ntitle: Hello\n---\nBody\n";
        let note = parse_note(raw);
        let doc = expect_valid(note.frontmatter);
        assert_eq!(doc.entries["type"].line, 4);
        assert_eq!(doc.entries["title"].line, 6);
        assert_eq!(note.body_start_line, 8);
    }

    #[test]
    fn reports_unclosed_delimiter_syntax_error_and_non_mapping_root() {
        let unclosed = parse_note("---\ntype: Note\ntitle: Oops\n");
        let err = expect_invalid(unclosed.frontmatter);
        assert_eq!(err.kind, FrontmatterErrorKind::UnclosedDelimiter);
        assert_eq!(err.line, Some(1));

        let bare_open = parse_note("---");
        assert!(matches!(
            bare_open.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::UnclosedDelimiter,
                line: Some(1),
                ..
            })
        ));

        let syntax = parse_note("---\ntype: [unterminated\n---\n# Body\n");
        let err = expect_invalid(syntax.frontmatter);
        assert_eq!(err.kind, FrontmatterErrorKind::SyntaxError);
        assert!(err.line.is_some());
        assert_eq!(syntax.body, "# Body\n");
        assert_eq!(syntax.body_start_line, 4);

        let invalid_tag = parse_note("---\ncount: !!int not_a_number\n---\n");
        let tag_err = expect_invalid(invalid_tag.frontmatter);
        assert_eq!(tag_err.kind, FrontmatterErrorKind::SyntaxError);
        assert_eq!(tag_err.line, Some(2));

        let multi_doc = parse_note("---\na: 1\n...\nb: 2\n---\n");
        let multi_err = expect_invalid(multi_doc.frontmatter);
        assert_eq!(multi_err.kind, FrontmatterErrorKind::SyntaxError);

        let seq_root = parse_note("---\n- a\n- b\n---\nBody\n");
        assert!(matches!(
            seq_root.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NotAMapping,
                ..
            })
        ));

        let scalar_root = parse_note("---\njust a string\n---\nBody\n");
        assert!(matches!(
            scalar_root.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NotAMapping,
                ..
            })
        ));

        let null_root = parse_note("---\nnull\n---\nBody\n");
        assert!(matches!(
            null_root.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NotAMapping,
                ..
            })
        ));
    }

    #[test]
    fn detects_top_level_and_nested_duplicate_keys_with_exact_lines() {
        let top_dup = parse_note("---\ntype: Note\ntitle: First\ntitle: Second\n---\nBody\n");
        let err = expect_invalid(top_dup.frontmatter);
        assert_eq!(
            err.kind,
            FrontmatterErrorKind::DuplicateKey {
                key: "title".to_owned()
            }
        );
        assert_eq!(err.line, Some(4));

        let quoted_dup = parse_note("---\ntitle: First\n\"title\": Second\n---\n");
        let qerr = expect_invalid(quoted_dup.frontmatter);
        assert_eq!(
            qerr.kind,
            FrontmatterErrorKind::DuplicateKey {
                key: "title".to_owned()
            }
        );
        assert_eq!(qerr.line, Some(3));

        let nested_dup = parse_note(
            "---\ntype: Note\ngenerated:\n  by: tool-a\n  at: \"2026-12-19T00:00:00Z\"\n  by: tool-b\n---\nBody\n",
        );
        let err = expect_invalid(nested_dup.frontmatter);
        assert_eq!(
            err.kind,
            FrontmatterErrorKind::DuplicateKey {
                key: "by".to_owned()
            }
        );
        assert_eq!(err.line, Some(6));

        let array_map_dup =
            parse_note("---\nsources:\n  - id: s1\n    resource: a.md\n    id: s2\n---\n");
        let err = expect_invalid(array_map_dup.frontmatter);
        assert_eq!(
            err.kind,
            FrontmatterErrorKind::DuplicateKey {
                key: "id".to_owned()
            }
        );
        assert_eq!(err.line, Some(5));
    }

    #[test]
    fn detects_non_string_keys_top_level_and_nested() {
        let int_key = parse_note("---\n42: answer\n---\n");
        assert!(matches!(
            int_key.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NonStringKey,
                line: Some(2),
                ..
            })
        ));

        let bool_key = parse_note("---\ntrue: flag\n---\n");
        assert!(matches!(
            bool_key.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NonStringKey,
                line: Some(2),
                ..
            })
        ));

        let nested_null_key = parse_note("---\nmeta:\n  ~: bad\n---\n");
        assert!(matches!(
            nested_null_key.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NonStringKey,
                line: Some(3),
                ..
            })
        ));

        let complex_key = parse_note("---\n? [a, b]\n: val\n---\n");
        assert!(matches!(
            complex_key.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::NonStringKey,
                line: Some(2),
                ..
            })
        ));
    }

    #[test]
    fn enforces_yaml_1_2_core_schema_types() {
        let raw = r"---
yes_val: yes
no_val: no
on_val: on
off_val: off
date_val: 2026-12-19
dt_val: 2026-12-19T09:00:00+09:00
bool_true: true
bool_false: false
null_word: null
null_tilde: ~
null_empty:
int_dec: 42
int_neg: -7
int_oct: 0o10
int_hex: 0x10
int_leading_zero: 010
float_val: 12.75
float_whole: 1.0
empty_str: ''
---
";
        let note = parse_note(raw);
        let doc = expect_valid(note.frontmatter);
        let map = doc.to_value_map();

        assert_eq!(map["yes_val"], YamlValue::String("yes".to_owned()));
        assert_eq!(map["no_val"], YamlValue::String("no".to_owned()));
        assert_eq!(map["on_val"], YamlValue::String("on".to_owned()));
        assert_eq!(map["off_val"], YamlValue::String("off".to_owned()));
        assert_eq!(map["date_val"], YamlValue::String("2026-12-19".to_owned()));
        assert_eq!(
            map["dt_val"],
            YamlValue::String("2026-12-19T09:00:00+09:00".to_owned())
        );
        assert_eq!(map["bool_true"], YamlValue::Bool(true));
        assert_eq!(map["bool_false"], YamlValue::Bool(false));
        assert_eq!(map["null_word"], YamlValue::Null);
        assert_eq!(map["null_tilde"], YamlValue::Null);
        assert_eq!(map["null_empty"], YamlValue::Null);
        assert_eq!(map["int_dec"], YamlValue::Integer(42));
        assert_eq!(map["int_neg"], YamlValue::Integer(-7));
        assert_eq!(map["int_oct"], YamlValue::Integer(8));
        assert_eq!(map["int_hex"], YamlValue::Integer(16));
        assert_eq!(map["int_leading_zero"], YamlValue::Integer(10));
        assert_eq!(map["float_val"], YamlValue::Float(12.75));
        assert_eq!(map["float_whole"], YamlValue::Float(1.0));
        assert_eq!(map["empty_str"], YamlValue::String(String::new()));

        assert_eq!(map["null_word"].yaml_type_name(), "null");
        assert_eq!(map["bool_true"].yaml_type_name(), "boolean");
        assert_eq!(map["int_dec"].yaml_type_name(), "integer");
        assert_eq!(map["float_val"].yaml_type_name(), "float");
        assert_eq!(map["yes_val"].yaml_type_name(), "string");
    }

    #[test]
    fn yaml_value_serializes_naturally_to_json() {
        let mut nested = IndexMap::new();
        nested.insert("by".to_owned(), YamlValue::String("claude".to_owned()));
        nested.insert("count".to_owned(), YamlValue::Integer(3));
        nested.insert("score".to_owned(), YamlValue::Float(0.5));
        nested.insert("ok".to_owned(), YamlValue::Bool(true));
        nested.insert("extra".to_owned(), YamlValue::Null);
        nested.insert(
            "tags".to_owned(),
            YamlValue::Array(vec![YamlValue::String("okf".to_owned())]),
        );

        let val = YamlValue::Mapping(nested);
        assert_eq!(val.yaml_type_name(), "object");
        let json = serde_json::to_value(&val).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "by": "claude",
                "count": 3,
                "score": 0.5,
                "ok": true,
                "extra": null,
                "tags": ["okf"]
            })
        );
    }

    #[test]
    fn orders_keys_per_resolved_config_and_okf_standard_rules() {
        let cfg = custom_config(
            r#"
[vault]
root = true

[frontmatter.fields.owner]
type = "string"
"#,
        );
        // Built-in order: type, title, description, status, stale_after, then owner.
        let mut entries = IndexMap::new();
        entries.insert("zebra".to_owned(), YamlValue::String("last".to_owned()));
        entries.insert(
            "sources".to_owned(),
            YamlValue::Array(vec![YamlValue::String("a".to_owned())]),
        );
        entries.insert("title".to_owned(), YamlValue::String("Doc".to_owned()));
        entries.insert(
            "alpha".to_owned(),
            YamlValue::String("first-undef".to_owned()),
        );
        entries.insert("owner".to_owned(), YamlValue::String("alice".to_owned()));
        entries.insert(
            "tags".to_owned(),
            YamlValue::Array(vec![YamlValue::String("rust".to_owned())]),
        );
        entries.insert("type".to_owned(), YamlValue::String("Note".to_owned()));

        let serialized = serialize_frontmatter(&entries, &cfg);
        let parsed = parse_note(&serialized);
        let doc = expect_valid(parsed.frontmatter);

        let keys: Vec<&str> = doc.entries.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "type", "title", "owner", "sources", "tags", "zebra", "alpha"
            ]
        );

        // Idempotent on second serialization.
        let serialized_again = serialize_frontmatter(&doc.to_value_map(), &cfg);
        assert_eq!(serialized, serialized_again);
    }

    #[test]
    fn lossless_round_trip_for_nested_okf_metadata() {
        let cfg = minimal_config();
        let raw = r#"---
type: Specification
title: "Shosai（書斎）v0.1 実装仕様書"
description: ""
status: draft
stale_after: "2027-03-19T00:00:00Z"
tags:
  - okf
  - shosai
generated:
  by: agent-v1
  at: "2026-12-19T00:00:00Z"
  nested:
    model: neon
    retries: 2
verified:
  - by: metal
    at: "2026-12-20T00:00:00Z"
  - by: reviewer
    at: "2026-12-21T00:00:00Z"
sources:
  - id: shosai-design
    resource: /projects/shosai/design.md
    title: "Design: Core Decisions"
parameters: {}
runtime: []
---

# Shosai

---

Body paragraph with horizontal rule above.
"#;
        let first = parse_note(raw);
        let doc1 = expect_valid(first.frontmatter);
        let map1 = doc1.to_value_map();

        let rendered1 = render_note(&map1, &cfg, &first.body);
        let second = parse_note(&rendered1);
        let doc2 = expect_valid(second.frontmatter);
        let map2 = doc2.to_value_map();

        assert_eq!(map1, map2);
        assert_eq!(first.body, second.body);

        // Strict idempotence after first canonical render.
        let rendered2 = render_note(&map2, &cfg, &second.body);
        assert_eq!(rendered1, rendered2);
    }

    #[test]
    fn safe_quoting_round_trips_tricky_scalars_and_nested_arrays() {
        let cfg = minimal_config();
        let mut entries = IndexMap::new();
        entries.insert("s_true".to_owned(), YamlValue::String("true".to_owned()));
        entries.insert("s_false".to_owned(), YamlValue::String("False".to_owned()));
        entries.insert("s_yes".to_owned(), YamlValue::String("yes".to_owned()));
        entries.insert("s_no".to_owned(), YamlValue::String("NO".to_owned()));
        entries.insert("s_null".to_owned(), YamlValue::String("null".to_owned()));
        entries.insert("s_tilde".to_owned(), YamlValue::String("~".to_owned()));
        entries.insert("s_empty".to_owned(), YamlValue::String(String::new()));
        entries.insert("s_int".to_owned(), YamlValue::String("42".to_owned()));
        entries.insert("s_hex".to_owned(), YamlValue::String("0x1f".to_owned()));
        entries.insert("s_float".to_owned(), YamlValue::String("3.14".to_owned()));
        entries.insert("s_inf".to_owned(), YamlValue::String(".inf".to_owned()));
        entries.insert(
            "s_date".to_owned(),
            YamlValue::String("2026-12-19".to_owned()),
        );
        entries.insert(
            "s_dt".to_owned(),
            YamlValue::String("2026-12-19T00:00:00Z".to_owned()),
        );
        entries.insert(
            "s_colon".to_owned(),
            YamlValue::String("key: value".to_owned()),
        );
        entries.insert(
            "s_hash".to_owned(),
            YamlValue::String("foo # not comment".to_owned()),
        );
        entries.insert(
            "s_spaces".to_owned(),
            YamlValue::String("  padded  ".to_owned()),
        );
        entries.insert(
            "s_multiline".to_owned(),
            YamlValue::String("line 1\n---\nline 3\n".to_owned()),
        );
        entries.insert(
            "s_unicode_sep".to_owned(),
            YamlValue::String("a\u{85}b\u{2028}c\u{2029}d\u{feff}e".to_owned()),
        );
        entries.insert(
            "s_quotes_slash".to_owned(),
            YamlValue::String("say \"hi\" \\ bye".to_owned()),
        );
        entries.insert(
            "true".to_owned(),
            YamlValue::String("quoted-key".to_owned()),
        );
        entries.insert("real_float_whole".to_owned(), YamlValue::Float(2.0));
        entries.insert("real_inf".to_owned(), YamlValue::Float(f64::INFINITY));
        entries.insert(
            "real_neg_inf".to_owned(),
            YamlValue::Float(f64::NEG_INFINITY),
        );
        entries.insert(
            "matrix".to_owned(),
            YamlValue::Array(vec![
                YamlValue::Array(vec![YamlValue::Integer(1), YamlValue::Integer(2)]),
                YamlValue::Array(vec![YamlValue::Integer(3), YamlValue::Integer(4)]),
            ]),
        );

        let serialized = serialize_frontmatter(&entries, &cfg);
        // Ensure YAML 1.1 ambiguous strings and dates/datetimes are quoted in output.
        assert!(serialized.contains("s_true: \"true\"\n"));
        assert!(serialized.contains("s_yes: \"yes\"\n"));
        assert!(serialized.contains("s_empty: \"\"\n"));
        assert!(serialized.contains("s_int: \"42\"\n"));
        assert!(serialized.contains("s_date: \"2026-12-19\"\n"));
        assert!(serialized.contains("s_dt: \"2026-12-19T00:00:00Z\"\n"));
        assert!(serialized.contains("\"true\": quoted-key\n"));
        assert!(serialized.contains("real_float_whole: 2.0\n"));

        let reparsed = parse_note(&serialized);
        let doc = expect_valid(reparsed.frontmatter);
        assert_eq!(doc.to_value_map(), entries);

        let serialized_twice = serialize_frontmatter(&doc.to_value_map(), &cfg);
        assert_eq!(serialized, serialized_twice);

        // NaN float round-trip (NaN != NaN so inspect explicitly)
        let mut nan_entries = IndexMap::new();
        nan_entries.insert("nan_val".to_owned(), YamlValue::Float(f64::NAN));
        let nan_yaml = serialize_frontmatter(&nan_entries, &cfg);
        assert_eq!(nan_yaml, "---\nnan_val: .nan\n---\n");
        let nan_doc = expect_valid(parse_note(&nan_yaml).frontmatter);
        assert!(matches!(
            nan_doc.entries["nan_val"].value,
            YamlValue::Float(v) if v.is_nan()
        ));
    }

    #[test]
    fn render_note_normalizes_crlf_and_preserves_trailing_newline() {
        let cfg = minimal_config();
        let mut entries = IndexMap::new();
        entries.insert("type".to_owned(), YamlValue::String("Note".to_owned()));

        let with_trailing = render_note(&entries, &cfg, "\r\n# Title\r\nLine\r\n");
        assert_eq!(with_trailing, "---\ntype: Note\n---\n\n# Title\nLine\n");

        let without_trailing = render_note(&entries, &cfg, "\r\n# Title\r\nLine");
        assert_eq!(without_trailing, "---\ntype: Note\n---\n\n# Title\nLine");

        let empty_body = render_note(&IndexMap::new(), &cfg, "");
        assert_eq!(empty_body, "---\n---\n");
    }

    #[test]
    fn resolves_yaml_aliases_safely() {
        let raw = "---\nbase: &b\n  env: prod\ncopy: *b\n---\n";
        let note = parse_note(raw);
        let doc = expect_valid(note.frontmatter);
        let map = doc.to_value_map();
        assert_eq!(map["base"], map["copy"]);

        let missing_alias = parse_note("---\ncopy: *unknown\n---\n");
        assert!(matches!(
            missing_alias.frontmatter,
            FrontmatterState::Invalid(FrontmatterParseError {
                kind: FrontmatterErrorKind::SyntaxError,
                line: Some(2),
                ..
            })
        ));

        // Exponential alias expansion is rejected cleanly within budget.
        let bomb = "---\na: &a [x, x, x, x, x, x, x, x, x, x]\nb: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\nc: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\nd: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c, *c]\ne: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d, *d]\nf: &f [*e, *e, *e, *e, *e, *e, *e, *e, *e, *e]\n---\n";
        let bomb_err = expect_invalid(parse_note(bomb).frontmatter);
        assert_eq!(bomb_err.kind, FrontmatterErrorKind::SyntaxError);
    }
}
