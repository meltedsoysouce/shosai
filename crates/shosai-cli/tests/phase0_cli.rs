use std::fs;
use std::process::{Command, Output};

use tempfile::TempDir;

fn shosai_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shosai")
}

#[expect(clippy::expect_used, reason = "Integration test helper")]
fn run_shosai(cwd: &std::path::Path, args: &[&str]) -> Output {
    Command::new(shosai_bin())
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("failed to execute shosai binary")
}

#[test]
fn e2e_init_and_reinit_rejection() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("demo-vault");

    let out = run_shosai(
        tmp.path(),
        &[
            "init",
            "demo-vault",
            "--now",
            "2026-12-19T09:00:00+09:00",
            "--json",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        json["created"],
        serde_json::json!(["shosai.toml", "index.md", "log.md"])
    );
    assert_eq!(json["skipped"], serde_json::json!([]));

    let log_md = fs::read_to_string(vault_dir.join("log.md")).unwrap();
    assert!(log_md.contains("## 2026-12-19\n"));
    assert!(!log_md.starts_with("---"));

    let index_md = fs::read_to_string(vault_dir.join("index.md")).unwrap();
    assert!(index_md.starts_with("---\nokf_version: \"0.3\"\n"));

    // Second init on same directory must fail with exit code 2 without overwriting
    let second = run_shosai(tmp.path(), &["init", "demo-vault", "--json"]);
    assert_eq!(second.status.code(), Some(2));
    let err_json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(err_json["error"]["code"], "already_exists");
}

#[test]
fn e2e_init_config_only() {
    let tmp = TempDir::new().unwrap();
    let out = run_shosai(tmp.path(), &["init", "--config-only"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(tmp.path().join("shosai.toml").is_file());
    assert!(!tmp.path().join("index.md").exists());
    assert!(!tmp.path().join("log.md").exists());
}

#[test]
fn e2e_config_explain_three_level_cascade_json_and_human() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let deep = root.join("projects/shosai");
    fs::create_dir_all(&deep).unwrap();

    fs::write(
        root.join("shosai.toml"),
        r#"
[vault]
root = true

[lint]
unknown_fields = "warn"

[freshness]
ttl = "60d"

[frontmatter.fields.status]
required = "warn"
default = "draft"
"#,
    )
    .unwrap();

    fs::write(
        root.join("projects/shosai.toml"),
        r#"
[freshness]
ttl = "30d"

[frontmatter.fields.project]
type = "string"
required = "error"
"#,
    )
    .unwrap();

    fs::write(
        deep.join("shosai.toml"),
        r#"
[search]
allow_missing_status = false

[frontmatter.fields.status]
required = "error"
"#,
    )
    .unwrap();

    // Explain targeting a non-existent note path inside deep directory via --vault
    let out = run_shosai(
        tmp.path(),
        &[
            "--vault",
            root.to_str().unwrap(),
            "--json",
            "config",
            "explain",
            "projects/shosai/spec.md",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["target"], "projects/shosai/spec.md");
    assert_eq!(json["config_dir"], "projects/shosai");
    assert_eq!(
        json["layers"],
        serde_json::json!([
            "shosai.toml",
            "projects/shosai.toml",
            "projects/shosai/shosai.toml"
        ])
    );
    assert_eq!(json["lint"]["unknown_fields"]["value"], "warn");
    assert_eq!(json["lint"]["unknown_fields"]["source"], "shosai.toml");
    assert_eq!(json["freshness"]["ttl"]["value"], "30d");
    assert_eq!(json["freshness"]["ttl"]["source"], "projects/shosai.toml");
    assert_eq!(json["freshness"]["fallback_ttl"]["value"], "0d");
    assert_eq!(json["freshness"]["fallback_ttl"]["source"], "<built-in>");
    assert_eq!(json["search"]["allow_missing_status"]["value"], false);
    assert_eq!(
        json["search"]["allow_missing_status"]["source"],
        "projects/shosai/shosai.toml"
    );

    // Partial field override provenance across 3 layers + built-in
    let status = &json["frontmatter"]["fields"]["status"];
    assert_eq!(status["type"]["value"], "enum");
    assert_eq!(status["type"]["source"], "<built-in>");
    assert_eq!(status["default"]["value"], "draft");
    assert_eq!(status["default"]["source"], "shosai.toml");
    assert_eq!(status["required"]["value"], "error");
    assert_eq!(status["required"]["source"], "projects/shosai/shosai.toml");

    let project = &json["frontmatter"]["fields"]["project"];
    assert_eq!(project["type"]["value"], "string");
    assert_eq!(project["type"]["source"], "projects/shosai.toml");

    // Human output works from inside subdirectory without --vault
    let human = run_shosai(&deep, &["config", "explain"]);
    assert_eq!(human.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("config_dir: projects/shosai"));
    assert!(stdout.contains("ttl = \"30d\"  # projects/shosai.toml"));
}

#[test]
fn e2e_missing_vault_root_and_invalid_config_exit_with_2() {
    let tmp = TempDir::new().unwrap();
    let out = run_shosai(tmp.path(), &["config", "explain", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let err_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err_json["error"]["code"], "vault_root_not_found");

    // Unknown key in shosai.toml -> exit 2
    fs::write(
        tmp.path().join("shosai.toml"),
        "[vault]\nroot = true\n[unknown_section]\nfoo = 1\n",
    )
    .unwrap();
    let bad = run_shosai(tmp.path(), &["config", "explain", "--json"]);
    assert_eq!(bad.status.code(), Some(2));
    let bad_json: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(bad_json["error"]["code"], "config_error");
}
