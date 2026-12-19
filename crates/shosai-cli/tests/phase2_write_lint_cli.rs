use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const FIXED_NOW: &str = "2026-06-15T12:00:00Z";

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

#[expect(clippy::panic, reason = "Integration test helper")]
fn parse_stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "failed to parse JSON stdout: {err}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        )
    })
}

#[expect(clippy::unwrap_used, reason = "Integration test fixture setup")]
fn setup_schema_vault() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    fs::write(
        root.join("shosai.toml"),
        r#"
[vault]
root = true

[lint]
unknown_fields = "warn"
okf_conformance = true
allow_okf_standard_fields = true

[freshness]
ttl = "30d"
fallback_ttl = "0d"

[frontmatter.fields.type]
type = "string"
required = "error"
default = "Note"

[frontmatter.fields.status]
type = "enum"
values = ["draft", "stable", "deprecated"]
required = "warn"
default = "draft"

[frontmatter.fields.title]
type = "string"
required = "error"

[frontmatter.fields.description]
type = "string"
required = "warn"
default = ""

[frontmatter.fields.created_at]
type = "datetime"
required = "warn"

[frontmatter.fields.stale_after]
type = "datetime"
required = "error"

[frontmatter.fields.tags]
type = "array"
item_type = "string"
required = "off"
"#,
    )
    .unwrap();

    fs::write(
        root.join("index.md"),
        "---\nokf_version: \"0.3\"\n---\n\n# Vault Index\n",
    )
    .unwrap();
    fs::write(
        root.join("log.md"),
        "# Vault Log\n\n## 2026-06-15\n\n- Initialized\n",
    )
    .unwrap();

    tmp
}

#[test]
fn e2e_new_creates_note_with_optional_md_parent_dirs_body_file_and_warnings() {
    let tmp = setup_schema_vault();
    let root = tmp.path();

    let body_src = root.join("draft-body.txt");
    fs::write(&body_src, "# Heading From Body\n\nBody paragraph.\n").unwrap();

    // Omit `.md`, nested parent dir does not exist yet, description defaults to "" (warn-only -> exit 0)
    let out = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "--json",
            "new",
            "deep/nested/my-idea",
            "--type",
            "Decision",
            "--field",
            "tags=rust",
            "--field",
            "tags=cli",
            "--body-file",
            "draft-body.txt",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let json = parse_stdout_json(&out);
    assert_eq!(json["ok"], true);
    assert_eq!(json["path"], "deep/nested/my-idea.md");
    let diags = json["diagnostics"].as_array().unwrap();
    assert!(
        diags.iter().any(|d| d["code"] == "SHS101"
            && d["severity"] == "warn"
            && d["field"] == "description"),
        "expected SHS101 warning for empty description, got {diags:?}"
    );

    let created_path = root.join("deep/nested/my-idea.md");
    assert!(created_path.is_file());
    let content = fs::read_to_string(&created_path).unwrap();
    assert!(content.contains("type: Decision\n"));
    assert!(content.contains("title: Heading From Body\n"));
    assert!(content.contains("created_at: \"2026-06-15T12:00:00Z\"\n"));
    assert!(content.contains("stale_after: \"2026-07-15T12:00:00Z\"\n"));
    assert!(content.contains("tags:\n  - rust\n  - cli\n"));
    assert!(content.ends_with("# Heading From Body\n\nBody paragraph.\n"));

    // Duplicate path must fail with exit code 2 without overwriting
    let dup = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "--json",
            "new",
            "deep/nested/my-idea.md",
            "--title",
            "Should Not Overwrite",
        ],
    );
    assert_eq!(dup.status.code(), Some(2));
    let dup_json = parse_stdout_json(&dup);
    assert_eq!(dup_json["error"]["code"], "already_exists");
    assert_eq!(fs::read_to_string(&created_path).unwrap(), content);
}

#[test]
fn e2e_new_refuses_on_validation_error_and_invalid_field_syntax() {
    let tmp = setup_schema_vault();
    let root = tmp.path();

    // Invalid enum value causes SHS102 error -> exit 1, file MUST NOT be created
    let bad_enum = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "--json",
            "new",
            "notes/invalid-status",
            "--title",
            "Bad Status",
            "--field",
            "status=bogus",
            "--field",
            "description=valid desc",
        ],
    );
    assert_eq!(bad_enum.status.code(), Some(1));
    let json = parse_stdout_json(&bad_enum);
    assert_eq!(json["ok"], false);
    assert_eq!(json["path"], "notes/invalid-status.md");
    let diags = json["diagnostics"].as_array().unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d["code"] == "SHS102" && d["severity"] == "error" && d["field"] == "status"),
        "expected SHS102 error, got {diags:?}"
    );
    assert!(
        !root.join("notes/invalid-status.md").exists(),
        "file must not be created when validation fails"
    );
    assert!(
        !root.join("notes").exists(),
        "parent dir should not be created when validation fails"
    );

    // Human mode refusal also exits 1 without creating file
    let bad_human = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "new",
            "notes/invalid-human",
            "--field",
            "status=bogus",
        ],
    );
    assert_eq!(bad_human.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_human.stdout).contains("SHS102"));
    assert!(!root.join("notes/invalid-human.md").exists());

    // Malformed `--field` (missing `=` or empty key) -> exit 2
    let no_eq = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "new",
            "notes/no-eq",
            "--field",
            "justkey",
        ],
    );
    assert_eq!(no_eq.status.code(), Some(2));
    assert!(!root.join("notes/no-eq.md").exists());

    let empty_key = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "new",
            "notes/empty-key",
            "--field",
            "=value",
        ],
    );
    assert_eq!(empty_key.status.code(), Some(2));
    assert!(!root.join("notes/empty-key.md").exists());

    // Human mode success works cleanly
    let ok_human = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "new",
            "notes/good",
            "--title",
            "Good Note",
            "--field",
            "description=Clean note",
        ],
    );
    assert_eq!(ok_human.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&ok_human.stdout).contains("notes/good.md"));
    assert!(root.join("notes/good.md").is_file());
}

#[test]
fn e2e_lint_fix_idempotence_and_stale_after_non_extension() {
    let tmp = setup_schema_vault();
    let root = tmp.path();
    fs::create_dir_all(root.join("notes")).unwrap();

    // Note 1: handwritten note without frontmatter (gets OKF004 + title from H1 + fallback_ttl)
    fs::write(
        root.join("notes/handwritten.md"),
        "# Handwritten Title\n\nSome prose.\n",
    )
    .unwrap();

    // Note 2: existing offset timestamp + valid existing stale_after (must normalize to UTC without extending)
    fs::write(
        root.join("notes/existing-offset.md"),
        "---\ntype: Note\nstatus: stable\ntitle: Existing Offset\ndescription: Has offset\ncreated_at: \"2026-01-01T09:00:00+09:00\"\nstale_after: \"2026-06-01T09:00:00+09:00\"\n---\nBody.\n",
    )
    .unwrap();

    // 1st `lint --fix` repairs both files; both are stale (handwritten has fallback_ttl=0d -> stale now, existing-offset is 2026-06-01T00:00:00Z < 2026-06-15)
    let first = run_shosai(root, &["--now", FIXED_NOW, "--json", "lint", "--fix"]);
    assert_eq!(
        first.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );
    let first_json = parse_stdout_json(&first);
    assert_eq!(first_json["ok"], true);
    assert_eq!(first_json["summary"]["files_checked"], 4); // index.md, log.md, + 2 notes
    assert_eq!(first_json["summary"]["files_fixed"], 2);
    assert_eq!(first_json["summary"]["errors"], 0);
    assert_eq!(first_json["summary"]["stale"], 2);

    let handwritten_after_1 = fs::read_to_string(root.join("notes/handwritten.md")).unwrap();
    let offset_after_1 = fs::read_to_string(root.join("notes/existing-offset.md")).unwrap();
    assert!(handwritten_after_1.contains("title: Handwritten Title\n"));
    assert!(handwritten_after_1.contains("stale_after: \"2026-06-15T12:00:00Z\"\n"));
    assert!(offset_after_1.contains("created_at: \"2026-01-01T00:00:00Z\"\n"));
    assert!(offset_after_1.contains("stale_after: \"2026-06-01T00:00:00Z\"\n"));

    // 2nd `lint --fix` (even at a later timestamp!) MUST be strictly idempotent:
    // files_fixed == 0 and stale_after MUST NOT be extended.
    let later_now = "2026-08-01T00:00:00Z";
    let second = run_shosai(root, &["--now", later_now, "--json", "lint", "--fix"]);
    assert_eq!(second.status.code(), Some(0));
    let second_json = parse_stdout_json(&second);
    assert_eq!(second_json["ok"], true);
    assert_eq!(second_json["summary"]["files_fixed"], 0);
    assert_eq!(second_json["summary"]["errors"], 0);
    assert_eq!(second_json["summary"]["stale"], 2);

    assert_eq!(
        fs::read_to_string(root.join("notes/handwritten.md")).unwrap(),
        handwritten_after_1
    );
    assert_eq!(
        fs::read_to_string(root.join("notes/existing-offset.md")).unwrap(),
        offset_after_1
    );

    // `--fail-on-stale` turns SHS201 stale notes into exit 1 and `ok: false`
    let fail_stale = run_shosai(
        root,
        &["--now", later_now, "--json", "lint", "--fail-on-stale"],
    );
    assert_eq!(fail_stale.status.code(), Some(1));
    let fail_json = parse_stdout_json(&fail_stale);
    assert_eq!(fail_json["ok"], false);
    assert_eq!(fail_json["summary"]["errors"], 0);
    assert_eq!(fail_json["summary"]["stale"], 2);
}

#[test]
fn e2e_lint_preserves_malformed_yaml_and_checks_reserved_files_and_dedupes_paths() {
    let tmp = setup_schema_vault();
    let root = tmp.path();
    fs::create_dir_all(root.join("notes/sub")).unwrap();

    // Malformed YAML (unclosed frontmatter -> OKF001)
    let broken_content = "---\ntitle: Broken\nno closing fence\n";
    let broken_path = root.join("notes/broken.md");
    fs::write(&broken_path, broken_content).unwrap();

    // Reserved file violations (OKF002):
    // 1. Subdirectory index.md with frontmatter
    let sub_index_content = "---\ntitle: Bad Sub Index\n---\n# Sub\n";
    let sub_index_path = root.join("notes/sub/index.md");
    fs::write(&sub_index_path, sub_index_content).unwrap();
    // 2. Root log.md with non-YYYY-MM-DD H2 heading
    let bad_log_content = "# Log\n\n## Invalid Heading\n";
    fs::write(root.join("log.md"), bad_log_content).unwrap();

    // Run `lint --fix`: must exit 1 and NOT touch broken.md or reserved files
    let out = run_shosai(root, &["--now", FIXED_NOW, "--json", "lint", "--fix"]);
    assert_eq!(out.status.code(), Some(1));
    let json = parse_stdout_json(&out);
    assert_eq!(json["ok"], false);
    assert_eq!(json["summary"]["files_fixed"], 0);
    assert!(json["summary"]["errors"].as_u64().unwrap() >= 3);

    let diags = json["diagnostics"].as_array().unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d["code"] == "OKF001" && d["path"] == "notes/broken.md" && d["axis"] == "okf"),
        "expected OKF001 for broken.md, got {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d["code"] == "OKF002" && d["path"] == "notes/sub/index.md"),
        "expected OKF002 for notes/sub/index.md, got {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d["code"] == "OKF002" && d["path"] == "log.md"),
        "expected OKF002 for log.md, got {diags:?}"
    );

    // Byte-for-byte untouched on disk
    assert_eq!(fs::read_to_string(&broken_path).unwrap(), broken_content);
    assert_eq!(
        fs::read_to_string(&sub_index_path).unwrap(),
        sub_index_content
    );
    assert_eq!(
        fs::read_to_string(root.join("log.md")).unwrap(),
        bad_log_content
    );

    // Overlapping target paths must be deduplicated (`notes/broken.md` + `notes`)
    let scoped = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "--json",
            "lint",
            "notes/broken.md",
            "notes",
        ],
    );
    assert_eq!(scoped.status.code(), Some(1));
    let scoped_json = parse_stdout_json(&scoped);
    assert_eq!(scoped_json["summary"]["files_checked"], 2); // notes/broken.md + notes/sub/index.md

    // Human output smoke check
    let human = run_shosai(root, &["--now", FIXED_NOW, "lint", "notes/broken.md"]);
    assert_eq!(human.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("OKF001"));
    assert!(stdout.contains("Checked 1 file(s)"));
}

#[test]
fn e2e_fmt_check_and_write_normalizes_without_backfilling() {
    let tmp = setup_schema_vault();
    let root = tmp.path();
    fs::create_dir_all(root.join("notes")).unwrap();

    // Unformatted note: keys out of schema order, +09:00 offset, CRLF, missing `title` and `description`
    let unformatted = "\u{FEFF}---\r\nstale_after: \"2027-01-01T09:00:00+09:00\"\r\ntype: Note\r\n---\r\nBody line.\r\n";
    let note_path = root.join("notes/unformatted.md");
    fs::write(&note_path, unformatted).unwrap();

    // Broken YAML note should be skipped untouched by fmt
    let broken = "---\ninvalid: [unclosed\n---\nBody\n";
    let broken_path = root.join("notes/broken.md");
    fs::write(&broken_path, broken).unwrap();

    // 1. `fmt --check` exits 1 and does NOT modify disk
    let check_before = run_shosai(root, &["--json", "fmt", "--check"]);
    assert_eq!(check_before.status.code(), Some(1));
    let before_json = parse_stdout_json(&check_before);
    assert_eq!(before_json["ok"], false);
    assert_eq!(before_json["checked"], 2);
    assert_eq!(
        before_json["changed"],
        serde_json::json!(["notes/unformatted.md"])
    );
    assert_eq!(fs::read_to_string(&note_path).unwrap(), unformatted);

    // 2. `fmt` formats in place and exits 0
    let apply = run_shosai(root, &["--json", "fmt"]);
    assert_eq!(apply.status.code(), Some(0));
    let apply_json = parse_stdout_json(&apply);
    assert_eq!(apply_json["ok"], true);
    assert_eq!(apply_json["checked"], 2);
    assert_eq!(
        apply_json["changed"],
        serde_json::json!(["notes/unformatted.md"])
    );

    let formatted = fs::read_to_string(&note_path).unwrap();
    assert!(!formatted.starts_with('\u{FEFF}'));
    assert!(!formatted.contains('\r'));
    // Canonical order: `type` before `stale_after`, UTC normalized
    assert_eq!(
        formatted,
        "---\ntype: Note\nstale_after: \"2027-01-01T00:00:00Z\"\n---\nBody line.\n"
    );
    // Missing fields MUST NOT be backfilled by `fmt`
    assert!(!formatted.contains("title:"));
    assert!(!formatted.contains("description:"));
    assert!(!formatted.contains("status:"));
    // Malformed note remains untouched
    assert_eq!(fs::read_to_string(&broken_path).unwrap(), broken);

    // 3. `fmt --check` now exits 0
    let check_after = run_shosai(root, &["--json", "fmt", "--check"]);
    assert_eq!(check_after.status.code(), Some(0));
    let after_json = parse_stdout_json(&check_after);
    assert_eq!(after_json["ok"], true);
    assert_eq!(after_json["changed"], serde_json::json!([]));
}

#[test]
fn e2e_renew_single_note_optional_md_directory_and_ttl() {
    let tmp = setup_schema_vault();
    let root = tmp.path();
    fs::create_dir_all(root.join("notes/batch")).unwrap();

    fs::write(
        root.join("notes/single.md"),
        "---\ntype: Note\nstatus: stable\ntitle: Single\ndescription: D\nstale_after: \"2026-01-01T00:00:00Z\"\n---\nBody\n",
    )
    .unwrap();
    fs::write(
        root.join("notes/batch/a.md"),
        "---\ntype: Note\nstatus: stable\ntitle: A\ndescription: D\nstale_after: \"2026-01-01T00:00:00Z\"\n---\nA\n",
    )
    .unwrap();
    fs::write(
        root.join("notes/batch/b.md"),
        "---\ntype: Note\nstatus: stable\ntitle: B\ndescription: D\nstale_after: \"2026-01-01T00:00:00Z\"\n---\nB\n",
    )
    .unwrap();

    // Renew single note WITHOUT `.md` using default config ttl (30d)
    let renew_single = run_shosai(
        root,
        &["--now", FIXED_NOW, "--json", "renew", "notes/single"],
    );
    assert_eq!(
        renew_single.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&renew_single.stdout),
        String::from_utf8_lossy(&renew_single.stderr)
    );
    let single_json = parse_stdout_json(&renew_single);
    assert_eq!(single_json["ok"], true);
    assert_eq!(single_json["renewed"][0]["path"], "notes/single.md");
    assert_eq!(
        single_json["renewed"][0]["stale_after"],
        "2026-07-15T12:00:00Z"
    );
    assert!(
        fs::read_to_string(root.join("notes/single.md"))
            .unwrap()
            .contains("stale_after: \"2026-07-15T12:00:00Z\"")
    );

    // Renew directory + single note WITH `.md` and explicit `--ttl 90d`
    let renew_dir = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "--json",
            "renew",
            "notes/batch",
            "notes/single.md",
            "--ttl",
            "90d",
        ],
    );
    assert_eq!(renew_dir.status.code(), Some(0));
    let dir_json = parse_stdout_json(&renew_dir);
    let renewed = dir_json["renewed"].as_array().unwrap();
    assert_eq!(renewed.len(), 3);
    // 2026-06-15 + 90 days = 2026-09-13
    for item in renewed {
        assert_eq!(item["stale_after"], "2026-09-13T12:00:00Z");
    }
    assert!(
        fs::read_to_string(root.join("notes/batch/a.md"))
            .unwrap()
            .contains("stale_after: \"2026-09-13T12:00:00Z\"")
    );
    assert!(
        fs::read_to_string(root.join("notes/batch/b.md"))
            .unwrap()
            .contains("stale_after: \"2026-09-13T12:00:00Z\"")
    );

    // Human output check
    let renew_human = run_shosai(
        root,
        &["--now", FIXED_NOW, "renew", "notes/single", "--ttl", "12h"],
    );
    assert_eq!(renew_human.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&renew_human.stdout);
    assert!(stdout.contains("notes/single.md"));
    assert!(stdout.contains("2026-06-16T00:00:00Z"));
}

#[test]
fn e2e_renew_rejects_invalid_ttl_empty_dir_reserved_and_broken_yaml() {
    let tmp = setup_schema_vault();
    let root = tmp.path();
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::create_dir_all(root.join("empty-dir")).unwrap();

    fs::write(
        root.join("notes/single.md"),
        "---\ntype: Note\nstatus: stable\ntitle: Single\ndescription: D\nstale_after: \"2026-01-01T00:00:00Z\"\n---\nBody\n",
    )
    .unwrap();

    // Invalid `--ttl` -> exit 2
    let bad_ttl = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "renew",
            "notes/single",
            "--ttl",
            "bogus",
        ],
    );
    assert_eq!(bad_ttl.status.code(), Some(2));

    // Empty directory -> exit 2
    let empty = run_shosai(root, &["--now", FIXED_NOW, "renew", "empty-dir"]);
    assert_eq!(empty.status.code(), Some(2));

    // Reserved file -> exit 2
    let reserved = run_shosai(root, &["--now", FIXED_NOW, "renew", "index.md"]);
    assert_eq!(reserved.status.code(), Some(2));

    // Broken YAML note -> exit 2 without touching file
    let broken = "---\ntitle: [unterminated\n---\nBody\n";
    let broken_path = root.join("notes/broken.md");
    fs::write(&broken_path, broken).unwrap();
    let bad_yaml = run_shosai(root, &["--now", FIXED_NOW, "renew", "notes/broken.md"]);
    assert_eq!(bad_yaml.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&broken_path).unwrap(), broken);
}

#[test]
fn e2e_inspect_fields_human_verbose_and_json_without_visibility_filtering() {
    let tmp = setup_schema_vault();
    let root = tmp.path();
    fs::create_dir_all(root.join("notes")).unwrap();

    // Active fresh note with defined + OKF standard + undefined fields
    fs::write(
        root.join("notes/fresh.md"),
        "---\ntype: Note\nstatus: stable\ntitle: Fresh\ndescription: \"\"\nstale_after: \"2027-01-01T00:00:00Z\"\nsuperseded_by: \"\"\ncustom_flag: true\n---\nFresh.\n",
    )
    .unwrap();

    // Deprecated + stale note MUST still be included (no visibility filtering per spec §5.2 #9)
    fs::write(
        root.join("notes/old.md"),
        "---\ntype: Note\nstatus: deprecated\ntitle: Old\ndescription: null\nstale_after: \"2020-01-01T00:00:00Z\"\ncustom_flag: 42\n---\nOld.\n",
    )
    .unwrap();

    // JSON without `--verbose`: occurrences omitted
    let json_brief_out = run_shosai(root, &["--now", FIXED_NOW, "--json", "inspect", "fields"]);
    assert_eq!(json_brief_out.status.code(), Some(0));
    let brief = parse_stdout_json(&json_brief_out);
    assert_eq!(brief["notes_scanned"], 2);
    let fields = brief["fields"].as_array().unwrap();

    let desc = fields.iter().find(|f| f["name"] == "description").unwrap();
    assert_eq!(desc["definition_status"], "defined");
    assert_eq!(desc["total_count"], 2);
    assert_eq!(desc["empty_or_null_count"], 2);
    assert_eq!(
        desc["type_counts"],
        serde_json::json!({"null": 1, "string": 1})
    );
    assert!(desc.get("occurrences").is_none());

    let superseded = fields
        .iter()
        .find(|f| f["name"] == "superseded_by")
        .unwrap();
    assert_eq!(superseded["definition_status"], "okf_standard");
    assert_eq!(superseded["total_count"], 1);
    assert_eq!(superseded["empty_or_null_count"], 1);

    let custom = fields.iter().find(|f| f["name"] == "custom_flag").unwrap();
    assert_eq!(custom["definition_status"], "undefined");
    assert_eq!(custom["total_count"], 2);
    assert_eq!(
        custom["type_counts"],
        serde_json::json!({"boolean": 1, "integer": 1})
    );
    assert!(custom.get("occurrences").is_none());

    // JSON with `--verbose`: occurrences included with path and line
    let json_verbose_out = run_shosai(
        root,
        &[
            "--now",
            FIXED_NOW,
            "--json",
            "inspect",
            "fields",
            "--verbose",
        ],
    );
    assert_eq!(json_verbose_out.status.code(), Some(0));
    let verbose = parse_stdout_json(&json_verbose_out);
    let custom_v = verbose["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "custom_flag")
        .unwrap();
    let occs = custom_v["occurrences"].as_array().unwrap();
    assert_eq!(occs.len(), 2);
    assert_eq!(occs[0]["path"], "notes/fresh.md");
    assert!(occs[0]["line"].as_u64().unwrap() > 0);
    assert_eq!(occs[0]["yaml_type"], "boolean");
    assert_eq!(occs[1]["path"], "notes/old.md");
    assert_eq!(occs[1]["yaml_type"], "integer");

    // Human output (normal & verbose)
    let human_out = run_shosai(root, &["--now", FIXED_NOW, "inspect", "fields"]);
    assert_eq!(human_out.status.code(), Some(0));
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(human_stdout.contains("Scanned 2 note(s)"));
    assert!(human_stdout.contains("custom_flag [undefined]"));
    assert!(human_stdout.contains("superseded_by [okf_standard]"));
    assert!(!human_stdout.contains("notes/fresh.md:"));

    let human_verbose = run_shosai(
        root,
        &["--now", FIXED_NOW, "inspect", "fields", "--verbose"],
    );
    assert_eq!(human_verbose.status.code(), Some(0));
    let verbose_stdout = String::from_utf8_lossy(&human_verbose.stdout);
    assert!(verbose_stdout.contains("notes/fresh.md:"));
    assert!(verbose_stdout.contains("notes/old.md:"));
}
