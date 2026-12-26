//! Deploying dotfiles packages into `$HOME` as symlinks, one file at a time.
//!
//! Each selected package is a directory in a source repo whose layout mirrors
//! `$HOME`, or the directory under it that the package's `target` names. Secondary sources layer over the main repo: when two roots have
//! the same file in the same package, the later root wins. A `.tmpl` file is
//! rendered into dfutil's rendered directory and the link points there.

pub mod author;
pub mod capture;
pub mod template;

use crate::config::{SourceRoot, Workspace};
use crate::selection::Selection;
use crate::state::{DeployState, LinkRecord, RenderRecord};
use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use template::Vars;

/// File name suffix marking a template.
pub const TEMPLATE_SUFFIX: &str = ".tmpl";
/// Per-package file listing globs not to deploy.
pub const LINKIGNORE: &str = ".linkignore";

/// One file a deploy wants in `$HOME`.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Where the link goes.
    pub target: PathBuf,
    /// The repo file (a template for rendered entries).
    pub source: PathBuf,
    pub package: String,
    pub root: String,
    /// Path inside the package, without `.tmpl`.
    pub relative: PathBuf,
    pub template: bool,
}

/// What happened (or would happen) to one target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change {
    Unchanged,
    Linked,
    /// A rendered file was rewritten (a var or palette change); its link
    /// was already in place.
    Rerendered,
    /// A foreign file was moved aside to `<target>.bak.<timestamp>`.
    BackedUp,
    /// A link dfutil made earlier, or a rendered copy no template uses, was
    /// removed.
    Pruned,
    Skipped,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub target: PathBuf,
    pub change: Change,
    pub detail: String,
}

/// Options for a deploy run.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Report what would change without touching anything.
    pub dry_run: bool,
    /// Overwrite rendered files that were edited in place (losing the edits).
    pub force: bool,
}

/// Collects the files the selected packages deploy.
pub fn collect(
    workspace: &Workspace,
    packages: &BTreeSet<String>,
) -> Result<BTreeMap<PathBuf, Entry>> {
    let mut entries = BTreeMap::new();
    for package in packages {
        let roots: Vec<&SourceRoot> = workspace
            .roots
            .iter()
            .filter(|root| root.present && root.path.join(package).is_dir())
            .collect();
        let ignore = linkignore(&roots, package)?;
        // A package with a `target` deploys under that directory of `$HOME`.
        let base = match workspace
            .config
            .packages
            .get(package)
            .and_then(|definition| definition.target.as_deref())
        {
            Some(target) => workspace.paths.home.join(target),
            None => workspace.paths.home.clone(),
        };
        for root in roots {
            let package_dir = root.path.join(package);
            for file in walk(&package_dir) {
                let relative = file
                    .strip_prefix(&package_dir)
                    .unwrap_or(&file)
                    .to_path_buf();
                if relative == Path::new(LINKIGNORE) || ignore.is_match(&relative) {
                    continue;
                }
                let name = relative.to_string_lossy();
                let (relative, template) = match name.strip_suffix(TEMPLATE_SUFFIX) {
                    Some(stripped) => (PathBuf::from(stripped), true),
                    None => (relative.clone(), false),
                };
                let target = base.join(&relative);
                entries.insert(
                    target.clone(),
                    Entry {
                        target,
                        source: file,
                        package: package.clone(),
                        root: root.name.clone(),
                        relative,
                        template,
                    },
                );
            }
        }
    }
    Ok(entries)
}

fn linkignore(roots: &[&SourceRoot], package: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for root in roots {
        let file = root.path.join(package).join(LINKIGNORE);
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for line in text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            builder.add(
                Glob::new(line)
                    .with_context(|| format!("{}: bad pattern `{line}`", file.display()))?,
            );
        }
    }
    Ok(builder.build()?)
}

/// Regular files and symlinks under `directory`, skipping `.git`.
fn walk(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if entry.file_name() != ".git" {
                        stack.push(path);
                    }
                }
                Ok(_) => files.push(path),
                Err(_) => {}
            }
        }
    }
    files.sort();
    files
}

/// Where a template's rendered output lives.
pub fn rendered_path(workspace: &Workspace, entry: &Entry) -> PathBuf {
    workspace
        .paths
        .rendered_dir
        .join(&entry.root)
        .join(&entry.package)
        .join(&entry.relative)
}

/// Deploys the selection's packages: renders templates, links files,
/// backs up foreign files, and prunes links from packages no longer deployed
/// and rendered copies no template uses.
pub fn deploy(
    workspace: &Workspace,
    selection: &Selection,
    state: &mut DeployState,
    options: &Options,
) -> Result<Vec<Item>> {
    let vars = template::workspace_vars(workspace)?;
    let entries = collect(workspace, &selection.packages)?;
    let mut items = Vec::new();
    let roots = workspace.present_root_paths();
    let timestamp = crate::util::timestamp();
    // Read before the run changes anything: it renders over copies and
    // replaces records as it goes, and a copy rewritten for one file is not
    // an edit when another file's record still names it.
    let mut copies: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    for rendered in state
        .links
        .values()
        .filter_map(|record| record.rendered.as_ref())
    {
        let edited = std::fs::read(&rendered.output)
            .ok()
            .map(|bytes| crate::util::sha256_hex(&bytes))
            .filter(|hash| *hash != rendered.sha256);
        let known = copies.entry(rendered.output.clone()).or_default();
        *known = known.take().or(edited);
    }
    let run = Run {
        vars: &vars,
        roots: &roots,
        timestamp: &timestamp,
        copies: &copies,
    };

    // The rendered copies still in use: every template's, and the one behind
    // a target this run leaves as it is.
    let mut kept = BTreeSet::new();
    // The copies a file this run skipped or failed on renders to.
    let mut waiting = BTreeSet::new();
    for entry in entries.values() {
        let item =
            deploy_one(workspace, entry, &run, state, options).unwrap_or_else(|error| Item {
                target: entry.target.clone(),
                change: Change::Error,
                detail: format!("{error:#}"),
            });
        let held = matches!(item.change, Change::Skipped | Change::Error);
        if entry.template {
            let output = rendered_path(workspace, entry);
            if held {
                waiting.insert(output.clone());
            }
            kept.insert(output);
        }
        if held && let Some(record) = state.links.get(&entry.target) {
            kept.extend(
                record
                    .rendered
                    .iter()
                    .map(|rendered| rendered.output.clone()),
            );
        }
        items.push(item);
    }

    let stale: Vec<PathBuf> = state
        .links
        .keys()
        .filter(|target| !entries.contains_key(*target))
        .cloned()
        .collect();
    for target in stale {
        let record = state.links[&target].clone();
        // The file that renders to this link's copy was skipped or failed
        // before the copy's text was settled, and the text isn't what the
        // record says: an edit made in place. The record is what says so, and
        // it and the link stay until that file deploys.
        if record.rendered.as_ref().is_some_and(|rendered| {
            waiting.contains(&rendered.output)
                && std::fs::read(&rendered.output)
                    .is_ok_and(|bytes| crate::util::sha256_hex(&bytes) != rendered.sha256)
        }) {
            continue;
        }
        // A file that deploys somewhere else now may render to the same copy.
        let in_use = record
            .rendered
            .as_ref()
            .is_some_and(|rendered| kept.contains(&rendered.output));
        // Reported with its link, below.
        kept.extend(
            record
                .rendered
                .iter()
                .map(|rendered| rendered.output.clone()),
        );
        let still_ours =
            std::fs::read_link(&target).is_ok_and(|points_at| points_at == record.source);
        if !options.dry_run {
            // A link that can't be removed keeps its record and its copy, and
            // the run goes on: stopping here would drop the record of every
            // file this run deployed.
            if still_ours && let Err(error) = std::fs::remove_file(&target) {
                items.push(Item {
                    target,
                    change: Change::Error,
                    detail: format!("no longer deployed, and removing the link failed: {error}"),
                });
                continue;
            }
            if let Some(rendered) = record.rendered.as_ref().filter(|_| !in_use) {
                std::fs::remove_file(&rendered.output).ok();
            }
            state.links.remove(&target);
        }
        items.push(Item {
            target,
            change: Change::Pruned,
            detail: if still_ours {
                "no longer deployed".into()
            } else {
                "no longer deployed; the file there now isn't dfutil's, left alone".into()
            },
        });
    }
    // A link standing where the rendered directory should be, or a link into
    // a repo on the way to it (every link a deploy makes leads into a repo
    // first), would send the sweep into whatever the link points at.
    let rendered_dir = &workspace.paths.rendered_dir;
    let in_place = std::fs::symlink_metadata(rendered_dir).is_ok_and(|metadata| metadata.is_dir())
        && !passes_a_link_into(rendered_dir, &roots, 8);
    let unused = if in_place {
        unused_rendered(rendered_dir, &kept, options.dry_run)
    } else {
        Vec::new()
    };
    for output in unused {
        items.push(Item {
            target: output,
            change: Change::Pruned,
            detail: "a rendered copy no template uses".into(),
        });
    }
    Ok(items)
}

/// The templates that name the variable `name`, over every repo that is
/// checked out, whether or not this host deploys them.
pub fn templates_naming(workspace: &Workspace, name: &str) -> Vec<PathBuf> {
    let mut templates = Vec::new();
    for root in workspace.roots.iter().filter(|root| root.present) {
        for file in walk(&root.path) {
            let is_template = file.to_string_lossy().ends_with(TEMPLATE_SUFFIX);
            if is_template
                && std::fs::read_to_string(&file).is_ok_and(|text| {
                    text.lines()
                        .flat_map(template::line_vars)
                        .any(|used| used == name)
                })
            {
                templates.push(file);
            }
        }
    }
    templates
}

/// Whether the template `text` names a secret variable, so that what it
/// renders to holds the secret's value.
pub fn takes_a_secret(workspace: &Workspace, text: &str) -> bool {
    text.lines().flat_map(template::line_vars).any(|name| {
        let definition = workspace.config.vars.get(&name);
        definition.is_some_and(|definition| definition.is_secret())
    })
}

/// Whether reaching `path` passes a link into one of `repos`, at one of its
/// parent directories or on the way to what a link there points at, `hops`
/// links deep. `repos` holds each checkout's resolved path.
fn passes_a_link_into(path: &Path, repos: &[PathBuf], hops: usize) -> bool {
    path.ancestors().any(|step| {
        let Ok(points_at) = std::fs::read_link(step) else {
            return false;
        };
        let beside = step.parent().unwrap_or(step);
        // Taken apart and put together again, which drops a `/` at the end
        // of the link's text: with one, the path names what the last link
        // leads to and that link is never read.
        let onward: PathBuf = beside
            .canonicalize()
            .unwrap_or_else(|_| beside.to_path_buf())
            .join(&points_at)
            .components()
            .collect();
        // The directory the link's text leads to is resolved and the last
        // name left as written: a repo's own link there leads out of the
        // repo, and a checkout below a linked directory is spelled another
        // way than `repos`.
        let inside = onward
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .zip(onward.file_name())
            .is_some_and(|(parent, name)| {
                let resolved = parent.join(name);
                repos.iter().any(|repo| resolved.starts_with(repo))
            });
        inside
            || crate::util::link_points_into(step, &points_at, repos).is_some()
            || (hops > 0 && passes_a_link_into(&onward, repos, hops - 1))
    })
}

/// Finds the files under `directory`, a real directory inside the rendered
/// directory or that directory itself, that aren't in `kept`: copies of
/// templates that moved or are gone. Unless `dry_run`, removes them and the
/// directories that leaves empty. A link is removed, never followed.
fn unused_rendered(directory: &Path, kept: &BTreeSet<PathBuf>, dry_run: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    let mut unused = Vec::new();
    for path in paths {
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
            unused.extend(unused_rendered(&path, kept, dry_run));
            if !dry_run {
                // Fails, as wanted, while the directory holds anything.
                std::fs::remove_dir(&path).ok();
            }
        } else if !kept.contains(&path) && (dry_run || std::fs::remove_file(&path).is_ok()) {
            unused.push(path);
        }
    }
    unused
}

/// What one deploy holds fixed for every file it handles.
struct Run<'a> {
    vars: &'a Vars,
    /// Canonical paths of the content repos on disk.
    roots: &'a [PathBuf],
    timestamp: &'a str,
    /// Each rendered copy a record named when the deploy began, with the
    /// copy's hash if it was edited in place since it was recorded.
    copies: &'a BTreeMap<PathBuf, Option<String>>,
}

fn deploy_one(
    workspace: &Workspace,
    entry: &Entry,
    run: &Run,
    state: &mut DeployState,
    options: &Options,
) -> Result<Item> {
    let &Run {
        vars,
        roots,
        timestamp,
        copies,
    } = run;
    let item = |change, detail: &str| Item {
        target: entry.target.clone(),
        change,
        detail: detail.to_string(),
    };
    // The rendered directory holds only what deploy writes there, and a link
    // in its place or above it would move it somewhere else.
    let rendered_dir = &workspace.paths.rendered_dir;
    if entry.target.starts_with(rendered_dir) || rendered_dir.starts_with(&entry.target) {
        anyhow::bail!(
            "{} is where dfutil keeps rendered files; a package can't deploy there",
            rendered_dir.display()
        );
    }
    // A parent directory that's a symlink into a repo (a folded stow link)
    // would make the target the repo file itself.
    if let Some(parent) = entry.target.parent()
        && let Ok(resolved) = parent.canonicalize()
        && roots.iter().any(|root| resolved.starts_with(root))
    {
        return Ok(item(
            Change::Skipped,
            "a parent directory is a symlink into a repo; remove that link and deploy again",
        ));
    }

    let hash_of = |path: &Path| {
        std::fs::read(path)
            .ok()
            .map(|bytes| crate::util::sha256_hex(&bytes))
    };
    // The link the last deploy made at this target, and the copy it rendered
    // for it, if it rendered one.
    let linked = state.links.get(&entry.target);
    let at_target = linked.and_then(|record| record.rendered.as_ref());
    let mut rerendered = false;
    let (link_to, rendered) = if entry.template {
        let output = rendered_path(workspace, entry);
        let text = std::fs::read_to_string(&entry.source)
            .with_context(|| format!("reading {}", entry.source.display()))?;
        let label = entry
            .source
            .strip_prefix(&workspace.paths.home)
            .unwrap_or(&entry.source)
            .display()
            .to_string();
        let rendered_text = template::render(&text, vars, &label)?;
        let sha256 = crate::util::sha256_hex(rendered_text.as_bytes());
        // Whether a secret's value is in the rendered text.
        let secret = takes_a_secret(workspace, &text);
        let on_disk = hash_of(&output);
        // An edit that happens to be the new text is no loss.
        let lost = |hash: &String| *hash != sha256;
        let own_edited = match copies.get(&output) {
            Some(edited) => edited.as_ref().is_some_and(lost),
            // No record names the copy at this path. When the record for
            // this target is of the same file from another source, a deploy
            // that stopped before it saved its state may have left the copy,
            // and text that's neither that record's render nor the new one
            // counts as an edit. A record of any other file says nothing
            // about this copy.
            None => linked.zip(at_target).zip(on_disk.as_ref()).is_some_and(
                |((record, recorded), hash)| {
                    let source = rendered_dir.join(&record.root).join(&record.package);
                    record.package == entry.package
                        && recorded.output.strip_prefix(source) == Ok(&entry.relative)
                        && *hash != recorded.sha256
                        && lost(hash)
                },
            ),
        };
        // The copy the last deploy wrote for this target is elsewhere when
        // the template has moved, and an edit made to it is as much at stake.
        let moved_edited = at_target
            .filter(|rendered| rendered.output != output)
            .and_then(|rendered| copies.get(&rendered.output))
            .and_then(Option::as_ref)
            .is_some_and(lost);
        if !options.force && (own_edited || moved_edited) {
            return Ok(item(
                Change::Skipped,
                "edited in place since the last deploy; run `dfutil capture` to keep the edits, or deploy with --force to discard them",
            ));
        }
        if on_disk.as_deref() != Some(sha256.as_str()) {
            rerendered = true;
            if !options.dry_run {
                // Rendered secrets stay readable by the owner only.
                write_preserving_mode(&output, rendered_text.as_bytes(), &entry.source, secret)?;
            }
        }
        if !options.dry_run {
            // The copy holds this text from here on, whatever becomes of the
            // link, and every record that names the copy says so: a later
            // look doesn't take the text for an edit.
            state
                .links
                .values_mut()
                .filter_map(|record| record.rendered.as_mut())
                .filter(|rendered| rendered.output == output)
                .for_each(|rendered| {
                    rendered.sha256.clone_from(&sha256);
                    rendered.secret = Some(secret);
                });
        }
        (
            output.clone(),
            Some(RenderRecord {
                template: entry.source.clone(),
                output,
                sha256,
                secret: Some(secret),
            }),
        )
    } else {
        // A plain file in a template's place: the copy the link pointed at
        // goes, and an edit made to it would go with it.
        if !options.force
            && let Some(edit) = at_target
                .and_then(|recorded| copies.get(&recorded.output))
                .and_then(Option::as_ref)
            && Some(edit) != hash_of(&entry.source).as_ref()
        {
            return Ok(item(
                Change::Skipped,
                "edited in place since the last deploy, and a plain file deploys here in its template's place; copy the edits into that file, then deploy with --force",
            ));
        }
        (entry.source.clone(), None)
    };

    let record = LinkRecord {
        source: link_to.clone(),
        package: entry.package.clone(),
        root: entry.root.clone(),
        rendered,
    };
    let current = std::fs::read_link(&entry.target).ok();
    let mut change = if rerendered {
        Change::Rerendered
    } else {
        Change::Unchanged
    };
    let mut detail = String::new();
    if current.as_deref() != Some(link_to.as_path()) {
        let exists = std::fs::symlink_metadata(&entry.target).is_ok();
        let recorded = state
            .links
            .get(&entry.target)
            .is_some_and(|previous| Some(&previous.source) == current.as_ref());
        // A link into a content repo is left over from linking these same
        // dotfiles another way (by hand, or another installer), so it's
        // replaced rather than backed up.
        let into_repo = current
            .as_ref()
            .and_then(|target| crate::util::link_points_into(&entry.target, target, roots));
        let ours = recorded || into_repo.is_some();
        change = Change::Linked;
        if let Some(root) = into_repo.filter(|_| !recorded) {
            detail = format!("replaced a link into {}", root.display());
        }
        if exists && !ours {
            let backup = PathBuf::from(format!("{}.bak.{timestamp}", entry.target.display()));
            detail = format!("moved the existing file to {}", backup.display());
            change = Change::BackedUp;
            if !options.dry_run {
                // A link to a rendered copy is backed up as the copy's text,
                // since the copy goes once no template renders to it.
                let to_rendered = current
                    .as_ref()
                    .is_some_and(|points_at| points_at.starts_with(&workspace.paths.rendered_dir));
                if to_rendered && std::fs::copy(&entry.target, &backup).is_ok() {
                    std::fs::remove_file(&entry.target)
                } else {
                    std::fs::rename(&entry.target, &backup)
                }
                .with_context(|| format!("backing up {}", entry.target.display()))?;
            }
        }
        if !options.dry_run {
            if exists && ours {
                std::fs::remove_file(&entry.target)?;
            }
            if let Some(parent) = entry.target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            std::os::unix::fs::symlink(&link_to, &entry.target).with_context(|| {
                format!(
                    "linking {} -> {}",
                    entry.target.display(),
                    link_to.display()
                )
            })?;
        }
    }
    if !options.dry_run {
        state.links.insert(entry.target.clone(), record);
    }
    Ok(Item {
        target: entry.target.clone(),
        change,
        detail,
    })
}

/// Writes a rendered file with the template's permission bits, so an
/// executable script template renders executable.
/// With `private`, group and other permissions are dropped.
fn write_preserving_mode(
    output: &Path,
    contents: &[u8],
    template: &Path,
    private: bool,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(template)
        .map(|metadata| metadata.permissions().mode() & 0o777)
        .unwrap_or(0o644);
    let mode = if private { mode & 0o700 } else { mode };
    crate::util::write_atomic_with_mode(output, contents, Some(mode))
}

/// A rendered file edited in place, with the template it came from.
#[derive(Clone, Debug, Serialize)]
pub struct Edited {
    pub target: PathBuf,
    pub template: PathBuf,
    pub output: PathBuf,
    /// The template text with the edits mapped back, when mapping worked.
    #[serde(skip)]
    pub captured: Option<String>,
    /// Template lines where a variable was restored by value match.
    pub restored_lines: Vec<usize>,
    pub problem: Option<String>,
}

/// Finds rendered files edited in place and maps each edit onto its
/// template: the one that renders to the file for `selection`, else the one
/// that deploys at the file's target, else the one the file was rendered
/// from. With
/// `write`, saves the new templates and records the edited files as the
/// current render.
pub fn capture_all(
    workspace: &Workspace,
    selection: &Selection,
    state: &mut DeployState,
    write: bool,
) -> Result<Vec<Edited>> {
    let vars = template::workspace_vars(workspace)?;
    // While a package can't be read, nothing says which file deploys where,
    // so each edit is reported and left for a later capture.
    let entries = collect(workspace, &selection.packages);
    let mut results = Vec::new();
    for (target, record) in state.links.iter_mut() {
        let Some(rendered) = &mut record.rendered else {
            continue;
        };
        let entry = entries.as_ref().ok().and_then(|entries| {
            entries
                .values()
                .find(|entry| entry.template && rendered_path(workspace, entry) == rendered.output)
                .or_else(|| entries.get(target))
        });
        let template = match entry.filter(|entry| entry.template) {
            Some(entry) => entry.source.clone(),
            None => rendered.template.clone(),
        };
        let Ok(edited) = std::fs::read_to_string(&rendered.output) else {
            continue;
        };
        if crate::util::sha256_hex(edited.as_bytes()) == rendered.sha256 {
            continue;
        }
        let mut result = Edited {
            target: target.clone(),
            template: template.clone(),
            output: rendered.output.clone(),
            captured: None,
            restored_lines: Vec::new(),
            problem: None,
        };
        let outcome = (|| -> Result<capture::Captured> {
            if let Err(error) = &entries {
                anyhow::bail!("{error:#}");
            }
            if let Some(plain) = entry.filter(|entry| !entry.template) {
                anyhow::bail!(
                    "{} deploys here in the template's place, so the edit can't be mapped back; copy the edit into it by hand",
                    plain.source.display()
                );
            }
            let template_text = std::fs::read_to_string(&template)
                .with_context(|| format!("reading {}", template.display()))?;
            let label = template.display().to_string();
            let base = template::render(&template_text, &vars, &label)?;
            if crate::util::sha256_hex(base.as_bytes()) != rendered.sha256 {
                anyhow::bail!(
                    "the template or a variable changed since this file was rendered, so the edit can't be mapped back safely; copy the edit into {} by hand",
                    template.display()
                );
            }
            capture::capture(&template_text, &vars, &edited, &label)
        })();
        match outcome {
            Ok(captured) => {
                if write {
                    crate::util::write_atomic(&template, captured.template.as_bytes())?;
                    rendered.template = template;
                    rendered.sha256 = crate::util::sha256_hex(edited.as_bytes());
                    // The copy holds what it held before the edit, so a
                    // capture only ever adds a secret to what the record
                    // says is in it.
                    if takes_a_secret(workspace, &captured.template) {
                        rendered.secret = Some(true);
                    }
                }
                result.restored_lines = captured.restored_lines;
                result.captured = Some(captured.template);
            }
            Err(error) => result.problem = Some(format!("{error:#}")),
        }
        results.push(result);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostConfig;
    use crate::config::tests::{SAMPLE, workspace_with};

    fn setup() -> (tempfile::TempDir, Workspace, Selection) {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        let write = |relative: &str, text: &str| {
            let path = repo.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("zsh/.zshrc", "plain\n");
        write("zsh/.config/zsh/aliases.zsh", "alias x=y\n");
        write(
            "zsh/.config/zsh/theme.zsh.tmpl",
            "bg={{ palette.base }} ed={{ editor }}\n",
        );
        write("zsh/notes/skip.md", "no\n");
        write("zsh/.linkignore", "# docs\nnotes/*\n");
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        (home, workspace, selection)
    }

    fn changes(items: &[Item]) -> Vec<(String, Change)> {
        items
            .iter()
            .map(|item| {
                (
                    item.target
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .to_string(),
                    item.change,
                )
            })
            .collect()
    }

    #[test]
    fn renders_holding_secrets_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles/zsh");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join(".netrc.tmpl"), "password {{ token }}\n").unwrap();
        std::fs::write(repo.join(".plain.tmpl"), "editor {{ editor }}\n").unwrap();
        for file in [".netrc.tmpl", ".plain.tmpl"] {
            std::fs::set_permissions(repo.join(file), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        let host = HostConfig {
            presets: vec!["base".into()],
            vars: [("token".to_string(), "hunter22".to_string())].into(),
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let mode = |name: &str| {
            std::fs::metadata(home.path().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(".netrc"), 0o600);
        assert_eq!(mode(".plain"), 0o644);
        // The state says which copy a secret went into.
        let secret = |name: &str| {
            let record = &state.links[&home.path().join(name)];
            record.rendered.as_ref().unwrap().secret
        };
        assert_eq!(secret(".netrc"), Some(true));
        assert_eq!(secret(".plain"), Some(false));
        // A record from before that was kept reads as unknown, and the
        // next deploy fills it in.
        let mut older = serde_json::to_value(&state).unwrap();
        for record in older["links"].as_object_mut().unwrap().values_mut() {
            record["rendered"].as_object_mut().unwrap().remove("secret");
        }
        let mut state: DeployState = serde_json::from_value(older).unwrap();
        assert_eq!(
            state.links[&home.path().join(".netrc")]
                .rendered
                .as_ref()
                .unwrap()
                .secret,
            None
        );
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert_eq!(
            state.links[&home.path().join(".netrc")]
                .rendered
                .as_ref()
                .unwrap()
                .secret,
            Some(true)
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join(".netrc")).unwrap(),
            "password hunter22\n"
        );
    }

    #[test]
    fn a_package_target_moves_its_files_under_that_directory() {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles/zsh");
        std::fs::create_dir_all(repo.join("skills/one")).unwrap();
        std::fs::write(repo.join("settings.json"), "{}\n").unwrap();
        std::fs::write(repo.join("skills/one/SKILL.md"), "skill\n").unwrap();
        std::fs::write(repo.join("theme.tmpl"), "ed={{ editor }}\n").unwrap();
        std::fs::write(repo.join("skip.md"), "no\n").unwrap();
        std::fs::write(repo.join(".linkignore"), "skip.md\n").unwrap();
        let config = SAMPLE.replace("zsh = {}", r#"zsh = { target = ".claude" }"#);
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &config, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();

        let home = home.path();
        assert_eq!(
            std::fs::read_link(home.join(".claude/skills/one/SKILL.md")).unwrap(),
            repo.join("skills/one/SKILL.md")
        );
        assert!(home.join(".claude/settings.json").is_symlink());
        assert_eq!(
            std::fs::read_to_string(home.join(".claude/theme")).unwrap(),
            "ed=nvim\n"
        );
        assert!(
            !home.join(".claude/skip.md").exists(),
            ".linkignore globs stay relative to the package"
        );
        assert!(!home.join("settings.json").exists());
    }

    #[test]
    fn a_package_target_must_stay_inside_home() {
        let home = tempfile::tempdir().unwrap();
        for target in ["/etc", "../up", "~/.claude", "a/../b", ""] {
            let config = SAMPLE.replace("zsh = {}", &format!(r#"zsh = {{ target = "{target}" }}"#));
            let error = workspace_with(home.path(), &config, HostConfig::default())
                .err()
                .unwrap_or_else(|| panic!("`{target}` was accepted"));
            assert!(format!("{error:#}").contains("packages.zsh.target"));
        }
    }

    #[test]
    fn links_renders_backs_up_and_prunes() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        std::fs::write(home.join(".zshrc"), "user's own\n").unwrap();
        let mut state = DeployState::default();

        let preview = deploy(
            &workspace,
            &selection,
            &mut state,
            &Options {
                dry_run: true,
                force: false,
            },
        )
        .unwrap();
        assert!(state.links.is_empty() && std::fs::read_link(home.join(".zshrc")).is_err());
        assert_eq!(preview.len(), 3);

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let summary = changes(&items);
        assert!(summary.contains(&(".zshrc".into(), Change::BackedUp)));
        assert!(summary.contains(&("theme.zsh".into(), Change::Linked)));
        assert!(!home.join("notes").exists(), ".linkignore applies");
        assert_eq!(
            std::fs::read_to_string(home.join(".config/zsh/theme.zsh")).unwrap(),
            "bg=#000000 ed=nvim\n"
        );
        let backups = std::fs::read_dir(home)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".zshrc.bak.")
            })
            .count();
        assert_eq!(backups, 1);

        let again = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(
            again.iter().all(|item| item.change == Change::Unchanged),
            "{again:?}"
        );

        // Switching palettes re-renders in place.
        let light = Workspace {
            host: HostConfig {
                palette: Some("light".into()),
                ..workspace.host.clone()
            },
            ..workspace.clone()
        };
        let switched = deploy(&light, &selection, &mut state, &Options::default()).unwrap();
        assert!(changes(&switched).contains(&("theme.zsh".into(), Change::Rerendered)));
        assert_eq!(
            std::fs::read_to_string(home.join(".config/zsh/theme.zsh")).unwrap(),
            "bg=#ffffff ed=nvim\n"
        );

        let none = Selection::default();
        let pruned = deploy(&workspace, &none, &mut state, &Options::default()).unwrap();
        assert!(pruned.iter().all(|item| item.change == Change::Pruned));
        assert!(std::fs::symlink_metadata(home.join(".zshrc")).is_err());
        assert!(state.links.is_empty());
    }

    #[test]
    fn links_into_the_repo_are_replaced_without_a_backup() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        // A rendered file's target linked straight at the repo's template, as
        // another installer might, and a link into the repo for a file that's gone.
        let theme = home.join(".config/zsh/theme.zsh");
        std::fs::create_dir_all(theme.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl"), &theme)
            .unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/zsh/.zshrc-old"), home.join(".zshrc"))
            .unwrap();
        let mut state = DeployState::default();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let summary = changes(&items);
        assert!(
            summary.contains(&(".zshrc".into(), Change::Linked)),
            "{items:?}"
        );
        assert!(
            summary.contains(&("theme.zsh".into(), Change::Linked)),
            "{items:?}"
        );
        let zshrc = items
            .iter()
            .find(|item| item.target.ends_with(".zshrc"))
            .unwrap();
        assert!(
            zshrc.detail.starts_with("replaced a link into "),
            "{zshrc:?}"
        );
        assert_eq!(
            std::fs::read_link(home.join(".zshrc")).unwrap(),
            home.join("dotfiles/zsh/.zshrc")
        );
        assert_eq!(
            std::fs::read_to_string(&theme).unwrap(),
            "bg=#000000 ed=nvim\n"
        );
        let backups = std::fs::read_dir(home)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bak."))
            .count();
        assert_eq!(backups, 0);
    }

    #[test]
    fn edits_to_rendered_files_are_protected_and_captured() {
        let (home, workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        // Editing through the link writes the rendered file.
        std::fs::write(&target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(changes(&items).contains(&("theme.zsh".into(), Change::Skipped)));

        let preview = capture_all(&workspace, &selection, &mut state, false).unwrap();
        assert_eq!(preview.len(), 1);
        let template_path = home.path().join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl");
        assert_eq!(
            std::fs::read_to_string(&template_path).unwrap(),
            "bg={{ palette.base }} ed={{ editor }}\n"
        );

        capture_all(&workspace, &selection, &mut state, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&template_path).unwrap(),
            "bg={{ palette.base }} ed={{ editor }}\nexport EXTRA=1\n"
        );
        let after = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(
            after.iter().all(|item| item.change == Change::Unchanged),
            "{after:?}"
        );
    }

    /// Adds a second source whose `zsh` package provides the theme template,
    /// so the template behind `~/.config/zsh/theme.zsh` moves.
    fn move_the_theme_template(home: &Path, workspace: &mut Workspace, text: &str) {
        let overlay = home.join("private");
        let template = overlay.join("zsh/.config/zsh/theme.zsh.tmpl");
        std::fs::create_dir_all(template.parent().unwrap()).unwrap();
        std::fs::write(template, text).unwrap();
        workspace.roots.push(SourceRoot {
            name: "private".into(),
            path: overlay,
            def: None,
            present: true,
        });
    }

    const THEME: &str = "bg={{ palette.base }} ed={{ editor }}\n";

    fn rendered_copy(state: &DeployState, target: &Path) -> PathBuf {
        state.links[target]
            .rendered
            .as_ref()
            .unwrap()
            .output
            .clone()
    }

    #[test]
    fn a_moved_templates_old_rendered_copy_is_removed() {
        let (home, mut workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let old = rendered_copy(&state, &target);
        move_the_theme_template(home.path(), &mut workspace, THEME);

        let dry = Options {
            dry_run: true,
            ..Options::default()
        };
        let planned = deploy(&workspace, &selection, &mut state, &dry).unwrap();
        let removals = |items: &[Item]| -> Vec<PathBuf> {
            items
                .iter()
                .filter(|item| item.change == Change::Pruned)
                .map(|item| item.target.clone())
                .collect()
        };
        assert_eq!(removals(&planned), std::slice::from_ref(&old));
        assert!(old.exists(), "a dry run removes nothing");

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert_eq!(removals(&items), std::slice::from_ref(&old));
        let new = rendered_copy(&state, &target);
        assert_ne!(new, old);
        assert_eq!(std::fs::read_link(&target).unwrap(), new);
        assert!(new.exists());
        assert!(!old.exists());
        // The directories that held only the old copy go with it.
        let old_root = workspace
            .paths
            .rendered_dir
            .join(state_root(&old, &workspace));
        assert!(!old_root.exists(), "{} is left", old_root.display());

        let after = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(
            after.iter().all(|item| item.change == Change::Unchanged),
            "{after:?}"
        );
    }

    /// The first directory of `output` under the rendered directory.
    fn state_root(output: &Path, workspace: &Workspace) -> PathBuf {
        let inside = output.strip_prefix(&workspace.paths.rendered_dir).unwrap();
        PathBuf::from(inside.components().next().unwrap().as_os_str())
    }

    #[test]
    fn an_edited_rendered_copy_outlives_its_templates_move() {
        let (home, mut workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let old = rendered_copy(&state, &target);
        std::fs::write(&target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();
        move_the_theme_template(home.path(), &mut workspace, THEME);

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let skipped = items.iter().find(|item| item.target == target).unwrap();
        assert_eq!(skipped.change, Change::Skipped);
        assert!(
            skipped.detail.contains("dfutil capture"),
            "{}",
            skipped.detail
        );
        assert!(
            items.iter().all(|item| item.change != Change::Pruned),
            "{items:?}"
        );
        assert_eq!(std::fs::read_link(&target).unwrap(), old);
        assert!(std::fs::read_to_string(&old).unwrap().contains("EXTRA"));

        // Capture puts the edit in the template that deploys here today, and
        // leaves the one the copy was rendered from alone.
        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].problem, None);
        let moved_to = home.path().join("private/zsh/.config/zsh/theme.zsh.tmpl");
        assert_eq!(captured[0].template, moved_to);
        assert_eq!(
            std::fs::read_to_string(&moved_to).unwrap(),
            format!("{THEME}export EXTRA=1\n")
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl"))
                .unwrap(),
            THEME
        );

        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(!old.exists());
        assert_eq!(
            std::fs::read_link(&target).unwrap(),
            rendered_copy(&state, &target)
        );
        assert!(std::fs::read_to_string(&target).unwrap().contains("EXTRA"));
    }

    #[test]
    fn an_edit_that_cant_be_captured_waits_for_a_forced_deploy() {
        let (home, mut workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let old = rendered_copy(&state, &target);
        std::fs::write(&target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();
        // The template that takes over renders something else.
        let other = "ed={{ editor }}\n";
        move_the_theme_template(home.path(), &mut workspace, other);

        for _ in 0..2 {
            let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
            let problem = captured[0].problem.as_deref().unwrap_or_default();
            assert!(
                problem.contains("changed since this file was rendered"),
                "{problem}"
            );
            let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
            let skipped = items.iter().find(|item| item.target == target).unwrap();
            assert_eq!(skipped.change, Change::Skipped, "{skipped:?}");
            assert_eq!(std::fs::read_link(&target).unwrap(), old);
            assert!(std::fs::read_to_string(&old).unwrap().contains("EXTRA"));
        }
        assert_eq!(
            std::fs::read_to_string(home.path().join("private/zsh/.config/zsh/theme.zsh.tmpl"))
                .unwrap(),
            other
        );

        let force = Options {
            force: true,
            ..Options::default()
        };
        deploy(&workspace, &selection, &mut state, &force).unwrap();
        assert!(!old.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "ed=nvim\n");
    }

    #[test]
    fn rendered_copies_no_template_uses_are_removed() {
        let (home, workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let in_use = rendered_copy(&state, &target);
        // A copy an earlier deploy left behind, and a link to a file elsewhere.
        let rendered_dir = &workspace.paths.rendered_dir;
        let left_behind = rendered_dir.join("main/starship/.config/starship.toml");
        std::fs::create_dir_all(left_behind.parent().unwrap()).unwrap();
        std::fs::write(&left_behind, "format = ''\n").unwrap();
        let outside = home.path().join("keep.txt");
        std::fs::write(&outside, "keep\n").unwrap();
        let link = rendered_dir.join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let outside_directory = home.path().join("keep");
        std::fs::create_dir_all(&outside_directory).unwrap();
        std::fs::write(outside_directory.join("inside.txt"), "keep\n").unwrap();
        let directory_link = rendered_dir.join("directory-link");
        std::os::unix::fs::symlink(&outside_directory, &directory_link).unwrap();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let mut removed: Vec<&Path> = items
            .iter()
            .filter(|item| item.change == Change::Pruned)
            .map(|item| item.target.as_path())
            .collect();
        removed.sort();
        let mut expected = [
            directory_link.as_path(),
            link.as_path(),
            left_behind.as_path(),
        ];
        expected.sort();
        assert_eq!(removed, expected);
        assert!(!left_behind.exists() && !left_behind.parent().unwrap().exists());
        assert!(link.symlink_metadata().is_err() && directory_link.symlink_metadata().is_err());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep\n");
        assert!(outside_directory.join("inside.txt").exists());
        assert!(in_use.exists());

        // A template the repo drops is reported once, with its link.
        std::fs::remove_file(home.path().join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl")).unwrap();
        let dry = Options {
            dry_run: true,
            ..Options::default()
        };
        let planned = deploy(&workspace, &selection, &mut state, &dry).unwrap();
        let pruned: Vec<&Item> = planned
            .iter()
            .filter(|item| item.change == Change::Pruned)
            .collect();
        assert_eq!(pruned.len(), 1, "{planned:?}");
        assert_eq!(pruned[0].target, target);
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(!in_use.exists());
        assert!(std::fs::read_dir(rendered_dir).unwrap().next().is_none());
    }

    #[test]
    fn a_package_cant_put_a_link_where_rendered_files_live() {
        let (home, workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let rendered_dir = workspace.paths.rendered_dir.clone();
        let inside_home = rendered_dir.strip_prefix(home.path()).unwrap();
        let documents = home.path().join("documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("thesis.txt"), "keep\n").unwrap();

        // The repo ships a link at the rendered directory, at a parent of it,
        // and at a path inside it.
        let package = home.path().join("dotfiles/zsh");
        let ship = |relative: &Path| {
            let link = package.join(relative);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&documents, &link).unwrap();
            link
        };
        for relative in [
            inside_home.to_path_buf(),
            inside_home.join("main/zsh/extra"),
        ] {
            let link = ship(&relative);
            let target = home.path().join(&relative);
            let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
            let refused = items.iter().find(|item| item.target == target).unwrap();
            assert_eq!(refused.change, Change::Error, "{refused:?}");
            assert!(
                refused.detail.contains("can't deploy there"),
                "{}",
                refused.detail
            );
            assert!(
                target
                    .symlink_metadata()
                    .is_ok_and(|found| !found.is_symlink())
                    || !target.exists()
            );
            assert!(!state.links.contains_key(&target));
            std::fs::remove_file(link).unwrap();
        }
        let parent = inside_home.parent().unwrap();
        std::fs::remove_dir_all(package.join(parent)).ok();
        ship(parent);
        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let refused = items
            .iter()
            .find(|item| item.target == home.path().join(parent))
            .unwrap();
        assert_eq!(refused.change, Change::Error, "{refused:?}");
        assert!(rendered_dir.symlink_metadata().unwrap().is_dir());
        assert!(
            home.path()
                .join(parent)
                .symlink_metadata()
                .unwrap()
                .is_dir()
        );
        assert!(documents.join("thesis.txt").exists());
        assert!(rendered_copy(&state, &home.path().join(".config/zsh/theme.zsh")).exists());
    }

    #[test]
    fn a_redirected_rendered_directory_is_not_swept() {
        let (home, mut workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let home = home.path();
        let rendered_dir = workspace.paths.rendered_dir.clone();
        let above = rendered_dir.parent().unwrap().to_path_buf();
        let documents = home.join("documents");
        let figure = documents.join("rendered/figure.txt");
        std::fs::create_dir_all(figure.parent().unwrap()).unwrap();
        std::fs::write(documents.join("thesis.txt"), "keep\n").unwrap();
        std::fs::write(&figure, "keep\n").unwrap();
        let link = |points_at: &Path, at: &Path| {
            std::os::unix::fs::symlink(points_at, at).unwrap();
        };
        let mut run = || deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();

        // A link stands where the rendered directory was.
        let aside = home.join("rendered-aside");
        std::fs::rename(&rendered_dir, &aside).unwrap();
        link(&documents, &rendered_dir);
        run();
        assert!(documents.join("thesis.txt").exists());
        std::fs::remove_file(&rendered_dir).unwrap();
        std::fs::rename(&aside, &rendered_dir).unwrap();

        // A link that leads through a repo stands where the directory above
        // it was, as a deploy of a repo's own link would leave it.
        let in_repo = home.join("dotfiles/elsewhere");
        link(&documents, &in_repo);
        let above_aside = home.join("above-aside");
        std::fs::rename(&above, &above_aside).unwrap();
        link(&in_repo, &above);
        assert!(rendered_dir.symlink_metadata().unwrap().is_dir());
        run();
        assert!(figure.exists());

        // The user's own link there is fine, until a repo's link stands on
        // the way to what it points at.
        std::fs::remove_file(&above).unwrap();
        let store = home.join("store");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::rename(&above_aside, store.join("dfutil")).unwrap();
        link(&store.join("dfutil"), &above);
        let stray = rendered_dir.join("stray");
        std::fs::write(&stray, "left behind\n").unwrap();
        run();
        assert!(
            !stray.exists(),
            "the user's own link doesn't stop the sweep"
        );
        std::fs::rename(&store, home.join("store-aside")).unwrap();
        std::fs::create_dir_all(home.join("elsewhere/dfutil")).unwrap();
        std::fs::rename(
            documents.join("rendered"),
            home.join("elsewhere/dfutil/rendered"),
        )
        .unwrap();
        let figure = home.join("elsewhere/dfutil/rendered/figure.txt");
        std::fs::remove_file(&in_repo).unwrap();
        link(&home.join("elsewhere"), &in_repo);
        link(&in_repo, &store);
        assert!(rendered_dir.join("figure.txt").exists());
        run();
        assert!(figure.exists());
        drop(run);

        // The same with the repo's link in a checkout configured by a path
        // that is itself a link.
        std::fs::remove_file(&store).unwrap();
        let checkout = home.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        link(&home.join("elsewhere"), &checkout.join("elsewhere"));
        let configured = home.join("checkout-link");
        link(&checkout, &configured);
        workspace.roots.push(SourceRoot {
            name: "private".into(),
            path: configured.clone(),
            def: None,
            present: true,
        });
        std::fs::remove_file(&in_repo).unwrap();
        link(&configured.join("elsewhere"), &store);
        assert!(rendered_dir.join("figure.txt").exists());
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(figure.exists());

        // And in a checkout below a directory that is a link, which spells
        // the checkout's path another way than its resolved one.
        std::fs::remove_file(&store).unwrap();
        let below = home.join("parent/checkout");
        std::fs::create_dir_all(&below).unwrap();
        link(&home.join("elsewhere"), &below.join("elsewhere"));
        link(&home.join("parent"), &home.join("parent-link"));
        let spelled = home.join("parent-link/checkout");
        workspace.roots.push(SourceRoot {
            name: "work".into(),
            path: spelled.clone(),
            def: None,
            present: true,
        });
        link(&spelled.join("elsewhere"), &store);
        assert!(rendered_dir.join("figure.txt").exists());
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(figure.exists());

        // And when the user's own link names a repo's link with a `/` at its
        // end, which reads as what that link leads to.
        link(&home.join("elsewhere/dfutil"), &below.join("dfutil"));
        let hop = home.join("hop");
        link(&spelled.join("dfutil"), &hop);
        std::fs::remove_file(&above).unwrap();
        link(Path::new(&format!("{}/", hop.display())), &above);
        assert!(rendered_dir.join("figure.txt").exists());
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(figure.exists());
    }

    #[test]
    fn an_edited_rendered_copy_outlives_a_plain_file_in_its_templates_place() {
        let (home, workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let old = rendered_copy(&state, &target);
        std::fs::write(&target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();
        let directory = home.path().join("dotfiles/zsh/.config/zsh");
        std::fs::remove_file(directory.join("theme.zsh.tmpl")).unwrap();
        std::fs::write(directory.join("theme.zsh"), "plain\n").unwrap();

        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        let problem = captured[0].problem.as_deref().unwrap_or_default();
        assert!(problem.contains("in the template's place"), "{problem}");
        assert_eq!(
            std::fs::read_to_string(directory.join("theme.zsh")).unwrap(),
            "plain\n"
        );

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let skipped = items.iter().find(|item| item.target == target).unwrap();
        assert_eq!(skipped.change, Change::Skipped, "{skipped:?}");
        assert!(
            skipped.detail.contains("a plain file deploys here"),
            "{}",
            skipped.detail
        );
        assert_eq!(std::fs::read_link(&target).unwrap(), old);
        assert!(std::fs::read_to_string(&old).unwrap().contains("EXTRA"));

        let force = Options {
            force: true,
            ..Options::default()
        };
        deploy(&workspace, &selection, &mut state, &force).unwrap();
        assert_eq!(
            std::fs::read_link(&target).unwrap(),
            directory.join("theme.zsh")
        );
        assert!(!old.exists());
    }

    #[test]
    fn an_edit_to_a_moved_templates_new_copy_is_kept() {
        let (home, mut workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let old = rendered_copy(&state, &target);
        move_the_theme_template(home.path(), &mut workspace, THEME);
        // A deploy linked the new copy and failed before it saved its state;
        // the new copy was edited since.
        let entries = collect(&workspace, &selection.packages).unwrap();
        let new = rendered_path(&workspace, &entries[&target]);
        assert_ne!(new, old);
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&new, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let skipped = items.iter().find(|item| item.target == target).unwrap();
        assert_eq!(skipped.change, Change::Skipped, "{skipped:?}");
        assert!(std::fs::read_to_string(&new).unwrap().contains("EXTRA"));
        assert!(old.exists());
    }

    #[test]
    fn a_backed_up_link_to_a_rendered_copy_keeps_the_copys_text() {
        let (home, mut workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let old = rendered_copy(&state, &target);
        let text = std::fs::read_to_string(&old).unwrap();
        // The state is lost, so the link at the target is nobody's.
        let mut state = DeployState::default();
        move_the_theme_template(home.path(), &mut workspace, THEME);

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let backed_up = items.iter().find(|item| item.target == target).unwrap();
        assert_eq!(backed_up.change, Change::BackedUp, "{backed_up:?}");
        assert!(!old.exists());
        let backup = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.to_string_lossy().contains("theme.zsh.bak."))
            .unwrap();
        assert!(!backup.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);
        assert_eq!(
            std::fs::read_link(&target).unwrap(),
            rendered_copy(&state, &target)
        );
    }

    /// The workspace `setup` makes, with the `zsh` package deploying under
    /// `target`: each file deploys somewhere else and renders where it did.
    fn with_zsh_target(home: &Path, target: &str) -> (Workspace, Selection) {
        let config = SAMPLE.replace("zsh = {}", &format!(r#"zsh = {{ target = "{target}" }}"#));
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home, &config, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        (workspace, selection)
    }

    /// Gives the `zsh` package two templates, deploys them with `workspace`
    /// (the one `setup` makes), and then gives the package the target `x`, so `theme.tmpl` deploys at `~/x/theme`,
    /// where the link to the copy of `x/theme.tmpl` is.
    fn a_template_lands_on_anothers_path(
        home: &Path,
        workspace: &Workspace,
        selection: &Selection,
        state: &mut DeployState,
    ) -> (Workspace, Selection) {
        let package = home.join("dotfiles/zsh");
        std::fs::create_dir_all(package.join("x")).unwrap();
        std::fs::write(package.join("theme.tmpl"), "one {{ editor }}\n").unwrap();
        std::fs::write(package.join("x/theme.tmpl"), "two {{ editor }}\n").unwrap();
        deploy(workspace, selection, state, &Options::default()).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("x/theme")).unwrap(),
            "two nvim\n"
        );
        with_zsh_target(home, "x")
    }

    #[test]
    fn a_template_that_lands_on_anothers_path_isnt_taken_for_an_edit() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        let mut state = DeployState::default();
        let (workspace, selection) =
            a_template_lands_on_anothers_path(home, &workspace, &selection, &mut state);
        // The template changes in the same step, so its copy is out of date
        // and matches neither the new text nor the other template's record.
        std::fs::write(home.join("dotfiles/zsh/theme.tmpl"), "uno {{ editor }}\n").unwrap();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let held: Vec<&Item> = items
            .iter()
            .filter(|item| matches!(item.change, Change::Skipped | Change::Error))
            .collect();
        assert!(held.is_empty(), "{held:?}");
        assert_eq!(
            std::fs::read_to_string(home.join("x/theme")).unwrap(),
            "uno nvim\n"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("x/x/theme")).unwrap(),
            "two nvim\n"
        );
        assert!(home.join("theme").symlink_metadata().is_err());
    }

    #[test]
    fn capture_writes_to_the_template_that_renders_to_the_edited_copy() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        let mut state = DeployState::default();
        let (workspace, selection) =
            a_template_lands_on_anothers_path(home, &workspace, &selection, &mut state);
        // The link at `~/x/theme` still leads to the copy of `x/theme.tmpl`.
        std::fs::write(home.join("x/theme"), "two nvim\nexport EXTRA=1\n").unwrap();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        for target in ["x/theme", "x/x/theme"] {
            let item = items
                .iter()
                .find(|item| item.target == home.join(target))
                .unwrap();
            assert_eq!(item.change, Change::Skipped, "{item:?}");
        }
        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].problem, None);
        let package = home.join("dotfiles/zsh");
        assert_eq!(captured[0].template, package.join("x/theme.tmpl"));
        assert!(
            std::fs::read_to_string(package.join("x/theme.tmpl"))
                .unwrap()
                .contains("EXTRA")
        );
        assert_eq!(
            std::fs::read_to_string(package.join("theme.tmpl")).unwrap(),
            "one {{ editor }}\n"
        );

        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("x/theme")).unwrap(),
            "one nvim\n"
        );
        assert!(
            std::fs::read_to_string(home.join("x/x/theme"))
                .unwrap()
                .contains("EXTRA")
        );
    }

    #[test]
    fn a_template_waiting_on_anothers_edit_deploys_once_the_edit_is_captured() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        let mut state = DeployState::default();
        let (workspace, selection) =
            a_template_lands_on_anothers_path(home, &workspace, &selection, &mut state);
        // The other template's copy is edited, and this one's template
        // changes, so its own copy is out of date and not edited.
        std::fs::write(home.join("x/theme"), "two nvim\nexport EXTRA=1\n").unwrap();
        std::fs::write(home.join("dotfiles/zsh/theme.tmpl"), "uno {{ editor }}\n").unwrap();

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        for target in ["x/theme", "x/x/theme"] {
            let item = items
                .iter()
                .find(|item| item.target == home.join(target))
                .unwrap();
            assert_eq!(item.change, Change::Skipped, "{item:?}");
        }
        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].problem, None);

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let held: Vec<&Item> = items
            .iter()
            .filter(|item| matches!(item.change, Change::Skipped | Change::Error))
            .collect();
        assert!(held.is_empty(), "{held:?}");
        assert_eq!(
            std::fs::read_to_string(home.join("x/theme")).unwrap(),
            "uno nvim\n"
        );
        assert!(
            std::fs::read_to_string(home.join("x/x/theme"))
                .unwrap()
                .contains("EXTRA")
        );
    }

    #[test]
    fn an_edit_already_in_its_template_doesnt_hold_the_old_link() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        let template = home.join("dotfiles/zsh/x.tmpl");
        std::fs::write(&template, "one {{ editor }}\n").unwrap();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        // The copy is edited in place, and the same text put in the template
        // by hand.
        std::fs::write(home.join("x"), "one nvim\nexport EXTRA=1\n").unwrap();
        std::fs::write(&template, "one {{ editor }}\nexport EXTRA=1\n").unwrap();

        // `~/x` has to become a directory, so the first run fails on the
        // file and takes the old link away.
        let (workspace, selection) = with_zsh_target(home, "x");
        let first = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(first.iter().any(|item| item.change == Change::Error));
        let second = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let held: Vec<&Item> = second
            .iter()
            .filter(|item| matches!(item.change, Change::Skipped | Change::Error))
            .collect();
        assert!(held.is_empty(), "{held:?}");
        assert_eq!(
            std::fs::read_to_string(home.join("x/x")).unwrap(),
            "one nvim\nexport EXTRA=1\n"
        );
    }

    #[test]
    fn a_link_that_cant_be_removed_doesnt_stop_the_run() {
        use std::os::unix::fs::PermissionsExt;
        let (home, workspace, selection) = setup();
        let home = home.path();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();

        // The theme template goes, so its link is stale, and the directory
        // that holds the link can't be written to. A new template arrives.
        let package = home.join("dotfiles/zsh");
        std::fs::remove_file(package.join(".config/zsh/theme.zsh.tmpl")).unwrap();
        std::fs::write(package.join("new.tmpl"), "new {{ editor }}\n").unwrap();
        let holds_the_link = home.join(".config/zsh");
        let locked = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(&holds_the_link, locked).unwrap();
        let items = deploy(&workspace, &selection, &mut state, &Options::default());
        std::fs::set_permissions(&holds_the_link, std::fs::Permissions::from_mode(0o755)).unwrap();

        let items = items.unwrap();
        let stale = home.join(".config/zsh/theme.zsh");
        let item = items.iter().find(|item| item.target == stale).unwrap();
        assert_eq!(item.change, Change::Error, "{item:?}");
        // The record stays with the link, and the rest of the run is recorded.
        assert!(state.links.contains_key(&stale));
        assert!(stale.is_symlink());
        assert!(state.links.contains_key(&home.join("new")));
        assert_eq!(
            std::fs::read_to_string(home.join("new")).unwrap(),
            "new nvim\n"
        );

        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let item = items.iter().find(|item| item.target == stale).unwrap();
        assert_eq!(item.change, Change::Pruned, "{item:?}");
        assert!(!stale.exists() && !state.links.contains_key(&stale));
    }

    #[test]
    fn a_copy_rewritten_earlier_in_the_run_isnt_taken_for_an_edit() {
        let (home, untargeted, its_selection) = setup();
        let home = home.path();
        let package = home.join("dotfiles/zsh");
        std::fs::create_dir_all(package.join("x")).unwrap();
        std::fs::write(package.join("theme.tmpl"), "one {{ editor }}\n").unwrap();
        std::fs::write(package.join("x/theme.tmpl"), "two {{ editor }}\n").unwrap();
        let (workspace, selection) = with_zsh_target(home, "x");
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("x/theme")).unwrap(),
            "one nvim\n"
        );

        // The target goes and the first template changes. `~/theme` deploys
        // first and rewrites the copy the record for `~/x/theme` still names.
        std::fs::write(package.join("theme.tmpl"), "uno {{ editor }}\n").unwrap();
        let items = deploy(&untargeted, &its_selection, &mut state, &Options::default()).unwrap();
        let held: Vec<&Item> = items
            .iter()
            .filter(|item| matches!(item.change, Change::Skipped | Change::Error))
            .collect();
        assert!(held.is_empty(), "{held:?}");
        assert_eq!(
            std::fs::read_to_string(home.join("theme")).unwrap(),
            "uno nvim\n"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("x/theme")).unwrap(),
            "two nvim\n"
        );
        assert!(home.join("x/x/theme").symlink_metadata().is_err());
        let captured = capture_all(&untargeted, &its_selection, &mut state, false).unwrap();
        assert!(captured.is_empty(), "{captured:?}");
    }

    #[test]
    fn an_edit_outlives_a_deploy_that_fails_on_its_template() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let old_target = home.join(".config/zsh/theme.zsh");
        let copy = rendered_copy(&state, &old_target);
        std::fs::write(&old_target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();

        // The package gets a target, and its template a variable this host
        // has no value for.
        let template = home.join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl");
        std::fs::write(
            &template,
            "bg={{ palette.base }} ed={{ editor }} {{ missing }}\n",
        )
        .unwrap();
        let (workspace, selection) = with_zsh_target(home, ".claude");
        let new_target = home.join(".claude/.config/zsh/theme.zsh");
        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let failed = items.iter().find(|item| item.target == new_target).unwrap();
        assert_eq!(failed.change, Change::Error, "{failed:?}");

        // With the template put right, the edit is still known as one.
        std::fs::write(&template, THEME).unwrap();
        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let skipped = items.iter().find(|item| item.target == new_target).unwrap();
        assert_eq!(skipped.change, Change::Skipped, "{skipped:?}");
        assert!(std::fs::read_to_string(&copy).unwrap().contains("EXTRA"));
        let captured = capture_all(&workspace, &selection, &mut state, false).unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].problem, None);
    }

    #[test]
    fn a_new_target_below_an_old_link_deploys_on_the_second_run() {
        let (home, workspace, selection) = setup();
        let home = home.path();
        std::fs::write(home.join("dotfiles/zsh/x.tmpl"), "one {{ editor }}\n").unwrap();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(home.join("x").symlink_metadata().unwrap().is_symlink());

        // `~/x` has to become a directory, and the old link stands there
        // until the first run prunes it. The template changed as well, so
        // that run rewrites the copy before it fails.
        std::fs::write(home.join("dotfiles/zsh/x.tmpl"), "uno {{ editor }}\n").unwrap();
        let (workspace, selection) = with_zsh_target(home, "x");
        let first = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(first.iter().any(|item| item.change == Change::Error));
        let second = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let failed: Vec<&Item> = second
            .iter()
            .filter(|item| item.change == Change::Error)
            .collect();
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(
            std::fs::read_to_string(home.join("x/x")).unwrap(),
            "uno nvim\n"
        );
        let captured = capture_all(&workspace, &selection, &mut state, false).unwrap();
        assert!(captured.is_empty(), "{captured:?}");
    }

    #[test]
    fn a_new_package_target_keeps_an_edit_and_the_copy_both_paths_share() {
        let (home, workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let old_target = home.path().join(".config/zsh/theme.zsh");
        let copy = rendered_copy(&state, &old_target);
        std::fs::write(&old_target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();

        // The package gets a target: the template deploys somewhere else and
        // renders to the same copy.
        let (workspace, selection) = with_zsh_target(home.path(), ".claude");
        let new_target = home.path().join(".claude/.config/zsh/theme.zsh");
        let items = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let skipped = items.iter().find(|item| item.target == new_target).unwrap();
        assert_eq!(skipped.change, Change::Skipped, "{skipped:?}");
        assert!(
            std::fs::read_to_string(&old_target)
                .unwrap()
                .contains("EXTRA")
        );
        let again = deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let skipped = again.iter().find(|item| item.target == new_target).unwrap();
        assert_eq!(skipped.change, Change::Skipped, "{skipped:?}");
        assert!(std::fs::read_to_string(&copy).unwrap().contains("EXTRA"));

        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        assert_eq!(captured[0].problem, None);

        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert!(old_target.symlink_metadata().is_err());
        assert_eq!(std::fs::read_link(&new_target).unwrap(), copy);
        assert!(
            std::fs::read_to_string(&new_target)
                .unwrap()
                .contains("EXTRA")
        );
    }

    #[test]
    fn capture_waits_while_a_package_cant_be_read() {
        let (home, workspace, selection) = setup();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        let target = home.path().join(".config/zsh/theme.zsh");
        let recorded = state.links[&target]
            .rendered
            .as_ref()
            .unwrap()
            .sha256
            .clone();
        std::fs::write(&target, "bg=#000000 ed=nvim\nexport EXTRA=1\n").unwrap();
        let linkignore = home.path().join("dotfiles/zsh/.linkignore");
        std::fs::write(&linkignore, "[abc\n").unwrap();
        assert!(collect(&workspace, &selection.packages).is_err());

        // No error, so a sync goes on to pull the fix; the edit is reported.
        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        let problem = captured[0].problem.as_deref().unwrap_or_default();
        assert!(problem.contains("bad pattern"), "{problem}");
        let template = home.path().join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl");
        assert_eq!(std::fs::read_to_string(&template).unwrap(), THEME);
        assert_eq!(
            state.links[&target].rendered.as_ref().unwrap().sha256,
            recorded
        );

        std::fs::write(&linkignore, "notes/*\n").unwrap();
        let captured = capture_all(&workspace, &selection, &mut state, true).unwrap();
        assert_eq!(captured[0].problem, None);
        assert!(
            std::fs::read_to_string(&template)
                .unwrap()
                .contains("EXTRA")
        );
    }

    #[test]
    fn overlay_sources_win_for_the_same_file() {
        let (home, mut workspace, selection) = setup();
        let overlay = home.path().join("private");
        std::fs::create_dir_all(overlay.join("zsh")).unwrap();
        std::fs::write(overlay.join("zsh/.zshrc"), "private\n").unwrap();
        workspace.roots.push(SourceRoot {
            name: "private".into(),
            path: overlay.clone(),
            def: None,
            present: true,
        });
        let entries = collect(&workspace, &selection.packages).unwrap();
        let zshrc = &entries[&home.path().join(".zshrc")];
        assert_eq!(zshrc.root, "private");
        assert_eq!(zshrc.source, overlay.join("zsh/.zshrc"));
    }
}
