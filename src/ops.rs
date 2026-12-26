//! High-level operations shared by the CLI and the TUI. Each takes the
//! state lock for its duration, so a scheduled update and an open TUI never
//! write at once.

use crate::config::{HostConfig, Workspace};
use crate::deploy;
use crate::fonts;
use crate::gitops::{self, SyncReport, SyncResult};
use crate::plan::{self, Mode, Options, Plan};
use crate::remote::Remote;
use crate::selection::Selection;
use crate::state::{self, DeployState, Lock, ToolState};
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

impl Session {
    pub fn load(host_path: &Path, home_override: Option<&Path>, offline: bool) -> Result<Self> {
        let mut workspace = Workspace::load(host_path, home_override)?;
        let selection = Selection::compute(&workspace)?;
        workspace.notes.extend(selection.notes.iter().cloned());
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
        self.selection = Selection::compute(&self.workspace)?;
        self.workspace
            .notes
            .extend(self.selection.notes.iter().cloned());
        Ok(())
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
    pub fn plan(&self, options: &Options, everything: bool) -> Result<Plan> {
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
                names.retain(|name| only.contains(name));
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
        let _locks = self.lock()?;
        let plan = self.plan(options, false)?;
        self.apply_plan(&plan, options.only.is_none(), log)
    }

    /// Applies an already computed plan (the TUI shows it first).
    pub fn apply_plan(&self, plan: &Plan, with_deploy: bool, log: Log) -> Result<ApplyReport> {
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
        })
    }

    pub fn deploy(&self, options: &deploy::Options) -> Result<Vec<deploy::Item>> {
        let _locks = if options.dry_run {
            Vec::new()
        } else {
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
    pub fn sync(&mut self, log: Log) -> Result<ApplyReport> {
        let _locks = self.lock()?;
        self.sync_locked(log)
    }

    fn sync_locked(&mut self, log: Log) -> Result<ApplyReport> {
        gitops::clone_missing(&self.workspace, &log)?;
        self.reload()?;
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
        let sync = gitops::sync_all(&self.workspace);
        self.reload()?;
        let dotfiles = self.deploy_locked(&deploy::Options::default())?;
        Ok(ApplyReport {
            tools: Vec::new(),
            resolve_errors: Vec::new(),
            dotfiles,
            sync,
            notes: self.workspace.notes.clone(),
        })
    }

    /// The scheduled job: sync, then install whatever changed.
    pub fn update(&mut self, log: Log) -> Result<ApplyReport> {
        let _locks = self.lock()?;
        let mut report = self.sync_locked(log)?;
        let plan = self.plan(&Options::default(), false)?;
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

    /// One-off install: adds tools to this host's `tools` (or drops them
    /// from `exclude_tools`) and installs just those.
    pub fn install(&mut self, names: &[String], log: Log) -> Result<ApplyReport> {
        for name in names {
            if !self.workspace.config.tools.contains_key(name) {
                bail!("unknown tool `{name}`; add it with `dfutil tool add` first");
            }
        }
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
        // Refusing (another tool still needs one) puts host.toml back as it was.
        let original = std::fs::read(&self.host_path)
            .with_context(|| format!("reading {}", self.host_path.display()))?;
        for name in names {
            crate::config_edit::host_list(&self.host_path, "tools", name, false)?;
        }
        self.reload()?;
        for name in names {
            if self.selection.tools.contains(name) {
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
        crate::util::run_checked(
            std::process::Command::new("git")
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
}
