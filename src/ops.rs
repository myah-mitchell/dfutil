//! High-level operations shared by the CLI and the TUI. Each takes the
//! state lock for its duration, so a scheduled update and an open TUI never
//! write at once.

use crate::config::{
    BuildMode, HostConfig, Problem, ProblemKind, SELF_TOOL, VERSION, Workspace, written_by,
};
use crate::deploy;
use crate::fonts;
use crate::gitops::{self, SyncReport, SyncResult};
use crate::plan::{self, Mode, Options, Plan};
use crate::remote::Remote;
use crate::selection::Selection;
use crate::state::{self, DeployState, Lock, Method, ToolState};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Concurrent version lookups.
const LOOKUP_THREADS: usize = 8;

/// A loaded host: workspace, selection, and an HTTP client.
pub struct Session {
    pub host_path: PathBuf,
    pub home_override: Option<PathBuf>,
    pub workspace: Workspace,
    pub selection: Selection,
    pub remote: Remote,
}

/// Progress callback.
pub type Log<'a> = &'a (dyn Fn(String) + Sync);

/// Works out what the host selects. A config that is bad selects nothing.
fn select(workspace: &mut Workspace) -> Result<Selection> {
    if workspace.is_bad() {
        return Ok(Selection::default());
    }
    let selection = Selection::compute(workspace)?;
    workspace.notes.extend(selection.notes.iter().cloned());
    Ok(selection)
}

impl Session {
    pub fn load(host_path: &Path, home_override: Option<&Path>, offline: bool) -> Result<Self> {
        let mut workspace = Workspace::load(host_path, home_override)?;
        let selection = select(&mut workspace)?;
        let ttl = Duration::from_secs(workspace.config.settings.cache_ttl.unwrap_or(3600));
        let remote = Remote::new(&workspace.paths.cache_dir, ttl, offline);
        Ok(Self {
            host_path: host_path.to_path_buf(),
            home_override: home_override.map(Path::to_path_buf),
            workspace,
            selection,
            remote,
        })
    }

    /// Re-reads every config file (after a sync or an edit).
    pub fn reload(&mut self) -> Result<()> {
        self.workspace = Workspace::load(&self.host_path, self.home_override.as_deref())?;
        self.selection = select(&mut self.workspace)?;
        Ok(())
    }

    /// Refuses while the config has a problem. `only` names the tools a run
    /// is held to: a file from a newer dfutil still lets dfutil install its
    /// own update, since that is the fix.
    pub(crate) fn check(&self, only: Option<&BTreeSet<String>>) -> Result<()> {
        let own_update = !self.workspace.is_bad()
            && only
                .is_some_and(|only| !only.is_empty() && only.iter().all(|name| name == SELF_TOOL));
        if own_update {
            return Ok(());
        }
        self.workspace.checked()
    }

    /// Takes the state locks every changing operation holds.
    pub(crate) fn lock(&self) -> Result<Vec<Lock>> {
        let paths = &self.workspace.paths;
        let mut locks = vec![Lock::acquire(&paths.state_dir)?];
        if let Some(directory) = paths.tool_state.parent()
            && directory != paths.state_dir
        {
            locks.push(Lock::acquire(directory)?);
        }
        Ok(locks)
    }

    pub fn tool_state(&self) -> Result<ToolState> {
        state::load(&self.workspace.paths.tool_state)
    }

    pub fn deploy_state(&self) -> Result<DeployState> {
        state::load(&self.workspace.paths.deploy_state)
    }

    /// Plans tool changes. With `everything`, also looks up versions of
    /// tools that aren't selected, for listing.
    ///
    /// A config that is bad plans nothing: with no tools known, every
    /// installed tool would look like one to remove.
    pub fn plan(&self, options: &Options, everything: bool) -> Result<Plan> {
        if self.workspace.is_bad() {
            return Ok(Plan { rows: Vec::new() });
        }
        let state = self.tool_state()?;
        let mut names =
            plan::names_to_resolve(&self.workspace, &self.selection, &state, everything);
        if let Some(only) = &options.only {
            for name in only {
                if !self.workspace.config.tools.contains_key(name) {
                    bail!("unknown tool `{name}`");
                }
            }
            if !everything {
                let swaps = plan::swaps(&self.workspace, &self.selection, &state);
                let scope = plan::scope(only, &swaps);
                names.retain(|name| scope.contains(name));
            }
        }
        let resolved = plan::resolve_all(&self.workspace, &self.remote, &names, LOOKUP_THREADS);
        Ok(plan::build(
            &self.workspace,
            &self.selection,
            &state,
            &resolved,
            options,
        ))
    }

    /// What the updates waiting in `plan` bring, by tool name. A tool
    /// resolved from GitHub releases is answered from the response cache.
    pub fn release_notes(&self, plan: &Plan) -> BTreeMap<String, plan::Notes> {
        plan::release_notes(&self.workspace, &self.remote, plan, LOOKUP_THREADS)
    }

    /// Installs, upgrades, and removes tools per `options`, then deploys
    /// dotfiles unless `options.only` restricts the run to some tools.
    pub fn apply(&self, options: &Options, log: Log) -> Result<ApplyReport> {
        self.check(options.only.as_ref())?;
        let _locks = self.lock()?;
        let plan = self.plan(options, false)?;
        self.apply_plan(&plan, options.only.is_none(), log)
    }

    /// Applies an already computed plan (the TUI shows it first).
    pub fn apply_plan(&self, plan: &Plan, with_deploy: bool, log: Log) -> Result<ApplyReport> {
        // Every tool the run covers counts, changed or not: `post_apply`
        // runs for those with nothing to change as well.
        let covered = plan.rows.iter().filter(|row| row.in_scope);
        let covered: BTreeSet<String> = covered.map(|row| row.name.clone()).collect();
        self.check((!with_deploy).then_some(&covered))?;
        if plan.has_changes() {
            self.workspace.paths.check_writable()?;
        }
        // Dotfiles deploy first, as in `update`, so post_apply hooks see the
        // deployed config.
        let dotfiles = if with_deploy {
            self.deploy_locked(&deploy::Options::default())?
        } else {
            Vec::new()
        };
        let state = self.tool_state()?;
        let (_, tools) = plan::apply(&self.workspace, plan, &self.remote, state, log)?;
        let errors: Vec<String> = plan
            .errors()
            .map(|row| format!("{}: {}", row.name, row.error.clone().unwrap_or_default()))
            .collect();
        Ok(ApplyReport {
            tools,
            resolve_errors: errors,
            dotfiles,
            sync: Vec::new(),
            notes: self.workspace.notes.clone(),
            problems: self.workspace.problems.clone(),
        })
    }

    /// Deploys dotfiles, or with `dry_run` lists what a deploy would do. A
    /// config that is bad lists nothing: with no packages known, every
    /// deployed file would look like one to remove.
    pub fn deploy(&self, options: &deploy::Options) -> Result<Vec<deploy::Item>> {
        let _locks = if options.dry_run {
            if self.workspace.is_bad() {
                return Ok(Vec::new());
            }
            Vec::new()
        } else {
            self.check(None)?;
            self.lock()?
        };
        self.deploy_locked(options)
    }

    fn deploy_locked(&self, options: &deploy::Options) -> Result<Vec<deploy::Item>> {
        let mut state = self.deploy_state()?;
        let items = deploy::deploy(&self.workspace, &self.selection, &mut state, options)?;
        if !options.dry_run {
            state::save(&self.workspace.paths.deploy_state, &state)?;
        }
        Ok(items)
    }

    /// Maps in-place edits of rendered files back onto their templates.
    pub fn capture(&self, write: bool) -> Result<Vec<deploy::Edited>> {
        if write {
            self.check(None)?;
        } else if self.workspace.is_bad() {
            return Ok(Vec::new());
        }
        let _locks = if write { self.lock()? } else { Vec::new() };
        let mut state = self.deploy_state()?;
        let edited = deploy::capture_all(&self.workspace, &self.selection, &mut state, write)?;
        if write {
            state::save(&self.workspace.paths.deploy_state, &state)?;
        }
        Ok(edited)
    }

    /// Clones missing sources, captures template edits, pulls every repo
    /// (stashing and reapplying local changes), reloads the config, and
    /// redeploys dotfiles.
    ///
    /// While the config has a problem, a sync only clones and pulls, which
    /// is how a fix made on another host arrives. It deploys afterward when
    /// the pull left no problem.
    pub fn sync(&mut self, log: Log) -> Result<ApplyReport> {
        let _locks = self.lock()?;
        self.sync_locked(log)
    }

    fn sync_locked(&mut self, log: Log) -> Result<ApplyReport> {
        if let Err(error) = gitops::clone_missing(&self.workspace, &log) {
            // The pull may bring the fix for a config that doesn't load, so
            // a source that can't be cloned doesn't stop it.
            if !self.workspace.is_bad() {
                return Err(error);
            }
            log(format!("{error:#}"));
        }
        self.reload()?;
        if self.workspace.problems.is_empty() {
            let mut state = self.deploy_state()?;
            let captured = deploy::capture_all(&self.workspace, &self.selection, &mut state, true)?;
            state::save(&self.workspace.paths.deploy_state, &state)?;
            for edited in &captured {
                match &edited.problem {
                    None => log(format!(
                        "captured edits to {} into {}",
                        edited.target.display(),
                        edited.template.display()
                    )),
                    Some(problem) => log(format!("{}: {problem}", edited.target.display())),
                }
            }
        }
        let sync = gitops::sync_all(&self.workspace);
        self.reload()?;
        let dotfiles = match self.workspace.checked() {
            Ok(()) => self.deploy_locked(&deploy::Options::default())?,
            Err(problem) => {
                log(format!("pulled only: {problem}"));
                Vec::new()
            }
        };
        Ok(ApplyReport {
            tools: Vec::new(),
            resolve_errors: Vec::new(),
            dotfiles,
            sync,
            notes: self.workspace.notes.clone(),
            problems: self.workspace.problems.clone(),
        })
    }

    /// The scheduled job: sync, then install whatever changed.
    ///
    /// While a config file is from a newer dfutil, or the config doesn't
    /// load, the only thing installed is dfutil's own update: the newer
    /// dfutil is what reads the file, and may read what this one can't.
    pub fn update(&mut self, log: Log) -> Result<ApplyReport> {
        let _locks = self.lock()?;
        let mut report = self.sync_locked(log)?;
        let mut options = Options::default();
        if !self.workspace.problems.is_empty() {
            for line in report.sync.iter().map(describe_sync) {
                log(line);
            }
            if self.workspace.is_bad() {
                return self.update_alone(report, log);
            }
            if !self.selection.tools.contains(SELF_TOOL) {
                bail!(
                    "{}; this host doesn't install dfutil as a tool, so update it by hand",
                    self.workspace.problems[0].message
                );
            }
            log(format!("updating only {SELF_TOOL}"));
            options.only = Some(BTreeSet::from([SELF_TOOL.to_string()]));
        }
        let plan = self.plan(&options, false)?;
        let state = self.tool_state()?;
        if plan.has_changes() {
            self.workspace.paths.check_writable()?;
        }
        let (_, tools) = plan::apply(&self.workspace, &plan, &self.remote, state, log)?;
        report.tools = tools;
        report.resolve_errors = plan
            .errors()
            .map(|row| format!("{}: {}", row.name, row.error.clone().unwrap_or_default()))
            .collect();
        Ok(report)
    }

    /// dfutil's own update from a config that doesn't load. Its tool
    /// definition is read on its own and nothing else of the config is
    /// used, so the update happens only where the tool state says dfutil is
    /// installed as a tool: which tools the host selects wasn't read.
    fn update_alone(&self, mut report: ApplyReport, log: Log) -> Result<ApplyReport> {
        let Err(refused) = self.workspace.checked() else {
            return Ok(report);
        };
        // Installing a newer dfutil by hand is the way out only when a file
        // says a newer one wrote it.
        let newer = |problem: &Problem| problem.kind == ProblemKind::Newer;
        let newer = self.workspace.problems.iter().any(newer);
        let state = self.tool_state()?;
        let Some(installed) = state.tools.get(SELF_TOOL) else {
            if newer {
                bail!(
                    "{refused:#}; {SELF_TOOL} isn't installed as a tool on this host, so update it by hand"
                );
            }
            return Err(refused);
        };
        let mut alone = match self.workspace.for_own_update() {
            Ok(alone) => alone,
            Err(unread) if newer => bail!(
                "{refused:#}; {SELF_TOOL} can't be updated alone either ({unread:#}), so update it by hand"
            ),
            Err(_) => return Err(refused),
        };
        // Whether dfutil builds from source can be a preset's choice, and
        // the presets weren't read, so it installs the way it is installed.
        alone.host.build = Some(match installed.method {
            Method::Cargo => BuildMode::Source,
            _ => BuildMode::Prebuilt,
        });
        // The update already happened when a newer dfutil is installed than
        // the one that is running.
        let running_older = written_by(&installed.current.version)
            .zip(written_by(VERSION))
            .is_some_and(|(installed, running)| installed > running);
        log(format!(
            "the config doesn't load, so only {SELF_TOOL} is updated, from its definition in {}",
            alone.tool_origins[SELF_TOOL].display()
        ));
        let own_update = BTreeSet::from([SELF_TOOL.to_string()]);
        let selection = Selection {
            tools: own_update.clone(),
            ..Selection::default()
        };
        let options = Options {
            only: Some(own_update.clone()),
            ..Options::default()
        };
        let resolved = plan::resolve_all(&alone, &self.remote, &own_update, LOOKUP_THREADS);
        let mut plan = plan::build(&alone, &selection, &state, &resolved, &options);
        // `only` already leaves every other tool the state lists as it is;
        // this makes sure no row for one reaches the install.
        plan.rows.retain(|row| row.name == SELF_TOOL);
        if plan.has_changes() {
            alone.paths.check_writable()?;
        }
        let held = plan.rows.iter().any(|row| row.held);
        let installed = installed.current.version.clone();
        let (_, tools) = plan::apply_alone(&alone, &plan, &self.remote, state, log)?;
        report.resolve_errors = plan
            .errors()
            .map(|row| format!("{}: {}", row.name, row.error.clone().unwrap_or_default()))
            .collect();
        if tools.iter().any(|outcome| outcome.ok) {
            log(format!(
                "{SELF_TOOL} is updated; run the update again with the new {SELF_TOOL}"
            ));
        } else if tools.is_empty() && report.resolve_errors.is_empty() {
            log(if running_older {
                format!(
                    "{SELF_TOOL} {installed} is installed and this is {VERSION}; run the installed one and update again"
                )
            } else if held {
                format!(
                    "the newest {SELF_TOOL} is held back after a rollback, so the config has to be fixed"
                )
            } else {
                format!("there is no update for {SELF_TOOL}, so the config has to be fixed")
            });
        }
        report.tools = tools;
        Ok(report)
    }

    /// One-off install: adds tools to this host's `tools` (or drops them
    /// from `exclude_tools`) and installs just those. A tool that another
    /// selected tool replaces is refused, since selecting it changes nothing.
    pub fn install(&mut self, names: &[String], log: Log) -> Result<ApplyReport> {
        self.check(Some(&names.iter().cloned().collect()))?;
        for name in names {
            if !self.workspace.config.tools.contains_key(name) {
                bail!("unknown tool `{name}`; add it with `dfutil tool add` first");
            }
        }
        // Refusing puts host.toml back as it was.
        let original = std::fs::read(&self.host_path)
            .with_context(|| format!("reading {}", self.host_path.display()))?;
        for name in names {
            crate::config_edit::host_list(&self.host_path, "exclude_tools", name, false)?;
        }
        self.reload()?;
        // Only list tools no preset already selects.
        for name in names {
            if !self.selection.tools.contains(name) {
                crate::config_edit::host_list(&self.host_path, "tools", name, true)?;
            }
        }
        self.reload()?;
        for name in names {
            if let Some(by) = self.selection.replaced.get(name).cloned() {
                crate::util::write_atomic(&self.host_path, &original)?;
                self.reload()?;
                bail!("{name} is replaced by {by} on this host; uninstall {by} to use it");
            }
        }
        let only: BTreeSet<String> = names.iter().cloned().collect();
        self.apply(
            &Options {
                mode: Mode::Changed,
                only: Some(only),
            },
            log,
        )
    }

    /// Removes tools from this host: drops them from `tools`, and excludes
    /// them when a preset still selects them.
    pub fn uninstall(&mut self, names: &[String], log: Log) -> Result<ApplyReport> {
        self.check(None)?;
        // Refusing (another tool still needs one) puts host.toml back as it was.
        let original = std::fs::read(&self.host_path)
            .with_context(|| format!("reading {}", self.host_path.display()))?;
        for name in names {
            crate::config_edit::host_list(&self.host_path, "tools", name, false)?;
        }
        self.reload()?;
        for name in names {
            // A replaced tool would come back once its replacement is gone.
            if self.selection.tools.contains(name) || self.selection.replaced.contains_key(name) {
                crate::config_edit::host_list(&self.host_path, "exclude_tools", name, true)?;
            }
        }
        self.reload()?;
        for name in names {
            if self.selection.tools.contains(name) {
                let reasons = self.selection.reasons[name].join(", ");
                crate::util::write_atomic(&self.host_path, &original)?;
                self.reload()?;
                bail!("{name} is still required by another selected tool ({reasons})");
            }
        }
        let only: BTreeSet<String> = names.iter().cloned().collect();
        self.apply(
            &Options {
                mode: Mode::Changed,
                only: Some(only),
            },
            log,
        )
    }

    /// Switches a tool back to a version it kept: the one before its last
    /// install, or the one named `version`.
    pub fn rollback(&self, name: &str, version: Option<&str>) -> Result<String> {
        self.check(None)?;
        let _locks = self.lock()?;
        let mut state = self.tool_state()?;
        let record = state
            .tools
            .get(name)
            .with_context(|| format!("{name} isn't installed"))?;
        let rolled = crate::install::rollback(&self.workspace.paths, name, record, version)?;
        let version = rolled.current.version.clone();
        state.tools.insert(name.to_string(), rolled);
        state::save(&self.workspace.paths.tool_state, &state)?;
        Ok(version)
    }

    /// Switches the palette and re-renders templates.
    pub fn set_palette(&mut self, name: &str) -> Result<Vec<deploy::Item>> {
        self.check(None)?;
        if !self.workspace.palettes.contains_key(name) {
            bail!(
                "no palette named `{name}`; available: {}",
                self.workspace
                    .palettes
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        crate::config_edit::host_set(&self.host_path, "palette", Some(name))?;
        self.reload()?;
        self.deploy(&deploy::Options::default())
    }

    /// Switches the Nerd Font: installs it, then re-renders templates. A
    /// failed install puts `host.toml` back, so templates never name a font
    /// that isn't there.
    pub fn set_font(&mut self, name: &str, log: Log) -> Result<ApplyReport> {
        self.check(None)?;
        let font = fonts::find(name).with_context(|| fonts::unknown(name))?;
        let original = std::fs::read(&self.host_path)
            .with_context(|| format!("reading {}", self.host_path.display()))?;
        crate::config_edit::host_set(&self.host_path, "font", Some(font.name))?;
        let result = self.install_font(log);
        if !matches!(&result, Ok(report) if !report.failed()) {
            crate::util::write_atomic(&self.host_path, &original)?;
            self.reload()?;
            return result;
        }
        let mut report = result?;
        report.dotfiles = self.deploy(&deploy::Options::default())?;
        Ok(report)
    }

    /// Installs the font `host.toml` names, selecting the font tool when no
    /// preset does. A host that excludes it, or gets its fonts from Windows,
    /// only gets a note.
    fn install_font(&mut self, log: Log) -> Result<ApplyReport> {
        self.reload()?;
        let tool = fonts::TOOL.to_string();
        let skipped = if self.workspace.platform.wsl {
            Some("WSL terminals use Windows fonts, so install it on Windows".to_string())
        } else if self.workspace.host.exclude_tools.contains(&tool) {
            Some(format!(
                "`{tool}` is in exclude_tools, so it wasn't installed"
            ))
        } else {
            None
        };
        if let Some(reason) = skipped {
            let mut notes = self.workspace.notes.clone();
            notes.push(format!("font: {reason}"));
            return Ok(ApplyReport {
                notes,
                problems: self.workspace.problems.clone(),
                ..ApplyReport::default()
            });
        }
        self.install(&[tool], log)
    }

    /// Path of the host config used for scheduling and hooks.
    pub fn host_path(&self) -> &Path {
        &self.host_path
    }
}

pub fn describe_sync(report: &SyncReport) -> String {
    let stash = if report.stashed {
        " (local changes stashed and reapplied)"
    } else {
        ""
    };
    match &report.result {
        SyncResult::UpToDate => format!("up to date{stash}"),
        SyncResult::Updated { from, to } => format!("updated {from}..{to}{stash}"),
        SyncResult::RolledBack { reason } => format!("not updated, repo left as it was: {reason}"),
        SyncResult::Failed { reason } => format!("failed: {reason}"),
    }
}

/// Everything an apply, sync, or update did, for printing or `--json`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ApplyReport {
    pub tools: Vec<plan::Outcome>,
    pub resolve_errors: Vec<String>,
    pub dotfiles: Vec<deploy::Item>,
    pub sync: Vec<SyncReport>,
    pub notes: Vec<String>,
    /// What is wrong with the config as the run left it.
    pub problems: Vec<Problem>,
}

impl ApplyReport {
    pub fn changed(&self) -> bool {
        self.tools.iter().any(|outcome| outcome.ok)
            || self.dotfiles.iter().any(|item| {
                !matches!(
                    item.change,
                    deploy::Change::Unchanged | deploy::Change::Skipped | deploy::Change::Error
                )
            })
            || self
                .sync
                .iter()
                .any(|report| matches!(report.result, SyncResult::Updated { .. }))
    }

    pub fn failed(&self) -> bool {
        self.tools.iter().any(|outcome| !outcome.ok)
            || !self.resolve_errors.is_empty()
            || self
                .dotfiles
                .iter()
                .any(|item| item.change == deploy::Change::Error)
            || self.sync.iter().any(|report| {
                matches!(
                    report.result,
                    SyncResult::RolledBack { .. } | SyncResult::Failed { .. }
                )
            })
    }
}

/// Sets up a new host: writes `host.toml` pointing at the content repo,
/// cloning it first when given a URL.
pub fn init(
    host_path: &Path,
    home: &Path,
    repo: &str,
    clone_to: Option<&Path>,
    presets: Vec<String>,
    scope: Option<crate::paths::Scope>,
    log: Log,
) -> Result<PathBuf> {
    let looks_remote = repo.contains("://")
        || repo.starts_with("git@")
        || (repo.contains(':') && !repo.starts_with('/') && !repo.starts_with('~'));
    let checkout = if looks_remote {
        let destination = match clone_to {
            Some(path) => std::path::absolute(path)?,
            None => home.join(".dotfiles"),
        };
        if destination.exists() {
            bail!(
                "{} already exists; pass --clone-to or point --repo at it",
                destination.display()
            );
        }
        log(format!("cloning {repo} into {}", destination.display()));
        let mut command = std::process::Command::new("git");
        #[cfg(test)]
        gitops::apart_from_the_developer(&mut command);
        crate::util::run_checked(
            command
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["clone", "--quiet", "--", repo])
                .arg(&destination),
        )?;
        destination
    } else {
        // A relative --repo is relative to where init runs. It's stored
        // absolute (or `~/`-relative) because links point at it.
        let path = crate::util::expand_tilde(repo, home);
        std::fs::canonicalize(&path).with_context(|| format!("finding {}", path.display()))?
    };
    let config_file = checkout.join(crate::config::REPO_CONFIG_FILE);
    let config = crate::config::RepoConfig::load(&config_file)?;
    let presets = if presets.is_empty() {
        config.settings.presets.clone()
    } else {
        presets
    };
    for preset in &presets {
        if !config.presets.contains_key(preset) {
            bail!("{}: no preset named `{preset}`", config_file.display());
        }
    }
    let repo_text = match checkout.strip_prefix(home) {
        Ok(relative) => format!("~/{}", relative.display()),
        Err(_) => checkout.display().to_string(),
    };
    let host = HostConfig {
        repo: repo_text,
        presets,
        scope,
        ..HostConfig::default()
    };
    if let Some(parent) = host_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::config_edit::create_host(host_path, &host)?;
    Ok(checkout)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = r#"
[tools.hello]
kind = "script"
install = "mkdir -p \"$DFUTIL_TOOL_DIR\" && printf '#!/bin/sh\necho hi\n' > \"$DFUTIL_TOOL_DIR/hello\" && chmod +x \"$DFUTIL_TOOL_DIR/hello\""
version = "echo 1.0.0"
bins = ["hello=hello"]

[tools.extra]
kind = "script"
install = "true"
version = "echo 2.0.0"

[tools.needy]
kind = "script"
install = "true"
version = "echo 3.0.0"
requires = ["hello"]

[presets.base]
tools = ["hello"]
"#;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("dfutil.toml"), REPO).unwrap();
        let host = home.path().join(".config/dfutil/host.toml");
        let quiet = |_: String| {};
        init(
            &host,
            home.path(),
            "~/dotfiles",
            None,
            vec!["base".into()],
            None,
            &quiet,
        )
        .unwrap();
        (home, host)
    }

    fn host_lists(host: &Path) -> (Vec<String>, Vec<String>) {
        let config = HostConfig::load(host).unwrap();
        (config.tools, config.exclude_tools)
    }

    #[test]
    fn install_and_uninstall_edit_the_host_config_minimally() {
        let (home, host) = setup();
        let quiet = |_: String| {};
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(home.path().join(".local/bin/hello").exists());

        // A preset tool is excluded, not just dropped from `tools`.
        let report = session.uninstall(&["hello".into()], &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(!home.path().join(".local/bin/hello").exists());
        assert_eq!(host_lists(&host), (vec![], vec!["hello".to_string()]));

        // Reinstalling a preset tool only lifts the exclusion.
        session.install(&["hello".into()], &quiet).unwrap();
        assert_eq!(host_lists(&host), (vec![], vec![]));
        assert!(home.path().join(".local/bin/hello").exists());

        // A tool outside every preset goes into `tools`, and back out.
        session.install(&["extra".into()], &quiet).unwrap();
        assert_eq!(host_lists(&host), (vec!["extra".to_string()], vec![]));
        assert!(session.tool_state().unwrap().tools.contains_key("extra"));
        session.uninstall(&["extra".into()], &quiet).unwrap();
        assert_eq!(host_lists(&host), (vec![], vec![]));
        assert!(!session.tool_state().unwrap().tools.contains_key("extra"));

        assert!(session.install(&["nope".into()], &quiet).is_err());
    }

    #[test]
    fn a_config_that_is_bad_is_read_and_nothing_is_applied() {
        let (home, host) = setup();
        let config = home.path().join("dotfiles/dfutil.toml");
        let good = format!("{REPO}packages = [\"zsh\"]\n\n[packages.zsh]\n");
        std::fs::create_dir_all(home.path().join("dotfiles/zsh")).unwrap();
        std::fs::write(home.path().join("dotfiles/zsh/.zshrc"), "# zsh\n").unwrap();
        std::fs::write(&config, &good).unwrap();
        let quiet = |_: String| {};
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        let installed = home.path().join(".local/bin/hello");
        let linked = home.path().join(".zshrc");
        assert!(installed.exists() && linked.exists());
        let host_before = std::fs::read_to_string(&host).unwrap();

        // The file stops being TOML: dfutil still loads, with nothing in it.
        std::fs::write(&config, format!("{good}[presets.base\n")).unwrap();
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        assert!(session.workspace.is_bad());
        // Nothing is planned or listed, so nothing looks like it should go.
        assert!(
            session
                .plan(&Options::default(), true)
                .unwrap()
                .rows
                .is_empty()
        );
        let dry_run = deploy::Options {
            dry_run: true,
            force: false,
        };
        assert!(session.deploy(&dry_run).unwrap().is_empty());
        assert!(session.capture(false).unwrap().is_empty());

        let empty = Plan { rows: Vec::new() };
        let refused = [
            session.apply(&Options::default(), &quiet).map(drop),
            session.apply_plan(&empty, true, &quiet).map(drop),
            session.deploy(&deploy::Options::default()).map(drop),
            session.capture(true).map(drop),
            session.install(&["hello".into()], &quiet).map(drop),
            session.install(&[SELF_TOOL.into()], &quiet).map(drop),
            session.uninstall(&["hello".into()], &quiet).map(drop),
            session.rollback("hello", None).map(drop),
            session.set_palette("dark").map(drop),
            session.set_font("Hack", &quiet).map(drop),
            session.update(&quiet).map(drop),
        ];
        for (index, result) in refused.into_iter().enumerate() {
            let error = result
                .expect_err("refused while the config is bad")
                .to_string();
            assert!(
                error.contains("nothing is applied until this is fixed")
                    && error.contains("dfutil.toml: line "),
                "{index}: {error}"
            );
        }
        assert!(installed.exists() && linked.exists());
        assert_eq!(std::fs::read_to_string(&host).unwrap(), host_before);

        // A sync still runs, and deploys nothing.
        let lines = std::sync::Mutex::new(Vec::new());
        let log = |line: String| lines.lock().unwrap().push(line);
        let report = session.sync(&log).unwrap();
        assert!(report.dotfiles.is_empty());
        let lines = lines.into_inner().unwrap().join("\n");
        assert!(lines.contains("pulled only:"), "{lines}");
        assert!(linked.exists());

        // Fixed, everything works again, without a new session.
        std::fs::write(&config, &good).unwrap();
        session.reload().unwrap();
        assert!(session.workspace.problems.is_empty());
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
    }

    /// A config with dfutil and one other tool, both with a zsh init line.
    /// `own` is the rest of dfutil's definition and `rest` whatever follows.
    fn config_with_own_tool(stamp: &str, hello: &str, own: &str, rest: &str) -> String {
        format!(
            r#"{stamp}
[tools.hello]
kind = "script"
install = "true"
version = "echo {hello}"
init = {{ zsh = "echo hello-init" }}

[tools.{SELF_TOOL}]
kind = "script"
install = "true"
{own}

[presets.base]
tools = ["hello", "{SELF_TOOL}"]
shells = ["zsh"]
{rest}"#
        )
    }

    #[test]
    fn a_config_that_doesnt_load_still_updates_dfutil_alone() {
        let (home, host) = setup();
        let config = home.path().join("dotfiles/dfutil.toml");
        // Versions older than the running dfutil, as an installed one is.
        let own = |version: &str| {
            format!("version = \"echo {version}\"\ninit = {{ zsh = \"echo own-init-{version}\" }}")
        };
        std::fs::write(
            &config,
            config_with_own_tool("", "1.0.0", &own("0.0.1"), ""),
        )
        .unwrap();
        let lines = std::sync::Mutex::new(Vec::new());
        let log = |line: String| lines.lock().unwrap().push(line);
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        let report = session.apply(&Options::default(), &log).unwrap();
        assert!(!report.failed(), "{report:?}");
        let installed = |session: &Session, name: &str| {
            let state = session.tool_state().unwrap();
            state
                .tools
                .get(name)
                .map(|record| record.current.version.clone())
        };
        let init_dir = session.workspace.paths.init_dir.clone();
        let init = |name: &str| std::fs::read_to_string(init_dir.join(name)).unwrap();
        assert!(init("init.zsh").contains("hello.zsh") && init("init.zsh").contains("dfutil.zsh"));

        // A newer file this dfutil can't load: a kind it doesn't know. Its
        // own definition is read alone, without what it requires.
        let newer = "dfutil_version = \"999.0.0\"";
        let unknown_kind = "[tools.later]\nkind = \"brew\"\n";
        let own_newer = format!(
            "{}\nrequires = [\"later\"]\npackages = [\"nothing\"]",
            own("0.0.2")
        );
        std::fs::write(
            &config,
            config_with_own_tool(newer, "5.0.0", &own_newer, unknown_kind),
        )
        .unwrap();
        let report = session.update(&log).unwrap();
        assert!(session.workspace.is_bad());
        assert!(!report.failed(), "{report:?}");
        assert_eq!(report.tools.len(), 1, "{report:?}");
        assert!(!report.problems.is_empty() && report.dotfiles.is_empty());
        assert_eq!(installed(&session, SELF_TOOL).as_deref(), Some("0.0.2"));
        // Nothing else moved, and every tool's shell line is still there.
        assert_eq!(installed(&session, "hello").as_deref(), Some("1.0.0"));
        assert!(init("init.zsh").contains("hello.zsh") && init("init.zsh").contains("dfutil.zsh"));
        assert_eq!(init("hello.zsh"), "hello-init\n");
        assert_eq!(init("dfutil.zsh"), "own-init-0.0.2\n");
        assert!(!init_dir.join("dfutil.bash").exists());
        let said = |lines: &std::sync::Mutex<Vec<String>>, text: &str| {
            let found = lines.lock().unwrap().iter().any(|line| line.contains(text));
            lines.lock().unwrap().clear();
            found
        };
        assert!(said(&lines, "run the update again"));
        let state = session.tool_state().unwrap();
        let recorded = state.tools[SELF_TOOL].fingerprint.clone();

        // With nothing newer to install, the config is what needs fixing.
        let report = session.update(&log).unwrap();
        assert!(report.tools.is_empty() && !report.failed(), "{report:?}");
        assert!(said(&lines, "there is no update for dfutil"));
        // The install is recorded as the whole definition's, so the config
        // that loads later doesn't install the same version again.
        let whole: crate::config::RepoConfig =
            toml::from_str(&config_with_own_tool("", "5.0.0", &own_newer, "")).unwrap();
        assert_eq!(recorded, whole.tools[SELF_TOOL].fingerprint());

        // Everything else stays refused.
        for refused in [
            session.install(&[SELF_TOOL.into()], &log).map(drop),
            session.apply(&Options::default(), &log).map(drop),
        ] {
            let error = refused.unwrap_err().to_string();
            assert!(error.contains("nothing is applied"), "{error}");
        }

        // A definition that fails a check every tool passes isn't installed,
        // and neither is one this dfutil can't read or one for another
        // platform.
        let outside = format!("{}\nbins = [\"dfutil=../../outside\"]", own("0.0.3"));
        let unreadable = format!("{}\nassets = \"not-a-table\"", own("0.0.3"));
        let elsewhere = format!("{}\nwhen = {{ os = \"plan9\" }}", own("0.0.3"));
        for definition in [outside, unreadable, elsewhere] {
            std::fs::write(
                &config,
                config_with_own_tool(newer, "5.0.0", &definition, unknown_kind),
            )
            .unwrap();
            let error = format!("{:#}", session.update(&log).unwrap_err());
            assert!(
                error.contains("written by dfutil 999.0.0")
                    && error.contains("can't be updated alone")
                    && error.contains("by hand"),
                "{error}"
            );
            // What a file holds isn't repeated, only where it is wrong.
            assert!(!error.contains("not-a-table"), "{error}");
            assert_eq!(installed(&session, SELF_TOOL).as_deref(), Some("0.0.2"));
        }

        // A config that is plainly wrong, with no newer stamp, gets the same
        // try, and with no definition to read only says what is wrong.
        std::fs::write(
            &config,
            config_with_own_tool("", "5.0.0", &own("0.0.4"), unknown_kind),
        )
        .unwrap();
        let report = session.update(&log).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert_eq!(installed(&session, SELF_TOOL).as_deref(), Some("0.0.4"));
        assert_eq!(installed(&session, "hello").as_deref(), Some("1.0.0"));
        std::fs::write(&config, format!("{REPO}{unknown_kind}")).unwrap();
        let error = format!("{:#}", session.update(&log).unwrap_err());
        assert!(
            error.contains("nothing is applied") && !error.contains("by hand"),
            "{error}"
        );
    }

    #[test]
    fn the_own_update_goes_by_what_is_installed_and_what_can_be_read() {
        let (home, host) = setup();
        let config = home.path().join("dotfiles/dfutil.toml");
        let unknown_kind = "[tools.later]\nkind = \"brew\"\n";
        let newer = "dfutil_version = \"999.0.0\"";
        let lines = std::sync::Mutex::new(Vec::new());
        let log = |line: String| lines.lock().unwrap().push(line);
        let said = |lines: &std::sync::Mutex<Vec<String>>, text: &str| {
            let found = lines.lock().unwrap().iter().any(|line| line.contains(text));
            lines.lock().unwrap().clear();
            found
        };
        // dfutil has no init line yet, and requires another tool.
        let own = "version = \"echo 0.0.1\"\nrequires = [\"hello\"]";
        std::fs::write(&config, config_with_own_tool("", "1.0.0", own, "")).unwrap();
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        let report = session.apply(&Options::default(), &log).unwrap();
        assert!(!report.failed(), "{report:?}");
        let init_dir = session.workspace.paths.init_dir.clone();
        let version = |session: &Session| {
            let state = session.tool_state().unwrap();
            state.tools[SELF_TOOL].current.version.clone()
        };

        // A config that stops loading changes nothing about a dfutil that
        // is current: what it requires is still part of its recipe.
        std::fs::write(
            &config,
            config_with_own_tool("", "1.0.0", own, unknown_kind),
        )
        .unwrap();
        let report = session.update(&log).unwrap();
        assert!(report.tools.is_empty() && !report.failed(), "{report:?}");
        assert!(said(&lines, "there is no update for dfutil"));

        // An init line that is new gets its script, for every shell it has
        // one for: which shells this host uses wasn't read.
        let with_init = |version: &str, zsh: &str| {
            format!(
                "version = \"echo {version}\"\ninit = {{ zsh = \"{zsh}\", bash = \"echo own-bash\" }}"
            )
        };
        std::fs::write(
            &config,
            config_with_own_tool(
                "",
                "1.0.0",
                &with_init("0.0.2", "echo own-zsh"),
                unknown_kind,
            ),
        )
        .unwrap();
        let report = session.update(&log).unwrap();
        assert!(!report.failed(), "{report:?}");
        let script = init_dir.join("dfutil.zsh");
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "own-zsh\n");
        let bash = std::fs::read_to_string(init_dir.join("dfutil.bash")).unwrap();
        assert_eq!(bash, "own-bash\n");
        assert!(!init_dir.join("dfutil.nu").exists());

        // An init command that fails once is run again by the next update,
        // with the definition as it was.
        let marker = home.path().join("ran-once");
        let once = format!(
            "[ -e {0} ] || {{ touch {0}; exit 1; }}; echo again",
            marker.display()
        );
        std::fs::write(
            &config,
            config_with_own_tool("", "1.0.0", &with_init("0.0.3", &once), unknown_kind),
        )
        .unwrap();
        let report = session.update(&log).unwrap();
        assert!(report.failed() && marker.exists(), "{report:?}");
        let report = session.update(&log).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "again\n");
        let aggregate = std::fs::read_to_string(init_dir.join("init.zsh")).unwrap();
        assert!(aggregate.contains("hello.zsh") && aggregate.contains("dfutil.zsh"));

        // A source's definition wins over the main repo's, as it does in a
        // config that loads, though the main file that names the source
        // doesn't load.
        let work = home.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let source = "[sources.work]\nurl = \"https://example.com/work.git\"\npath = \"~/work\"\n";
        let in_source = |version: &str| {
            format!(
                "[tools.{SELF_TOOL}]\nkind = \"script\"\ninstall = \"true\"\nversion = \"echo {version}\"\n"
            )
        };
        std::fs::write(work.join("dfutil.toml"), in_source("0.0.5")).unwrap();
        let main = config_with_own_tool(
            newer,
            "1.0.0",
            &with_init("0.0.4", "echo again"),
            &format!("{unknown_kind}{source}"),
        );
        std::fs::write(&config, &main).unwrap();
        session.reload().unwrap();
        lines.lock().unwrap().clear();
        session.update(&log).unwrap();
        assert_eq!(version(&session), "0.0.5");
        assert!(said(&lines, "work/dfutil.toml"));

        // Which definition wins is unknown while a repo's file can't be read
        // at all, the list of sources can't, or a source isn't cloned, so
        // nothing is installed. The sync still pulls what it can.
        let uncloned = format!(
            "{main}[sources.zeta]\nurl = \"{}\"\n",
            home.path().join("no-such-repo.git").display()
        );
        std::fs::write(&config, uncloned).unwrap();
        session.reload().unwrap();
        let report = session.sync(&log).unwrap();
        assert!(report.dotfiles.is_empty() && !report.problems.is_empty());
        assert!(said(&lines, "cloning source `zeta`"));
        let error = format!("{:#}", session.update(&log).unwrap_err());
        assert!(
            error.contains("source `zeta` isn't cloned") && error.contains("by hand"),
            "{error}"
        );
        std::fs::write(&config, &main).unwrap();
        session.reload().unwrap();
        std::fs::write(work.join("dfutil.toml"), "[tools.dfutil\n").unwrap();
        let error = format!("{:#}", session.update(&log).unwrap_err());
        assert!(
            error.contains("isn't valid TOML") && error.contains("by hand"),
            "{error}"
        );
        std::fs::write(work.join("dfutil.toml"), in_source("0.0.6")).unwrap();
        let untyped = main.replace("url = \"https://example.com/work.git\"", "url = 5");
        assert_ne!(untyped, main);
        std::fs::write(&config, untyped).unwrap();
        let error = format!("{:#}", session.update(&log).unwrap_err());
        assert!(
            error.contains("sources: can't be read") && error.contains("by hand"),
            "{error}"
        );
        assert_eq!(version(&session), "0.0.5");

        // A host that leaves dfutil out doesn't get it updated either.
        std::fs::write(&config, &main).unwrap();
        crate::config_edit::host_list(&host, "exclude_tools", SELF_TOOL, true).unwrap();
        let error = format!("{:#}", session.update(&log).unwrap_err());
        assert!(
            error.contains("exclude_tools") && error.contains("by hand"),
            "{error}"
        );
        crate::config_edit::host_list(&host, "exclude_tools", SELF_TOOL, false).unwrap();

        // A dfutil newer than the running one is already installed: the
        // update happened, and the one to run is the installed one.
        std::fs::write(work.join("dfutil.toml"), in_source("999.0.0")).unwrap();
        session.update(&log).unwrap();
        lines.lock().unwrap().clear();
        let report = session.update(&log).unwrap();
        assert!(report.tools.is_empty(), "{report:?}");
        assert!(said(&lines, "999.0.0 is installed and this is"));
    }

    #[test]
    fn a_host_without_dfutil_as_a_tool_is_told_to_update_by_hand() {
        let (home, host) = setup();
        let config = home.path().join("dotfiles/dfutil.toml");
        let own = "version = \"echo 2.0.0\"";
        let unknown_kind = "[tools.later]\nkind = \"brew\"\n";
        let quiet = |_: String| {};
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();

        // The config selects dfutil, but nothing says so that can be read:
        // the tool state is what counts, and it has no dfutil.
        let newer = "dfutil_version = \"999.0.0\"";
        std::fs::write(
            &config,
            config_with_own_tool(newer, "1.0.0", own, unknown_kind),
        )
        .unwrap();
        let error = format!("{:#}", session.update(&quiet).unwrap_err());
        assert!(
            error.contains("written by dfutil 999.0.0")
                && error.contains("isn't installed as a tool")
                && error.contains("by hand"),
            "{error}"
        );
        // A report says what is wrong with the config, for `--json`.
        let report = session.sync(&quiet).unwrap();
        assert_eq!(report.problems.len(), 2, "{:?}", report.problems);

        std::fs::write(
            &config,
            config_with_own_tool("", "1.0.0", own, unknown_kind),
        )
        .unwrap();
        let error = format!("{:#}", session.update(&quiet).unwrap_err());
        assert!(
            error.contains("nothing is applied") && !error.contains("by hand"),
            "{error}"
        );
        assert!(session.tool_state().unwrap().tools.is_empty());
    }

    #[test]
    fn a_file_from_a_newer_dfutil_only_lets_dfutil_update_itself() {
        let (home, host) = setup();
        let config = home.path().join("dotfiles/dfutil.toml");
        let own_tool = |version: &str| {
            format!(
                "dfutil_version = \"999.0.0\"\n{}\n[tools.{SELF_TOOL}]\nkind = \"script\"\ninstall = \"true\"\nversion = \"echo {version}\"\n",
                REPO.replace(
                    "tools = [\"hello\"]",
                    &format!("tools = [\"hello\", \"{SELF_TOOL}\"]")
                )
            )
        };
        std::fs::write(&config, own_tool("9.9.9")).unwrap();
        let quiet = |_: String| {};
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        assert!(!session.workspace.is_bad() && !session.workspace.problems.is_empty());
        let installed = |session: &Session, name: &str| {
            let state = session.tool_state().unwrap();
            state
                .tools
                .get(name)
                .map(|record| record.current.version.clone())
        };

        // Everything is read: the plan lists both tools.
        let plan = session.plan(&Options::default(), false).unwrap();
        assert_eq!(plan.changes().count(), 2);
        let dry_run = deploy::Options {
            dry_run: true,
            force: false,
        };
        session.deploy(&dry_run).unwrap();

        let refused = [
            session.apply(&Options::default(), &quiet).map(drop),
            session.apply_plan(&plan, false, &quiet).map(drop),
            session.deploy(&deploy::Options::default()).map(drop),
            session.capture(true).map(drop),
            session.install(&["hello".into()], &quiet).map(drop),
            session
                .install(&[SELF_TOOL.into(), "hello".into()], &quiet)
                .map(drop),
            session.uninstall(&["hello".into()], &quiet).map(drop),
            session.rollback(SELF_TOOL, None).map(drop),
            session.set_font("Hack", &quiet).map(drop),
        ];
        for (index, result) in refused.into_iter().enumerate() {
            let error = result
                .expect_err("refused while a file is newer")
                .to_string();
            assert!(
                error.contains("written by dfutil 999.0.0"),
                "{index}: {error}"
            );
        }
        assert_eq!(installed(&session, "hello"), None);
        assert_eq!(installed(&session, SELF_TOOL), None);

        // dfutil itself installs, alone.
        let report = session.install(&[SELF_TOOL.into()], &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert_eq!(installed(&session, SELF_TOOL).as_deref(), Some("9.9.9"));
        assert_eq!(installed(&session, "hello"), None);

        // An update pulls, then updates dfutil and nothing else.
        std::fs::write(&config, own_tool("9.9.10")).unwrap();
        let lines = std::sync::Mutex::new(Vec::new());
        let log = |line: String| lines.lock().unwrap().push(line);
        let report = session.update(&log).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(report.dotfiles.is_empty());
        let lines = lines.into_inner().unwrap().join("\n");
        assert!(
            lines.contains(&format!("updating only {SELF_TOOL}")),
            "{lines}"
        );
        assert_eq!(installed(&session, SELF_TOOL).as_deref(), Some("9.9.10"));
        assert_eq!(installed(&session, "hello"), None);

        // A host that doesn't install dfutil as a tool is told to do it by hand.
        std::fs::write(
            &config,
            own_tool("9.9.10").replace(&format!(", \"{SELF_TOOL}\"]"), "]"),
        )
        .unwrap();
        let error = session.update(&quiet).unwrap_err().to_string();
        assert!(error.contains("by hand"), "{error}");

        // A plan that covers no tool, or another tool with nothing to
        // change, is no update of dfutil: `post_apply` would still run.
        std::fs::write(&config, own_tool("9.9.10")).unwrap();
        session.reload().unwrap();
        let covering = |names: &[&str]| Options {
            only: Some(names.iter().map(|name| name.to_string()).collect()),
            ..Options::default()
        };
        let none = session.plan(&covering(&[]), false).unwrap();
        assert!(!none.has_changes());
        let both = session
            .plan(&covering(&[SELF_TOOL, "hello"]), false)
            .unwrap();
        for plan in [&none, &both] {
            let error = session.apply_plan(plan, false, &quiet).unwrap_err();
            assert!(
                error.to_string().contains("written by dfutil 999.0.0"),
                "{error}"
            );
        }
        let own = session.plan(&covering(&[SELF_TOOL]), false).unwrap();
        assert!(!own.has_changes());
        session.apply_plan(&own, false, &quiet).unwrap();
    }

    #[test]
    fn post_apply_runs_on_every_apply_and_reports_failures() {
        let (home, host) = setup();
        // A post_apply on `hello` that logs its version, and one on `extra`
        // that fails.
        let repo = REPO.replace(
            "bins = [\"hello=hello\"]",
            r#"bins = ["hello=hello"]
post_apply = "echo \"$DFUTIL_VERSION\" >> \"$HOME/post-apply.log\"""#,
        );
        let repo = repo.replace(
            "version = \"echo 2.0.0\"",
            "version = \"echo 2.0.0\"\npost_apply = \"exit 3\"",
        );
        std::fs::write(home.path().join("dotfiles/dfutil.toml"), repo).unwrap();
        let quiet = |_: String| {};
        let log = home.path().join("post-apply.log");

        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "1.0.0\n");

        // Nothing to install, but the hook still runs and the run is unchanged.
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed() && !report.changed(), "{report:?}");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "1.0.0\n1.0.0\n");

        // A failing hook fails the run without stopping the others.
        session.install(&["extra".into()], &quiet).unwrap();
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(report.failed(), "{report:?}");
        let failure = report.tools.iter().find(|outcome| !outcome.ok).unwrap();
        assert_eq!(failure.name, "extra");
        assert!(
            failure.message.contains("extra: post_apply failed"),
            "{report:?}"
        );
        // `install extra` only touches extra, so hello logged on the last apply alone.
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 3);

        // Deselected tools don't run it.
        session.uninstall(&["extra".into()], &quiet).unwrap();
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
    }

    #[test]
    fn a_refused_uninstall_leaves_the_host_config_alone() {
        let (home, host) = setup();
        let quiet = |_: String| {};
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        session.install(&["needy".into()], &quiet).unwrap();
        let before = std::fs::read(&host).unwrap();
        let error = session.uninstall(&["hello".into()], &quiet).unwrap_err();
        assert!(error.to_string().contains("still required"), "{error}");
        assert_eq!(std::fs::read(&host).unwrap(), before);
        assert!(session.selection.tools.contains("hello"));
    }

    #[test]
    fn init_refuses_unknown_presets_and_existing_host_files() {
        let (home, host) = setup();
        let quiet = |_: String| {};
        assert!(init(&host, home.path(), "~/dotfiles", None, vec![], None, &quiet).is_err());
        let other = home.path().join("other.toml");
        assert!(
            init(
                &other,
                home.path(),
                "~/dotfiles",
                None,
                vec!["missing".into()],
                None,
                &quiet
            )
            .is_err()
        );
    }

    #[test]
    fn a_url_clones_into_dot_dotfiles_unless_something_is_already_there() {
        let home = tempfile::tempdir().unwrap();
        let taken = home.path().join(".dotfiles");
        std::fs::create_dir_all(&taken).unwrap();
        let host = home.path().join(".config/dfutil/host.toml");
        let quiet = |_: String| {};
        let error = init(
            &host,
            home.path(),
            "git@git.example.com:me/dotfiles.git",
            None,
            vec![],
            None,
            &quiet,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("{} already exists", taken.display()))
        );
        assert!(!host.exists());
    }

    #[test]
    fn a_relative_repo_path_is_resolved_against_home_and_links_stay_absolute() {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        std::fs::create_dir_all(repo.join("zsh/.config/zsh")).unwrap();
        std::fs::write(repo.join("zsh/.config/zsh/aliases.zsh"), "alias x=y\n").unwrap();
        std::fs::write(
            repo.join("dfutil.toml"),
            "[packages.zsh]\n\n[presets.base]\npackages = [\"zsh\"]\n",
        )
        .unwrap();
        // Written by hand, or by an older init, the way it was on a real host.
        let host = home.path().join(".config/dfutil/host.toml");
        std::fs::create_dir_all(host.parent().unwrap()).unwrap();
        std::fs::write(&host, "repo = \"./dotfiles\"\npresets = [\"base\"]\n").unwrap();

        let session = Session::load(&host, Some(home.path()), true).unwrap();
        session.deploy(&deploy::Options::default()).unwrap();
        let link = home.path().join(".config/zsh/aliases.zsh");
        let target = std::fs::read_link(&link).unwrap();
        assert!(target.is_absolute(), "{}", target.display());
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "alias x=y\n");
    }

    #[test]
    fn init_stores_a_relative_repo_argument_as_an_absolute_path() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let repo = elsewhere.path().join("dotfiles");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("dfutil.toml"), REPO).unwrap();
        let host = home.path().join(".config/dfutil/host.toml");
        let quiet = |_: String| {};
        // Relative to the working directory, as typed on the command line.
        let cwd = std::env::current_dir().unwrap();
        let relative = pathdiff(&repo, &cwd);
        init(&host, home.path(), &relative, None, vec![], None, &quiet).unwrap();
        assert_eq!(
            HostConfig::load(&host).unwrap().repo,
            repo.canonicalize().unwrap().display().to_string()
        );
    }

    /// `target` relative to `base`, both absolute.
    fn pathdiff(target: &Path, base: &Path) -> String {
        let common = base
            .ancestors()
            .find(|ancestor| target.starts_with(ancestor))
            .unwrap();
        let ups = base.strip_prefix(common).unwrap().components().count();
        let mut relative = PathBuf::from(".");
        for _ in 0..ups {
            relative.push("..");
        }
        relative.push(target.strip_prefix(common).unwrap());
        relative.display().to_string()
    }

    /// Caches a nerd-fonts release at `tag` whose archives are local files,
    /// so an offline session can install from it.
    fn cache_font_release(home: &Path, tag: &str) {
        use std::io::{Read, Write};
        let dir = home.join("release").join(tag);
        std::fs::create_dir_all(&dir).unwrap();
        let mut assets = Vec::new();
        let mut sums = String::new();
        for (archive, files) in [
            ("Hack", vec!["HackNerdFont-Regular.ttf", "LICENSE"]),
            (
                "Meslo",
                vec![
                    "MesloLGSNerdFont-Regular.ttf",
                    "MesloLGMNerdFont-Regular.ttf",
                ],
            ),
        ] {
            let entries: Vec<(&str, &str, u32)> =
                files.iter().map(|file| (*file, tag, 0o644)).collect();
            let gz = crate::install::archive::tests::make_tar_gz(&dir, "plain.tar.gz", &entries);
            let mut tar = Vec::new();
            flate2::read::GzDecoder::new(std::fs::File::open(gz).unwrap())
                .read_to_end(&mut tar)
                .unwrap();
            let path = dir.join(format!("{archive}.tar.xz"));
            let mut encoder =
                liblzma::write::XzEncoder::new(std::fs::File::create(&path).unwrap(), 1);
            encoder.write_all(&tar).unwrap();
            encoder.finish().unwrap();
            let hash = crate::util::sha256_file(&path).unwrap();
            sums.push_str(&format!("{hash}  {archive}.tar.xz\n"));
            assets.push(path);
        }
        assets.push(dir.join("SHA-256.txt"));
        std::fs::write(&assets[2], sums).unwrap();
        let assets: Vec<serde_json::Value> = assets
            .iter()
            .map(|path| {
                serde_json::json!({
                    "name": path.file_name().unwrap().to_str().unwrap(),
                    "browser_download_url": format!("file://{}", path.display()),
                })
            })
            .collect();
        let cache = crate::paths::Paths::for_home(home, crate::paths::Scope::User)
            .cache_dir
            .join("github");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            cache.join("ryanoasis__nerd-fonts.json"),
            serde_json::json!([{
                "tag_name": tag, "draft": false, "prerelease": false,
                "published_at": "2026-01-01T00:00:00Z", "assets": assets,
            }])
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn setting_a_font_installs_it_and_switching_replaces_it() {
        if crate::platform::Platform::detect().wsl {
            return; // The font tool is skipped there.
        }
        let (home, host) = setup();
        let repo = home.path().join("dotfiles");
        std::fs::write(
            repo.join("dfutil.toml"),
            format!("{REPO}packages = [\"term\"]\n[packages]\nterm = {{}}\n"),
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("term")).unwrap();
        cache_font_release(home.path(), "v1.0.0");
        let quiet = |_: String| {};
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        let report = session.set_font("hack", &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        let fonts = home.path().join(".local/share/fonts/nerd-font");
        assert!(fonts.join("HackNerdFont-Regular.ttf").is_file());
        let record = |session: &Session| session.tool_state().unwrap().tools["nerd-font"].clone();
        assert!(record(&session).verified);
        let config = HostConfig::load(&host).unwrap();
        assert_eq!(config.font.as_deref(), Some("Hack"));
        assert_eq!(config.tools, ["nerd-font"]);

        // An upgrade keeps the old version, and rolling back holds the new.
        cache_font_release(home.path(), "v1.1.0");
        let report = session.apply(&Options::default(), &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert_eq!(session.rollback("nerd-font", None).unwrap(), "v1.0.0");
        assert_eq!(
            std::fs::read_to_string(fonts.join("HackNerdFont-Regular.ttf")).unwrap(),
            "v1.0.0"
        );

        // Switching ignores that hold, renders the new family, installs only
        // the chosen family, and leaves no other font to roll back to.
        std::fs::write(repo.join("term/.term.tmpl"), "font={{ font.mono }}\n").unwrap();
        let report = session.set_font("MesloLGS", &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(fonts.join("MesloLGSNerdFont-Regular.ttf").is_file());
        assert!(!fonts.join("MesloLGMNerdFont-Regular.ttf").exists());
        assert!(!fonts.join("HackNerdFont-Regular.ttf").exists());
        assert_eq!(
            std::fs::read_to_string(home.path().join(".term")).unwrap(),
            "font=MesloLGS Nerd Font Mono\n"
        );
        let switched = record(&session);
        assert!(switched.previous.is_none());
        let versions = std::fs::read_dir(home.path().join(".local/share/dfutil/tools/nerd-font"))
            .unwrap()
            .count();
        assert_eq!(versions, 1, "the old font's versions are deleted");

        // The release has no FiraCode: the config and the font stay put.
        let report = session.set_font("FiraCode", &quiet).unwrap();
        assert!(report.failed());
        assert_eq!(session.workspace.font().unwrap().name, "MesloLGS");
        assert!(fonts.join("MesloLGSNerdFont-Regular.ttf").is_file());
        assert!(session.set_font("Comic Sans", &quiet).is_err());

        // A failure after the download leaves the old font's files whole.
        let installed = std::fs::read_link(&fonts).unwrap();
        std::fs::remove_file(&fonts).unwrap();
        std::fs::write(&fonts, "user's").unwrap();
        assert!(session.set_font("Hack", &quiet).unwrap().failed());
        assert!(installed.join("MesloLGSNerdFont-Regular.ttf").is_file());
        assert_eq!(session.workspace.font().unwrap().name, "MesloLGS");
        std::fs::remove_file(&fonts).unwrap();
        std::os::unix::fs::symlink(&installed, &fonts).unwrap();

        session.uninstall(&["nerd-font".into()], &quiet).unwrap();
        assert!(std::fs::symlink_metadata(&fonts).is_err());

        // An excluded font tool stays excluded; only the setting changes.
        crate::config_edit::host_list(&host, "exclude_tools", "nerd-font", true).unwrap();
        let report = session.set_font("Hack", &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("exclude_tools"))
        );
        assert!(!fonts.exists());
    }

    #[test]
    fn a_replacement_swaps_in_and_out_with_one_command_each() {
        let (home, host) = setup();
        // `hello-window` links the same binary as `hello`.
        let window = r#"
[tools.hello-window]
kind = "script"
install = "mkdir -p \"$DFUTIL_TOOL_DIR\" && printf '#!/bin/sh\necho window\n' > \"$DFUTIL_TOOL_DIR/hello\" && chmod +x \"$DFUTIL_TOOL_DIR/hello\""
version = "echo 1.0.0"
bins = ["hello=hello"]
replaces = ["hello"]
"#;
        std::fs::write(
            home.path().join("dotfiles/dfutil.toml"),
            format!("{REPO}{window}"),
        )
        .unwrap();
        let quiet = |_: String| {};
        let mut session = Session::load(&host, Some(home.path()), true).unwrap();
        session.apply(&Options::default(), &quiet).unwrap();
        let linked = || std::fs::read_link(home.path().join(".local/bin/hello")).unwrap();
        assert!(!linked().to_string_lossy().contains("hello-window"));

        let names = ["hello-window".to_string()];
        let report = session.install(&names, &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(linked().to_string_lossy().contains("hello-window"));
        assert!(!session.tool_state().unwrap().tools.contains_key("hello"));
        assert_eq!(host_lists(&host), (names.to_vec(), vec![]));
        let again = session.plan(&Options::default(), false).unwrap();
        assert!(!again.has_changes());

        // Asking for the replaced tool is refused and changes nothing.
        let before = std::fs::read(&host).unwrap();
        let error = session.install(&["hello".into()], &quiet).unwrap_err();
        assert!(
            error.to_string().contains("replaced by hello-window"),
            "{error}"
        );
        assert_eq!(std::fs::read(&host).unwrap(), before);

        let report = session.uninstall(&names, &quiet).unwrap();
        assert!(!report.failed(), "{report:?}");
        assert!(!linked().to_string_lossy().contains("hello-window"));
        assert_eq!(host_lists(&host), (vec![], vec![]));

        // Uninstalling both leaves neither.
        session.install(&names, &quiet).unwrap();
        session
            .uninstall(&["hello".into(), "hello-window".into()], &quiet)
            .unwrap();
        assert!(!home.path().join(".local/bin/hello").exists());
        assert_eq!(host_lists(&host), (vec![], vec!["hello".to_string()]));
    }
}
