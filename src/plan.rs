//! Comparing what a host should have with what it has, and carrying out the
//! difference.
//!
//! Planning is split from resolving so it can be tested without a network:
//! [`resolve_all`] looks up versions (in parallel), and [`build`] is a pure
//! function of the workspace, selection, state, and those lookups.

use crate::config::{ToolDef, VersionSource, Workspace};
use crate::install::{self, InstallContext, Resolved};
use crate::remote::{ReleaseNote, Remote};
use crate::selection::Selection;
use crate::state::{Method, ToolRecord, ToolState};
use crate::version::{Pin, Version};
use anyhow::{Result, anyhow};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// What an apply run reinstalls on top of what changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Mode {
    /// Install missing tools and those whose version or recipe changed.
    #[default]
    Changed,
    /// Also reinstall these tools (every selected tool when `None`).
    Reinstall(Option<BTreeSet<String>>),
}

/// Planning options.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub mode: Mode,
    /// Restrict the run to these tools: nothing else is installed or removed,
    /// apart from the other half of a [`Swap`] with one of them.
    pub only: Option<BTreeSet<String>>,
}

/// What will happen to a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Install,
    Upgrade,
    Reinstall,
    Uninstall,
    Keep,
    /// Not selected and not installed: listed for information only.
    Available,
    /// The tool couldn't be resolved; see `error`.
    Error,
}

impl Action {
    pub fn changes_something(self) -> bool {
        matches!(
            self,
            Action::Install | Action::Upgrade | Action::Reinstall | Action::Uninstall
        )
    }
}

/// One line of `dfutil status` / `plan`, and one row of the TUI tools table.
#[derive(Clone, Debug, Serialize)]
pub struct ToolRow {
    pub name: String,
    pub description: Option<String>,
    pub category: Option<String>,
    pub selected: bool,
    /// Why it's selected (preset names, `host`, `required by x`).
    pub reasons: Vec<String>,
    /// The selected tool that takes this one's place, when one does.
    pub replaced_by: Option<String>,
    pub pin: String,
    pub installed: Option<String>,
    pub installed_method: Option<Method>,
    pub available: Option<String>,
    pub method: Option<Method>,
    pub action: Action,
    /// Why the action was chosen.
    pub why: String,
    pub notes: Vec<String>,
    pub error: Option<String>,
    pub verified: bool,
    pub has_previous: bool,
    /// The versions the tool can be rolled back to, newest first.
    pub kept: Vec<String>,
    /// Kept back on purpose: the available version is one the user rolled
    /// back from.
    pub held: bool,
    #[serde(skip)]
    pub resolved: Option<Resolved>,
    /// Inside the run's `--only` set (always, without `--only`).
    #[serde(skip)]
    pub in_scope: bool,
}

impl ToolRow {
    /// The installed and the available version, when a different version
    /// is waiting: an upgrade the plan would make, or one held back after
    /// a rollback.
    pub fn update_waiting(&self) -> Option<(&str, &str)> {
        if self.action != Action::Upgrade && !self.held {
            return None;
        }
        let installed = self.installed.as_deref()?;
        let available = self.available.as_deref()?;
        (installed != available).then_some((installed, available))
    }
}

/// A computed plan: one row per known or installed tool, in name order.
#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    pub rows: Vec<ToolRow>,
}

impl Plan {
    pub fn changes(&self) -> impl Iterator<Item = &ToolRow> {
        self.rows
            .iter()
            .filter(|row| row.action.changes_something())
    }

    pub fn has_changes(&self) -> bool {
        self.changes().next().is_some()
    }

    pub fn errors(&self) -> impl Iterator<Item = &ToolRow> {
        self.rows.iter().filter(|row| row.action == Action::Error)
    }
}

/// Resolves versions for `names` with up to `threads` lookups at once.
/// Failures are returned per tool rather than failing the whole lookup.
pub fn resolve_all(
    workspace: &Workspace,
    remote: &Remote,
    names: &BTreeSet<String>,
    threads: usize,
) -> BTreeMap<String, Result<Resolved, String>> {
    let build = workspace.build_mode();
    let queue = Mutex::new(names.iter().cloned().collect::<Vec<_>>());
    let results = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                loop {
                    let Some(name) = queue.lock().unwrap().pop() else {
                        break;
                    };
                    let outcome = match workspace.config.tools.get(&name) {
                        Some(tool) => {
                            install::resolve(remote, &workspace.platform, &name, tool, build)
                                .map_err(|error| format!("{error:#}"))
                        }
                        None => Err("no longer defined in the config".to_string()),
                    };
                    results.lock().unwrap().insert(name, outcome);
                }
            });
        }
    });
    results.into_inner().unwrap()
}

/// What a tool's waiting update brings: the notes of the releases it moves
/// through, newest first, or a sentence saying why there are none to show.
pub type Notes = Result<Vec<ReleaseNote>, String>;

/// The notes of every tool with an update waiting (see
/// [`ToolRow::update_waiting`]), by tool name, with up to `threads`
/// lookups at once. They come from the GitHub releases of the tool's
/// `repo`: the listing a version lookup of those releases has cached, and
/// one request for a tool whose versions come from somewhere else.
pub fn release_notes(
    workspace: &Workspace,
    remote: &Remote,
    plan: &Plan,
    threads: usize,
) -> BTreeMap<String, Notes> {
    let waiting: Vec<(&ToolRow, &ToolDef)> = plan
        .rows
        .iter()
        .filter(|row| row.update_waiting().is_some())
        .filter_map(|row| Some((row, workspace.config.tools.get(&row.name)?)))
        .collect();
    let threads = threads.clamp(1, waiting.len().max(1));
    let queue = Mutex::new(waiting);
    let results = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let Some((row, tool)) = queue.lock().unwrap().pop() else {
                        break;
                    };
                    let Some((installed, available)) = row.update_waiting() else {
                        continue;
                    };
                    let notes = tool_notes(remote, &row.name, tool, installed, available);
                    results.lock().unwrap().insert(row.name.clone(), notes);
                }
            });
        }
    });
    results.into_inner().unwrap()
}

fn tool_notes(
    remote: &Remote,
    name: &str,
    tool: &ToolDef,
    installed: &str,
    available: &str,
) -> Notes {
    let Some(repo) = &tool.repo else {
        return Err(format!(
            "Release notes are read from GitHub releases, and {name} has no `repo` set."
        ));
    };
    if tool.versions == VersionSource::Tags {
        return Err(format!(
            "{name} takes its versions from the git tags of {repo}, which carry no release notes."
        ));
    }
    let releases = remote
        .github_release_notes(repo)
        .map_err(|error| format!("The release notes of {repo} couldn't be read: {error:#}"))?;
    let pin = tool.pin().unwrap_or(Pin::Latest);
    let notes: Vec<ReleaseNote> = notes_between(&releases, installed, available, &pin)
        .into_iter()
        .cloned()
        .collect();
    if notes.is_empty() {
        return Err(format!(
            "{repo} has no release between {installed} and {available}."
        ));
    }
    Ok(notes)
}

/// The releases an update from `installed` to `available` moves through,
/// newest first: every release with a version above the installed one, up
/// to and including the available one. Prereleases on the way are left
/// out, since a stable pin never installs them. A prefix pin
/// (`fork-v1.2-*`) follows one family of tags, prereleases included, so
/// it keeps exactly the tags with its prefix. Versions with no order to go
/// by (a tag such as `nightly`, or two builds of one version) leave only
/// the release tagged `available`.
pub fn notes_between<'a>(
    releases: &'a [ReleaseNote],
    installed: &str,
    available: &str,
    pin: &Pin,
) -> Vec<&'a ReleaseNote> {
    let tagged_available = || {
        releases
            .iter()
            .filter(|note| note.candidate.tag == available)
            .take(1)
            .collect()
    };
    let (Some(from), Some(to)) = (Version::parse(installed), Version::parse(available)) else {
        return tagged_available();
    };
    // Two builds of one version have no order, and are still two releases.
    if from == to && crate::version::build(installed) != crate::version::build(available) {
        return tagged_available();
    }
    let mut notes: Vec<(Version, &ReleaseNote)> = releases
        .iter()
        .filter_map(|note| {
            let tag = &note.candidate.tag;
            let version = Version::parse(tag)?;
            let wanted = match pin {
                Pin::Prefix(prefix) => tag.starts_with(prefix.as_str()),
                _ => version == to || (!note.candidate.prerelease && version.pre.is_none()),
            };
            (wanted && from < version && version <= to).then_some((version, note))
        })
        .collect();
    notes.sort_by(|left, right| right.0.cmp(&left.0));
    notes.into_iter().map(|(_, note)| note).collect()
}

/// Tools whose versions a plan needs: selected or installed ones, plus every
/// defined tool when `everything` is set (for listing available versions).
pub fn names_to_resolve(
    workspace: &Workspace,
    selection: &Selection,
    state: &ToolState,
    everything: bool,
) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = selection.tools.iter().cloned().collect();
    names.extend(
        state
            .tools
            .keys()
            .filter(|name| workspace.config.tools.contains_key(*name))
            .cloned(),
    );
    if everything {
        names.extend(
            workspace
                .config
                .tools
                .iter()
                .filter(|(_, tool)| tool.when.matches(&workspace.platform))
                .map(|(name, _)| name.clone()),
        );
    }
    names
}

/// One tool making way for another, through `replaces`: a tool for the one
/// that replaces it, or a replacement that is no longer selected for the
/// tool it stood in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Swap {
    pub removed: String,
    pub installed: String,
}

/// The swaps this host is due. Both may link the same files, so neither half
/// is any use without the other.
pub fn swaps(workspace: &Workspace, selection: &Selection, state: &ToolState) -> Vec<Swap> {
    let is_installed = |name: &String| state.tools.contains_key(name);
    let mut swaps: Vec<Swap> = selection
        .replaced
        .iter()
        .filter(|(name, _)| is_installed(name))
        .map(|(name, by)| Swap {
            removed: name.clone(),
            installed: by.clone(),
        })
        .collect();
    for name in state.tools.keys() {
        if selection.tools.contains(name) || selection.replaced.contains_key(name) {
            continue;
        }
        let back = crate::selection::replaces(&workspace.config.tools, name);
        swaps.extend(
            back.into_iter()
                .filter(|back| selection.tools.contains(back) && !is_installed(back))
                .map(|back| Swap {
                    removed: name.clone(),
                    installed: back,
                }),
        );
    }
    swaps
}

/// The tools an `--only` run covers: those it names, and the other half of
/// each swap one of them is part of.
pub fn scope(only: &BTreeSet<String>, swaps: &[Swap]) -> BTreeSet<String> {
    let mut scope = only.clone();
    for swap in swaps {
        if only.contains(&swap.removed) || only.contains(&swap.installed) {
            scope.insert(swap.removed.clone());
            scope.insert(swap.installed.clone());
        }
    }
    scope
}

/// Builds the plan. Pure: no network, no file system.
pub fn build(
    workspace: &Workspace,
    selection: &Selection,
    state: &ToolState,
    resolved: &BTreeMap<String, Result<Resolved, String>>,
    options: &Options,
) -> Plan {
    let mut names: BTreeSet<&String> = workspace.config.tools.keys().collect();
    names.extend(state.tools.keys());
    let swaps = swaps(workspace, selection, state);
    let scope = options.only.as_ref().map(|only| scope(only, &swaps));
    let in_scope = |name: &str| scope.as_ref().is_none_or(|scope| scope.contains(name));
    // A tool isn't removed for one that can't be looked up, since that would
    // leave the host with neither.
    let waits_for = |name: &str| {
        swaps
            .iter()
            .find(|swap| {
                swap.removed == name
                    && !state.tools.contains_key(&swap.installed)
                    && !matches!(resolved.get(&swap.installed), Some(Ok(_)))
            })
            .map(|swap| swap.installed.as_str())
    };

    let rows = names
        .into_iter()
        .map(|name| {
            let tool = workspace.config.tools.get(name);
            let record = state.tools.get(name);
            let selected = selection.tools.contains(name);
            let lookup = resolved.get(name);
            let mut row = ToolRow {
                name: name.clone(),
                description: tool.and_then(|tool| tool.description.clone()),
                category: tool.and_then(|tool| tool.category.clone()),
                selected,
                reasons: selection.reasons.get(name).cloned().unwrap_or_default(),
                replaced_by: selection.replaced.get(name).cloned(),
                pin: tool
                    .and_then(|tool| tool.pin().ok())
                    .map(|pin| pin.to_string())
                    .unwrap_or_else(|| "latest".into()),
                installed: record.map(|record| record.current.version.clone()),
                installed_method: record.map(|record| record.method),
                available: None,
                method: None,
                action: Action::Keep,
                why: String::new(),
                notes: Vec::new(),
                error: None,
                verified: record.is_some_and(|record| record.verified),
                has_previous: record.is_some_and(|record| record.previous.is_some()),
                kept: record
                    .map(|record| {
                        record
                            .restorable()
                            .map(|kept| kept.version.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
                held: false,
                resolved: None,
                in_scope: in_scope(name),
            };
            match lookup {
                Some(Ok(resolved)) => {
                    row.available = resolved.version.clone();
                    if let (Some(record), Some(tag)) = (record, &row.available)
                        && record.method == Method::Script
                    {
                        row.installed = Some(as_tagged(&record.current.version, tag));
                    }
                    row.method = Some(resolved.method);
                    row.notes = resolved.notes.clone();
                    row.resolved = Some(resolved.clone());
                }
                Some(Err(error)) => row.error = Some(error.clone()),
                None => {}
            }
            let (action, why) = match waits_for(name) {
                Some(other) if row.in_scope => (
                    Action::Keep,
                    format!("kept until {other} can be installed in its place"),
                ),
                _ => decide(name, tool, record, selected, &row, options, in_scope(name)),
            };
            row.held = action == Action::Keep
                && record.is_some_and(|record| {
                    record.skip_version.is_some() && record.skip_version == row.available
                });
            row.action = action;
            row.why = why;
            row
        })
        .collect();
    Plan { rows }
}

fn decide(
    name: &str,
    tool: Option<&ToolDef>,
    record: Option<&ToolRecord>,
    selected: bool,
    row: &ToolRow,
    options: &Options,
    in_scope: bool,
) -> (Action, String) {
    let keep_or_available = |why: &str| {
        if record.is_some() {
            (Action::Keep, why.to_string())
        } else {
            (Action::Available, why.to_string())
        }
    };
    if !in_scope {
        return keep_or_available("outside --only");
    }
    let Some(record) = record else {
        if !selected {
            return (
                Action::Available,
                match &row.replaced_by {
                    Some(by) => format!("replaced by {by}"),
                    None => "not selected".into(),
                },
            );
        }
        return match &row.resolved {
            Some(_) => (Action::Install, "not installed".into()),
            None => (
                Action::Error,
                row.error.clone().unwrap_or_else(|| "not resolved".into()),
            ),
        };
    };
    if !selected {
        // `--only` names tools to work on; it never removes what it didn't name
        // unless the name is deselected.
        return (
            Action::Uninstall,
            match &row.replaced_by {
                Some(by) => format!("replaced by {by}"),
                None => "no longer selected".into(),
            },
        );
    }
    let Some(resolved) = &row.resolved else {
        return match &row.error {
            Some(error) => (Action::Error, error.clone()),
            None => (Action::Keep, "not checked".into()),
        };
    };
    let forced = match &options.mode {
        Mode::Changed => false,
        Mode::Reinstall(None) => true,
        Mode::Reinstall(Some(names)) => names.contains(name),
    };
    let fingerprint_changed = tool.is_some_and(|tool| tool.fingerprint() != record.fingerprint);
    let method_changed = resolved.method != record.method;
    let version_changed = resolved.version.as_ref().is_some_and(|version| {
        *version != record.current.version && !script_version_matches(record, version)
    });
    // A rollback holds back a version of one font, not a switch to another.
    let font_changed = fingerprint_changed && tool.is_some_and(|tool| tool.font_files.is_some());
    let held = !forced
        && !font_changed
        && record.skip_version.is_some()
        && record.skip_version == resolved.version;
    if held {
        (
            Action::Keep,
            format!(
                "rolled back from {}; reinstall to take it again",
                resolved.version.clone().unwrap_or_default()
            ),
        )
    } else if version_changed {
        (
            Action::Upgrade,
            format!(
                "{} -> {}",
                row.installed.as_deref().unwrap_or(&record.current.version),
                resolved.version.clone().unwrap_or_default()
            ),
        )
    } else if method_changed {
        (
            Action::Reinstall,
            format!("method {} -> {}", record.method, resolved.method),
        )
    } else if fingerprint_changed {
        (Action::Reinstall, "recipe changed".into())
    } else if forced {
        (Action::Reinstall, "reinstall requested".into())
    } else {
        (Action::Keep, "up to date".into())
    }
}

/// Script tools record what their version command printed (`1.2.3`), while
/// the release tag may be `v1.2.3`; treat those as equal. Two builds of one
/// version (`1.2.3+k3s1` and `v1.2.3+k3s2`) are different releases.
///
/// The tag the tool was installed from says which build it is, whatever
/// the tool prints: a tool need not print the build its tag carries, and
/// may print one of its own. A record without that tag has only what the
/// tool printed to go by, and there a build only one of the two names
/// decides nothing.
fn script_version_matches(record: &ToolRecord, tag: &str) -> bool {
    let parse = crate::version::Version::parse;
    let build = crate::version::build;
    let reported = record.current.version.as_str();
    let same_build = match (&record.current.tag, build(tag), build(reported)) {
        (Some(installed_from), tagged, _) => build(installed_from) == tagged,
        (None, Some(tagged), Some(reported)) => tagged == reported,
        (None, _, _) => true,
    };
    record.method == Method::Script
        && parse(tag).is_some()
        && parse(tag) == parse(reported)
        && same_build
}

/// A script tool's version in the spelling of its release tags. The record
/// holds what the tool's version command printed, without a leading `v`
/// (`1.2.3`). When the tool's releases are tagged `v1.2.4`, the `v` goes
/// back on, so the installed and the available version read alike.
fn as_tagged(reported: &str, tag: &str) -> String {
    let is_a_number = |text: &str| text.starts_with(|first: char| first.is_ascii_digit());
    match tag.chars().next() {
        Some(prefix @ ('v' | 'V')) if is_a_number(&tag[1..]) && is_a_number(reported) => {
            format!("{prefix}{reported}")
        }
        _ => reported.to_string(),
    }
}

/// Outcome of applying one tool.
#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub name: String,
    pub action: Action,
    pub ok: bool,
    pub message: String,
}

/// Carries out a plan's changes, saving state after every tool so an
/// interrupted run keeps what it finished. Tools install in dependency
/// waves; prebuilt downloads in a wave run up to four at a time, everything
/// else one at a time.
pub fn apply(
    workspace: &Workspace,
    plan: &Plan,
    remote: &Remote,
    state: ToolState,
    log: &(dyn Fn(String) + Sync),
) -> Result<(ToolState, Vec<Outcome>)> {
    let shells = shells_for(workspace);
    let (state, outcomes) = apply_rows(workspace, plan, remote, state, &shells, log)?;
    let installed: BTreeSet<String> = state
        .tools
        .keys()
        .filter(|name| workspace.config.tools.contains_key(*name))
        .cloned()
        .collect();
    install::init::write_aggregates(&workspace.paths, &installed)?;
    Ok((state, outcomes))
}

/// Carries out a plan made from the definition of the tool `name` alone,
/// in a workspace that holds no other tool (see
/// [`Workspace::for_own_update`]). Which shells the host uses is in the
/// presets, and those weren't read, so the tool's init scripts are generated
/// for every shell it has an init line for: a script nobody sources costs
/// nothing, and one that is missing is never made up for while the recipe
/// stays the same. The aggregate init files source every installed tool
/// that has a script, since which of them the config still defines isn't
/// known either.
pub fn apply_alone(
    workspace: &Workspace,
    plan: &Plan,
    remote: &Remote,
    state: ToolState,
    log: &(dyn Fn(String) + Sync),
) -> Result<(ToolState, Vec<Outcome>)> {
    let shells = install::init::SHELLS.map(str::to_string).into();
    let (state, outcomes) = apply_rows(workspace, plan, remote, state, &shells, log)?;
    let installed: BTreeSet<String> = state.tools.keys().cloned().collect();
    install::init::write_aggregates(&workspace.paths, &installed)?;
    Ok((state, outcomes))
}

/// The changes themselves, for [`apply`] and [`apply_alone`]. A tool's init
/// scripts are generated for `shells`.
fn apply_rows(
    workspace: &Workspace,
    plan: &Plan,
    remote: &Remote,
    state: ToolState,
    shells: &BTreeSet<String>,
    log: &(dyn Fn(String) + Sync),
) -> Result<(ToolState, Vec<Outcome>)> {
    let paths = &workspace.paths;
    let state = Mutex::new(state);
    let outcomes = Mutex::new(Vec::new());
    let repo_root = workspace.main_root().path.clone();
    let repo_roots = workspace.present_root_paths();
    let context = InstallContext {
        paths,
        remote,
        platform: &workspace.platform,
        repo_root: &repo_root,
        repo_roots: &repo_roots,
        keep_versions: workspace.keep_versions(),
        log,
    };
    let save = |state: &ToolState| crate::state::save(&paths.tool_state, state);

    for row in plan
        .rows
        .iter()
        .filter(|row| row.action == Action::Uninstall)
    {
        let record = state.lock().unwrap().tools.get(&row.name).cloned();
        let Some(record) = record else { continue };
        let tool = workspace.config.tools.get(&row.name);
        log(format!("{}: uninstalling", row.name));
        let result = install::uninstall(paths, &row.name, tool, &record, &repo_root);
        install::init::remove(paths, &row.name);
        let mut guard = state.lock().unwrap();
        if result.is_ok() {
            guard.tools.remove(&row.name);
            save(&guard)?;
        }
        outcomes
            .lock()
            .unwrap()
            .push(outcome(row, result.map(|_| "removed".to_string())));
    }

    let to_install: Vec<&ToolRow> = plan
        .rows
        .iter()
        .filter(|row| {
            matches!(
                row.action,
                Action::Install | Action::Upgrade | Action::Reinstall
            )
        })
        .collect();
    let failed: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    for wave in waves(workspace, &to_install) {
        let (parallel, serial): (Vec<&ToolRow>, Vec<&ToolRow>) = wave
            .into_iter()
            .partition(|row| row.method == Some(Method::Prebuilt));
        let install_row = |row: &ToolRow| {
            let tool = &workspace.config.tools[&row.name];
            let blocked: Vec<String> = requirements(workspace, row)
                .into_iter()
                .filter(|required| failed.lock().unwrap().contains(*required))
                .cloned()
                .collect();
            let result = if !blocked.is_empty() {
                Err(anyhow!(
                    "skipped: required tool {} failed",
                    blocked.join(", ")
                ))
            } else {
                let resolved = row
                    .resolved
                    .as_ref()
                    .expect("planned installs are resolved");
                let existing = state.lock().unwrap().tools.get(&row.name).cloned();
                install::install(&context, &row.name, tool, resolved, existing.as_ref()).and_then(
                    |mut record| {
                        let message = format!("{} ({})", record.current.version, record.method);
                        // Record what's on disk first, so a failing post step
                        // can't leave the state naming a different version.
                        {
                            let mut guard = state.lock().unwrap();
                            guard.tools.insert(row.name.clone(), record.clone());
                            save(&guard)?;
                        }
                        let finish = install::post_install(&context, &row.name, tool, resolved)
                            .and_then(|()| {
                                install::init::remove(paths, &row.name);
                                install::init::generate(paths, &row.name, tool, shells).map(|_| ())
                            });
                        if let Err(error) = finish {
                            // An empty fingerprint reads as "recipe changed",
                            // so the next apply finishes the job.
                            record.fingerprint = String::new();
                            let mut guard = state.lock().unwrap();
                            guard.tools.insert(row.name.clone(), record);
                            save(&guard)?;
                            return Err(error);
                        }
                        Ok(message)
                    },
                )
            };
            match &result {
                Ok(message) => log(format!("{}: installed {message}", row.name)),
                Err(error) => {
                    log(format!("{}: failed: {error:#}", row.name));
                    failed.lock().unwrap().insert(row.name.clone());
                }
            }
            outcomes.lock().unwrap().push(outcome(row, result));
        };
        for chunk in parallel.chunks(4) {
            std::thread::scope(|scope| {
                for row in chunk {
                    scope.spawn(|| install_row(row));
                }
            });
        }
        for row in serial {
            install_row(row);
        }
    }

    let state = state.into_inner().unwrap();
    let failed = failed.into_inner().unwrap();
    let mut outcomes = outcomes.into_inner().unwrap();
    run_post_apply(workspace, plan, &state, &failed, &context, &mut outcomes);
    outcomes.sort_by(|left, right| left.name.cmp(&right.name));
    Ok((state, outcomes))
}

/// Runs `post_apply` for every selected, installed tool in scope that didn't
/// fail this run, in name order. A failure marks the tool's outcome failed (or
/// adds one, for a tool that had nothing to do) and the rest still run. A
/// success adds nothing, so a run with no other change stays unchanged.
fn run_post_apply(
    workspace: &Workspace,
    plan: &Plan,
    state: &ToolState,
    failed: &BTreeSet<String>,
    context: &InstallContext,
    outcomes: &mut Vec<Outcome>,
) {
    for row in &plan.rows {
        let Some(tool) = workspace.config.tools.get(&row.name) else {
            continue;
        };
        let Some(record) = state.tools.get(&row.name) else {
            continue;
        };
        if tool.post_apply.is_none() || !row.selected || !row.in_scope || failed.contains(&row.name)
        {
            continue;
        }
        let Err(error) = install::post_apply(context, &row.name, tool, &record.current.version)
        else {
            continue;
        };
        (context.log)(format!("{}: failed: {error:#}", row.name));
        match outcomes.iter_mut().find(|outcome| outcome.name == row.name) {
            Some(existing) => {
                existing.ok = false;
                existing.message = format!("{}; {error:#}", existing.message);
            }
            None => outcomes.push(outcome(row, Err(error))),
        }
    }
}

fn shells_for(workspace: &Workspace) -> BTreeSet<String> {
    Selection::compute(workspace)
        .map(|selection| selection.shells)
        .unwrap_or_else(|_| ["zsh".to_string()].into())
}

fn outcome(row: &ToolRow, result: Result<String>) -> Outcome {
    match result {
        Ok(message) => Outcome {
            name: row.name.clone(),
            action: row.action,
            ok: true,
            message,
        },
        Err(error) => Outcome {
            name: row.name.clone(),
            action: row.action,
            ok: false,
            message: format!("{error:#}"),
        },
    }
}

/// What must install before `row`: its `requires`, plus the settings'
/// `build_requires` when it builds from source. A tool that can replace one
/// of those counts too, since on this host it may be the one that does.
fn requirements<'a>(workspace: &'a Workspace, row: &ToolRow) -> Vec<&'a String> {
    let Some(tool) = workspace.config.tools.get(&row.name) else {
        return Vec::new();
    };
    let mut required: Vec<&String> = tool.requires.iter().collect();
    if row.method == Some(Method::Cargo) {
        required.extend(
            workspace
                .config
                .settings
                .build_requires
                .iter()
                .filter(|name| **name != row.name),
        );
    }
    let tools = &workspace.config.tools;
    let stand_ins: Vec<&String> = tools
        .iter()
        .filter(|(name, tool)| !tool.replaces.is_empty() && **name != row.name)
        .filter(|(name, _)| {
            let replaced = crate::selection::replaces(tools, name);
            required.iter().any(|name| replaced.contains(*name))
        })
        .map(|(name, _)| name)
        .collect();
    required.extend(stand_ins);
    required
}

/// Splits rows into waves where each tool's requirements (among the rows)
/// are in earlier waves. Cycles are broken by putting the rest in one wave.
fn waves<'a>(workspace: &Workspace, rows: &[&'a ToolRow]) -> Vec<Vec<&'a ToolRow>> {
    let mut remaining: Vec<&ToolRow> = rows.to_vec();
    let names: BTreeSet<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut result = Vec::new();
    while !remaining.is_empty() {
        let (ready, blocked): (Vec<&ToolRow>, Vec<&ToolRow>) =
            remaining.into_iter().partition(|row| {
                requirements(workspace, row)
                    .into_iter()
                    .all(|required| !names.contains(required.as_str()) || done.contains(required))
            });
        if ready.is_empty() {
            result.push(blocked);
            break;
        }
        done.extend(ready.iter().map(|row| row.name.clone()));
        result.push(ready);
        remaining = blocked;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostConfig;
    use crate::config::tests::{SAMPLE, workspace_with};
    use crate::state::InstalledVersion;

    fn resolved(version: &str, method: Method) -> Result<Resolved, String> {
        Ok(Resolved {
            method,
            version: Some(version.into()),
            source: None,
            asset: None,
            checksum: None,
            notes: vec![],
        })
    }

    fn record(workspace: &Workspace, name: &str, version: &str) -> ToolRecord {
        ToolRecord {
            current: InstalledVersion {
                version: version.into(),
                install_dir: None,
                links: vec![],
                tag: None,
            },
            previous: None,
            older: Vec::new(),
            method: Method::Prebuilt,
            source: None,
            fingerprint: workspace.config.tools[name].fingerprint(),
            sha256: None,
            verified: false,
            installed_at: 0,
            skip_version: None,
        }
    }

    fn setup(host: HostConfig) -> (tempfile::TempDir, Workspace, Selection) {
        let home = tempfile::tempdir().unwrap();
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        (home, workspace, selection)
    }

    fn note(tag: &str, prerelease: bool) -> ReleaseNote {
        ReleaseNote {
            candidate: crate::version::Candidate {
                tag: tag.into(),
                prerelease,
                published_at: None,
            },
            body: format!("notes of {tag}"),
        }
    }

    fn tags(notes: &[&ReleaseNote]) -> Vec<String> {
        notes
            .iter()
            .map(|note| note.candidate.tag.clone())
            .collect()
    }

    #[test]
    fn notes_cover_the_releases_an_update_moves_through() {
        // As GitHub lists them: by date, which a backport puts out of order.
        let releases = [
            note("v1.3.0-rc.1", true),
            note("v1.1.1", false),
            note("v1.2.0", false),
            note("v1.2.0-beta.1", true),
            note("v1.1.0", false),
            note("v1.0.0", false),
            note("nightly", true),
        ];
        let between = |installed: &str, available: &str| {
            tags(&notes_between(
                &releases,
                installed,
                available,
                &Pin::Latest,
            ))
        };
        // Above the installed version, up to the available one, newest
        // first, whether or not the installed version is written with a v.
        assert_eq!(between("1.0.0", "v1.2.0"), ["v1.2.0", "v1.1.1", "v1.1.0"]);
        assert_eq!(between("v1.1.0", "v1.1.1"), ["v1.1.1"]);
        // A prerelease is listed only as the version being installed.
        assert_eq!(between("v1.1.1", "v1.3.0-rc.1"), ["v1.3.0-rc.1", "v1.2.0"]);
        // Leaving a prerelease for its release is a move through it.
        assert_eq!(between("v1.2.0-beta.1", "v1.2.0"), ["v1.2.0"]);
        // Nothing newer: a rollback's own version is not a release note.
        assert!(between("v1.2.0", "v1.2.0").is_empty());
        assert!(between("v1.2.0", "v1.4.0").is_empty());
        // Tags with no order to go by: the release being installed alone.
        assert_eq!(between("v1.0.0", "nightly"), ["nightly"]);
        assert!(between("build-a", "build-b").is_empty());

        // Another build of the installed version is the release being
        // installed, though no version lies between the two.
        let builds = [note("v1.30.2+k3s2", false), note("v1.30.2+k3s1", false)];
        let between = |installed: &str, available: &str| {
            tags(&notes_between(&builds, installed, available, &Pin::Latest))
        };
        assert_eq!(between("v1.30.2+k3s1", "v1.30.2+k3s2"), ["v1.30.2+k3s2"]);
        assert!(between("v1.30.2+k3s2", "v1.30.2+k3s2").is_empty());
    }

    #[test]
    fn notes_of_a_prefix_pin_stay_in_its_family_of_tags() {
        let releases = [
            note("fork-v1.2.0", true),
            note("v1.1.5", false),
            note("fork-v1.1.0", true),
            note("fork-v1.0.0", true),
        ];
        let pin = Pin::parse("fork-v*").unwrap();
        assert_eq!(
            tags(&notes_between(
                &releases,
                "fork-v1.0.0",
                "fork-v1.2.0",
                &pin
            )),
            ["fork-v1.2.0", "fork-v1.1.0"]
        );
    }

    #[test]
    fn release_notes_come_from_the_cached_listing_or_say_why_not() {
        let (home, workspace, selection) = setup(HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        });
        let mut state = ToolState::default();
        for (name, version) in [
            ("ripgrep", "14.1.0"),
            ("node", "v22.0.0"),
            ("ccstatusline", "1.9.0"),
        ] {
            state
                .tools
                .insert(name.into(), record(&workspace, name, version));
        }
        let lookups: BTreeMap<_, _> = [
            ("ripgrep".to_string(), resolved("14.1.0", Method::Prebuilt)),
            ("node".to_string(), resolved("v22.2.0", Method::Prebuilt)),
            ("ccstatusline".to_string(), resolved("2.0.0", Method::Npm)),
        ]
        .into();
        let plan = build(
            &workspace,
            &selection,
            &state,
            &lookups,
            &Options::default(),
        );
        let cache = home.path().join("cache");
        let remote = Remote::new(&cache, std::time::Duration::from_secs(3600), true);

        // With nothing cached and no network, each tool says why.
        let notes = release_notes(&workspace, &remote, &plan, 4);
        // A tool with no update waiting has no entry.
        assert_eq!(
            notes.keys().collect::<Vec<_>>(),
            ["ccstatusline", "node"],
            "{notes:?}"
        );
        let reason = notes["ccstatusline"].as_ref().unwrap_err();
        assert!(reason.contains("no `repo`"), "{reason}");
        let reason = notes["node"].as_ref().unwrap_err();
        assert!(reason.contains("nodejs/node") && reason.contains("couldn't be read"));

        // The listing the version lookup caches answers for the notes.
        std::fs::create_dir_all(cache.join("github")).unwrap();
        std::fs::write(
            cache.join("github/nodejs__node.json"),
            r#"[
                {"tag_name": "v23.0.0", "published_at": "2026-05-01T00:00:00Z", "body": "next"},
                {"tag_name": "v22.2.0", "published_at": "2026-04-01T10:00:00Z", "body": "two", "assets": []},
                {"tag_name": "v22.1.5", "draft": true, "body": "not out"},
                {"tag_name": "v22.1.0", "body": null},
                {"tag_name": "v22.0.0", "body": "installed"}
            ]"#,
        )
        .unwrap();
        let notes = release_notes(&workspace, &remote, &plan, 1);
        let node = notes["node"].as_ref().unwrap();
        assert_eq!(
            tags(&node.iter().collect::<Vec<_>>()),
            ["v22.2.0", "v22.1.0"]
        );
        assert_eq!(node[0].body, "two");
        assert_eq!(
            node[0].candidate.published_at.as_deref(),
            Some("2026-04-01T10:00:00Z")
        );
        assert_eq!(node[1].body, "");

        // No release in the range, and versions that come from git tags.
        let tool = &workspace.config.tools["node"];
        let reason = tool_notes(&remote, "node", tool, "v30.0.0", "v31.0.0").unwrap_err();
        assert!(reason.contains("no release between v30.0.0 and v31.0.0"));
        let tagged = ToolDef {
            versions: VersionSource::Tags,
            ..tool.clone()
        };
        let reason = tool_notes(&remote, "node", &tagged, "v22.0.0", "v22.2.0").unwrap_err();
        assert!(reason.contains("git tags"), "{reason}");
    }

    fn action(plan: &Plan, name: &str) -> Action {
        plan.rows
            .iter()
            .find(|row| row.name == name)
            .unwrap()
            .action
    }

    #[test]
    fn a_script_tool_s_version_reads_in_the_spelling_of_its_tags() {
        let (_home, workspace, selection) = setup(HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        });
        let reported = |name: &str, version: &str| ToolRecord {
            method: Method::Script,
            ..record(&workspace, name, version)
        };
        let mut state = ToolState::default();
        state
            .tools
            .insert("ripgrep".into(), reported("ripgrep", "14.1.0"));
        state
            .tools
            .insert("node".into(), reported("node", "22.0.0"));
        state.tools.insert(
            "ccstatusline".into(),
            reported("ccstatusline", "1.30.2+k3s1"),
        );
        let lookups: BTreeMap<_, _> = [
            ("ripgrep".to_string(), resolved("v14.1.0", Method::Script)),
            ("node".to_string(), resolved("v22.1.0", Method::Script)),
            (
                "ccstatusline".to_string(),
                resolved("v1.30.2+k3s2", Method::Script),
            ),
        ]
        .into();
        let plan = build(
            &workspace,
            &selection,
            &state,
            &lookups,
            &Options::default(),
        );
        let installed = |name: &str| {
            let row = plan.rows.iter().find(|row| row.name == name).unwrap();
            row.installed.clone().unwrap()
        };
        let why = |name: &str| {
            let row = plan.rows.iter().find(|row| row.name == name).unwrap();
            row.why.clone()
        };
        assert_eq!(installed("ripgrep"), "v14.1.0");
        assert_eq!(action(&plan, "ripgrep"), Action::Keep);
        // An older version gets the `v` too, in the list and in the reason.
        assert_eq!(installed("node"), "v22.0.0");
        assert_eq!(action(&plan, "node"), Action::Upgrade);
        assert_eq!(why("node"), "v22.0.0 -> v22.1.0");
        // Another build of the same version is another release.
        assert_eq!(installed("ccstatusline"), "v1.30.2+k3s1");
        assert_eq!(action(&plan, "ccstatusline"), Action::Upgrade);
        assert_eq!(why("ccstatusline"), "v1.30.2+k3s1 -> v1.30.2+k3s2");

        // The same build is not, and neither is a build the tool doesn't
        // print.
        let matches =
            |version: &str, tag: &str| script_version_matches(&reported("ripgrep", version), tag);
        assert!(matches("1.30.2+k3s1", "v1.30.2+k3s1"));
        assert!(matches("0.25.0", "v0.25.0+musl"));
        assert!(matches("0.25.0+musl", "v0.25.0"));
        assert!(!matches("1.30.2+k3s1", "v1.30.2+k3s2"));
        assert!(!matches("1.30.1+k3s1", "v1.30.2+k3s1"));
        // A tool that prints a build of its own is planned once. The tag
        // it is then installed from is not planned again.
        assert!(!matches("1.2.3+g1a2b3c", "v1.2.3+1"));
        let mut settled = reported("ripgrep", "1.2.3+g1a2b3c");
        settled.current.tag = Some("v1.2.3+1".into());
        assert!(script_version_matches(&settled, "v1.2.3+1"));
        assert!(!script_version_matches(&settled, "v1.2.3+2"));
        assert!(!script_version_matches(&settled, "v1.2.4+1"));
        // A tool that prints no build still moves to the next build of
        // its version.
        let mut quiet = reported("ripgrep", "0.25.0");
        quiet.current.tag = Some("v0.25.0+1".into());
        assert!(script_version_matches(&quiet, "v0.25.0+1"));
        assert!(!script_version_matches(&quiet, "v0.25.0+2"));

        // Only a leading `v` goes back on. A tag spelled another way, or a
        // version that is no number, leaves what the tool reported.
        assert_eq!(as_tagged("0.25.0", "v0.25.0+musl"), "v0.25.0");
        assert_eq!(as_tagged("1.7.0", "V1.7.1"), "V1.7.0");
        assert_eq!(as_tagged("1.7.1", "jq-1.7.1"), "1.7.1");
        assert_eq!(as_tagged("1.7.1", "1.7.2"), "1.7.1");
        assert_eq!(as_tagged("nightly", "v1.7.1"), "nightly");
        assert_eq!(as_tagged("1.7.1", "vnext"), "1.7.1");
        assert_eq!(as_tagged("1.7.1", ""), "1.7.1");
    }

    #[test]
    fn installs_missing_upgrades_changed_and_keeps_current() {
        let (_home, workspace, selection) = setup(HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        });
        let mut state = ToolState::default();
        state
            .tools
            .insert("ripgrep".into(), record(&workspace, "ripgrep", "14.1.0"));
        state
            .tools
            .insert("node".into(), record(&workspace, "node", "v22.0.0"));
        let lookups: BTreeMap<_, _> = [
            ("ripgrep".to_string(), resolved("14.1.0", Method::Prebuilt)),
            ("node".to_string(), resolved("v22.1.0", Method::Prebuilt)),
            ("ccstatusline".to_string(), resolved("2.0.0", Method::Npm)),
        ]
        .into();
        let plan = build(
            &workspace,
            &selection,
            &state,
            &lookups,
            &Options::default(),
        );
        assert_eq!(action(&plan, "ripgrep"), Action::Keep);
        assert_eq!(action(&plan, "node"), Action::Upgrade);
        assert_eq!(action(&plan, "ccstatusline"), Action::Install);

        let reinstall = Options {
            mode: Mode::Reinstall(Some(["ripgrep".to_string()].into())),
            only: None,
        };
        let plan = build(&workspace, &selection, &state, &lookups, &reinstall);
        assert_eq!(action(&plan, "ripgrep"), Action::Reinstall);
    }

    #[test]
    fn a_rolled_back_version_is_skipped_until_a_newer_one_or_a_reinstall() {
        let (_home, workspace, selection) = setup(HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        });
        let mut held = record(&workspace, "ripgrep", "14.1.0");
        held.skip_version = Some("14.1.1".into());
        let mut state = ToolState::default();
        state.tools.insert("ripgrep".into(), held);
        let plan_with = |version: &str, options: &Options| {
            let lookups: BTreeMap<_, _> =
                [("ripgrep".to_string(), resolved(version, Method::Prebuilt))].into();
            build(&workspace, &selection, &state, &lookups, options)
        };
        let held_plan = plan_with("14.1.1", &Options::default());
        assert_eq!(action(&held_plan, "ripgrep"), Action::Keep);
        let row = |plan: &Plan| plan.rows.iter().find(|row| row.name == "ripgrep").cloned();
        assert!(row(&held_plan).unwrap().held);
        let newer = plan_with("14.2.0", &Options::default());
        assert_eq!(action(&newer, "ripgrep"), Action::Upgrade);
        assert!(!row(&newer).unwrap().held);
        let reinstall = Options {
            mode: Mode::Reinstall(Some(["ripgrep".to_string()].into())),
            only: None,
        };
        assert_eq!(
            action(&plan_with("14.1.1", &reinstall), "ripgrep"),
            Action::Upgrade
        );
    }

    #[test]
    fn recipe_and_method_changes_trigger_reinstalls() {
        let (_home, workspace, selection) = setup(HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        });
        let mut state = ToolState::default();
        let mut stale = record(&workspace, "ripgrep", "14.1.0");
        stale.fingerprint = "old".into();
        state.tools.insert("ripgrep".into(), stale);
        let lookups: BTreeMap<_, _> =
            [("ripgrep".to_string(), resolved("14.1.0", Method::Prebuilt))].into();
        let plan = build(
            &workspace,
            &selection,
            &state,
            &lookups,
            &Options::default(),
        );
        assert_eq!(action(&plan, "ripgrep"), Action::Reinstall);

        state.tools.get_mut("ripgrep").unwrap().fingerprint =
            workspace.config.tools["ripgrep"].fingerprint();
        let lookups: BTreeMap<_, _> =
            [("ripgrep".to_string(), resolved("14.1.0", Method::Cargo))].into();
        let plan = build(
            &workspace,
            &selection,
            &state,
            &lookups,
            &Options::default(),
        );
        assert_eq!(action(&plan, "ripgrep"), Action::Reinstall);
    }

    #[test]
    fn deselected_tools_are_removed_except_outside_only() {
        let (_home, workspace, selection) = setup(HostConfig::default());
        let mut state = ToolState::default();
        state
            .tools
            .insert("ripgrep".into(), record(&workspace, "ripgrep", "14.1.0"));
        let lookups = BTreeMap::new();
        let plan = build(
            &workspace,
            &selection,
            &state,
            &lookups,
            &Options::default(),
        );
        assert_eq!(action(&plan, "ripgrep"), Action::Uninstall);
        let only = Options {
            mode: Mode::Changed,
            only: Some(["node".to_string()].into()),
        };
        let plan = build(&workspace, &selection, &state, &lookups, &only);
        assert_eq!(action(&plan, "ripgrep"), Action::Keep);
        assert_eq!(action(&plan, "node"), Action::Available);
    }

    #[test]
    fn lookup_failures_become_error_rows() {
        let (_home, workspace, selection) = setup(HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        });
        let lookups: BTreeMap<_, _> =
            [("ripgrep".to_string(), Err("rate limited".to_string()))].into();
        let plan = build(
            &workspace,
            &selection,
            &ToolState::default(),
            &lookups,
            &Options::default(),
        );
        assert_eq!(action(&plan, "ripgrep"), Action::Error);
        assert_eq!(plan.errors().count(), 1);
    }

    #[test]
    fn source_builds_wait_for_build_requires() {
        let home = tempfile::tempdir().unwrap();
        let repo = SAMPLE.replacen(
            "presets = [\"base\"]\n",
            "presets = [\"base\"]\nbuild_requires = [\"rustup\"]\n",
            1,
        ) + "\n[tools.rustup]\nkind = \"script\"\ninstall = \"true\"\n";
        let host = HostConfig {
            presets: vec!["base".into()],
            build: Some(crate::config::BuildMode::Source),
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        let lookups: BTreeMap<_, _> = [
            ("ripgrep".to_string(), resolved("14.1.0", Method::Cargo)),
            ("rustup".to_string(), resolved("1", Method::Script)),
        ]
        .into();
        let plan = build(
            &workspace,
            &selection,
            &ToolState::default(),
            &lookups,
            &Options::default(),
        );
        let rows: Vec<&ToolRow> = plan.changes().collect();
        let names: Vec<Vec<&str>> = waves(&workspace, &rows)
            .iter()
            .map(|wave| wave.iter().map(|row| row.name.as_str()).collect())
            .collect();
        assert_eq!(names, [vec!["rustup"], vec!["ripgrep"]]);
    }

    #[test]
    fn waves_respect_requires() {
        let (_home, workspace, selection) = setup(HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        });
        let lookups: BTreeMap<_, _> = [
            ("ripgrep".to_string(), resolved("1", Method::Prebuilt)),
            ("node".to_string(), resolved("1", Method::Prebuilt)),
            ("ccstatusline".to_string(), resolved("1", Method::Npm)),
        ]
        .into();
        let plan = build(
            &workspace,
            &selection,
            &ToolState::default(),
            &lookups,
            &Options::default(),
        );
        let rows: Vec<&ToolRow> = plan.changes().collect();
        let waves = waves(&workspace, &rows);
        let first: Vec<&str> = waves[0].iter().map(|row| row.name.as_str()).collect();
        assert!(first.contains(&"node") && !first.contains(&"ccstatusline"));
        assert_eq!(waves[1][0].name, "ccstatusline");
    }

    #[test]
    fn a_swap_goes_both_ways_and_waits_for_a_tool_it_cannot_look_up() {
        let home = tempfile::tempdir().unwrap();
        let repo = format!(
            "{SAMPLE}\n[tools.rg-window]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"ripgrep\"]\n"
        );
        // Each case: the host's extra tools, the tool installed, and the tool
        // that takes its place.
        for (tools, old, new) in [
            (vec!["rg-window".to_string()], "ripgrep", "rg-window"),
            (vec![], "rg-window", "ripgrep"),
        ] {
            let host = HostConfig {
                presets: vec!["base".into()],
                tools,
                ..HostConfig::default()
            };
            let workspace = workspace_with(home.path(), &repo, host).unwrap();
            let selection = Selection::compute(&workspace).unwrap();
            let mut state = ToolState::default();
            state
                .tools
                .insert(old.into(), record(&workspace, old, "1.0.0"));
            let found: BTreeMap<_, _> = [
                (old.to_string(), resolved("1.0.0", Method::Prebuilt)),
                (new.to_string(), resolved("1.0.0", Method::Prebuilt)),
            ]
            .into();
            let mut missing = found.clone();
            missing.insert(new.to_string(), Err("no asset".into()));

            // Naming either half covers both.
            for only in [None, Some(old), Some(new)] {
                let options = Options {
                    mode: Mode::Changed,
                    only: only.map(|name| [name.to_string()].into()),
                };
                let plan = build(&workspace, &selection, &state, &found, &options);
                assert_eq!(action(&plan, old), Action::Uninstall, "{only:?}");
                assert_eq!(action(&plan, new), Action::Install, "{only:?}");

                let plan = build(&workspace, &selection, &state, &missing, &options);
                assert_eq!(action(&plan, old), Action::Keep, "{only:?}");
                assert_eq!(action(&plan, new), Action::Error, "{only:?}");
            }
            let other = Options {
                mode: Mode::Changed,
                only: Some(["node".to_string()].into()),
            };
            let plan = build(&workspace, &selection, &state, &found, &other);
            assert!(!plan.has_changes());
        }
    }

    #[test]
    fn a_tool_waits_for_the_replacement_of_what_it_requires() {
        let home = tempfile::tempdir().unwrap();
        let repo = format!(
            "{SAMPLE}\n[tools.z-node]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"node\"]\n"
        );
        let host = HostConfig {
            tools: vec!["ccstatusline".into(), "z-node".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        let lookups: BTreeMap<_, _> = [
            ("ccstatusline".to_string(), resolved("1", Method::Npm)),
            ("z-node".to_string(), resolved("1", Method::Script)),
        ]
        .into();
        let plan = build(
            &workspace,
            &selection,
            &ToolState::default(),
            &lookups,
            &Options::default(),
        );
        let rows: Vec<&ToolRow> = plan.changes().collect();
        let names: Vec<Vec<&str>> = waves(&workspace, &rows)
            .iter()
            .map(|wave| wave.iter().map(|row| row.name.as_str()).collect())
            .collect();
        assert_eq!(names, [vec!["z-node"], vec!["ccstatusline"]]);
    }
}
