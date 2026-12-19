//! CommonMark/GFM markdown parsing for H1 title extraction, section slicing, and `log.md` headings.

use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::time::parse_strict_date;

/// A parsed H2 heading from `log.md` with its 1-indexed line number and date validity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogHeading {
    /// Trimmed plain text extracted from the H2 heading.
    pub text: String,
    /// 1-indexed line number where the heading begins.
    pub line: usize,
    /// Whether `text` is a valid strict `YYYY-MM-DD` calendar date.
    pub is_valid_date: bool,
}

#[derive(Debug)]
struct ParsedHeading {
    level: HeadingLevel,
    is_atx: bool,
    text: String,
    line_start: usize,
    line: usize,
}

struct ActiveHeading {
    level: HeadingLevel,
    is_atx: bool,
    line_start: usize,
    line: usize,
    text: String,
}

fn parser_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
}

const fn is_container_tag(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::BlockQuote(_)
            | Tag::List(_)
            | Tag::Item
            | Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListDefinition
    )
}

const fn is_container_tag_end(tag_end: TagEnd) -> bool {
    matches!(
        tag_end,
        TagEnd::BlockQuote(_)
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListDefinition
    )
}

fn line_start_offset(markdown: &str, byte_offset: usize) -> usize {
    markdown
        .get(..byte_offset)
        .and_then(|prefix| prefix.rfind('\n'))
        .map_or(0, |newline_idx| newline_idx + 1)
}

fn line_number_at(markdown: &str, byte_offset: usize) -> usize {
    let newlines = markdown
        .get(..byte_offset)
        .map_or(0, |prefix| prefix.bytes().filter(|&b| b == b'\n').count());
    newlines + 1
}

fn is_atx_heading(markdown: &str, range: &Range<usize>, level: HeadingLevel) -> bool {
    let Some(slice) = markdown.get(range.clone()) else {
        return false;
    };
    let without_trailing_eol = slice.trim_end_matches(['\r', '\n']);
    if without_trailing_eol.contains('\n') || without_trailing_eol.contains('\r') {
        return false;
    }

    let hashes = level as usize;
    let bytes = without_trailing_eol.as_bytes();
    if bytes.len() < hashes || !bytes[..hashes].iter().all(|&b| b == b'#') {
        return false;
    }

    bytes.get(hashes).is_none_or(u8::is_ascii_whitespace)
}

fn parse_top_level_headings(markdown: &str) -> Vec<ParsedHeading> {
    let mut headings = Vec::new();
    let mut container_depth: usize = 0;
    let mut active: Option<ActiveHeading> = None;

    for (event, range) in Parser::new_ext(markdown, parser_options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if is_container_tag(&tag) {
                    container_depth += 1;
                } else if container_depth == 0
                    && let Tag::Heading { level, .. } = tag
                {
                    active = Some(ActiveHeading {
                        level,
                        is_atx: is_atx_heading(markdown, &range, level),
                        line_start: line_start_offset(markdown, range.start),
                        line: line_number_at(markdown, range.start),
                        text: String::new(),
                    });
                }
            }
            Event::End(tag_end) => {
                if is_container_tag_end(tag_end) {
                    container_depth = container_depth.saturating_sub(1);
                } else if matches!(tag_end, TagEnd::Heading(_))
                    && let Some(heading) = active.take()
                {
                    headings.push(ParsedHeading {
                        level: heading.level,
                        is_atx: heading.is_atx,
                        text: heading.text.trim().to_owned(),
                        line_start: heading.line_start,
                        line: heading.line,
                    });
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some(heading) = active.as_mut() {
                    heading.text.push_str(&text);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(heading) = active.as_mut() {
                    heading.text.push(' ');
                }
            }
            _ => {}
        }
    }

    headings
}

/// Extracts the trimmed plain text of the first non-empty top-level ATX H1 heading
/// outside fenced or indented code blocks (spec §4.5).
///
/// Setext H1 headings (`===`) and empty/whitespace-only H1 headings are ignored.
#[must_use]
pub fn extract_first_h1(markdown: &str) -> Option<String> {
    parse_top_level_headings(markdown)
        .into_iter()
        .find(|heading| {
            heading.level == HeadingLevel::H1 && heading.is_atx && !heading.text.is_empty()
        })
        .map(|heading| heading.text)
}

/// Extracts the exact section slice starting at the first top-level ATX heading whose trimmed
/// text matches `heading.trim()`, up to (not including) the start of the next top-level heading
/// of the same or higher level, or EOF (spec §5.2).
///
/// Preserves the original line endings (LF or CRLF) and never treats headings inside code blocks
/// as section boundaries. Returns `None` if `heading.trim()` is empty or no matching ATX heading
/// is found.
#[must_use]
pub fn extract_section(markdown: &str, heading: &str) -> Option<String> {
    let target = heading.trim();
    if target.is_empty() {
        return None;
    }

    let headings = parse_top_level_headings(markdown);
    let matched_idx = headings
        .iter()
        .position(|candidate| candidate.is_atx && candidate.text == target)?;
    let matched = &headings[matched_idx];

    let end = headings[matched_idx + 1..]
        .iter()
        .find(|next| next.level <= matched.level)
        .map_or(markdown.len(), |next| next.line_start);

    markdown.get(matched.line_start..end).map(str::to_owned)
}

/// Extracts all top-level H2 headings outside code blocks with 1-indexed line numbers,
/// validating each trimmed heading text with [`crate::time::parse_strict_date`]
/// (spec §4.4 `OKF002`).
#[must_use]
pub fn extract_log_h2_headings(markdown: &str) -> Vec<LogHeading> {
    parse_top_level_headings(markdown)
        .into_iter()
        .filter(|heading| heading.level == HeadingLevel::H2)
        .map(|heading| {
            let is_valid_date = parse_strict_date(&heading.text).is_ok();
            LogHeading {
                text: heading.text,
                line: heading.line,
                is_valid_date,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_first_h1_skips_fenced_and_indented_code_blocks() {
        let md = "\
```markdown
# Fake H1 in backtick fence
```

~~~
# Fake H1 in tilde fence
~~~

    # Fake H1 in indented code block

## Not an H1

# Real Document Title

# Second H1
";
        assert_eq!(extract_first_h1(md), Some("Real Document Title".to_owned()));
    }

    #[test]
    fn extract_first_h1_ignores_setext_headings() {
        let only_setext = "\
Setext Title
============

Body text.
";
        assert_eq!(extract_first_h1(only_setext), None);

        let setext_then_atx = "\
Setext Title
============

# ATX Title
";
        assert_eq!(
            extract_first_h1(setext_then_atx),
            Some("ATX Title".to_owned())
        );

        let hash_prefix_setext = "\
#not-an-atx-heading
===================

# Real ATX
";
        assert_eq!(
            extract_first_h1(hash_prefix_setext),
            Some("Real ATX".to_owned())
        );
    }

    #[test]
    fn extract_first_h1_handles_inline_formatting_whitespace_and_empty_h1s() {
        let md = "\
#
#    
# ###
#   Using `shosai` *safely* and **quickly** with [OKF](https://example.com)   ###
";
        assert_eq!(
            extract_first_h1(md),
            Some("Using shosai safely and quickly with OKF".to_owned())
        );
    }

    #[test]
    fn extract_first_h1_handles_unicode_crlf_and_ignores_blockquotes() {
        let md = "> # Quoted H1\r\n\r\n   # Shosai（書斎）v0.1 仕様書\r\n";
        assert_eq!(
            extract_first_h1(md),
            Some("Shosai（書斎）v0.1 仕様書".to_owned())
        );
    }

    #[test]
    fn extract_section_includes_nested_headings_and_stops_at_sibling_or_parent() {
        let md = "\
# Root

## Overview

Top intro.

### Details

Nested detail.

#### Deep Dive

Deep text.

## Next Section

Should not appear.

# Another Root

Also excluded.
";
        let expected = "\
## Overview

Top intro.

### Details

Nested detail.

#### Deep Dive

Deep text.

";
        assert_eq!(extract_section(md, "Overview"), Some(expected.to_owned()));
        assert_eq!(
            extract_section(md, "  Overview  "),
            Some(expected.to_owned())
        );

        let next_expected = "\
## Next Section

Should not appear.

";
        assert_eq!(
            extract_section(md, "Next Section"),
            Some(next_expected.to_owned())
        );

        let last_expected = "\
# Another Root

Also excluded.
";
        assert_eq!(
            extract_section(md, "Another Root"),
            Some(last_expected.to_owned())
        );
    }

    #[test]
    fn extract_section_ignores_fake_headings_in_code_blocks_and_blockquotes() {
        let md = "\
## Usage

```markdown
## fake
# also fake
```

> ## quoted fake

Still inside Usage.

## Appendix

End.
";
        let expected = "\
## Usage

```markdown
## fake
# also fake
```

> ## quoted fake

Still inside Usage.

";
        assert_eq!(extract_section(md, "Usage"), Some(expected.to_owned()));
        assert_eq!(extract_section(md, "fake"), None);
        assert_eq!(extract_section(md, "quoted fake"), None);
    }

    #[test]
    fn extract_section_preserves_crlf_and_handles_missing_or_setext() {
        let md = "# Title\r\n\r\n## Section `One`\r\n\r\nLine 1.\r\n### Sub\r\nLine 2.\r\n## Section Two\r\nTail";
        let expected = "## Section `One`\r\n\r\nLine 1.\r\n### Sub\r\nLine 2.\r\n";
        assert_eq!(
            extract_section(md, "Section One"),
            Some(expected.to_owned())
        );
        assert_eq!(
            extract_section(md, "Section Two"),
            Some("## Section Two\r\nTail".to_owned())
        );
        assert_eq!(extract_section(md, "Missing"), None);
        assert_eq!(extract_section(md, "   "), None);

        let setext = "Setext Heading\n==============\n\nBody\n";
        assert_eq!(extract_section(setext, "Setext Heading"), None);
    }

    #[test]
    fn extract_section_stops_at_indented_next_heading_line_start() {
        let md = "  ## Alpha\nBody\n  ## Beta\nMore\n";
        assert_eq!(
            extract_section(md, "Alpha"),
            Some("  ## Alpha\nBody\n".to_owned())
        );
    }

    #[test]
    fn extract_log_h2_headings_validates_dates_line_numbers_and_ignores_code_blocks() {
        let md = "\
# Vault Log

## 2026-03-19

Added initial spec.

### Sub-heading ignored

```markdown
## 2026-01-01
## fake heading inside fence
```

    ## 2026-01-02

## 2026-02-29

Invalid non-leap-year date.

## 2024-02-29

Valid leap-year date.

## Weekly Summary

Not a date.
";
        let headings = extract_log_h2_headings(md);
        assert_eq!(
            headings,
            vec![
                LogHeading {
                    text: "2026-03-19".to_owned(),
                    line: 3,
                    is_valid_date: true,
                },
                LogHeading {
                    text: "2026-02-29".to_owned(),
                    line: 16,
                    is_valid_date: false,
                },
                LogHeading {
                    text: "2024-02-29".to_owned(),
                    line: 20,
                    is_valid_date: true,
                },
                LogHeading {
                    text: "Weekly Summary".to_owned(),
                    line: 24,
                    is_valid_date: false,
                },
            ]
        );
    }

    #[test]
    fn extract_log_h2_headings_handles_crlf_and_empty_h2() {
        let md = "# Log\r\n\r\n## 2026-12-19\r\n\r\n##   \r\n\r\n## 2026-3-9\r\n";
        let headings = extract_log_h2_headings(md);
        assert_eq!(
            headings,
            vec![
                LogHeading {
                    text: "2026-12-19".to_owned(),
                    line: 3,
                    is_valid_date: true,
                },
                LogHeading {
                    text: String::new(),
                    line: 5,
                    is_valid_date: false,
                },
                LogHeading {
                    text: "2026-3-9".to_owned(),
                    line: 7,
                    is_valid_date: false,
                },
            ]
        );
    }
}
