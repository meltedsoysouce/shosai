//! CLI adapter layer for Shosai (`shosai`).

mod cmd_explore;
mod cmd_write;
mod common;

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::process::ExitCode;

use camino::{Utf8Path, Utf8PathBuf};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use shosai_core::config::ResolvedConfig;
use shosai_core::path::VaultRelPath;
use shosai_core::visibility::VisibilityOptions;
use shosai_store::vault::{
    discover_vault_root, init_vault, load_config_for_dir, resolve_target_paths,
};

use crate::cmd_explore::{ListArgs, ReadArgs, SearchArgs, run_list, run_read, run_search};
use crate::cmd_write::{
    FmtArgs, InspectFieldsArgs, LintArgs, NewArgs, RenewArgs, run_fmt, run_inspect_fields,
    run_lint, run_new, run_renew,
};
use crate::common::{
    AppContext, CliError, CommandOutput, absolutize, current_dir_utf8, resolve_now, serialize_json,
};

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

#[derive(Debug, Clone, Copy, Args)]
struct VisibilityFlags {
    /// Include stale or unknown-freshness notes.
    #[arg(long)]
    include_stale: bool,

    /// Include deprecated notes.
    #[arg(long)]
    include_deprecated: bool,

    /// Include all notes regardless of visibility gates.
    #[arg(long)]
    all: bool,
}

impl From<VisibilityFlags> for VisibilityOptions {
    fn from(flags: VisibilityFlags) -> Self {
        Self {
            include_stale: flags.include_stale,
            include_deprecated: flags.include_deprecated,
            all: flags.all,
        }
    }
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

    /// Create a new note validated against its directory's cascaded schema.
    New {
        /// Vault-relative path (`.md` extension optional).
        path: Utf8PathBuf,

        /// Explicit note title (overrides H1 and filename).
        #[arg(long)]
        title: Option<String>,

        /// Explicit note type (overrides config default).
        #[arg(long = "type")]
        note_type: Option<String>,

        /// Frontmatter field assignment (`KEY=VALUE`); may be repeated.
        #[arg(long = "field", value_name = "KEY=VALUE")]
        fields: Vec<String>,

        /// Read initial Markdown body from a file.
        #[arg(long, value_name = "PATH")]
        body_file: Option<Utf8PathBuf>,
    },

    /// Run 3-axis validation (OKF conformance, Vault schema, freshness).
    Lint {
        /// Target files or directories (defaults to entire vault).
        paths: Vec<Utf8PathBuf>,

        /// Apply deterministic safe fixes in place.
        #[arg(long)]
        fix: bool,

        /// Exit with code 1 if any `SHS201` stale note is found.
        #[arg(long)]
        fail_on_stale: bool,
    },

    /// Normalize YAML frontmatter formatting without backfilling missing fields.
    Fmt {
        /// Target files or directories (defaults to entire vault).
        paths: Vec<Utf8PathBuf>,

        /// Check formatting without writing files (exits 1 if changes needed).
        #[arg(long)]
        check: bool,
    },

    /// Explicitly extend `stale_after` to `now + ttl` for one or more notes.
    Renew {
        /// Target note files or directories.
        #[arg(required = true)]
        paths: Vec<Utf8PathBuf>,

        /// Override `[freshness].ttl` (e.g. `30d`, `12h`).
        #[arg(long, value_name = "DURATION")]
        ttl: Option<String>,
    },

    /// List current (visible) notes in lexicographical path order.
    List {
        /// Optional target directory (defaults to entire vault).
        dir: Option<Utf8PathBuf>,

        #[command(flatten)]
        visibility: VisibilityFlags,
    },

    /// Read a note (or a single heading section) through the visibility gate.
    Read {
        /// Vault-relative note path (`.md` extension optional).
        path: Utf8PathBuf,

        /// Extract only the section starting at the matching ATX heading.
        #[arg(long, value_name = "HEADING")]
        section: Option<String>,

        #[command(flatten)]
        visibility: VisibilityFlags,
    },

    /// Full-text search across visible notes with silent-blindspot skipped summaries.
    Search {
        /// Regular expression (or literal with `-F`) search pattern.
        pattern: String,

        /// Optional target directory (defaults to entire vault).
        dir: Option<Utf8PathBuf>,

        /// Case-insensitive matching.
        #[arg(short = 'i', long = "ignore-case")]
        ignore_case: bool,

        /// Interpret pattern as a fixed literal string.
        #[arg(short = 'F', long = "fixed-strings")]
        fixed_strings: bool,

        /// Number of context lines before and after each match.
        #[arg(
            short = 'C',
            long = "context",
            default_value_t = 0,
            value_name = "LINES"
        )]
        context: usize,

        #[command(flatten)]
        visibility: VisibilityFlags,
    },

    /// Inspect vault metadata across all regular notes.
    Inspect {
        /// Inspection subcommand.
        #[command(subcommand)]
        command: InspectCommand,
    },

    /// Inspect effective cascaded configuration.
    Config {
        /// Configuration subcommand.
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
enum InspectCommand {
    /// Summarize all top-level frontmatter fields, types, and definition status.
    Fields {
        /// Optional target directory (defaults to entire vault).
        dir: Option<Utf8PathBuf>,

        /// Include per-occurrence file paths and line numbers.
        #[arg(long)]
        verbose: bool,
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

#[derive(Debug, Serialize)]
struct JsonErrorEnvelope<'a> {
    error: JsonErrorBody<'a>,
}

#[derive(Debug, Serialize)]
struct JsonErrorBody<'a> {
    code: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct ConfigExplainJson<'a> {
    vault_root: &'a Utf8Path,
    target: &'a str,
    config_dir: &'a str,
    #[serde(flatten)]
    resolved: &'a ResolvedConfig,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;

    match run(cli) {
        Ok(output) => {
            if !output.stdout.is_empty() {
                write_stdout_graceful(output.stdout.as_bytes());
            }
            if !output.stderr.is_empty() {
                write_stderr_graceful(output.stderr.as_bytes());
            }
            ExitCode::from(output.exit_code)
        }
        Err(err) => {
            if json {
                let envelope = JsonErrorEnvelope {
                    error: JsonErrorBody {
                        code: err.code,
                        message: &err.message,
                        superseded_by: err.superseded_by.as_deref(),
                    },
                };
                if let Ok(mut serialized) = serde_json::to_string_pretty(&envelope) {
                    serialized.push('\n');
                    write_stdout_graceful(serialized.as_bytes());
                }
            } else {
                let mut msg = format!("error: {}\n", err.message);
                if let Some(superseded) = &err.superseded_by {
                    let _ = writeln!(msg, "superseded_by: {superseded}");
                }
                write_stderr_graceful(msg.as_bytes());
            }
            ExitCode::from(err.exit_code)
        }
    }
}

fn write_stdout_graceful(bytes: &[u8]) {
    let mut handle = io::stdout().lock();
    let _ = handle.write_all(bytes);
}

fn write_stderr_graceful(bytes: &[u8]) {
    let mut handle = io::stderr().lock();
    let _ = handle.write_all(bytes);
}

fn run(cli: Cli) -> Result<CommandOutput, CliError> {
    let ctx = AppContext {
        cwd: current_dir_utf8()?,
        vault: cli.vault,
        now: resolve_now(cli.now.as_deref())?,
        json: cli.json,
    };

    match cli.command {
        Command::Init { dir, config_only } => run_init(&ctx, dir, config_only),
        Command::New {
            path,
            title,
            note_type,
            fields,
            body_file,
        } => run_new(
            &ctx,
            &NewArgs {
                path,
                title,
                note_type,
                fields,
                body_file,
            },
        ),
        Command::Lint {
            paths,
            fix,
            fail_on_stale,
        } => run_lint(
            &ctx,
            &LintArgs {
                paths,
                fix,
                fail_on_stale,
            },
        ),
        Command::Fmt { paths, check } => run_fmt(&ctx, &FmtArgs { paths, check }),
        Command::Renew { paths, ttl } => run_renew(&ctx, &RenewArgs { paths, ttl }),
        Command::List { dir, visibility } => run_list(
            &ctx,
            &ListArgs {
                dir,
                visibility: visibility.into(),
            },
        ),
        Command::Read {
            path,
            section,
            visibility,
        } => run_read(
            &ctx,
            &ReadArgs {
                path,
                section,
                visibility: visibility.into(),
            },
        ),
        Command::Search {
            pattern,
            dir,
            ignore_case,
            fixed_strings,
            context,
            visibility,
        } => run_search(
            &ctx,
            &SearchArgs {
                pattern,
                dir,
                ignore_case,
                fixed_strings,
                context,
                visibility: visibility.into(),
            },
        ),
        Command::Inspect {
            command: InspectCommand::Fields { dir, verbose },
        } => run_inspect_fields(&ctx, &InspectFieldsArgs { dir, verbose }),
        Command::Config {
            command: ConfigCommand::Explain { target_path },
        } => run_config_explain(
            &ctx.cwd,
            ctx.vault.as_deref(),
            target_path.as_deref(),
            ctx.json,
        )
        .map(CommandOutput::ok),
    }
}

fn run_init(
    ctx: &AppContext,
    dir: Option<Utf8PathBuf>,
    config_only: bool,
) -> Result<CommandOutput, CliError> {
    let target = match dir.or_else(|| ctx.vault.clone()) {
        Some(path) => absolutize(&ctx.cwd, &path),
        None => ctx.cwd.clone(),
    };
    let report =
        init_vault(&target, config_only, ctx.now).map_err(|err| CliError::from_store(&err))?;
    let out = if ctx.json {
        serialize_json(&report)?
    } else {
        format_init_human(&report)
    };
    Ok(CommandOutput::ok(out))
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
