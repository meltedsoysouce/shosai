//! CLI adapter layer for Shosai (`shosai`).

use std::fmt::Write as _;
use std::process::ExitCode;

use camino::{Utf8Path, Utf8PathBuf};
use clap::{Parser, Subcommand};
use serde::Serialize;
use shosai_core::config::ResolvedConfig;
use shosai_core::path::VaultRelPath;
use shosai_core::time::Now;
use shosai_store::error::StoreError;
use shosai_store::vault::{
    discover_vault_root, init_vault, load_config_for_dir, resolve_target_paths,
};

const EXIT_OK: u8 = 0;
const EXIT_CONFIG_OR_IO: u8 = 2;

/// Shosai (書斎) — OKF-compatible Obsidian Vault CLI.
#[derive(Debug, Parser)]
#[command(name = "shosai", version, about)]
struct Cli {
    /// Vault root directory or search starting directory.
    #[arg(long, global = true, value_name = "DIR")]
    vault: Option<Utf8PathBuf>,

    /// Inject current timestamp (RFC 3339 with offset, e.g. 2026-12-19T12:00:00Z).
    #[arg(long, global = true, value_name = "RFC3339")]
    now: Option<String>,

    /// Emit machine-readable JSON output to stdout.
    #[arg(long, global = true)]
    json: bool,

    /// Subcommand to execute.
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize a Vault with `shosai.toml` (and root `index.md` / `log.md`).
    Init {
        /// Target directory (defaults to current directory).
        dir: Option<Utf8PathBuf>,

        /// Only create `shosai.toml` without generating `index.md` or `log.md`.
        #[arg(long)]
        config_only: bool,
    },

    /// Inspect effective cascaded configuration.
    Config {
        /// Configuration subcommand.
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Show resolved configuration values and their provenance for a target path.
    Explain {
        /// Target directory or note path (defaults to current directory or vault root).
        target_path: Option<Utf8PathBuf>,
    },
}

#[derive(Debug)]
struct CliError {
    exit_code: u8,
    code: &'static str,
    message: String,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_CONFIG_OR_IO,
            code: "invalid_argument",
            message: message.into(),
        }
    }

    fn from_store(err: &StoreError) -> Self {
        let code = match err {
            StoreError::VaultRootNotFound { .. } => "vault_root_not_found",
            StoreError::OutsideVault { .. } => "outside_vault",
            StoreError::NonUtf8Path { .. } => "non_utf8_path",
            StoreError::AlreadyExists { .. } => "already_exists",
            StoreError::ConcurrentModification { .. } => "concurrent_modification",
            StoreError::InvalidSearchPattern { .. } => "invalid_search_pattern",
            StoreError::Path(_) => "invalid_path",
            StoreError::Config(_) => "config_error",
            StoreError::Io { .. } => "io_error",
        };
        Self {
            exit_code: EXIT_CONFIG_OR_IO,
            code,
            message: err.to_string(),
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonErrorEnvelope<'a> {
    error: JsonErrorBody<'a>,
}

#[derive(Debug, Serialize)]
struct JsonErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

#[derive(Debug, Serialize)]
struct ConfigExplainJson<'a> {
    vault_root: &'a Utf8Path,
    target: &'a str,
    config_dir: &'a str,
    #[serde(flatten)]
    resolved: &'a ResolvedConfig,
}

#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI entrypoint is the designated boundary for terminal output."
)]
fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;

    match run(cli) {
        Ok(output) => {
            if !output.is_empty() {
                print!("{output}");
            }
            ExitCode::from(EXIT_OK)
        }
        Err(err) => {
            if json {
                let envelope = JsonErrorEnvelope {
                    error: JsonErrorBody {
                        code: err.code,
                        message: &err.message,
                    },
                };
                if let Ok(serialized) = serde_json::to_string_pretty(&envelope) {
                    println!("{serialized}");
                }
            } else {
                eprintln!("error: {}", err.message);
            }
            ExitCode::from(err.exit_code)
        }
    }
}

fn run(cli: Cli) -> Result<String, CliError> {
    let now = resolve_now(cli.now.as_deref())?;
    let cwd = current_dir_utf8()?;

    match cli.command {
        Command::Init { dir, config_only } => {
            let target = match dir.or(cli.vault) {
                Some(path) => absolutize(&cwd, &path),
                None => cwd,
            };
            let report =
                init_vault(&target, config_only, now).map_err(|err| CliError::from_store(&err))?;
            if cli.json {
                serialize_json(&report)
            } else {
                Ok(format_init_human(&report))
            }
        }
        Command::Config { command } => match command {
            ConfigCommand::Explain { target_path } => {
                run_config_explain(&cwd, cli.vault.as_deref(), target_path.as_deref(), cli.json)
            }
        },
    }
}

fn run_config_explain(
    cwd: &Utf8Path,
    vault_opt: Option<&Utf8Path>,
    target_opt: Option<&Utf8Path>,
    json: bool,
) -> Result<String, CliError> {
    let (vault_root, target_rel, config_dir) = if let Some(vault_arg) = vault_opt {
        let vault_start = absolutize(cwd, vault_arg);
        let root = discover_vault_root(&vault_start).map_err(|err| CliError::from_store(&err))?;
        if let Some(target_arg) = target_opt {
            let abs_target = if target_arg.is_absolute() {
                target_arg.to_owned()
            } else {
                root.join(target_arg)
            };
            let (t_rel, c_dir) = resolve_target_paths(&root, &abs_target)
                .map_err(|err| CliError::from_store(&err))?;
            (root, t_rel, c_dir)
        } else {
            (root, VaultRelPath::root(), VaultRelPath::root())
        }
    } else {
        let target_abs = match target_opt {
            Some(t) => absolutize(cwd, t),
            None => cwd.to_owned(),
        };
        let root = discover_vault_root(&target_abs).map_err(|err| CliError::from_store(&err))?;
        let (t_rel, c_dir) =
            resolve_target_paths(&root, &target_abs).map_err(|err| CliError::from_store(&err))?;
        (root, t_rel, c_dir)
    };

    let resolved =
        load_config_for_dir(&vault_root, &config_dir).map_err(|err| CliError::from_store(&err))?;

    if json {
        let payload = ConfigExplainJson {
            vault_root: &vault_root,
            target: target_rel.display_or_dot(),
            config_dir: config_dir.display_or_dot(),
            resolved: &resolved,
        };
        serialize_json(&payload)
    } else {
        Ok(format_explain_human(
            &vault_root,
            &target_rel,
            &config_dir,
            &resolved,
        ))
    }
}

fn resolve_now(now_arg: Option<&str>) -> Result<Now, CliError> {
    match now_arg {
        Some(raw) => Now::parse_rfc3339(raw)
            .map_err(|err| CliError::usage(format!("invalid --now value: {err}"))),
        None => Ok(Now::from_timestamp(jiff::Timestamp::now())),
    }
}

fn current_dir_utf8() -> Result<Utf8PathBuf, CliError> {
    let cwd = std::env::current_dir()
        .map_err(|err| CliError::usage(format!("failed to read current directory: {err}")))?;
    Utf8PathBuf::from_path_buf(cwd).map_err(|non_utf8| {
        CliError::usage(format!(
            "current directory is not valid UTF-8: {}",
            non_utf8.to_string_lossy()
        ))
    })
}

fn absolutize(cwd: &Utf8Path, path: &Utf8Path) -> Utf8PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    }
}

fn serialize_json<T: Serialize>(value: &T) -> Result<String, CliError> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|err| CliError::usage(format!("failed to serialize JSON output: {err}")))?;
    text.push('\n');
    Ok(text)
}

fn format_init_human(report: &shosai_store::vault::InitReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Initialized Shosai Vault at {}", report.vault_root);
    for path in &report.created {
        let _ = writeln!(out, "  created: {path}");
    }
    for path in &report.skipped {
        let _ = writeln!(out, "  skipped (exists): {path}");
    }
    out
}

fn format_explain_human(
    vault_root: &Utf8Path,
    target: &VaultRelPath,
    config_dir: &VaultRelPath,
    cfg: &ResolvedConfig,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "vault_root: {vault_root}");
    let _ = writeln!(out, "target: {}", target.display_or_dot());
    let _ = writeln!(out, "config_dir: {}", config_dir.display_or_dot());
    let layer_list: Vec<&str> = cfg.layers.iter().map(VaultRelPath::as_str).collect();
    let _ = writeln!(out, "layers: [{}]", layer_list.join(", "));
    let _ = writeln!(out);

    let _ = writeln!(out, "[exclude]");
    let _ = writeln!(
        out,
        "  paths = {:?}  # {}",
        cfg.exclude.paths.value, cfg.exclude.paths.source
    );

    let _ = writeln!(out, "\n[lint]");
    let _ = writeln!(
        out,
        "  unknown_fields = {:?}  # {}",
        cfg.lint.unknown_fields.value.to_string(),
        cfg.lint.unknown_fields.source
    );
    let _ = writeln!(
        out,
        "  okf_conformance = {}  # {}",
        cfg.lint.okf_conformance.value, cfg.lint.okf_conformance.source
    );
    let _ = writeln!(
        out,
        "  allow_okf_standard_fields = {}  # {}",
        cfg.lint.allow_okf_standard_fields.value, cfg.lint.allow_okf_standard_fields.source
    );

    let _ = writeln!(out, "\n[freshness]");
    let _ = writeln!(
        out,
        "  ttl = {:?}  # {}",
        cfg.freshness.ttl.value.as_str(),
        cfg.freshness.ttl.source
    );
    let _ = writeln!(
        out,
        "  fallback_ttl = {:?}  # {}",
        cfg.freshness.fallback_ttl.value.as_str(),
        cfg.freshness.fallback_ttl.source
    );

    let _ = writeln!(out, "\n[search]");
    let _ = writeln!(
        out,
        "  active_statuses = {:?}  # {}",
        cfg.search.active_statuses.value, cfg.search.active_statuses.source
    );
    let _ = writeln!(
        out,
        "  allow_missing_status = {}  # {}",
        cfg.search.allow_missing_status.value, cfg.search.allow_missing_status.source
    );

    for (name, field) in &cfg.frontmatter.fields {
        let _ = writeln!(out, "\n[frontmatter.fields.{name}]");
        let _ = writeln!(
            out,
            "  type = {:?}  # {}",
            field.field_type.value.to_string(),
            field.field_type.source
        );
        let _ = writeln!(
            out,
            "  required = {:?}  # {}",
            field.required.value.to_string(),
            field.required.source
        );
        if let Some(item_type) = &field.item_type {
            let _ = writeln!(
                out,
                "  item_type = {:?}  # {}",
                item_type.value.to_string(),
                item_type.source
            );
        }
        if let Some(values) = &field.values {
            let _ = writeln!(out, "  values = {:?}  # {}", values.value, values.source);
        }
        if let Some(default) = &field.default {
            let _ = writeln!(out, "  default = {}  # {}", default.value, default.source);
        }
    }

    out
}
