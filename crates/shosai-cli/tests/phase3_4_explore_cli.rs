use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Instant;

use serde_json::Value;
use tempfile::TempDir;

const NOW: &str = "2026-12-19T12:00:00Z";

fn shosai_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shosai")
}

#[expect(clippy::expect_used, reason = "Integration test helper")]
fn run_shosai(cwd: &Path, args: &[&str]) -> Output {
    Command::new(shosai_bin())
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("failed to execute shosai binary")
}

#[expect(clippy::expect_used, reason = "Integration test helper")]
fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("failed to create parent directory");
    }
    fs::write(full, content).expect("failed to write test fixture file");
}

#[expect(clippy::expect_used, reason = "Integration test helper")]
fn parse_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).expect("stdout must be valid JSON")
}

#[expect(clippy::expect_used, reason = "Integration test helper")]
fn collect_paths(json: &Value) -> Vec<String> {
    json.as_array()
        .expect("expected JSON array")
        .iter()
        .map(|v| v["path"].as_str().expect("missing path").to_owned())
        .collect()
}

/// Creates a realistic mixed-visibility Vault covering every spec §4.6 state.
#[expect(clippy::expect_used, reason = "Integration test helper")]
fn create_mixed_vault() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp vault");
    let root = tmp.path();

    // Root config: allow_missing_status = false, stale_after optional (off) by default.
    write_file(
        root,
        "shosai.toml",
        r#"
[vault]
root = true

[exclude]
paths = ["templates/**"]

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = false

[frontmatter.fields.type]
type = "string"
required = "warn"
default = "Note"

[frontmatter.fields.status]
type = "enum"
values = ["draft", "stable", "deprecated", "archived"]
required = "warn"
default = "draft"

[frontmatter.fields.stale_after]
type = "datetime"
required = "off"
"#,
    );

    // Subdirectory config where stale_after is required -> missing stale_after is UnknownFreshness.
    write_file(
        root,
        "strict/shosai.toml",
        r#"
[frontmatter.fields.stale_after]
required = "error"
"#,
    );

    // Reserved & excluded files (never listed or searched).
    write_file(
        root,
        "index.md",
        "---\nokf_version: \"0.3\"\ntitle: \"Vault Index\"\n---\n# Index\nshared_token\n",
    );
    write_file(root, "log.md", "# Log\n\n## 2026-12-19\nshared_token\n");
    write_file(
        root,
        "templates/tpl.md",
        "---\ntype: \"Template\"\nstatus: stable\ntitle: \"Template\"\n---\nshared_token\n",
    );

    // 1. Fresh active note with custom nested frontmatter (for jq filtering).
    write_file(
        root,
        "notes/fresh.md",
        r#"---
type: "Decision"
status: stable
title: "Fresh Decision"
description: "Current architecture choice"
stale_after: "2027-06-01T00:00:00Z"
tags:
  - rust
  - cli
owner: "platform-team"
priority: 1
---
# Fresh Decision

shared_token appears here.

## Details

Implementation details for `shosai`.

### Nested Subheading

Nested detail text.

```markdown
## Fake Heading Inside Code Block
```

## Next Section

After details.
"#,
    );

    // 2. Evergreen active note (no stale_after, root config has required = "off").
    write_file(
        root,
        "notes/evergreen.md",
        r#"---
type: "Guide"
status: draft
title: "Evergreen Guide"
description: ""
---
# Evergreen Guide

Always valid evergreen content.
"#,
    );

    // 3. Stale active note (stale_after in the past).
    write_file(
        root,
        "notes/stale.md",
        r#"---
type: "Runbook"
status: stable
title: "Old Runbook"
stale_after: "2026-01-01T00:00:00Z"
---
# Old Runbook

shared_token in stale runbook.
stale_only_secret_body
"#,
    );

    // 4. Deprecated but NOT stale note with superseded_by.
    write_file(
        root,
        "archive/deprecated_fresh.md",
        r#"---
type: "Decision"
status: deprecated
title: "Legacy OKF Design"
stale_after: "2027-06-01T00:00:00Z"
superseded_by: "/notes/fresh.md"
---
# Legacy OKF Design

shared_token in deprecated fresh note.
deprecated_only_secret_body
"#,
    );

    // 5. Both deprecated AND stale note with superseded_by.
    write_file(
        root,
        "archive/deprecated_stale.md",
        r#"---
type: "Decision"
status: deprecated
title: "Ancient Design"
stale_after: "2025-01-01T00:00:00Z"
superseded_by: "/notes/fresh.md"
---
# Ancient Design

deprecated_and_stale_token
"#,
    );

    // 6. Missing status (hidden because allow_missing_status = false).
    write_file(
        root,
        "notes/no_status.md",
        r#"---
type: "Memo"
title: "Statusless Memo"
---
# Statusless Memo

missing_status_token
"#,
    );

    // 7. Inactive status ("archived" not in active_statuses).
    write_file(
        root,
        "notes/inactive.md",
        r#"---
type: "Memo"
status: archived
title: "Archived Memo"
---
# Archived Memo

inactive_status_token
"#,
    );

    // 8. Missing frontmatter (plain hand-written markdown).
    write_file(
        root,
        "notes/plain.md",
        "# Hand-Written Note\n\nplain_no_frontmatter_token\n",
    );

    // 9. Malformed YAML frontmatter (OKF001).
    write_file(
        root,
        "notes/malformed.md",
        "---\ntitle: [unclosed\n---\nmalformed_body_token\n",
    );

    // 10. Unknown freshness in strict/ (stale_after required = "error" but omitted).
    write_file(
        root,
        "strict/missing_stale.md",
        r#"---
type: "Spec"
status: stable
title: "Strict Missing Stale"
---
# Strict Missing Stale

strict_unknown_freshness_token
"#,
    );

    tmp
}

#[test]
fn e2e_list_default_human_json_and_empty_scope() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // Default `list`: only fresh & evergreen active notes in lexicographical path order.
    let human = run_shosai(root, &["--now", NOW, "list"]);
    assert_eq!(
        human.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let stdout = String::from_utf8_lossy(&human.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "notes/evergreen.md\tGuide\tdraft\t-\tEvergreen Guide",
            "notes/fresh.md\tDecision\tstable\t2027-06-01T00:00:00Z\tFresh Decision",
        ]
    );

    // `--json`: exposes freshness, warnings, and full frontmatter for jq filtering.
    let json_out = run_shosai(root, &["--now", NOW, "--json", "list"]);
    assert_eq!(json_out.status.code(), Some(0));
    let items = parse_json(&json_out);
    let arr = items.as_array().unwrap();
    assert_eq!(arr.len(), 2);

    assert_eq!(arr[0]["path"], "notes/evergreen.md");
    assert_eq!(arr[0]["freshness"], "evergreen");
    assert_eq!(arr[0]["description"], "");
    assert_eq!(arr[0]["stale_after"], Value::Null);
    assert_eq!(arr[0]["warnings"], serde_json::json!([]));

    assert_eq!(arr[1]["path"], "notes/fresh.md");
    assert_eq!(arr[1]["type"], "Decision");
    assert_eq!(arr[1]["status"], "stable");
    assert_eq!(arr[1]["freshness"], "fresh");
    assert_eq!(arr[1]["title"], "Fresh Decision");
    assert_eq!(arr[1]["description"], "Current architecture choice");
    assert_eq!(arr[1]["stale_after"], "2027-06-01T00:00:00Z");
    assert_eq!(arr[1]["frontmatter"]["owner"], "platform-team");
    assert_eq!(arr[1]["frontmatter"]["priority"], 1);
    assert_eq!(
        arr[1]["frontmatter"]["tags"],
        serde_json::json!(["rust", "cli"])
    );

    // Directory scope with 0 matching notes still exits 0.
    let empty_scope = run_shosai(root, &["--now", NOW, "--json", "list", "archive"]);
    assert_eq!(empty_scope.status.code(), Some(0));
    assert_eq!(parse_json(&empty_scope), serde_json::json!([]));

    let empty_human = run_shosai(root, &["--now", NOW, "list", "archive"]);
    assert_eq!(empty_human.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&empty_human.stdout), "");
}

#[test]
fn e2e_list_override_flags_are_independent_and_all_includes_malformed() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // `--include-stale` ONLY unlocks stale & unknown freshness, never deprecated.
    let stale_only = run_shosai(root, &["--now", NOW, "--json", "list", "--include-stale"]);
    assert_eq!(stale_only.status.code(), Some(0));
    let stale_json = parse_json(&stale_only);
    assert_eq!(
        collect_paths(&stale_json),
        vec![
            "notes/evergreen.md",
            "notes/fresh.md",
            "notes/stale.md",
            "strict/missing_stale.md",
        ]
    );
    assert_eq!(stale_json[2]["freshness"], "stale");
    assert_eq!(stale_json[3]["freshness"], "unknown");

    // `--include-deprecated` ONLY unlocks deprecated-fresh, never stale or deprecated-stale.
    let dep_only = run_shosai(
        root,
        &["--now", NOW, "--json", "list", "--include-deprecated"],
    );
    assert_eq!(dep_only.status.code(), Some(0));
    assert_eq!(
        collect_paths(&parse_json(&dep_only)),
        vec![
            "archive/deprecated_fresh.md",
            "notes/evergreen.md",
            "notes/fresh.md",
        ]
    );

    // Both `--include-stale` AND `--include-deprecated` unlock `deprecated_stale.md` too.
    let both = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "list",
            "--include-stale",
            "--include-deprecated",
        ],
    );
    assert_eq!(both.status.code(), Some(0));
    assert_eq!(
        collect_paths(&parse_json(&both)),
        vec![
            "archive/deprecated_fresh.md",
            "archive/deprecated_stale.md",
            "notes/evergreen.md",
            "notes/fresh.md",
            "notes/stale.md",
            "strict/missing_stale.md",
        ]
    );

    // `--all`: includes missing/malformed frontmatter, missing status, inactive status.
    let all = run_shosai(root, &["--now", NOW, "--json", "list", "--all"]);
    assert_eq!(all.status.code(), Some(0));
    let all_json = parse_json(&all);
    assert_eq!(
        collect_paths(&all_json),
        vec![
            "archive/deprecated_fresh.md",
            "archive/deprecated_stale.md",
            "notes/evergreen.md",
            "notes/fresh.md",
            "notes/inactive.md",
            "notes/malformed.md",
            "notes/no_status.md",
            "notes/plain.md",
            "notes/stale.md",
            "strict/missing_stale.md",
        ]
    );

    let all_arr = all_json.as_array().unwrap();
    let plain = all_arr
        .iter()
        .find(|v| v["path"] == "notes/plain.md")
        .unwrap();
    assert_eq!(plain["freshness"], "unknown");
    assert_eq!(plain["frontmatter"], serde_json::json!({}));

    let malformed = all_arr
        .iter()
        .find(|v| v["path"] == "notes/malformed.md")
        .unwrap();
    assert_eq!(malformed["freshness"], "unknown");
    assert_eq!(malformed["frontmatter"], serde_json::json!({}));
}

#[test]
fn e2e_read_visibility_gate_warnings_and_superseded_by() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // `.md` extension is optional; clean fresh note has no warning banner.
    let ok_no_ext = run_shosai(root, &["--now", NOW, "read", "notes/fresh"]);
    assert_eq!(ok_no_ext.status.code(), Some(0));
    let body = String::from_utf8_lossy(&ok_no_ext.stdout);
    assert!(body.starts_with("# Fresh Decision\n"));
    assert!(!body.contains("# [WARNING:"));
    assert!(body.contains("shared_token appears here."));

    // `--json` output includes path, freshness, warnings, frontmatter, content.
    let ok_json = run_shosai(root, &["--now", NOW, "--json", "read", "notes/fresh.md"]);
    assert_eq!(ok_json.status.code(), Some(0));
    let parsed = parse_json(&ok_json);
    assert_eq!(parsed["path"], "notes/fresh.md");
    assert_eq!(parsed["freshness"], "fresh");
    assert_eq!(parsed["warnings"], serde_json::json!([]));
    assert!(parsed.get("section").is_none());
    assert_eq!(parsed["frontmatter"]["owner"], "platform-team");

    // Stale note without `--include-stale` exits 3 and leaks NO body.
    let blocked_stale = run_shosai(root, &["--now", NOW, "read", "notes/stale"]);
    assert_eq!(blocked_stale.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&blocked_stale.stdout), "");
    let stderr = String::from_utf8_lossy(&blocked_stale.stderr);
    assert!(stderr.contains("stale"));
    assert!(!stderr.contains("stale_only_secret_body"));

    // Deprecated note exits 3 and reports `superseded_by` in human stderr and JSON error.
    let blocked_dep_human = run_shosai(root, &["--now", NOW, "read", "archive/deprecated_fresh"]);
    assert_eq!(blocked_dep_human.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&blocked_dep_human.stdout), "");
    let dep_stderr = String::from_utf8_lossy(&blocked_dep_human.stderr);
    assert!(dep_stderr.contains("superseded_by: /notes/fresh.md"));
    assert!(!dep_stderr.contains("deprecated_only_secret_body"));

    let blocked_dep_json = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "read",
            "archive/deprecated_fresh.md",
        ],
    );
    assert_eq!(blocked_dep_json.status.code(), Some(3));
    let dep_err = parse_json(&blocked_dep_json);
    assert_eq!(dep_err["error"]["code"], "visibility_blocked");
    assert_eq!(dep_err["error"]["superseded_by"], "/notes/fresh.md");

    // Flag independence: wrong flag still exits 3.
    assert_eq!(
        run_shosai(
            root,
            &[
                "--now",
                NOW,
                "read",
                "archive/deprecated_fresh",
                "--include-stale",
            ],
        )
        .status
        .code(),
        Some(3)
    );
    assert_eq!(
        run_shosai(
            root,
            &["--now", NOW, "read", "notes/stale", "--include-deprecated"],
        )
        .status
        .code(),
        Some(3)
    );

    // Unlocking stale/deprecated prepends `# [WARNING: ...]` in human mode & populates `warnings` in JSON.
    let unlocked_stale = run_shosai(
        root,
        &["--now", NOW, "read", "notes/stale", "--include-stale"],
    );
    assert_eq!(unlocked_stale.status.code(), Some(0));
    let stale_stdout = String::from_utf8_lossy(&unlocked_stale.stdout);
    assert!(stale_stdout.starts_with("# [WARNING: stale (stale_after: 2026-01-01T00:00:00Z)]\n"));
    assert!(stale_stdout.contains("stale_only_secret_body"));

    let unlocked_dep_json = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "read",
            "archive/deprecated_fresh",
            "--include-deprecated",
        ],
    );
    assert_eq!(unlocked_dep_json.status.code(), Some(0));
    let dep_ok = parse_json(&unlocked_dep_json);
    assert_eq!(
        dep_ok["warnings"],
        serde_json::json!(["deprecated (superseded_by: /notes/fresh.md)"])
    );
    assert!(
        dep_ok["content"]
            .as_str()
            .unwrap()
            .contains("deprecated_only_secret_body")
    );
}

#[test]
fn e2e_read_section_extraction_and_error_codes() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // `--section` extracts exact section (including subheadings, ignoring code-block fake headings).
    let section_out = run_shosai(
        root,
        &["--now", NOW, "read", "notes/fresh", "--section", "Details"],
    );
    assert_eq!(section_out.status.code(), Some(0));
    let sec_text = String::from_utf8_lossy(&section_out.stdout);
    assert!(sec_text.starts_with("## Details\n"));
    assert!(sec_text.contains("### Nested Subheading"));
    assert!(sec_text.contains("## Fake Heading Inside Code Block"));
    assert!(!sec_text.contains("## Next Section"));

    // `--section` in `--json` mode includes `"section": "Details"`.
    let section_json = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "read",
            "notes/fresh",
            "--section",
            "Details",
        ],
    );
    assert_eq!(section_json.status.code(), Some(0));
    let sec_parsed = parse_json(&section_json);
    assert_eq!(sec_parsed["section"], "Details");
    assert!(
        sec_parsed["content"]
            .as_str()
            .unwrap()
            .starts_with("## Details\n")
    );

    // Missing `--section` returns exit code 2 (`section_not_found`).
    let missing_sec = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "read",
            "notes/fresh",
            "--section",
            "Does Not Exist",
        ],
    );
    assert_eq!(missing_sec.status.code(), Some(2));
    assert_eq!(
        parse_json(&missing_sec)["error"]["code"],
        "section_not_found"
    );

    // Missing file and path escaping vault return exit code 2.
    assert_eq!(
        run_shosai(root, &["--now", NOW, "read", "notes/nonexistent"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_shosai(root, &["--now", NOW, "read", "../outside"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn e2e_search_mixed_corpus_skipped_summary_and_exit_codes() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // Mixed corpus search: shows only fresh hit + `---` + skipped summary with redirect.
    let mixed_human = run_shosai(root, &["--now", NOW, "search", "shared_token"]);
    assert_eq!(mixed_human.status.code(), Some(0));
    let out = String::from_utf8_lossy(&mixed_human.stdout);
    assert!(out.contains(
        "notes/fresh.md [type=Decision | status=stable | stale_after=2027-06-01T00:00:00Z]\n"
    ));
    assert!(out.contains("  15: shared_token appears here.\n"));
    assert!(out.contains("---\n"));
    assert!(out.contains(
        "skipped: 1 deprecated note matched (\"archive/deprecated_fresh.md\" -> \"/notes/fresh.md\"; pass --include-deprecated to view)\n"
    ));
    assert!(out.contains(
        "skipped: 1 stale note matched (\"notes/stale.md\"; pass --include-stale to view)\n"
    ));
    assert!(!out.contains("shared_token in stale runbook"));
    assert!(!out.contains("shared_token in deprecated fresh note"));

    // Mixed corpus `--json` output exposes query, hits, skipped, and redirects.
    let mixed_json = run_shosai(root, &["--now", NOW, "--json", "search", "shared_token"]);
    assert_eq!(mixed_json.status.code(), Some(0));
    let j = parse_json(&mixed_json);
    assert_eq!(j["query"]["pattern"], "shared_token");
    assert_eq!(j["hits"].as_array().unwrap().len(), 1);
    assert_eq!(j["hits"][0]["path"], "notes/fresh.md");
    assert_eq!(j["hits"][0]["freshness"], "fresh");
    assert_eq!(j["hits"][0]["matches"][0]["line_number"], 15);
    assert_eq!(j["skipped"].as_array().unwrap().len(), 2);
    assert_eq!(
        j["redirects"],
        serde_json::json!([
            {
                "from": "archive/deprecated_fresh.md",
                "to": "/notes/fresh.md",
                "reason": "deprecated"
            }
        ])
    );

    // Zero visible hits but hidden hits exist -> exit 1 AND still emits skipped summary!
    let zero_vis_human = run_shosai(
        root,
        &["--now", NOW, "search", "deprecated_only_secret_body"],
    );
    assert_eq!(zero_vis_human.status.code(), Some(1));
    let zv_stdout = String::from_utf8_lossy(&zero_vis_human.stdout);
    assert!(!zv_stdout.starts_with("---\n"));
    assert!(zv_stdout.contains(
        "skipped: 1 deprecated note matched (\"archive/deprecated_fresh.md\" -> \"/notes/fresh.md\"; pass --include-deprecated to view)\n"
    ));

    let zero_vis_json = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "search",
            "deprecated_only_secret_body",
        ],
    );
    assert_eq!(zero_vis_json.status.code(), Some(1));
    let zv_j = parse_json(&zero_vis_json);
    assert_eq!(zv_j["hits"], serde_json::json!([]));
    assert_eq!(zv_j["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(zv_j["redirects"].as_array().unwrap().len(), 1);

    // Completely unmatched pattern -> exit 1; invalid regex -> exit 2.
    let no_match = run_shosai(
        root,
        &["--now", NOW, "search", "definitely_not_anywhere_xyz"],
    );
    assert_eq!(no_match.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&no_match.stdout), "");

    let bad_regex = run_shosai(root, &["--now", NOW, "--json", "search", "[unclosed"]);
    assert_eq!(bad_regex.status.code(), Some(2));
    assert_eq!(
        parse_json(&bad_regex)["error"]["code"],
        "invalid_search_pattern"
    );
}

#[test]
fn e2e_search_regex_case_fixed_context_and_crlf() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // CRLF note: lines 1..=5 are frontmatter, lines 6..=9 are body.
    write_file(
        root,
        "notes/crlf.md",
        "---\r\ntype: \"Note\"\r\nstatus: stable\r\ntitle: \"CRLF Note\"\r\n---\r\nIntro before match\r\nPhase 12 marker: [a-z]+ exact\r\nAfter match context\r\nCaseSensitive TARGET_WORD\r\n",
    );

    // Regex + `-C 1` + CRLF real line numbers.
    let regex_ctx = run_shosai(
        root,
        &["--now", NOW, "search", r"^Phase\s+\d+\s+marker", "-C", "1"],
    );
    assert_eq!(regex_ctx.status.code(), Some(0));
    let ctx_out = String::from_utf8_lossy(&regex_ctx.stdout);
    assert!(ctx_out.contains("notes/crlf.md [type=Note | status=stable]\n"));
    assert!(ctx_out.contains("  6- Intro before match\n"));
    assert!(ctx_out.contains("  7: Phase 12 marker: [a-z]+ exact\n"));
    assert!(ctx_out.contains("  8- After match context\n"));
    assert!(!ctx_out.contains('\r'));

    // `-F` fixed literal string matching.
    let fixed = run_shosai(root, &["--now", NOW, "--json", "search", "-F", "[a-z]+"]);
    assert_eq!(fixed.status.code(), Some(0));
    let fixed_j = parse_json(&fixed);
    assert_eq!(fixed_j["hits"].as_array().unwrap().len(), 1);
    assert_eq!(fixed_j["hits"][0]["path"], "notes/crlf.md");
    assert_eq!(fixed_j["hits"][0]["matches"][0]["line_number"], 7);

    // `-i` case-insensitive matching.
    let ci = run_shosai(
        root,
        &["--now", NOW, "--json", "search", "-i", "target_word"],
    );
    assert_eq!(ci.status.code(), Some(0));
    let ci_j = parse_json(&ci);
    assert_eq!(ci_j["hits"].as_array().unwrap().len(), 1);
    assert_eq!(ci_j["hits"][0]["matches"][0]["line_number"], 9);
}

#[test]
fn e2e_search_visibility_overrides_and_dir_scope() {
    let tmp = create_mixed_vault();
    let root = tmp.path();

    // `--include-deprecated` and `--include-stale` independently unlock hidden hits.
    let with_dep = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "search",
            "shared_token",
            "--include-deprecated",
        ],
    );
    assert_eq!(with_dep.status.code(), Some(0));
    let dep_j = parse_json(&with_dep);
    assert_eq!(
        collect_paths(&dep_j["hits"]),
        vec!["archive/deprecated_fresh.md", "notes/fresh.md"]
    );
    assert_eq!(collect_paths(&dep_j["skipped"]), vec!["notes/stale.md"]);

    let with_stale = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "search",
            "shared_token",
            "--include-stale",
        ],
    );
    assert_eq!(with_stale.status.code(), Some(0));
    let stale_j = parse_json(&with_stale);
    assert_eq!(
        collect_paths(&stale_j["hits"]),
        vec!["notes/fresh.md", "notes/stale.md"]
    );
    assert_eq!(
        collect_paths(&stale_j["skipped"]),
        vec!["archive/deprecated_fresh.md"]
    );

    // `--all` unlocks frontmatter-less notes cleanly without empty `[]` brackets.
    let plain_all = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "search",
            "plain_no_frontmatter_token",
            "--all",
        ],
    );
    assert_eq!(plain_all.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&plain_all.stdout),
        "notes/plain.md\n  3: plain_no_frontmatter_token\n"
    );

    // Directory scope `[dir]` restricts search cleanly.
    let scoped = run_shosai(
        root,
        &[
            "--now",
            NOW,
            "--json",
            "search",
            "shared_token",
            "archive",
            "--include-deprecated",
        ],
    );
    assert_eq!(scoped.status.code(), Some(0));
    let scoped_j = parse_json(&scoped);
    assert_eq!(scoped_j["query"]["dir"], "archive");
    assert_eq!(
        collect_paths(&scoped_j["hits"]),
        vec!["archive/deprecated_fresh.md"]
    );
    assert_eq!(scoped_j["skipped"], serde_json::json!([]));
}

#[test]
fn e2e_search_200_note_corpus_accuracy_and_performance() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    write_file(
        root,
        "shosai.toml",
        r#"
[vault]
root = true

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = false
"#,
    );

    // 120 fresh notes (60 matching, 60 non-matching)
    for i in 0..120 {
        let marker = if i % 2 == 0 {
            "corpus_needle_alpha"
        } else {
            "other_content"
        };
        write_file(
            root,
            &format!("fresh/note_{i:03}.md"),
            &format!(
                "---\ntype: \"Note\"\nstatus: stable\ntitle: \"Fresh {i}\"\nstale_after: \"2027-06-01T00:00:00Z\"\n---\n# Fresh {i}\n\nLine with {marker}.\n"
            ),
        );
    }

    // 40 stale notes (all matching)
    for i in 0..40 {
        write_file(
            root,
            &format!("stale/note_{i:03}.md"),
            &format!(
                "---\ntype: \"Note\"\nstatus: stable\ntitle: \"Stale {i}\"\nstale_after: \"2026-01-01T00:00:00Z\"\n---\n# Stale {i}\n\nStale corpus_needle_alpha.\n"
            ),
        );
    }

    // 40 deprecated notes with superseded_by (all matching)
    for i in 0..40 {
        write_file(
            root,
            &format!("deprecated/note_{i:03}.md"),
            &format!(
                "---\ntype: \"Note\"\nstatus: deprecated\ntitle: \"Deprecated {i}\"\nstale_after: \"2027-06-01T00:00:00Z\"\nsuperseded_by: \"/fresh/note_{i:03}.md\"\n---\n# Deprecated {i}\n\nDeprecated corpus_needle_alpha.\n"
            ),
        );
    }

    let started = Instant::now();
    let out = run_shosai(
        root,
        &["--now", NOW, "--json", "search", "corpus_needle_alpha"],
    );
    let elapsed = started.elapsed();

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let json = parse_json(&out);
    let hits = json["hits"].as_array().unwrap();
    let skipped = json["skipped"].as_array().unwrap();
    let redirects = json["redirects"].as_array().unwrap();

    assert_eq!(hits.len(), 60);
    assert_eq!(skipped.len(), 80);
    assert_eq!(redirects.len(), 40);

    // Verify lexicographical ordering and exact line numbers of hits.
    assert_eq!(hits[0]["path"], "fresh/note_000.md");
    assert_eq!(hits[59]["path"], "fresh/note_118.md");
    for hit in hits {
        assert_eq!(hit["matches"][0]["line_number"], 9);
    }

    // Human mode should also truncate preview cleanly without flooding.
    let human = run_shosai(root, &["--now", NOW, "search", "corpus_needle_alpha"]);
    assert_eq!(human.status.code(), Some(0));
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    assert!(human_stdout.contains("skipped: 40 deprecated notes matched ("));
    assert!(human_stdout.contains("+30 more"));
    assert!(human_stdout.contains("skipped: 40 stale notes matched ("));

    // Generous sanity bound so CI never flakes while still verifying fast execution.
    assert!(
        elapsed.as_secs() < 15,
        "200-note search took unexpectedly long: {elapsed:?}"
    );
}
