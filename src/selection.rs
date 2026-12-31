//! Turns a host's presets, extra tools, and exclusions into the effective set
//! of tools, packages, and shells for this platform.

use crate::config::{BuildMode, PresetDef, ToolDef, ToolKind, Workspace};
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// The reason a tool in `settings.build_requires` is selected.
const FOR_SOURCE_BUILDS: &str = "needed for source builds";

/// What this host gets.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Selection {
    pub tools: BTreeSet<String>,
    pub packages: BTreeSet<String>,
    pub shells: BTreeSet<String>,
    /// Why each tool is selected: preset names, `host`, or `required by <tool>`.
    pub reasons: BTreeMap<String, Vec<String>>,
    /// Tools left out because another selected tool replaces them, each with
    /// the tool that does.
    pub replaced: BTreeMap<String, String>,
    /// Selected tools and packages left out because their `when` doesn't
    /// match, or because a release tool has no asset for this platform.
    pub skipped_for_platform: Vec<String>,
    /// Warnings for the user: selected tools left out for a missing asset.
    pub notes: Vec<String>,
}

impl Selection {
    pub fn compute(workspace: &Workspace) -> Result<Selection> {
        let config = &workspace.config;
        let host = &workspace.host;
        let mut selection = Selection::default();

        let presets = expand_presets(&host.presets, &config.presets);
        for preset_name in &presets {
            let Some(preset) = config.presets.get(preset_name) else {
                continue;
            };
            for tool in &preset.tools {
                selection.add_tool(tool, preset_name);
            }
            selection.packages.extend(preset.packages.iter().cloned());
            selection.shells.extend(preset.shells.iter().cloned());
        }
        for tool in &host.tools {
            selection.add_tool(tool, "host");
        }
        selection.packages.extend(host.packages.iter().cloned());
        for tool in &host.exclude_tools {
            selection.tools.remove(tool);
            selection.reasons.remove(tool);
        }
        for package in &host.exclude_packages {
            selection.packages.remove(package);
        }

        // Pull in requirements transitively (an npm tool needs node).
        let initial: Vec<String> = selection.tools.iter().cloned().collect();
        selection.add_requirements(workspace, initial);
        let build = effective_build_mode(workspace);
        let mut skipped = Vec::new();
        let mut notes = Vec::new();
        selection.retain_platform_tools(workspace, build, &mut skipped, &mut notes);

        // Tools every source build needs (a Rust toolchain) join only when
        // something selected actually builds from source.
        let needs_build_tools = selection.tools.iter().any(|name| {
            config
                .tools
                .get(name)
                .is_some_and(|tool| builds_from_source(tool, build))
        });
        if needs_build_tools {
            let mut added = Vec::new();
            for name in &config.settings.build_requires {
                if host.exclude_tools.contains(name) {
                    continue;
                }
                if selection.tools.insert(name.clone()) {
                    added.push(name.clone());
                }
                selection
                    .reasons
                    .entry(name.clone())
                    .or_default()
                    .push(FOR_SOURCE_BUILDS.into());
            }
            selection.add_requirements(workspace, added);
            selection.retain_platform_tools(workspace, build, &mut skipped, &mut notes);
        }

        selection.drop_unmet_requirements(workspace, &mut skipped, &mut notes);
        // Only once it's settled which tools this platform gets, so a tool
        // stays when its replacement turns out not to install here.
        selection.drop_replaced(workspace);
        selection.drop_orphans(workspace, build);
        selection.add_tool_packages(workspace);

        let platform = &workspace.platform;
        selection.packages.retain(|name| {
            let keep = config
                .packages
                .get(name)
                .is_some_and(|package| package.when.matches(platform));
            if !keep {
                skipped.push(format!("package {name}"));
            }
            keep
        });
        selection
            .reasons
            .retain(|name, _| selection.tools.contains(name));
        selection.skipped_for_platform = skipped;
        selection.notes = notes;

        selection
            .shells
            .extend(config.settings.shells.iter().cloned());
        if selection.shells.is_empty() {
            selection.shells.insert("zsh".into());
        }
        Ok(selection)
    }

    /// Adds what the queued tools `require`, transitively.
    fn add_requirements(&mut self, workspace: &Workspace, mut queue: Vec<String>) {
        while let Some(tool_name) = queue.pop() {
            let Some(tool) = workspace.config.tools.get(&tool_name) else {
                continue;
            };
            for required in &tool.requires {
                if self.tools.insert(required.clone()) {
                    queue.push(required.clone());
                }
                self.reasons
                    .entry(required.clone())
                    .or_default()
                    .push(format!("required by {tool_name}"));
            }
        }
    }

    /// Adds the dotfile packages of every selected tool, except those the
    /// host excludes.
    fn add_tool_packages(&mut self, workspace: &Workspace) {
        for name in &self.tools {
            let Some(tool) = workspace.config.tools.get(name) else {
                continue;
            };
            self.packages.extend(
                tool.packages
                    .iter()
                    .filter(|package| !workspace.host.exclude_packages.contains(package))
                    .cloned(),
            );
        }
    }

    /// Drops tools that require a tool no longer selected (one skipped for
    /// this platform, say), repeating until nothing more drops. A selected
    /// tool that replaces the required one will do.
    fn drop_unmet_requirements(
        &mut self,
        workspace: &Workspace,
        skipped: &mut Vec<String>,
        notes: &mut Vec<String>,
    ) {
        let tools = &workspace.config.tools;
        loop {
            let unmet: Vec<(String, String)> = self
                .tools
                .iter()
                .filter_map(|name| {
                    let tool = tools.get(name)?;
                    let missing = tool
                        .requires
                        .iter()
                        .find(|required| !self.provides(workspace, required))?;
                    Some((name.clone(), missing.clone()))
                })
                .collect();
            if unmet.is_empty() {
                break;
            }
            for (name, missing) in unmet {
                self.tools.remove(&name);
                skipped.push(format!("tool {name}"));
                notes.push(format!(
                    "skipping {name}: it requires {missing}, which isn't selected here"
                ));
            }
        }
    }

    /// Whether `name` is selected, or a tool that replaces it is.
    fn provides(&self, workspace: &Workspace, name: &str) -> bool {
        self.tools.contains(name)
            || self
                .tools
                .iter()
                .any(|tool| replaces(&workspace.config.tools, tool).contains(name))
    }

    /// Drops every tool that another selected tool replaces.
    fn drop_replaced(&mut self, workspace: &Workspace) {
        let tools = &workspace.config.tools;
        for by in &self.tools {
            for name in replaces(tools, by) {
                if self.tools.contains(&name) {
                    // In a chain, the tool at its head is the one that stays.
                    let replaced_too = self
                        .tools
                        .iter()
                        .any(|other| replaces(tools, other).contains(by));
                    if !replaced_too {
                        self.replaced.entry(name).or_insert_with(|| by.clone());
                    }
                }
            }
        }
        let replaced = &self.replaced;
        self.tools.retain(|name| !replaced.contains_key(name));
    }

    /// Drops tools selected only for something that is no longer selected:
    /// a tool that required them, or a source build.
    fn drop_orphans(&mut self, workspace: &Workspace, build: BuildMode) {
        loop {
            let source_builds = self.tools.iter().any(|name| {
                workspace
                    .config
                    .tools
                    .get(name)
                    .is_some_and(|tool| builds_from_source(tool, build))
            });
            let orphaned: Vec<String> = self
                .tools
                .iter()
                .filter(|name| {
                    let reasons = self.reasons.get(*name).map(Vec::as_slice).unwrap_or(&[]);
                    !reasons.is_empty()
                        && reasons.iter().all(|reason| {
                            (reason == FOR_SOURCE_BUILDS && !source_builds)
                                || reason
                                    .strip_prefix("required by ")
                                    .is_some_and(|by| !self.tools.contains(by))
                        })
                })
                .cloned()
                .collect();
            if orphaned.is_empty() {
                break;
            }
            for name in orphaned {
                self.tools.remove(&name);
            }
        }
    }

    /// Drops tools whose `when` doesn't match this platform, and release
    /// tools with nothing to download here unless they build from source.
    fn retain_platform_tools(
        &mut self,
        workspace: &Workspace,
        build: BuildMode,
        skipped: &mut Vec<String>,
        notes: &mut Vec<String>,
    ) {
        let platform = &workspace.platform;
        self.tools.retain(|name| {
            let Some(tool) = workspace.config.tools.get(name) else {
                return false;
            };
            if !tool.when.matches(platform) {
                skipped.push(format!("tool {name}"));
                return false;
            }
            if tool.kind() == Some(ToolKind::Github)
                && !builds_from_source(tool, build)
                && tool.asset_for(platform).is_none()
            {
                skipped.push(format!("tool {name}"));
                notes.push(format!(
                    "skipping {name}: no release asset for {}-{} (tried {})",
                    platform.os,
                    platform.arch,
                    platform.asset_keys().join(", ")
                ));
                return false;
            }
            true
        });
    }

    fn add_tool(&mut self, tool: &str, reason: &str) {
        self.tools.insert(tool.to_string());
        self.reasons
            .entry(tool.to_string())
            .or_default()
            .push(reason.to_string());
    }
}

/// The host's presets plus everything they extend, each once, parents first.
pub fn expand_presets(roots: &[String], presets: &BTreeMap<String, PresetDef>) -> Vec<String> {
    fn visit(
        name: &str,
        presets: &BTreeMap<String, PresetDef>,
        seen: &mut BTreeSet<String>,
        out: &mut Vec<String>,
    ) {
        if !seen.insert(name.to_string()) {
            return;
        }
        if let Some(preset) = presets.get(name) {
            for parent in &preset.extends {
                visit(parent, presets, seen, out);
            }
        }
        out.push(name.to_string());
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for root in roots {
        visit(root, presets, &mut seen, &mut out);
    }
    out
}

/// Finds a cycle in preset `extends`, returning its path when there is one.
pub fn find_preset_cycle(presets: &BTreeMap<String, PresetDef>) -> Option<Vec<String>> {
    find_cycle(presets, |preset| &preset.extends)
}

/// Finds a cycle in tool `replaces`, returning its path when there is one.
pub fn find_replaces_cycle(tools: &BTreeMap<String, ToolDef>) -> Option<Vec<String>> {
    find_cycle(tools, |tool| &tool.replaces)
}

fn find_cycle<T>(
    entries: &BTreeMap<String, T>,
    next: impl Fn(&T) -> &[String],
) -> Option<Vec<String>> {
    fn walk<T>(
        name: &str,
        entries: &BTreeMap<String, T>,
        next: &impl Fn(&T) -> &[String],
        stack: &mut Vec<String>,
        done: &mut BTreeSet<String>,
    ) -> Option<Vec<String>> {
        if let Some(position) = stack.iter().position(|entry| entry == name) {
            let mut cycle = stack[position..].to_vec();
            cycle.push(name.to_string());
            return Some(cycle);
        }
        if done.contains(name) {
            return None;
        }
        stack.push(name.to_string());
        if let Some(entry) = entries.get(name) {
            for following in next(entry) {
                if let Some(cycle) = walk(following, entries, next, stack, done) {
                    return Some(cycle);
                }
            }
        }
        stack.pop();
        done.insert(name.to_string());
        None
    }
    let mut done = BTreeSet::new();
    entries
        .keys()
        .find_map(|name| walk(name, entries, &next, &mut Vec::new(), &mut done))
}

/// Every tool `name` stands in for: those in its `replaces`, and those that
/// they replace in turn.
pub fn replaces(tools: &BTreeMap<String, ToolDef>, name: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut queue = vec![name];
    while let Some(next) = queue.pop() {
        for replaced in tools.get(next).map_or(&[][..], |tool| &tool.replaces) {
            if found.insert(replaced.clone()) {
                queue.push(replaced);
            }
        }
    }
    found
}

/// Whether `tool` builds from source under `build`: a cargo tool always, a
/// release tool with a `crate` under the source build mode.
pub fn builds_from_source(tool: &ToolDef, build: BuildMode) -> bool {
    tool.kind() == Some(ToolKind::Cargo)
        || (build == BuildMode::Source && tool.crate_name.is_some())
}

/// Build mode: the host's choice, else `source` if any selected preset asks
/// for it, else the repo default, else prebuilt.
pub fn effective_build_mode(workspace: &Workspace) -> BuildMode {
    if let Some(build) = workspace.host.build {
        return build;
    }
    let presets = expand_presets(&workspace.host.presets, &workspace.config.presets);
    let preset_wants_source = presets.iter().any(|name| {
        workspace
            .config
            .presets
            .get(name)
            .is_some_and(|preset| preset.build == Some(BuildMode::Source))
    });
    if preset_wants_source {
        return BuildMode::Source;
    }
    workspace.config.settings.build.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostConfig;
    use crate::config::tests::{SAMPLE, workspace_with};

    #[test]
    fn unions_presets_extras_and_requirements() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        let tools: Vec<&str> = selection.tools.iter().map(String::as_str).collect();
        assert_eq!(tools, ["ccstatusline", "node", "ripgrep"]);
        assert_eq!(selection.reasons["node"], ["required by ccstatusline"]);
        assert_eq!(selection.reasons["ripgrep"], ["base"]);
        assert!(selection.packages.contains("zsh"));
        assert!(selection.shells.contains("zsh"));
    }

    #[test]
    fn host_excludes_and_platform_conditions_remove_entries() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            presets: vec!["base".into()],
            exclude_tools: vec!["ripgrep".into()],
            packages: vec!["wsl-only".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(selection.tools.is_empty());
        assert!(!selection.packages.contains("wsl-only"));
        assert_eq!(selection.skipped_for_platform, ["package wsl-only"]);
    }

    #[test]
    fn release_tools_without_an_asset_are_skipped_with_a_note() {
        let home = tempfile::tempdir().unwrap();
        let repo = SAMPLE.replace("assets.linux-x86_64", "assets.linux-aarch64");
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &repo, host.clone()).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(selection.tools.is_empty());
        assert_eq!(selection.skipped_for_platform, ["tool ripgrep"]);
        assert_eq!(selection.notes.len(), 1);
        assert!(
            selection.notes[0].contains("skipping ripgrep: no release asset for linux-x86_64"),
            "{:?}",
            selection.notes
        );

        // Building from source needs no asset, so the tool stays.
        let host = HostConfig {
            build: Some(BuildMode::Source),
            ..host
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(selection.tools.contains("ripgrep"));
        assert!(selection.notes.is_empty());
    }

    #[test]
    fn tools_requiring_a_skipped_tool_drop_out_too() {
        let home = tempfile::tempdir().unwrap();
        let repo = SAMPLE.replace("assets.linux = ", "assets.linux-aarch64 = ");
        let host = HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(!selection.tools.contains("node"));
        assert!(!selection.tools.contains("ccstatusline"));
        assert!(selection.tools.contains("ripgrep"));
        assert!(
            selection
                .notes
                .iter()
                .any(|note| note.contains("skipping ccstatusline: it requires node")),
            "{:?}",
            selection.notes
        );
    }

    #[test]
    fn excluded_build_requires_stay_out() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            presets: vec!["base".into()],
            build: Some(BuildMode::Source),
            exclude_tools: vec!["rustup".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &with_build_requires(), host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(!selection.tools.contains("rustup"));
        assert!(selection.tools.contains("ripgrep"));
    }

    /// SAMPLE with a `rustup` script tool listed in `settings.build_requires`.
    fn with_build_requires() -> String {
        SAMPLE.replacen(
            "presets = [\"base\"]\n",
            "presets = [\"base\"]\nbuild_requires = [\"rustup\"]\n",
            1,
        ) + "\n[tools.rustup]\nkind = \"script\"\ninstall = \"true\"\n"
    }

    #[test]
    fn build_requires_join_only_when_something_builds_from_source() {
        let home = tempfile::tempdir().unwrap();
        let repo = with_build_requires();
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &repo, host.clone()).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(!selection.tools.contains("rustup"));

        let host = HostConfig {
            build: Some(BuildMode::Source),
            ..host
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(selection.tools.contains("rustup"));
        assert_eq!(selection.reasons["rustup"], ["needed for source builds"]);
    }

    #[test]
    fn one_off_selection_without_presets() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            tools: vec!["ripgrep".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert_eq!(selection.tools.iter().collect::<Vec<_>>(), ["ripgrep"]);
        assert!(selection.packages.is_empty());
    }

    /// SAMPLE with a `rg-config` package linked to the ripgrep tool.
    fn with_tool_package() -> String {
        SAMPLE
            .replace("[packages]\n", "[packages]\nrg-config = {}\n")
            .replace("pin = \"14\"", "pin = \"14\"\npackages = [\"rg-config\"]")
    }

    #[test]
    fn selected_tools_bring_their_packages() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            tools: vec!["ripgrep".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &with_tool_package(), host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert_eq!(selection.packages.iter().collect::<Vec<_>>(), ["rg-config"]);
    }

    #[test]
    fn unselected_tools_bring_no_packages() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            presets: vec!["base".into()],
            exclude_tools: vec!["ripgrep".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &with_tool_package(), host.clone()).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(!selection.packages.contains("rg-config"));

        // Nor does a tool that drops out for want of a release asset.
        let repo = with_tool_package().replace("assets.linux-x86_64", "assets.linux-aarch64");
        let host = HostConfig {
            exclude_tools: Vec::new(),
            ..host
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(!selection.packages.contains("rg-config"));
    }

    #[test]
    fn excluded_packages_stay_out_of_tool_packages() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            presets: vec!["base".into()],
            exclude_packages: vec!["rg-config".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &with_tool_package(), host).unwrap();
        let selection = Selection::compute(&workspace).unwrap();
        assert!(selection.tools.contains("ripgrep"));
        assert!(!selection.packages.contains("rg-config"));
    }

    #[test]
    fn preset_build_mode_applies_unless_the_host_overrides() {
        let home = tempfile::tempdir().unwrap();
        let repo = format!("{SAMPLE}\n[presets.cargo]\nbuild = \"source\"\n");
        let host = HostConfig {
            presets: vec!["cargo".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &repo, host.clone()).unwrap();
        assert_eq!(effective_build_mode(&workspace), BuildMode::Source);
        let host = HostConfig {
            build: Some(BuildMode::Prebuilt),
            ..host
        };
        let workspace = workspace_with(home.path(), &repo, host).unwrap();
        assert_eq!(effective_build_mode(&workspace), BuildMode::Prebuilt);
    }

    /// SAMPLE with `rg-window`, which replaces ripgrep, in a preset of its own.
    fn with_replacement(extra: &str) -> String {
        format!(
            "{SAMPLE}\n[tools.rg-window]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"ripgrep\"]\n{extra}\n[presets.window]\nextends = [\"base\"]\ntools = [\"rg-window\"]\n"
        )
    }

    fn select(repo: &str, host: HostConfig) -> Selection {
        let home = tempfile::tempdir().unwrap();
        let workspace = workspace_with(home.path(), repo, host).unwrap();
        Selection::compute(&workspace).unwrap()
    }

    fn preset(name: &str) -> HostConfig {
        HostConfig {
            presets: vec![name.into()],
            ..HostConfig::default()
        }
    }

    #[test]
    fn a_replacement_takes_the_tools_place_only_where_it_is_selected() {
        let repo = with_replacement("");
        let selection = select(&repo, preset("window"));
        assert!(selection.tools.contains("rg-window"));
        assert!(!selection.tools.contains("ripgrep"));
        assert_eq!(selection.replaced["ripgrep"], "rg-window");
        assert!(!selection.reasons.contains_key("ripgrep"));

        let selection = select(&repo, preset("base"));
        assert!(selection.tools.contains("ripgrep"));
        assert!(selection.replaced.is_empty());

        let host = HostConfig {
            exclude_tools: vec!["rg-window".into()],
            ..preset("window")
        };
        assert!(select(&repo, host).tools.contains("ripgrep"));
    }

    #[test]
    fn a_replacement_that_drops_out_here_leaves_the_tool_in_place() {
        // Not for this platform, or in need of a tool that isn't.
        let needy = "requires = [\"mac\"]\n[tools.mac]\nkind = \"script\"\ninstall = \"true\"\nwhen = { os = \"macos\" }";
        for extra in ["when = { os = \"macos\" }", needy] {
            let selection = select(&with_replacement(extra), preset("window"));
            assert!(selection.tools.contains("ripgrep"), "{extra}");
            assert!(!selection.tools.contains("rg-window"), "{extra}");
            assert!(selection.replaced.is_empty(), "{extra}");
        }
    }

    #[test]
    fn a_replacement_meets_requirements_on_the_tool_it_replaces() {
        let needs =
            "[tools.needs-rg]\nkind = \"script\"\ninstall = \"true\"\nrequires = [\"ripgrep\"]";
        let host = HostConfig {
            tools: vec!["needs-rg".into()],
            ..preset("window")
        };
        let repo = with_replacement(needs);
        // The second repo has no ripgrep for this platform at all.
        let no_asset = repo.replace("assets.linux-x86_64", "assets.linux-aarch64");
        for repo in [repo, no_asset] {
            let selection = select(&repo, host.clone());
            let tools: Vec<&str> = selection.tools.iter().map(String::as_str).collect();
            assert_eq!(tools, ["needs-rg", "rg-window"]);
        }
    }

    #[test]
    fn what_only_a_replaced_tool_needed_goes_with_it() {
        // ripgrep is the one source build, and the one tool that needs `lib`.
        let repo = with_replacement("[tools.lib]\nkind = \"script\"\ninstall = \"true\"")
            .replacen(
                "presets = [\"base\"]\n",
                "presets = [\"base\"]\nbuild_requires = [\"rustup\"]\n",
                1,
            )
            .replace("[tools.ripgrep]", "[tools.ripgrep]\nrequires = [\"lib\"]")
            + "\n[tools.rustup]\nkind = \"script\"\ninstall = \"true\"\n";
        let source = |name: &str| HostConfig {
            build: Some(BuildMode::Source),
            ..preset(name)
        };
        let selection = select(&repo, source("base"));
        assert!(selection.tools.contains("rustup") && selection.tools.contains("lib"));
        let selection = select(&repo, source("window"));
        let tools: Vec<&str> = selection.tools.iter().map(String::as_str).collect();
        assert_eq!(tools, ["rg-window"]);
    }

    #[test]
    fn the_head_of_a_chain_of_replacements_stays() {
        let newest =
            "[tools.a-newest]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"rg-window\"]";
        let host = HostConfig {
            tools: vec!["a-newest".into()],
            ..preset("window")
        };
        let selection = select(&with_replacement(newest), host);
        let tools: Vec<&str> = selection.tools.iter().map(String::as_str).collect();
        assert_eq!(tools, ["a-newest"]);
        assert_eq!(selection.replaced["ripgrep"], "a-newest");
        assert_eq!(selection.replaced["rg-window"], "a-newest");
    }
}
