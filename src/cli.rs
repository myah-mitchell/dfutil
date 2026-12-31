//! Command-line interface. Every command has a `--json` form for ansible;
//! JSON output always carries a top-level `changed` flag.

use crate::config::{BuildMode, PresetDef, ToolDef, ToolKind, Workspace};
use crate::deploy;
use crate::ops::{self, ApplyReport, Session};
use crate::paths::{Paths, Scope};
use crate::plan::{Action, Mode, Options, Plan};
use crate::util::{clean, clean_lines};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeSet;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Parser, Debug)]
#[command(
    name = "dfutil",
    version,
    about = "Install command-line tools and deploy dotfiles from a content repo"
)]
pub struct Cli {
    /// Host config file.
    #[arg(long, global = true, env = "DFUTIL_HOST_CONFIG")]
    pub host_config: Option<PathBuf>,
    /// Use a different home directory (for testing a config in a scratch home).
    #[arg(long, global = true, env = "DFUTIL_HOME", hide = true)]
    pub home: Option<PathBuf>,
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Don't ask for confirmation. Required when stdin isn't a terminal.
    #[arg(long, short = 'y', global = true)]
    pub yes: bool,
    /// Use cached version lookups only; never touch the network.
    #[arg(long, global = true)]
    pub offline: bool,
    /// Look versions up again instead of using cached lookups.
    #[arg(long, global = true, conflicts_with = "offline")]
    pub refresh: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Set up this host: write host.toml pointing at a content repo.
    Init {
        /// Content repo: a local path, or a git URL to clone.
        #[arg(long)]
        repo: String,
        /// Where to clone a URL (default ~/.dotfiles).
        #[arg(long)]
        clone_to: Option<PathBuf>,
        /// Presets to select (default: the repo's `settings.presets`).
        #[arg(long = "preset", value_delimiter = ',')]
        presets: Vec<String>,
        /// Install tools for this user or system-wide.
        #[arg(long, value_parser = parse_scope)]
        scope: Option<Scope>,
    },
    /// List tools with installed and available versions.
    Status {
        /// Also look up versions of tools that aren't selected.
        #[arg(long)]
        all: bool,
    },
    /// Show what `apply` would change.
    Plan(ApplyArgs),
    /// Install and update the selected tools and deploy dotfiles.
    Apply(ApplyArgs),
    /// Install tools on this host (adds them to host.toml).
    Install {
        #[arg(required = true)]
        tools: Vec<String>,
    },
    /// Reinstall tools (all selected tools when none are named).
    Reinstall { tools: Vec<String> },
    /// Remove tools from this host (updates host.toml).
    Uninstall {
        #[arg(required = true)]
        tools: Vec<String>,
    },
    /// Switch a tool back to the version it had before its last install,
    /// or to another version it kept.
    Rollback {
        tool: String,
        /// A kept version to go back to; the newest kept one when left out.
        version: Option<String>,
    },
    /// Sync repos, then install whatever changed (what the schedule runs).
    Update,
    /// Manage tool definitions.
    #[command(subcommand)]
    Tool(ToolCommand),
    /// Manage presets.
    #[command(subcommand)]
    Preset(PresetCommand),
    /// List or switch color palettes.
    #[command(subcommand)]
    Palette(PaletteCommand),
    /// List Nerd Fonts, or switch to one.
    #[command(subcommand)]
    Font(FontCommand),
    /// List or set template variables.
    #[command(subcommand)]
    Var(VarCommand),
    /// Link dotfiles into $HOME, rendering templates.
    Deploy {
        #[arg(long)]
        dry_run: bool,
        /// Overwrite rendered files edited in place, discarding the edits.
        #[arg(long)]
        force: bool,
    },
    /// Copy edits made to rendered files back into their templates.
    Capture {
        #[arg(long)]
        dry_run: bool,
    },
    /// Show incoming or outgoing changes in the content repos.
    #[command(subcommand)]
    Diff(DiffCommand),
    /// Capture edits, pull every repo (stashing local changes), and redeploy.
    Sync,
    /// Git hooks.
    #[command(subcommand)]
    Hook(HookCommand),
    /// Scheduled automatic updates.
    #[command(subcommand)]
    Schedule(ScheduleCommand),
    /// Check the configuration.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Open the terminal UI (the default on a terminal with no command).
    Tui,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ApplyArgs {
    /// Reinstall these tools even if unchanged (all selected when given with no names).
    #[arg(long, num_args = 0.., value_delimiter = ',')]
    pub reinstall: Option<Vec<String>>,
    /// Only touch these tools; skips dotfile deployment.
    #[arg(long, value_delimiter = ',')]
    pub only: Option<Vec<String>>,
}

impl ApplyArgs {
    fn options(&self) -> Options {
        Options {
            mode: match &self.reinstall {
                None => Mode::Changed,
                Some(names) if names.is_empty() => Mode::Reinstall(None),
                Some(names) => Mode::Reinstall(Some(names.iter().cloned().collect())),
            },
            only: self
                .only
                .as_ref()
                .map(|names| names.iter().cloned().collect()),
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum ToolCommand {
    /// Add a tool definition to dfutil.toml.
    Add(ToolAddArgs),
}

#[derive(Args, Debug)]
pub struct ToolAddArgs {
    pub name: String,
    /// github (default with --repo), cargo, npm, uv, or script.
    #[arg(long, value_parser = parse_kind)]
    pub kind: Option<ToolKind>,
    /// GitHub owner/name.
    #[arg(long)]
    pub repo: Option<String>,
    /// Version pin: empty, 14, 14.1, 14.1.0, v14.1.0, or a prefix ending in `*`.
    #[arg(long)]
    pub pin: Option<String>,
    /// crates.io crate, for source builds.
    #[arg(long = "crate")]
    pub crate_name: Option<String>,
    /// npm or PyPI package name.
    #[arg(long)]
    pub package: Option<String>,
    /// Asset glob per platform, as KEY=GLOB (KEY like linux-x86_64, linux, any).
    #[arg(long = "asset")]
    pub assets: Vec<String>,
    /// Binary to link: NAME or NAME=path/in/archive.
    #[arg(long = "bin")]
    pub bins: Vec<String>,
    #[arg(long)]
    pub description: Option<String>,
    /// Also add the tool to this host.
    #[arg(long)]
    pub install: bool,
    /// File to add it to (default: the main repo's dfutil.toml).
    #[arg(long)]
    pub file: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum PresetCommand {
    /// List presets and what they select.
    List,
    /// Create a preset in dfutil.toml.
    Create {
        name: String,
        #[arg(long, value_delimiter = ',')]
        tools: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        packages: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        extends: Vec<String>,
        #[arg(long)]
        description: Option<String>,
        /// Also select it on this host.
        #[arg(long)]
        select: bool,
    },
    /// Select a preset on this host.
    Select { name: String },
    /// Deselect a preset on this host.
    Deselect { name: String },
}

#[derive(Subcommand, Debug)]
pub enum PaletteCommand {
    List,
    /// Switch palettes and re-render templates.
    Set {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum FontCommand {
    /// List the fonts to pick from, with their family names.
    List,
    /// Install a font on this host and re-render templates.
    Set {
        /// A name or family from `font list`.
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum VarCommand {
    /// List variables (secret values are hidden).
    List,
    /// Set a variable's value for this host.
    Set { name: String, value: String },
}

#[derive(Subcommand, Debug)]
pub enum DiffCommand {
    /// Commits and changes waiting upstream.
    Incoming {
        /// Compare against what was last fetched.
        #[arg(long)]
        no_fetch: bool,
    },
    /// Local changes not yet pushed, including edits to rendered templates.
    Outgoing,
}

#[derive(Subcommand, Debug)]
pub enum HookCommand {
    /// Install the secret-blocking pre-commit hook in each content repo.
    Install,
    /// Run the pre-commit check (called by the hook).
    PreCommit {
        #[arg(long)]
        repo: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
pub enum ScheduleCommand {
    Enable {
        #[arg(long, visible_alias = "interval", value_enum, default_value = "daily")]
        frequency: crate::schedule::Frequency,
    },
    Disable,
    Status,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Load and check every config file.
    Validate,
    /// Print the merged config as TOML.
    Show,
}

fn parse_scope(text: &str) -> Result<Scope, String> {
    match text {
        "user" => Ok(Scope::User),
        "system" => Ok(Scope::System),
        _ => Err("expected `user` or `system`".into()),
    }
}

fn parse_kind(text: &str) -> Result<ToolKind, String> {
    toml::Value::String(text.to_string())
        .try_into()
        .map_err(|_| "expected github, cargo, npm, uv, or script".to_string())
}

/// Prints a line to a command's standard output.
macro_rules! say {
    ($output:expr, $($argument:tt)*) => {
        $output.write(false, format_args!("{}\n", format_args!($($argument)*)))
    };
}

/// Prints a line to a command's standard error.
macro_rules! warn {
    ($output:expr, $($argument:tt)*) => {
        $output.write(true, format_args!("{}\n", format_args!($($argument)*)))
    };
}

/// Runs the CLI; returns the process exit code.
pub fn run(cli: Cli) -> Result<i32> {
    let output = Output {
        json: cli.json,
        captured: None,
    };
    execute(cli, &output)
}

/// Runs the CLI and returns what it printed with its result, in place of
/// printing it. It never prompts.
#[cfg(test)]
pub(crate) fn run_captured(cli: Cli) -> (Result<i32>, Captured) {
    let output = Output {
        json: cli.json,
        captured: Some(Mutex::default()),
    };
    let result = execute(cli, &output);
    let captured = output
        .captured
        .and_then(|captured| captured.into_inner().ok());
    (result, captured.unwrap_or_default())
}

fn execute(cli: Cli, output: &Output) -> Result<i32> {
    let host_path = cli.host_config.clone().unwrap_or_else(|| match &cli.home {
        Some(home) => Paths::for_home(home, Scope::User).host_config(),
        None => Paths::from_env(Scope::User).host_config(),
    });
    let interactive = output.captured.is_none()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    let log = |line: String| {
        if output.json {
            warn!(output, "{line}");
        } else {
            say!(output, "{line}");
        }
    };

    let command = match cli.command {
        Some(command) => command,
        None if interactive && !cli.json => Command::Tui,
        None => bail!("no command given; see `dfutil --help`"),
    };

    if let Command::Init {
        repo,
        clone_to,
        presets,
        scope,
    } = &command
    {
        let home = cli
            .home
            .clone()
            .unwrap_or_else(|| Paths::from_env(Scope::User).home);
        let checkout = ops::init(
            &host_path,
            &home,
            repo,
            clone_to.as_deref(),
            presets.clone(),
            *scope,
            &log,
        )?;
        if interactive && !cli.yes && !cli.json {
            init_prompts(&host_path, &checkout, presets.is_empty())?;
        }
        let repo_config =
            crate::config::RepoConfig::load(&checkout.join(crate::config::REPO_CONFIG_FILE))?;
        let host_vars = crate::config::HostConfig::load(&host_path)?.vars;
        let unset: Vec<&String> = repo_config
            .vars
            .iter()
            .filter(|(name, definition)| {
                definition.default_value().is_none() && !host_vars.contains_key(*name)
            })
            .map(|(name, _)| name)
            .collect();
        if !unset.is_empty() && !cli.json {
            say!(
                output,
                "set these template variables before deploying: {} (`dfutil var set <name> <value>`)",
                unset
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        output.done(
            true,
            &format!(
                "wrote {} (repo {}); run `dfutil apply` next",
                host_path.display(),
                checkout.display()
            ),
            json!({ "host_config": host_path, "repo": checkout }),
        );
        return Ok(0);
    }
    if let Command::Hook(HookCommand::PreCommit { repo }) = &command {
        return hook_pre_commit(&host_path, cli.home.as_deref(), repo, output);
    }

    let mut session = Session::load(&host_path, cli.home.as_deref(), cli.offline)?;
    if cli.refresh {
        session.remote.refresh();
    }
    if matches!(command, Command::Tui) {
        crate::tui::run(session)?;
        return Ok(0);
    }
    for problem in &session.workspace.problems {
        warn!(output, "dfutil: problem: {}", problem.message);
    }
    let code = dispatch(command, &mut session, cli.yes, interactive, output, &log)?;
    // A config that is bad fails the run, also when the command only looked.
    Ok(if code == 0 && session.workspace.is_bad() {
        2
    } else {
        code
    })
}

/// Runs a command that works on a loaded host.
fn dispatch(
    command: Command,
    session: &mut Session,
    yes: bool,
    interactive: bool,
    output: &Output,
    log: &(impl Fn(String) + Sync),
) -> Result<i32> {
    let confirm = |plan_text: &str| -> Result<bool> {
        if yes {
            return Ok(true);
        }
        if !interactive {
            bail!("refusing to make changes without confirmation; pass --yes");
        }
        print!("{}Proceed? [y/N] ", clean_lines(plan_text));
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
    };

    match command {
        Command::Init { .. } | Command::Hook(HookCommand::PreCommit { .. }) | Command::Tui => {
            unreachable!()
        }
        Command::Status { all } => {
            let plan = session.plan(&Options::default(), all)?;
            output.plan(&plan, all, &session.workspace);
            Ok(0)
        }
        Command::Plan(args) => {
            let plan = session.plan(&args.options(), false)?;
            let deploy_items = if args.only.is_none() {
                session.deploy(&deploy::Options {
                    dry_run: true,
                    force: false,
                })?
            } else {
                Vec::new()
            };
            if output.json {
                let changed = plan.has_changes()
                    || deploy_items
                        .iter()
                        .any(|item| item.change != deploy::Change::Unchanged);
                output.print_json(json!({
                    "changed": changed,
                    "tools": plan.rows,
                    "dotfiles": deploy_items,
                    "notes": session.workspace.notes,
                    "problems": session.workspace.problems,
                }));
            } else {
                for note in &session.workspace.notes {
                    say!(output, "note: {note}");
                }
                output.print(&plan_text(&plan));
                output.print(&deploy_text(&deploy_items, true));
            }
            Ok(if plan.errors().next().is_some() { 1 } else { 0 })
        }
        Command::Apply(args) => {
            let options = args.options();
            if !yes {
                let _locks = session.lock()?;
                let plan = session.plan(&options, false)?;
                if !plan.has_changes() && !output.json && args.only.is_some() {
                    say!(output, "nothing to do");
                    return Ok(0);
                }
                if plan.has_changes() && !confirm(&plan_text(&plan))? {
                    return Ok(1);
                }
                let report = session.apply_plan(&plan, args.only.is_none(), &log)?;
                return Ok(output.report(&report));
            }
            let report = session.apply(&options, &log)?;
            Ok(output.report(&report))
        }
        Command::Install { tools } => {
            let report = session.install(&tools, &log)?;
            Ok(output.report(&report))
        }
        Command::Reinstall { tools } => {
            let options = Options {
                mode: Mode::Reinstall(if tools.is_empty() {
                    None
                } else {
                    Some(tools.iter().cloned().collect())
                }),
                only: if tools.is_empty() {
                    None
                } else {
                    Some(tools.iter().cloned().collect())
                },
            };
            let _locks = session.lock()?;
            let plan = session.plan(&options, false)?;
            if !confirm(&plan_text(&plan))? {
                return Ok(1);
            }
            let report = session.apply_plan(&plan, false, &log)?;
            Ok(output.report(&report))
        }
        Command::Uninstall { tools } => {
            if !confirm(&format!("Remove {} from this host.\n", tools.join(", ")))? {
                return Ok(1);
            }
            let report = session.uninstall(&tools, &log)?;
            Ok(output.report(&report))
        }
        Command::Rollback { tool, version } => {
            let version = session.rollback(&tool, version.as_deref())?;
            output.done(
                true,
                &format!("{tool} is back on {version}"),
                json!({ "tool": tool, "version": version }),
            );
            Ok(0)
        }
        Command::Update => {
            let report = session.update(&log)?;
            Ok(output.report(&report))
        }
        Command::Tool(ToolCommand::Add(args)) => tool_add(session, args, output, &log),
        Command::Preset(command) => preset(session, command, output),
        Command::Palette(PaletteCommand::List) => {
            let active = session.workspace.palette_name().map(str::to_string);
            let names: Vec<&String> = session.workspace.palettes.keys().collect();
            if output.json {
                output.print_json(json!({ "changed": false, "active": active, "palettes": names }));
            } else {
                for name in names {
                    let marker = if Some(name) == active.as_ref() {
                        "*"
                    } else {
                        " "
                    };
                    say!(output, "{marker} {name}");
                }
            }
            Ok(0)
        }
        Command::Palette(PaletteCommand::Set { name }) => {
            let items = session.set_palette(&name)?;
            output.deploy(&items, false);
            Ok(0)
        }
        Command::Font(FontCommand::List) => {
            let active = session.workspace.font();
            if output.json {
                let rows: Vec<serde_json::Value> = crate::fonts::FONTS
                    .iter()
                    .map(|font| {
                        json!({
                            "name": font.name,
                            "archive": font.archive,
                            "family": font.family(),
                            "mono": font.mono(),
                            "propo": font.propo(),
                        })
                    })
                    .collect();
                output.print_json(json!({
                    "changed": false,
                    "active": active.map(|font| font.name),
                    "fonts": rows,
                }));
            } else {
                for font in crate::fonts::FONTS {
                    let marker = if Some(font) == active { "*" } else { " " };
                    say!(output, "{marker} {:<26} {}", font.name, font.family());
                }
            }
            Ok(0)
        }
        Command::Font(FontCommand::Set { name }) => {
            let report = session.set_font(&name, &log)?;
            Ok(output.report(&report))
        }
        Command::Var(VarCommand::List) => {
            let rows = var_rows(session)?;
            if output.json {
                output.print_json(var_list_json(session, &rows));
            } else {
                output.print(&var_list_text(&rows));
            }
            Ok(0)
        }
        Command::Var(VarCommand::Set { name, value }) => {
            // A config that is bad lists no variables, so the files say.
            let workspace = &session.workspace;
            let declared = if workspace.is_bad() {
                !workspace.files_declaring_var(&name).is_empty()
            } else {
                workspace.config.vars.contains_key(&name)
            };
            if !declared {
                bail!("`{name}` isn't declared in [vars] of dfutil.toml");
            }
            crate::config_edit::host_var(&session.host_path, &name, &value)?;
            output.done(
                true,
                &format!("set {name}; run `dfutil deploy` to re-render templates"),
                json!({ "var": name }),
            );
            Ok(0)
        }
        Command::Deploy { dry_run, force } => {
            let items = session.deploy(&deploy::Options { dry_run, force })?;
            output.deploy(&items, dry_run);
            Ok(
                if items
                    .iter()
                    .any(|item| item.change == deploy::Change::Error)
                {
                    1
                } else {
                    0
                },
            )
        }
        Command::Capture { dry_run } => {
            // Diffs are worked out before writing, against the old template.
            let preview = session.capture(false)?;
            let edited = if dry_run {
                preview.clone()
            } else {
                session.capture(true)?
            };
            if output.json {
                let changed = !dry_run && edited.iter().any(|edit| edit.problem.is_none());
                output.print_json(json!({ "changed": changed, "captured": edited }));
            } else if edited.is_empty() {
                say!(output, "no rendered files were edited");
            } else {
                for edit in &edited {
                    let shown = preview
                        .iter()
                        .find(|before| before.target == edit.target && edit.problem.is_none())
                        .unwrap_or(edit);
                    output.print(&capture_text(shown, dry_run));
                }
            }
            Ok(if edited.iter().any(|edit| edit.problem.is_some()) {
                1
            } else {
                0
            })
        }
        Command::Diff(DiffCommand::Incoming { no_fetch }) => {
            let incoming = crate::gitops::incoming(&session.workspace, !no_fetch);
            if output.json {
                output.print_json(json!({ "changed": false, "repos": incoming }));
            } else {
                for repo in &incoming {
                    say!(output, "== {} ({})", repo.root, repo.path.display());
                    if let Some(problem) = &repo.problem {
                        say!(output, "  {problem}");
                    } else if repo.commits.is_empty() {
                        say!(
                            output,
                            "  up to date with {}",
                            repo.upstream.clone().unwrap_or_default()
                        );
                    } else {
                        for commit in &repo.commits {
                            say!(output, "  {commit}");
                        }
                        say!(output, "{}", repo.diff);
                    }
                }
            }
            Ok(0)
        }
        Command::Diff(DiffCommand::Outgoing) => {
            let edited = session.capture(false)?;
            let outgoing = crate::gitops::outgoing(&session.workspace);
            if output.json {
                output.print_json(
                    json!({ "changed": false, "repos": outgoing, "uncaptured": edited }),
                );
            } else {
                for edit in &edited {
                    output.print(&capture_text(edit, true));
                }
                for repo in &outgoing {
                    say!(output, "== {} ({})", repo.root, repo.path.display());
                    if let Some(problem) = &repo.problem {
                        say!(output, "  {problem}");
                    }
                    for line in &repo.status {
                        say!(output, "  {line}");
                    }
                    for commit in &repo.commits {
                        say!(output, "  unpushed: {commit}");
                    }
                    if !repo.diff.is_empty() {
                        say!(output, "{}", repo.diff);
                    }
                }
            }
            Ok(0)
        }
        Command::Sync => {
            let report = session.sync(&log)?;
            Ok(output.report(&report))
        }
        Command::Hook(HookCommand::Install) => {
            let exe = std::env::current_exe().context("finding the dfutil executable")?;
            let exe = session.workspace.paths.linked_exe(&exe);
            let hooks = crate::gitops::install_hooks(&session.workspace, &exe)?;
            output.done(
                true,
                &format!("installed {} hook(s)", hooks.len()),
                json!({ "hooks": hooks }),
            );
            Ok(0)
        }
        Command::Schedule(command) => {
            let home = session.workspace.paths.home.clone();
            match command {
                ScheduleCommand::Enable { frequency } => {
                    let exe = std::env::current_exe().context("finding the dfutil executable")?;
                    let exe = session.workspace.paths.linked_exe(&exe);
                    let host = std::fs::canonicalize(&session.host_path)
                        .unwrap_or(session.host_path.clone());
                    match crate::schedule::enable(&home, &exe, &host, frequency)? {
                        crate::schedule::Enabled::Systemd { timer } => output.done(
                            true,
                            &format!("enabled {}", timer.display()),
                            json!({ "timer": timer }),
                        ),
                        crate::schedule::Enabled::Cron { line } => output.done(
                            false,
                            &format!(
                                "no systemd user session; add this line with `crontab -e`:\n{line}"
                            ),
                            json!({ "cron": line }),
                        ),
                    }
                }
                ScheduleCommand::Disable => {
                    crate::schedule::disable(&home)?;
                    output.done(true, "disabled the scheduled update", json!({}));
                }
                ScheduleCommand::Status => {
                    let status = crate::schedule::status(&home);
                    if output.json {
                        output.print_json(json!({ "changed": false, "schedule": status }));
                    } else if !status.installed {
                        say!(output, "no scheduled update");
                    } else {
                        say!(output, "schedule: {}", status.schedule.unwrap_or_default());
                        say!(
                            output,
                            "next run: {}",
                            status.next_run.unwrap_or_else(|| "unknown".into())
                        );
                        say!(
                            output,
                            "last result: {}",
                            status.last_result.unwrap_or_else(|| "unknown".into())
                        );
                    }
                }
            }
            Ok(0)
        }
        Command::Config(ConfigCommand::Validate) => {
            output.done(
                false,
                &validate_text(session),
                json!({
                    "notes": session.workspace.notes,
                    "problems": session.workspace.problems,
                }),
            );
            Ok(0)
        }
        Command::Config(ConfigCommand::Show) => {
            output.print(&shown_config(session)?);
            Ok(0)
        }
    }
}

/// Printed in place of a secret variable's value.
const SECRET: &str = "(secret)";

/// Printed in place of a value no config that loaded declares: nothing says
/// it isn't a secret.
const HIDDEN: &str = "(hidden)";

/// One row for each declared variable: its name, the value this host
/// renders with (a secret's is replaced by [`SECRET`], and one that isn't
/// set is null), whether it is secret, and its description.
fn var_rows(session: &Session) -> Result<Vec<serde_json::Value>> {
    let vars = crate::deploy::template::workspace_vars(&session.workspace)?;
    Ok(session
        .workspace
        .config
        .vars
        .iter()
        .map(|(name, definition)| {
            let value = vars.get(name).map(|value| {
                if definition.is_secret() {
                    SECRET.to_string()
                } else {
                    value.clone()
                }
            });
            json!({
                "name": name,
                "value": value,
                "secret": definition.is_secret(),
                "description": definition.description(),
            })
        })
        .collect())
}

/// What `var list --json` prints.
fn var_list_json(session: &Session, rows: &[serde_json::Value]) -> serde_json::Value {
    json!({
        "changed": false,
        "vars": rows,
        "problems": session.workspace.problems,
    })
}

/// What `var list` prints: one line for each variable.
fn var_list_text(rows: &[serde_json::Value]) -> String {
    rows.iter()
        .map(|row| {
            let value = row["value"].as_str().unwrap_or("(not set)");
            format!("{:<24} {value}\n", row["name"].as_str().unwrap_or_default())
        })
        .collect()
}

/// What `config show` prints: this host's choices and what they select, as
/// TOML.
fn shown_config(session: &Session) -> Result<String> {
    let shown = serde_json::to_value(ShowConfig::from(session))?;
    Ok(toml::to_string_pretty(&shown)?)
}

#[derive(Serialize)]
struct ShowConfig {
    host: crate::config::HostConfig,
    selected_tools: BTreeSet<String>,
    selected_packages: BTreeSet<String>,
    shells: BTreeSet<String>,
    build: BuildMode,
    scope: Scope,
}

impl From<&Session> for ShowConfig {
    fn from(session: &Session) -> Self {
        // A variable's value is printed only when a config that loaded
        // declares it and doesn't mark it secret. A config that is bad
        // declares none, so every value is hidden then.
        let mut host = session.workspace.host.clone();
        for (name, value) in &mut host.vars {
            match session.workspace.config.vars.get(name) {
                Some(definition) if !definition.is_secret() => {}
                Some(_) => *value = SECRET.into(),
                None => *value = HIDDEN.into(),
            }
        }
        Self {
            host,
            selected_tools: session.selection.tools.clone(),
            selected_packages: session.selection.packages.clone(),
            shells: session.selection.shells.clone(),
            build: session.workspace.build_mode(),
            scope: session.workspace.paths.scope,
        }
    }
}

fn prompt(question: &str, hidden: bool) -> Result<String> {
    print!("{}", clean_lines(question));
    std::io::stdout().flush()?;
    let toggle = |flag: &str| {
        std::process::Command::new("stty")
            .arg(flag)
            .stdin(std::process::Stdio::inherit())
            .status()
            .ok();
    };
    if hidden {
        toggle("-echo");
    }
    let mut answer = String::new();
    let result = std::io::stdin().read_line(&mut answer);
    if hidden {
        toggle("echo");
        println!();
    }
    result?;
    Ok(answer.trim().to_string())
}

/// On a terminal, `init` asks for presets (when none were given on the
/// command line) and for variables that have no default.
fn init_prompts(
    host_path: &std::path::Path,
    checkout: &std::path::Path,
    ask_presets: bool,
) -> Result<()> {
    let config = crate::config::RepoConfig::load(&checkout.join(crate::config::REPO_CONFIG_FILE))?;
    if ask_presets && !config.presets.is_empty() {
        println!("Presets:");
        for (name, preset) in &config.presets {
            // Read from a repo that may have been cloned a moment ago.
            println!(
                "  {:<16} {}",
                clean(name),
                clean(preset.description.as_deref().unwrap_or_default())
            );
        }
        let current = crate::config::HostConfig::load(host_path)?.presets;
        let answer = prompt(
            &format!(
                "Presets to select, comma-separated [{}]: ",
                current.join(",")
            ),
            false,
        )?;
        if !answer.is_empty() {
            let chosen: Vec<String> = answer
                .split(',')
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect();
            if let Some(unknown) = chosen
                .iter()
                .find(|name| !config.presets.contains_key(*name))
            {
                bail!("no preset named `{unknown}`; rerun `dfutil preset select` to fix");
            }
            for name in &current {
                crate::config_edit::host_list(host_path, "presets", name, false)?;
            }
            for name in &chosen {
                crate::config_edit::host_list(host_path, "presets", name, true)?;
            }
        }
    }
    for (name, definition) in &config.vars {
        if definition.default_value().is_some() {
            continue;
        }
        // Read from a repo that may have been cloned a moment ago, and
        // asked on one line.
        let description = definition
            .description()
            .map(|text| format!(" ({})", clean(text)))
            .unwrap_or_default();
        let value = prompt(
            &format!("Value for `{}`{description}, empty to skip: ", clean(name)),
            definition.is_secret(),
        )?;
        if !value.is_empty() {
            crate::config_edit::host_var(host_path, name, &value)?;
        }
    }
    Ok(())
}

/// The problems themselves are already on stderr, from the load.
fn validate_text(session: &Session) -> String {
    let mut text = if session.workspace.is_bad() {
        match session.workspace.problems.len() {
            1 => "configuration is not valid: 1 problem".to_string(),
            count => format!("configuration is not valid: {count} problems"),
        }
    } else {
        format!(
            "configuration is valid: {} tools, {} presets, {} packages, {} palettes",
            session.workspace.config.tools.len(),
            session.workspace.config.presets.len(),
            session.workspace.config.packages.len(),
            session.workspace.palettes.len()
        )
    };
    for note in &session.workspace.notes {
        text.push_str(&format!("\nnote: {note}"));
    }
    text
}

fn tool_add(
    session: &mut Session,
    args: ToolAddArgs,
    output: &Output,
    log: ops::Log,
) -> Result<i32> {
    let mut assets = std::collections::BTreeMap::new();
    for entry in &args.assets {
        let (key, glob) = entry
            .split_once('=')
            .with_context(|| format!("--asset `{entry}`: expected KEY=GLOB"))?;
        assets.insert(key.to_string(), glob.to_string());
    }
    let tool = ToolDef {
        kind: args.kind,
        description: args.description,
        repo: args.repo,
        pin: args.pin,
        crate_name: args.crate_name,
        package: args.package,
        assets,
        bins: args.bins,
        ..ToolDef::default()
    };
    if tool.kind().is_none() {
        bail!("give --repo, --crate, or --kind");
    }
    let file = args
        .file
        .unwrap_or_else(|| session.workspace.main_config_file());
    // A definition can only be checked against a config that loads.
    session.workspace.checked_for_edit()?;
    crate::config_edit::add_tool(&file, &args.name, &tool)?;
    session.reload()?;
    if let Err(problem) = session.workspace.checked_for_edit() {
        bail!(
            "{problem:#}\nThe new definition is in {}; fix or remove it.",
            file.display()
        );
    }
    if args.install {
        let report = session.install(std::slice::from_ref(&args.name), log)?;
        return Ok(output.report(&report));
    }
    output.done(
        true,
        &format!("added tools.{} to {}", args.name, file.display()),
        json!({ "tool": args.name, "file": file }),
    );
    Ok(0)
}

fn preset(session: &mut Session, command: PresetCommand, output: &Output) -> Result<i32> {
    match command {
        PresetCommand::List => {
            let selected = crate::selection::expand_presets(
                &session.workspace.host.presets,
                &session.workspace.config.presets,
            );
            if output.json {
                output.print_json(json!({ "changed": false, "presets": session.workspace.config.presets, "selected": selected }));
            } else {
                for (name, preset) in &session.workspace.config.presets {
                    let marker = if selected.contains(name) { "*" } else { " " };
                    let mut line = format!("{marker} {name:<16} {}", preset.tools.join(" "));
                    if !preset.extends.is_empty() {
                        line.push_str(&format!("  (extends {})", preset.extends.join(", ")));
                    }
                    say!(output, "{line}");
                }
            }
        }
        PresetCommand::Create {
            name,
            tools,
            packages,
            extends,
            description,
            select,
        } => {
            let preset = PresetDef {
                description,
                extends,
                tools,
                packages,
                ..PresetDef::default()
            };
            let file = session.workspace.main_config_file();
            // A preset can only be checked against a config that loads.
            session.workspace.checked_for_edit()?;
            crate::config_edit::add_preset(&file, &name, &preset)?;
            session.reload()?;
            if let Err(problem) = session.workspace.checked_for_edit() {
                bail!(
                    "{problem:#}\nThe new preset is in {}; fix or remove it.",
                    file.display()
                );
            }
            // Only a preset that loads is selected.
            if select {
                crate::config_edit::host_list(&session.host_path, "presets", &name, true)?;
            }
            output.done(
                true,
                &format!("added presets.{name} to {}", file.display()),
                json!({ "preset": name }),
            );
        }
        PresetCommand::Select { name } => {
            // A config that is bad lists no presets to look the name up in.
            session.workspace.checked_for_edit()?;
            if !session.workspace.config.presets.contains_key(&name) {
                bail!("no preset named `{name}`");
            }
            let changed =
                crate::config_edit::host_list(&session.host_path, "presets", &name, true)?;
            output.done(
                changed,
                &format!("selected {name}; run `dfutil apply`"),
                json!({ "preset": name }),
            );
        }
        PresetCommand::Deselect { name } => {
            let changed =
                crate::config_edit::host_list(&session.host_path, "presets", &name, false)?;
            output.done(
                changed,
                &format!("deselected {name}; run `dfutil apply` to remove its tools"),
                json!({ "preset": name }),
            );
        }
    }
    Ok(0)
}

fn hook_pre_commit(
    host_path: &std::path::Path,
    home: Option<&std::path::Path>,
    repo: &std::path::Path,
    output: &Output,
) -> Result<i32> {
    let workspace = crate::config::Workspace::load(host_path, home)?;
    // Which values are secret comes from the config, so one that didn't load
    // can't vouch for the commit.
    if workspace.is_bad() {
        warn!(
            output,
            "dfutil: commit blocked; the config has a problem, so secrets can't be checked:"
        );
        for problem in &workspace.problems {
            warn!(output, "  {}", problem.message);
        }
        return Ok(1);
    }
    let secrets = crate::deploy::template::secret_values(&workspace);
    let leaks = crate::gitops::staged_leaks(repo, &secrets)?;
    if leaks.is_empty() {
        return Ok(0);
    }
    warn!(
        output,
        "dfutil: commit blocked; staged changes contain secret template values:"
    );
    for leak in &leaks {
        warn!(output, "  {}: the value of `{}`", leak.file, leak.var);
    }
    warn!(
        output,
        "Replace each with `{{{{ <name> }}}}` in a .tmpl file, or unstage it."
    );
    Ok(1)
}

/// What a command printed: to each of its streams, and to both in the
/// order it was written, which is what a terminal shows.
#[derive(Default)]
pub(crate) struct Captured {
    pub out: String,
    pub err: String,
    pub shown: String,
}

/// Human or JSON output, to the process's own streams or kept for a test
/// to read back.
struct Output {
    json: bool,
    captured: Option<Mutex<Captured>>,
}

impl Output {
    /// Writes to standard error when `error`, else to standard output.
    /// What a command prints can quote a release, a repo's commits, a file,
    /// or a tool's own output, so no control character but a line break or
    /// a tab gets through to the terminal.
    fn write(&self, error: bool, text: std::fmt::Arguments) {
        let text = clean_lines(&text.to_string());
        match &self.captured {
            Some(captured) => {
                let mut captured = captured
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let stream = if error {
                    &mut captured.err
                } else {
                    &mut captured.out
                };
                stream.push_str(&text);
                captured.shown.push_str(&text);
            }
            None if error => eprint!("{text}"),
            None => print!("{text}"),
        }
    }

    /// Prints text that carries its own line ends to standard output.
    fn print(&self, text: &str) {
        self.write(false, format_args!("{text}"));
    }

    /// Prints a value as JSON. The serializer leaves the delete character
    /// and the C1 controls as they are inside a string, which the writer
    /// would turn into `?` and so change the value a script reads. They go
    /// out as `\u` escapes instead, which is the same string to a parser.
    fn print_json(&self, value: serde_json::Value) {
        use std::fmt::Write as _;
        let serialized = serde_json::to_string_pretty(&value).unwrap_or_default();
        let mut text = String::with_capacity(serialized.len());
        for character in serialized.chars() {
            if character.is_control() && character != '\n' {
                // Writing to a string can't fail.
                let _ = write!(text, "\\u{:04x}", u32::from(character));
            } else {
                text.push(character);
            }
        }
        say!(self, "{text}");
    }

    fn done(&self, changed: bool, message: &str, mut extra: serde_json::Value) {
        if self.json {
            if let Some(object) = extra.as_object_mut() {
                object.insert("changed".into(), json!(changed));
                object.insert("message".into(), json!(message));
            }
            self.print_json(extra);
        } else {
            say!(self, "{message}");
        }
    }

    fn plan(&self, plan: &Plan, all: bool, workspace: &Workspace) {
        if self.json {
            self.print_json(json!({
                "changed": false,
                "tools": plan.rows,
                "notes": workspace.notes,
                "problems": workspace.problems,
            }));
            return;
        }
        self.print(&status_text(plan, all));
        for note in &workspace.notes {
            say!(self, "note: {note}");
        }
    }

    fn deploy(&self, items: &[deploy::Item], dry_run: bool) {
        if self.json {
            let changed = !dry_run
                && items.iter().any(|item| {
                    !matches!(
                        item.change,
                        deploy::Change::Unchanged | deploy::Change::Skipped | deploy::Change::Error
                    )
                });
            self.print_json(json!({ "changed": changed, "dotfiles": items }));
        } else {
            self.print(&deploy_text(items, dry_run));
        }
    }

    /// Prints a report and returns the exit code.
    fn report(&self, report: &ApplyReport) -> i32 {
        if self.json {
            let mut value = serde_json::to_value(report).unwrap_or_default();
            if let Some(object) = value.as_object_mut() {
                object.insert("changed".into(), json!(report.changed()));
                object.insert("failed".into(), json!(report.failed()));
            }
            self.print_json(value);
        } else {
            for outcome in &report.tools {
                let status = if outcome.ok { "ok" } else { "FAILED" };
                say!(
                    self,
                    "{status:<7} {:<20} {:?} {}",
                    outcome.name,
                    outcome.action,
                    outcome.message
                );
            }
            for error in &report.resolve_errors {
                say!(self, "FAILED  {error}");
            }
            for sync in &report.sync {
                say!(self, "sync    {}: {}", sync.root, ops::describe_sync(sync));
            }
            self.print(&deploy_text(&report.dotfiles, false));
            for note in &report.notes {
                say!(self, "note: {note}");
            }
            // A config that can't be applied is not up to date.
            if !report.changed() && !report.failed() && report.problems.is_empty() {
                say!(self, "everything is up to date");
            }
        }
        i32::from(report.failed())
    }
}

/// The table `dfutil status` prints: one line per tool that is selected or
/// installed, or per known tool with `all`. A version, a reason, and an
/// error can hold text from a release or from a tool's own output, so each
/// goes through `clean`.
fn status_text(plan: &Plan, all: bool) -> String {
    let mut text = format!(
        "{:<20} {:<9} {:<18} {:<18} {:<10} STATUS\n",
        "TOOL", "SELECTED", "INSTALLED", "AVAILABLE", "PIN"
    );
    for row in &plan.rows {
        if !all && !row.selected && row.installed.is_none() {
            continue;
        }
        let status = match row.action {
            Action::Keep if row.replaced_by.is_some() => row.why.clone(),
            Action::Keep => "ok".to_string(),
            Action::Available if row.replaced_by.is_some() => row.why.clone(),
            Action::Available => String::new(),
            Action::Error => format!("error: {}", row.error.clone().unwrap_or_default()),
            // Only the action is put in lower case: the reason quotes
            // versions, which keep their spelling.
            action => format!("{}: {}", format!("{action:?}").to_lowercase(), row.why),
        };
        text.push_str(&format!(
            "{:<20} {:<9} {:<18} {:<18} {:<10} {}\n",
            row.name,
            if row.selected { "yes" } else { "" },
            clean(row.installed.as_deref().unwrap_or("-")),
            clean(row.available.as_deref().unwrap_or("-")),
            row.pin,
            clean(&status)
        ));
    }
    text
}

/// The changes `dfutil plan` lists and `apply` asks about, cleaned the way
/// the status table is.
fn plan_text(plan: &Plan) -> String {
    let mut text = String::new();
    for row in plan.changes() {
        text.push_str(&format!(
            "{:<10} {:<20} {}\n",
            format!("{:?}", row.action).to_lowercase(),
            row.name,
            clean(&row.why)
        ));
        for note in &row.notes {
            text.push_str(&format!("{:<10} {:<20} note: {}\n", "", "", clean(note)));
        }
    }
    for row in plan.errors() {
        text.push_str(&format!(
            "{:<10} {:<20} {}\n",
            "error",
            row.name,
            clean(row.error.as_deref().unwrap_or_default())
        ));
    }
    if text.is_empty() {
        text.push_str("tools: nothing to do\n");
    }
    text
}

fn deploy_text(items: &[deploy::Item], dry_run: bool) -> String {
    let mut text = String::new();
    for item in items
        .iter()
        .filter(|item| item.change != deploy::Change::Unchanged)
    {
        let verb = match (item.change, dry_run) {
            (deploy::Change::Linked, false) => "linked",
            (deploy::Change::Linked, true) => "would link",
            (deploy::Change::Rerendered, false) => "re-rendered",
            (deploy::Change::Rerendered, true) => "would re-render",
            (deploy::Change::BackedUp, false) => "backed up",
            (deploy::Change::BackedUp, true) => "would back up",
            (deploy::Change::Pruned, false) => "removed",
            (deploy::Change::Pruned, true) => "would remove",
            (deploy::Change::Skipped, _) => "skipped",
            (deploy::Change::Error, _) => "error",
            (deploy::Change::Unchanged, _) => "unchanged",
        };
        text.push_str(&format!("{verb:<16} {}", item.target.display()));
        if !item.detail.is_empty() {
            text.push_str(&format!(" ({})", item.detail));
        }
        text.push('\n');
    }
    text
}

fn capture_text(edit: &deploy::Edited, dry_run: bool) -> String {
    let mut text = format!("{} was edited in place\n", edit.target.display());
    match (&edit.problem, &edit.captured) {
        (Some(problem), _) => text.push_str(&format!("  can't capture: {problem}\n")),
        (None, Some(captured)) => {
            let current = std::fs::read_to_string(&edit.template).unwrap_or_default();
            let diff = similar::TextDiff::from_lines(&current, captured);
            let verb = if dry_run { "would update" } else { "updated" };
            text.push_str(&format!("  {verb} {}:\n", edit.template.display()));
            text.push_str(&diff.unified_diff().context_radius(2).to_string());
            if !edit.restored_lines.is_empty() {
                text.push_str(&format!(
                    "  check lines {:?}: variables were restored by matching their values\n",
                    edit.restored_lines
                ));
            }
        }
        (None, None) => {}
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch home with a repo holding one variable and a host that
    /// points at it. Returns the home and the two config files.
    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        std::fs::create_dir_all(&repo).unwrap();
        let config = repo.join("dfutil.toml");
        std::fs::write(&config, "[vars]\neditor = \"nvim\"\n").unwrap();
        let host = home.path().join(".config/dfutil/host.toml");
        let quiet = |_: String| {};
        ops::init(&host, home.path(), "~/dotfiles", None, vec![], None, &quiet).unwrap();
        (home, host, config)
    }

    fn run_in(home: &std::path::Path, host: &std::path::Path, arguments: &[&str]) -> Result<i32> {
        printed(home, host, arguments).0
    }

    /// Runs a command in a scratch home and returns its result with what
    /// it printed.
    fn printed(
        home: &std::path::Path,
        host: &std::path::Path,
        arguments: &[&str],
    ) -> (Result<i32>, Captured) {
        let mut command = vec![
            "dfutil".to_string(),
            "--offline".to_string(),
            "--yes".to_string(),
            "--home".to_string(),
            home.display().to_string(),
            "--host-config".to_string(),
            host.display().to_string(),
        ];
        command.extend(arguments.iter().map(|argument| argument.to_string()));
        run_captured(Cli::parse_from(command))
    }

    #[test]
    fn the_status_table_and_the_plan_print_no_control_character_from_a_release() {
        use crate::plan::ToolRow;
        let escape = "\u{1b}[2J";
        let row = |name: &str, action: Action| ToolRow {
            name: name.to_string(),
            description: None,
            category: None,
            selected: true,
            reasons: Vec::new(),
            replaced_by: None,
            pin: "latest".to_string(),
            installed: Some(format!("1.0.0{escape}")),
            installed_method: None,
            available: Some(format!("v1.1.0{escape}")),
            method: None,
            action,
            why: format!("1.0.0{escape} -> v1.1.0{escape}"),
            notes: vec![format!("built from source{escape}")],
            error: Some(format!("no release{escape}\nfound")),
            verified: false,
            has_previous: false,
            kept: Vec::new(),
            held: false,
            resolved: None,
            in_scope: true,
        };
        let plan = Plan {
            rows: vec![row("hello", Action::Upgrade), row("extra", Action::Error)],
        };
        for text in [status_text(&plan, false), plan_text(&plan)] {
            // A line break ends each line and is the only control
            // character left; the one inside the error is gone.
            assert!(
                !text.replace('\n', "").contains(char::is_control),
                "{text:?}"
            );
            assert_eq!(text.lines().count(), 3, "{text:?}");
            assert!(text.contains("1.0.0?[2J -> v1.1.0?[2J"), "{text:?}");
            assert!(text.contains("no release?[2J?found"), "{text:?}");
        }
    }

    #[test]
    fn nothing_a_command_prints_carries_a_control_character() {
        let output = Output {
            json: false,
            captured: Some(Mutex::default()),
        };
        say!(output, "note: built\rfrom\u{1b}[2J source\u{9b}");
        warn!(output, "\tproblem\u{7}: two\nlines");
        // A diff keeps the line ends of the file it is of.
        output.print("a diff\u{1b}]0;title\u{7}\r\n+\tline\n");
        let captured = output.captured.unwrap().into_inner().unwrap();
        assert_eq!(
            captured.out,
            "note: built?from?[2J source?\na diff?]0;title?\r\n+\tline\n"
        );
        assert_eq!(captured.err, "\tproblem?: two\nlines\n");
    }

    #[test]
    fn json_output_keeps_every_character_of_a_value() {
        let output = Output {
            json: true,
            captured: Some(Mutex::default()),
        };
        let path = "a\u{7f}b\u{9b}c\u{1b}d\r\ne";
        output.print_json(json!({ "path": path }));
        let captured = output.captured.unwrap().into_inner().unwrap();
        assert!(
            captured.out.contains(r"a\u007fb\u009bc\u001bd\r\ne"),
            "{}",
            captured.out
        );
        let read: serde_json::Value = serde_json::from_str(&captured.out).unwrap();
        assert_eq!(read["path"], path);
    }

    #[test]
    fn a_command_prints_its_result_and_keeps_problems_on_standard_error() {
        let (home, host, config) = setup();
        let (code, shown) = printed(home.path(), &host, &["status"]);
        assert_eq!(code.unwrap(), 0);
        assert!(shown.out.starts_with("TOOL "), "{}", shown.out);
        assert_eq!(shown.err, "");

        let (code, shown) = printed(home.path(), &host, &["sync"]);
        assert_eq!(code.unwrap(), 0);
        assert!(
            shown.out.ends_with("everything is up to date\n"),
            "{}",
            shown.out
        );

        // With --json the result is one JSON value, and nothing else is on
        // standard output.
        let (code, shown) = printed(home.path(), &host, &["--json", "status"]);
        assert_eq!(code.unwrap(), 0);
        let value: serde_json::Value = serde_json::from_str(&shown.out).unwrap();
        assert_eq!(value["changed"], json!(false));

        // A config that didn't load is a problem on standard error, and a
        // run that applied nothing from it doesn't call it up to date.
        std::fs::write(&config, "[vars\n").unwrap();
        let (code, shown) = printed(home.path(), &host, &["sync"]);
        assert_eq!(code.unwrap(), 2);
        assert!(shown.err.starts_with("dfutil: problem: "), "{}", shown.err);
        assert!(!shown.out.contains("up to date"), "{}", shown.out);
    }

    #[test]
    fn a_config_that_is_bad_fails_every_command_and_stops_the_ones_that_change() {
        let (home, host, config) = setup();
        for command in [&["status"][..], &["config", "validate"], &["apply"]] {
            assert_eq!(
                run_in(home.path(), &host, command).unwrap(),
                0,
                "{command:?}"
            );
        }

        std::fs::write(&config, "[vars\n").unwrap();
        // Looking still works, and says the run failed.
        for command in [&["status"][..], &["plan"], &["config", "validate"]] {
            assert_eq!(
                run_in(home.path(), &host, command).unwrap(),
                2,
                "{command:?}"
            );
        }
        // Changing is refused outright.
        for command in [&["apply"][..], &["deploy"], &["update"]] {
            let error = run_in(home.path(), &host, command).unwrap_err().to_string();
            assert!(
                error.contains("nothing is applied until this is fixed"),
                "{command:?}: {error}"
            );
        }
        // A sync pulls what it can and reports the run as failed.
        assert_eq!(run_in(home.path(), &host, &["sync"]).unwrap(), 2);

        // A file from a newer dfutil alone doesn't fail a command that looks.
        std::fs::write(&config, "dfutil_version = \"999.0.0\"\n").unwrap();
        assert_eq!(run_in(home.path(), &host, &["status"]).unwrap(), 0);
        assert!(run_in(home.path(), &host, &["apply"]).is_err());
    }

    /// A host with a plain variable it overrides, one it leaves unset, a
    /// secret, and a value no config declares.
    fn setup_with_vars() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (home, host, config) = setup();
        std::fs::write(
            &config,
            r#"[vars]
editor = "nvim"
git_email = { description = "Commit email" }
token = { secret = true, description = "API token" }
"#,
        )
        .unwrap();
        for (name, value) in [
            ("editor", "hx"),
            ("token", "hunter2-token"),
            ("stale", "left-behind"),
        ] {
            crate::config_edit::host_var(&host, name, value).unwrap();
        }
        (home, host, config)
    }

    #[test]
    fn var_list_shows_each_variable_and_never_a_secret() {
        let (home, host, config) = setup_with_vars();
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        let rows = var_rows(&session).unwrap();
        assert_eq!(
            rows,
            vec![
                json!({ "name": "editor", "value": "hx", "secret": false, "description": null }),
                json!({ "name": "git_email", "value": null, "secret": false, "description": "Commit email" }),
                json!({ "name": "token", "value": "(secret)", "secret": true, "description": "API token" }),
            ]
        );
        assert_eq!(
            var_list_text(&rows),
            format!(
                "{:<24} hx\n{:<24} (not set)\n{:<24} (secret)\n",
                "editor", "git_email", "token"
            )
        );
        let listed = var_list_json(&session, &rows);
        assert_eq!(listed["changed"], json!(false));
        assert_eq!(listed["vars"], json!(rows));
        assert_eq!(listed["problems"], json!([]));
        assert!(!listed.to_string().contains("hunter2"));
        assert_eq!(run_in(home.path(), &host, &["var", "list"]).unwrap(), 0);
        assert_eq!(
            run_in(home.path(), &host, &["--json", "var", "list"]).unwrap(),
            0
        );

        // A default is listed until the host sets its own value, and a
        // secret is hidden wherever its value comes from.
        std::fs::write(
            &config,
            "[vars]\neditor = \"nvim\"\ntoken = { secret = true, value = \"fallback-token\" }\n",
        )
        .unwrap();
        std::fs::write(&host, "repo = \"~/dotfiles\"\n").unwrap();
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        let rows = var_rows(&session).unwrap();
        assert_eq!(rows[0]["value"], json!("nvim"));
        assert_eq!(rows[1]["value"], json!("(secret)"));
        assert!(!var_list_text(&rows).contains("fallback"));

        // A config that is bad declares no variable: the list is empty, the
        // problem is in the JSON, and the command fails.
        std::fs::write(&config, "[vars\n").unwrap();
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        let rows = var_rows(&session).unwrap();
        assert!(rows.is_empty() && var_list_text(&rows).is_empty());
        let listed = var_list_json(&session, &rows);
        assert_eq!(listed["problems"].as_array().map(Vec::len), Some(1));
        assert_eq!(listed["problems"][0]["kind"], json!("bad"));
        assert_eq!(run_in(home.path(), &host, &["var", "list"]).unwrap(), 2);
    }

    #[test]
    fn config_show_prints_no_value_that_may_be_a_secret() {
        let (home, host, config) = setup_with_vars();
        let shown = |session: &Session| {
            let text = shown_config(session).unwrap();
            assert!(
                !text.contains("hunter2") && !text.contains("left-behind"),
                "{text}"
            );
            let table: toml::Table = text.parse().unwrap();
            table["host"]["vars"].clone()
        };
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        let vars = shown(&session);
        assert_eq!(vars["editor"].as_str(), Some("hx"));
        assert_eq!(vars["token"].as_str(), Some("(secret)"));
        // No config declares it, so nothing says it isn't a secret.
        assert_eq!(vars["stale"].as_str(), Some("(hidden)"));
        // The file itself keeps the values.
        let text = std::fs::read_to_string(&host).unwrap();
        assert!(text.contains("hunter2-token"), "{text}");

        // A config that is bad declares nothing, so every value is hidden.
        std::fs::write(&config, "[vars\n").unwrap();
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        let vars = shown(&session);
        for name in ["editor", "token", "stale"] {
            assert_eq!(vars[name].as_str(), Some("(hidden)"), "{name}");
        }
        assert_eq!(run_in(home.path(), &host, &["config", "show"]).unwrap(), 2);
    }

    #[test]
    fn an_edit_that_breaks_the_config_says_so() {
        let (home, host, config) = setup();
        let good = std::fs::read_to_string(&config).unwrap();
        let failure = |arguments: &[&str]| {
            let error = run_in(home.path(), &host, arguments).unwrap_err();
            format!("{error:#}")
        };

        // A preset of a tool nobody defines goes in, and the run says so.
        let error = failure(&["preset", "create", "extra", "--tools", "nope"]);
        assert!(error.contains("unknown tool `nope`"), "{error}");
        assert!(error.contains("fix or remove it"), "{error}");

        // The config is bad now. What has to be checked against it says why
        // it can't be, and writes nothing.
        let broken = std::fs::read_to_string(&config).unwrap();
        let host_before = std::fs::read_to_string(&host).unwrap();
        for command in [
            &["preset", "select", "extra"][..],
            &["preset", "create", "more"],
            &["tool", "add", "thing", "--repo", "example/thing"],
        ] {
            let error = failure(command);
            assert!(
                error.contains("the config doesn't load"),
                "{command:?}: {error}"
            );
            assert_eq!(std::fs::read_to_string(&config).unwrap(), broken);
            assert_eq!(std::fs::read_to_string(&host).unwrap(), host_before);
        }
        // A declared variable's value is still set, and an undeclared one
        // still isn't.
        assert_eq!(
            run_in(home.path(), &host, &["var", "set", "editor", "vim"]).unwrap(),
            2
        );
        let host_text = std::fs::read_to_string(&host).unwrap();
        assert!(host_text.contains("editor = \"vim\""), "{host_text}");
        let error = failure(&["var", "set", "nope", "x"]);
        assert!(error.contains("isn't declared"), "{error}");

        std::fs::write(&config, &good).unwrap();
        assert_eq!(run_in(home.path(), &host, &["status"]).unwrap(), 0);

        // A tool with a pin that can't be read goes in the same way.
        let error = failure(&[
            "tool",
            "add",
            "thing",
            "--repo",
            "example/thing",
            "--pin",
            "1*2",
        ]);
        assert!(error.contains("fix or remove it"), "{error}");

        // A preset that doesn't load is not selected on this host.
        std::fs::write(&config, &good).unwrap();
        let error = failure(&["preset", "create", "extra", "--tools", "nope", "--select"]);
        assert!(error.contains("unknown tool `nope`"), "{error}");
        let host_text = std::fs::read_to_string(&host).unwrap();
        assert!(!host_text.contains("extra"), "{host_text}");
    }

    #[test]
    fn the_commit_hook_refuses_while_the_config_is_bad() {
        let (home, host, config) = setup();
        let repo = home.path().join("dotfiles");
        let git = |arguments: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::gitops::apart_from_the_developer(&mut command);
            let status = command.current_dir(&repo).args(arguments).output().unwrap();
            assert!(status.status.success(), "{arguments:?}");
        };
        git(&["init", "--quiet"]);
        git(&["add", "dfutil.toml"]);
        let repo_text = repo.display().to_string();
        let hook = ["hook", "pre-commit", "--repo", &repo_text];
        let (code, shown) = printed(home.path(), &host, &hook);
        assert_eq!(code.unwrap(), 0);
        assert_eq!(shown.err, "");

        std::fs::write(&config, "[vars\n").unwrap();
        let (code, shown) = printed(home.path(), &host, &hook);
        assert_eq!(code.unwrap(), 1);
        assert!(
            shown.err.starts_with("dfutil: commit blocked"),
            "{}",
            shown.err
        );
    }
}
