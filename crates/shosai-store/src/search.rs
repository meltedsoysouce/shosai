//! Full-text body search engine powered by `grep-regex` and `grep-searcher`.

use std::borrow::Cow;
use std::io;

use camino::Utf8PathBuf;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use serde::Serialize;

use crate::error::StoreError;

/// Parameters controlling how a note body is searched (spec §5.2 #8 `search`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// Regular expression or literal pattern to search for.
    pub pattern: String,
    /// Perform case-insensitive matching (`-i`).
    pub ignore_case: bool,
    /// Treat `pattern` as a literal string rather than a regular expression (`-F`).
    pub fixed_strings: bool,
    /// Number of leading and trailing context lines to include around each match (`-C`).
    pub context_lines: usize,
}

/// A single matching or contextual line returned by [`SearchMatcher::search_body`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchLine {
    /// 1-indexed line number in the original full Markdown file.
    pub line_number: usize,
    /// Line contents with any trailing `\r\n` or `\n` stripped.
    pub text: String,
    /// `true` if emitted as before/after context, `false` if the line itself matched.
    pub is_context: bool,
}

/// Compiled full-text search matcher reusable across many note bodies.
#[derive(Debug, Clone)]
pub struct SearchMatcher {
    matcher: RegexMatcher,
    context_lines: usize,
}

impl SearchMatcher {
    /// Compiles a [`SearchQuery`] into a reusable [`SearchMatcher`].
    ///
    /// Configures `grep-regex` with line-oriented multi-line anchors (`^` / `$`),
    /// `line_terminator(Some(b'\n'))`, case sensitivity, and fixed-string mode.
    ///
    /// # Errors
    /// Returns [`StoreError::InvalidSearchPattern`] if `query.pattern` cannot be
    /// compiled as a valid single-line search pattern.
    pub fn compile(query: &SearchQuery) -> Result<Self, StoreError> {
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(query.ignore_case)
            .fixed_strings(query.fixed_strings)
            .multi_line(true)
            .line_terminator(Some(b'\n'))
            .build(&query.pattern)
            .map_err(|err| StoreError::InvalidSearchPattern {
                pattern: query.pattern.clone(),
                reason: err.to_string(),
            })?;

        Ok(Self {
            matcher,
            context_lines: query.context_lines,
        })
    }

    /// Searches a note `body` and returns all matching and context lines in
    /// ascending 1-indexed full-file line order.
    ///
    /// `body_start_line` is the 1-indexed line number in the original Markdown
    /// file where `body` begins (e.g., `1` if the file has no frontmatter, or
    /// the line immediately following the closing `---` delimiter).
    ///
    /// CRLF (`\r\n`) line endings are normalized prior to matching so regex `$`
    /// anchors match cleanly on Windows line endings and returned [`MatchLine::text`]
    /// values never retain trailing `\r` or `\n`.
    ///
    /// # Errors
    /// Returns [`StoreError::Io`] if the underlying `grep-searcher` engine
    /// reports an unexpected I/O error.
    pub fn search_body(
        &self,
        body: &str,
        body_start_line: usize,
    ) -> Result<Vec<MatchLine>, StoreError> {
        if body.is_empty() {
            return Ok(Vec::new());
        }

        let normalized = normalize_crlf(body);
        let mut searcher = SearcherBuilder::new()
            .line_number(true)
            .before_context(self.context_lines)
            .after_context(self.context_lines)
            .bom_sniffing(false)
            .build();

        let mut sink = CollectSink {
            line_offset: body_start_line.saturating_sub(1),
            lines: Vec::new(),
        };

        searcher
            .search_slice(&self.matcher, normalized.as_bytes(), &mut sink)
            .map_err(search_io_error)?;

        Ok(sink.lines)
    }

    /// Performs a fast existence check, stopping immediately upon the first match.
    ///
    /// Used for excluded-note skipped summaries and `superseded_by` redirect
    /// detection without collecting line text or context windows.
    ///
    /// # Errors
    /// Returns [`StoreError::Io`] if the underlying `grep-searcher` engine
    /// reports an unexpected I/O error.
    pub fn has_match(&self, body: &str) -> Result<bool, StoreError> {
        if body.is_empty() {
            return Ok(false);
        }

        let normalized = normalize_crlf(body);
        let mut searcher = SearcherBuilder::new()
            .line_number(false)
            .bom_sniffing(false)
            .build();

        let mut sink = ExistsSink { matched: false };

        searcher
            .search_slice(&self.matcher, normalized.as_bytes(), &mut sink)
            .map_err(search_io_error)?;

        Ok(sink.matched)
    }
}

fn normalize_crlf(input: &str) -> Cow<'_, str> {
    if input.contains("\r\n") {
        Cow::Owned(input.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(input)
    }
}

fn strip_line_ending(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    bytes.strip_suffix(b"\r").unwrap_or(bytes)
}

fn decode_line(bytes: &[u8]) -> String {
    let trimmed = strip_line_ending(bytes);
    match std::str::from_utf8(trimmed) {
        Ok(text) => text.to_owned(),
        Err(_) => String::from_utf8_lossy(trimmed).into_owned(),
    }
}

fn search_io_error(source: io::Error) -> StoreError {
    StoreError::Io {
        path: Utf8PathBuf::from("<search-body>"),
        source,
    }
}

struct CollectSink {
    line_offset: usize,
    lines: Vec<MatchLine>,
}

impl CollectSink {
    fn push_line(&mut self, raw_line: Option<u64>, bytes: &[u8], is_context: bool) {
        let relative_line = raw_line.and_then(|n| usize::try_from(n).ok()).unwrap_or(1);
        let line_number = relative_line.saturating_add(self.line_offset);

        if let Some(last) = self.lines.last_mut()
            && last.line_number == line_number
        {
            if !is_context {
                last.is_context = false;
            }
            return;
        }

        self.lines.push(MatchLine {
            line_number,
            text: decode_line(bytes),
            is_context,
        });
    }
}

impl Sink for CollectSink {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.push_line(mat.line_number(), mat.bytes(), false);
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        self.push_line(context.line_number(), context.bytes(), true);
        Ok(true)
    }
}

struct ExistsSink {
    matched: bool,
}

impl Sink for ExistsSink {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, _mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.matched = true;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pattern: &str) -> SearchQuery {
        SearchQuery {
            pattern: pattern.to_owned(),
            ignore_case: false,
            fixed_strings: false,
            context_lines: 0,
        }
    }

    #[test]
    fn regex_search_matches_patterns_and_line_anchors() {
        let matcher = SearchMatcher::compile(&query(r"^##\s+Phase\s+\d+$")).unwrap();
        let body = "\
# Title
## Phase 1
Some notes about Phase 2
## Phase 2
## Phase 3 extra
## Phase 10";

        let lines = matcher.search_body(body, 1).unwrap();
        assert_eq!(
            lines,
            vec![
                MatchLine {
                    line_number: 2,
                    text: "## Phase 1".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 4,
                    text: "## Phase 2".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 6,
                    text: "## Phase 10".to_owned(),
                    is_context: false,
                },
            ]
        );
    }

    #[test]
    fn case_sensitive_and_case_insensitive_search() {
        let body = "Shosai Vault\nshosai cli\nSHOSAI SPEC\nother line\n";

        let sensitive = SearchMatcher::compile(&query("shosai")).unwrap();
        let sensitive_hits = sensitive.search_body(body, 1).unwrap();
        assert_eq!(
            sensitive_hits,
            vec![MatchLine {
                line_number: 2,
                text: "shosai cli".to_owned(),
                is_context: false,
            }]
        );

        let insensitive = SearchMatcher::compile(&SearchQuery {
            pattern: "shosai".to_owned(),
            ignore_case: true,
            fixed_strings: false,
            context_lines: 0,
        })
        .unwrap();
        let insensitive_hits = insensitive.search_body(body, 1).unwrap();
        assert_eq!(
            insensitive_hits,
            vec![
                MatchLine {
                    line_number: 1,
                    text: "Shosai Vault".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 2,
                    text: "shosai cli".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 3,
                    text: "SHOSAI SPEC".to_owned(),
                    is_context: false,
                },
            ]
        );
    }

    #[test]
    fn fixed_strings_treats_regex_metacharacters_literally() {
        let body = "\
hello world
pattern is [a-z]+ here
also [A-Z]+ upper
regex (foo|bar)? literal
";

        let literal = SearchMatcher::compile(&SearchQuery {
            pattern: "[a-z]+".to_owned(),
            ignore_case: false,
            fixed_strings: true,
            context_lines: 0,
        })
        .unwrap();
        let hits = literal.search_body(body, 1).unwrap();
        assert_eq!(
            hits,
            vec![MatchLine {
                line_number: 2,
                text: "pattern is [a-z]+ here".to_owned(),
                is_context: false,
            }]
        );

        let literal_ci = SearchMatcher::compile(&SearchQuery {
            pattern: "[a-z]+".to_owned(),
            ignore_case: true,
            fixed_strings: true,
            context_lines: 0,
        })
        .unwrap();
        let hits_ci = literal_ci.search_body(body, 1).unwrap();
        assert_eq!(hits_ci.len(), 2);
        assert_eq!(hits_ci[0].line_number, 2);
        assert_eq!(hits_ci[1].line_number, 3);

        let parens = SearchMatcher::compile(&SearchQuery {
            pattern: "(foo|bar)?".to_owned(),
            ignore_case: false,
            fixed_strings: true,
            context_lines: 0,
        })
        .unwrap();
        assert_eq!(
            parens.search_body(body, 1).unwrap(),
            vec![MatchLine {
                line_number: 4,
                text: "regex (foo|bar)? literal".to_owned(),
                is_context: false,
            }]
        );
    }

    #[test]
    fn context_lines_c1_with_non_overlapping_and_overlapping_windows() {
        let body = "\
line 1
HIT one
line 3
HIT two
line 5
line 6
line 7
line 8
HIT three
line 10
";
        let matcher = SearchMatcher::compile(&SearchQuery {
            pattern: "HIT".to_owned(),
            ignore_case: false,
            fixed_strings: false,
            context_lines: 1,
        })
        .unwrap();

        let lines = matcher.search_body(body, 1).unwrap();
        assert_eq!(
            lines,
            vec![
                MatchLine {
                    line_number: 1,
                    text: "line 1".to_owned(),
                    is_context: true,
                },
                MatchLine {
                    line_number: 2,
                    text: "HIT one".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 3,
                    text: "line 3".to_owned(),
                    is_context: true,
                },
                MatchLine {
                    line_number: 4,
                    text: "HIT two".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 5,
                    text: "line 5".to_owned(),
                    is_context: true,
                },
                MatchLine {
                    line_number: 8,
                    text: "line 8".to_owned(),
                    is_context: true,
                },
                MatchLine {
                    line_number: 9,
                    text: "HIT three".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 10,
                    text: "line 10".to_owned(),
                    is_context: true,
                },
            ]
        );
    }

    #[test]
    fn context_lines_c2_with_overlapping_and_adjacent_matches() {
        let body = "\
l1
l2
MATCH A
MATCH B
l5
l6
MATCH C
l8
l9
";
        let matcher = SearchMatcher::compile(&SearchQuery {
            pattern: "MATCH".to_owned(),
            ignore_case: false,
            fixed_strings: false,
            context_lines: 2,
        })
        .unwrap();

        let lines = matcher.search_body(body, 1).unwrap();
        let expected = vec![
            (1, "l1", true),
            (2, "l2", true),
            (3, "MATCH A", false),
            (4, "MATCH B", false),
            (5, "l5", true),
            (6, "l6", true),
            (7, "MATCH C", false),
            (8, "l8", true),
            (9, "l9", true),
        ];
        assert_eq!(
            lines
                .iter()
                .map(|m| (m.line_number, m.text.as_str(), m.is_context))
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn adjusts_line_numbers_by_body_start_line() {
        // Simulates a Markdown file where frontmatter occupies lines 1..=7
        // and the body starts at line 8.
        let body = "intro line\ntarget match here\nclosing line\n";
        let matcher = SearchMatcher::compile(&SearchQuery {
            pattern: "target".to_owned(),
            ignore_case: false,
            fixed_strings: false,
            context_lines: 1,
        })
        .unwrap();

        let lines = matcher.search_body(body, 8).unwrap();
        assert_eq!(
            lines,
            vec![
                MatchLine {
                    line_number: 8,
                    text: "intro line".to_owned(),
                    is_context: true,
                },
                MatchLine {
                    line_number: 9,
                    text: "target match here".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 10,
                    text: "closing line".to_owned(),
                    is_context: true,
                },
            ]
        );

        // Edge case: body_start_line == 0 saturates cleanly to 1-indexed body lines.
        let zero_based = matcher.search_body(body, 0).unwrap();
        assert_eq!(zero_based[0].line_number, 1);
        assert_eq!(zero_based[1].line_number, 2);
        assert_eq!(zero_based[2].line_number, 3);
    }

    #[test]
    fn crlf_inputs_match_end_of_line_anchors_and_strip_cr_lf() {
        let body = "before line\r\nexact end\r\nafter line\r\nexact end extra\r\nfinal line";
        let matcher = SearchMatcher::compile(&SearchQuery {
            pattern: r"^exact end$".to_owned(),
            ignore_case: false,
            fixed_strings: false,
            context_lines: 1,
        })
        .unwrap();

        let lines = matcher.search_body(body, 5).unwrap();
        assert_eq!(
            lines,
            vec![
                MatchLine {
                    line_number: 5,
                    text: "before line".to_owned(),
                    is_context: true,
                },
                MatchLine {
                    line_number: 6,
                    text: "exact end".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 7,
                    text: "after line".to_owned(),
                    is_context: true,
                },
            ]
        );
        for line in &lines {
            assert!(!line.text.contains('\r'));
            assert!(!line.text.contains('\n'));
        }

        // Also ensure `.` does not match `\r` before `$` on CRLF inputs.
        let dot_end = SearchMatcher::compile(&query(r"end.$")).unwrap();
        assert!(!dot_end.has_match("exact end\r\n").unwrap());
        assert!(matcher.has_match(body).unwrap());
    }

    #[test]
    fn unicode_and_japanese_text_matching() {
        let body = "\
# 書斎（Shosai）設計メモ
`shosai.toml` をルートから対象ディレクトリまで順に適用。
期限切れノートは既定で除外される。
日本語とASCIIの混在テスト: 状態=draft
";
        let matcher = SearchMatcher::compile(&SearchQuery {
            pattern: r"書斎.*メモ|対象ディレクトリ".to_owned(),
            ignore_case: false,
            fixed_strings: false,
            context_lines: 1,
        })
        .unwrap();

        let lines = matcher.search_body(body, 12).unwrap();
        assert_eq!(
            lines,
            vec![
                MatchLine {
                    line_number: 12,
                    text: "# 書斎（Shosai）設計メモ".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 13,
                    text: "`shosai.toml` をルートから対象ディレクトリまで順に適用。".to_owned(),
                    is_context: false,
                },
                MatchLine {
                    line_number: 14,
                    text: "期限切れノートは既定で除外される。".to_owned(),
                    is_context: true,
                },
            ]
        );

        let jp_fixed = SearchMatcher::compile(&SearchQuery {
            pattern: "期限切れノート".to_owned(),
            ignore_case: false,
            fixed_strings: true,
            context_lines: 0,
        })
        .unwrap();
        assert!(jp_fixed.has_match(body).unwrap());
        assert_eq!(jp_fixed.search_body(body, 1).unwrap()[0].line_number, 3);
    }

    #[test]
    fn invalid_regex_returns_invalid_search_pattern_error() {
        let err = SearchMatcher::compile(&query("[unclosed")).unwrap_err();
        match err {
            StoreError::InvalidSearchPattern { pattern, reason } => {
                assert_eq!(pattern, "[unclosed");
                assert_ne!(reason, "");
            }
            other => unreachable!("expected InvalidSearchPattern, got {other:?}"),
        }

        // Literal newline is rejected when `line_terminator(Some(b'\n'))` is active.
        let nl_err = SearchMatcher::compile(&query(r"foo\nbar")).unwrap_err();
        assert!(matches!(
            nl_err,
            StoreError::InvalidSearchPattern { pattern, .. } if pattern == r"foo\nbar"
        ));
    }

    #[test]
    fn has_match_fast_existence_check() {
        let matcher = SearchMatcher::compile(&SearchQuery {
            pattern: "needle".to_owned(),
            ignore_case: true,
            fixed_strings: false,
            context_lines: 2,
        })
        .unwrap();

        assert!(!matcher.has_match("").unwrap());
        assert!(!matcher.has_match("haystack\nonly\nhere\n").unwrap());
        assert!(
            matcher
                .has_match("NEEDLE on line 1\nmore\nlines\n")
                .unwrap()
        );
        assert!(
            matcher
                .has_match("line 1\nline 2\nfound needle here")
                .unwrap()
        );
        assert_eq!(matcher.search_body("", 1).unwrap(), Vec::new());
    }
}
