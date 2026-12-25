//! Per-panel state: cursors, scroll offsets, grouping, and the data jobs
//! delivered. Everything here is plain data with no terminal attached.

use super::input::Input;
use crate::config::{PresetDef, ToolDef};
use crate::deploy::{Change, Edited, Entry, Item};
use crate::fonts::{FONTS, Font};
use crate::gitops::{Incoming, Outgoing};
use crate::plan::{Action, Plan, ToolRow};
use crate::schedule;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

/// The four stacked panels on the left. The detail pane on the right always
/// describes the focused panel's selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Tools,
    Presets,
    Dotfiles,
    Repos,
}

impl Panel {
    pub const ALL: [Panel; 4] = [Panel::Tools, Panel::Presets, Panel::Dotfiles, Panel::Repos];

    pub fn title(self) -> &'static str {
        match self {
            Panel::Tools => "Tools",
            Panel::Presets => "Presets",
            Panel::Dotfiles => "Dotfiles",
            Panel::Repos => "Repos",
        }
    }

    pub fn index(self) -> usize {
        Panel::ALL
            .iter()
            .position(|panel| *panel == self)
            .expect("every panel is listed")
    }

    pub fn next(self) -> Panel {
        Panel::ALL[(self.index() + 1) % Panel::ALL.len()]
    }

    pub fn prev(self) -> Panel {
        Panel::ALL[(self.index() + Panel::ALL.len() - 1) % Panel::ALL.len()]
    }
}

/// A cursor over a list, with a scroll offset the renderer keeps in step.
#[derive(Clone, Debug, Default)]
pub struct Scroller {
    pub cursor: usize,
    offset: Cell<usize>,
}

impl Scroller {
    pub fn clamp(&mut self, len: usize) {
        self.cursor = self.cursor.min(len.saturating_sub(1));
    }

    pub fn down(&mut self, by: usize, len: usize) {
        self.cursor = (self.cursor + by).min(len.saturating_sub(1));
    }

    pub fn up(&mut self, by: usize) {
        self.cursor = self.cursor.saturating_sub(by);
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self, len: usize) {
        self.cursor = len.saturating_sub(1);
    }

    /// The range of rows to draw in `height` lines, scrolled just enough to
    /// keep the cursor visible.
    pub fn window(&self, height: usize, len: usize) -> std::ops::Range<usize> {
        let height = height.max(1);
        let mut offset = self.offset.get().min(len.saturating_sub(1));
        if self.cursor < offset {
            offset = self.cursor;
        } else if self.cursor >= offset + height {
            offset = self.cursor + 1 - height;
        }
        self.offset.set(offset);
        offset..(offset + height).min(len)
    }
}

/// The guide drawn before line `index` of a tree whose lines sit at
/// `depths`: a branch for the line itself and a rule for every ancestor that
/// still has lines below. Top-level lines get none.
/// Where a click on a scrollbar lands: `offset` cells down a track of
/// `track` cells maps onto positions `0..=last`, the track's ends onto the
/// first and last.
pub fn scroll_position(offset: usize, track: usize, last: usize) -> usize {
    if track <= 1 {
        return 0;
    }
    let offset = offset.min(track - 1);
    // Rounded, so the middle of the track is the middle of the content.
    (offset * last + (track - 1) / 2) / (track - 1)
}

pub fn tree_guide(depths: &[usize], index: usize) -> String {
    let depth = depths[index];
    let more_at = |level: usize| {
        depths[index + 1..]
            .iter()
            .take_while(|below| **below >= level)
            .any(|below| *below == level)
    };
    let mut guide = String::new();
    for level in 1..=depth {
        guide.push_str(match (level == depth, more_at(level)) {
            (true, true) => "├─ ",
            (true, false) => "└─ ",
            (false, true) => "│  ",
            (false, false) => "   ",
        });
    }
    guide
}

// ----- tools ----------------------------------------------------------------

/// How a tool reads at a glance: one glyph and one color in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Failed,
    Install,
    Upgrade,
    Reinstall,
    Remove,
    Held,
    Current,
    Off,
}

impl Status {
    pub fn of(row: &ToolRow) -> Status {
        match row.action {
            Action::Error => Status::Failed,
            Action::Install => Status::Install,
            Action::Upgrade => Status::Upgrade,
            Action::Reinstall => Status::Reinstall,
            Action::Uninstall => Status::Remove,
            Action::Keep if row.held => Status::Held,
            Action::Keep => Status::Current,
            Action::Available => Status::Off,
        }
    }

    /// Whether the row wants a decision or an apply.
    pub fn needs_attention(self) -> bool {
        matches!(
            self,
            Status::Failed | Status::Install | Status::Upgrade | Status::Reinstall | Status::Remove
        )
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Status::Failed => "✗",
            Status::Install => "+",
            Status::Upgrade => "↑",
            Status::Reinstall => "↻",
            Status::Remove => "−",
            Status::Held => "‖",
            Status::Current => "●",
            Status::Off => "○",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Failed => "lookup failed",
            Status::Install => "will install",
            Status::Upgrade => "update available",
            Status::Reinstall => "will reinstall",
            Status::Remove => "will be removed",
            Status::Held => "held after a rollback",
            Status::Current => "up to date",
            Status::Off => "not selected",
        }
    }
}

/// What the tools list is grouped by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grouping {
    Status,
    Preset,
    Category,
}

impl Grouping {
    pub const ALL: [Grouping; 3] = [Grouping::Status, Grouping::Preset, Grouping::Category];

    pub fn label(self) -> &'static str {
        match self {
            Grouping::Status => "status",
            Grouping::Preset => "preset",
            Grouping::Category => "category",
        }
    }

    pub fn next(self) -> Grouping {
        match self {
            Grouping::Status => Grouping::Preset,
            Grouping::Preset => Grouping::Category,
            Grouping::Category => Grouping::Status,
        }
    }
}

/// One line of the tools list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolItem {
    Header {
        /// Grouping-qualified key, such as `status:current`, for open state.
        key: String,
        label: String,
        count: usize,
        attention: usize,
        /// For preset groups: whether the preset is active on this host.
        active: Option<bool>,
        open: bool,
    },
    /// Index into the plan's rows.
    Tool(usize),
    /// A dotfile package the tool brings with it, under an opened tool.
    Package {
        tool: String,
        name: String,
        files: usize,
        open: bool,
    },
    /// One file of an opened package (index into the package's files).
    File {
        tool: String,
        package: String,
        index: usize,
    },
    /// A binary the tool links into the bin directory.
    Binary { tool: String, name: String },
}

impl ToolItem {
    /// How far the line is nested: groups at 0, tools at 1, and so on.
    pub fn depth(&self) -> usize {
        match self {
            ToolItem::Header { .. } => 0,
            ToolItem::Tool(_) => 1,
            ToolItem::Package { .. } | ToolItem::Binary { .. } => 2,
            ToolItem::File { .. } => 3,
        }
    }

    /// The key a tool's or a tool package's open state is stored under.
    pub fn tool_key(tool: &str) -> String {
        format!("tool:{tool}")
    }

    pub fn package_key(tool: &str, package: &str) -> String {
        format!("package:{tool}/{package}")
    }
}

/// What the cursor sits on, so it can follow its item when the list changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolAnchor {
    Header(String),
    Tool(String),
    /// A line under a tool, as `tool/package`, `tool/package/index`, or
    /// `tool/bin:name`.
    Child(String),
}

#[derive(Debug)]
pub struct ToolsState {
    pub plan: Option<Plan>,
    /// Why the last lookup failed, if it did.
    pub error: Option<String>,
    pub marked: BTreeSet<String>,
    pub filter: Input,
    pub filtering: bool,
    pub grouping: Grouping,
    /// Groups opened or closed by hand; the rest use their default.
    pub open: BTreeMap<String, bool>,
    pub list: Scroller,
}

impl Default for ToolsState {
    fn default() -> Self {
        Self {
            plan: None,
            error: None,
            marked: BTreeSet::new(),
            filter: Input::default(),
            filtering: false,
            grouping: Grouping::Status,
            open: BTreeMap::new(),
            list: Scroller::default(),
        }
    }
}

impl ToolsState {
    pub fn rows(&self) -> &[ToolRow] {
        self.plan.as_ref().map_or(&[], |plan| plan.rows.as_slice())
    }

    pub fn row(&self, name: &str) -> Option<&ToolRow> {
        self.rows().iter().find(|row| row.name == name)
    }

    /// Whether a tool or a tool's package was opened by hand. Both start closed.
    pub fn is_open(&self, key: &str) -> bool {
        self.open.get(key).copied().unwrap_or(false)
    }

    /// The lines under an opened tool: its packages, each followed by its
    /// files when opened, then its binaries.
    fn children(
        &self,
        name: &str,
        tool: &ToolDef,
        files: &BTreeMap<String, Vec<Entry>>,
    ) -> Vec<ToolItem> {
        let mut items = Vec::new();
        for package in &tool.packages {
            let count = files.get(package).map_or(0, Vec::len);
            let open = self.is_open(&ToolItem::package_key(name, package));
            items.push(ToolItem::Package {
                tool: name.to_string(),
                name: package.clone(),
                files: count,
                open,
            });
            if open {
                items.extend((0..count).map(|index| ToolItem::File {
                    tool: name.to_string(),
                    package: package.clone(),
                    index,
                }));
            }
        }
        items.extend(tool.bins.iter().map(|binary| ToolItem::Binary {
            tool: name.to_string(),
            name: binary.split('=').next().unwrap_or(binary).to_string(),
        }));
        items
    }

    /// The grouped, filtered tree. `tools` and `presets` are the config's,
    /// `active` the presets in effect on this host (extends included), and
    /// `files` every package's files.
    pub fn items(
        &self,
        tools: &BTreeMap<String, ToolDef>,
        presets: &BTreeMap<String, PresetDef>,
        active: &BTreeSet<String>,
        files: &BTreeMap<String, Vec<Entry>>,
    ) -> Vec<ToolItem> {
        let rows = self.rows();
        let needle = self.filter.text().to_lowercase();
        let shown: Vec<usize> = (0..rows.len())
            .filter(|index| needle.is_empty() || rows[*index].name.to_lowercase().contains(&needle))
            .collect();
        let status = |index: &usize| Status::of(&rows[*index]);

        // (key, label, active, members)
        let mut groups: Vec<(String, String, Option<bool>, Vec<usize>)> = Vec::new();
        match self.grouping {
            Grouping::Status => {
                type Bucket = (&'static str, &'static str, fn(Status) -> bool);
                let buckets: [Bucket; 4] = [
                    ("attention", "Needs attention", Status::needs_attention),
                    ("held", "Held back", |status| status == Status::Held),
                    ("current", "Up to date", |status| status == Status::Current),
                    ("off", "Not selected", |status| status == Status::Off),
                ];
                for (key, label, test) in buckets {
                    let mut members: Vec<usize> = shown
                        .iter()
                        .copied()
                        .filter(|index| test(status(index)))
                        .collect();
                    // Failures first, then by name.
                    members.sort_by_key(|index| (status(index), rows[*index].name.clone()));
                    groups.push((key.into(), label.into(), None, members));
                }
            }
            Grouping::Preset => {
                let mut placed = BTreeSet::new();
                for (name, preset) in presets {
                    let members: Vec<usize> = shown
                        .iter()
                        .copied()
                        .filter(|index| preset.tools.contains(&rows[*index].name))
                        .collect();
                    placed.extend(members.iter().copied());
                    groups.push((
                        name.clone(),
                        name.clone(),
                        Some(active.contains(name)),
                        members,
                    ));
                }
                let rest = shown
                    .iter()
                    .copied()
                    .filter(|index| !placed.contains(index))
                    .collect();
                groups.push(("-".into(), "In no preset".into(), None, rest));
            }
            Grouping::Category => {
                let mut by: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                let mut rest = Vec::new();
                for index in &shown {
                    match &rows[*index].category {
                        Some(category) => by.entry(category.clone()).or_default().push(*index),
                        None => rest.push(*index),
                    }
                }
                for (category, members) in by {
                    groups.push((category.clone(), category, None, members));
                }
                groups.push(("-".into(), "Uncategorized".into(), None, rest));
            }
        }
        groups.retain(|(_, _, _, members)| !members.is_empty());

        let any_flagged = shown.iter().any(|index| {
            let status = status(index);
            status.needs_attention() || status == Status::Held
        });
        let mut items = Vec::new();
        for (key, label, active, members) in groups {
            let key = format!("{}:{key}", self.grouping.label());
            let attention = members
                .iter()
                .filter(|index| status(index).needs_attention())
                .count();
            let flagged =
                attention > 0 || members.iter().any(|index| status(index) == Status::Held);
            // Open what wants a look; with nothing flagged, open the
            // up-to-date group so the list isn't all headers.
            let default = flagged || (!any_flagged && key == "status:current");
            let open = !needle.is_empty() || self.open.get(&key).copied().unwrap_or(default);
            items.push(ToolItem::Header {
                key,
                label,
                count: members.len(),
                attention,
                active,
                open,
            });
            if !open {
                continue;
            }
            for index in members {
                items.push(ToolItem::Tool(index));
                let name = &rows[index].name;
                if let Some(tool) = tools.get(name)
                    && self.is_open(&ToolItem::tool_key(name))
                {
                    items.extend(self.children(name, tool, files));
                }
            }
        }
        items
    }

    pub fn anchor(item: &ToolItem, rows: &[ToolRow]) -> ToolAnchor {
        match item {
            ToolItem::Header { key, .. } => ToolAnchor::Header(key.clone()),
            ToolItem::Tool(index) => ToolAnchor::Tool(rows[*index].name.clone()),
            ToolItem::Package { tool, name, .. } => ToolAnchor::Child(format!("{tool}/{name}")),
            ToolItem::File {
                tool,
                package,
                index,
            } => ToolAnchor::Child(format!("{tool}/{package}/{index}")),
            ToolItem::Binary { tool, name } => ToolAnchor::Child(format!("{tool}/bin:{name}")),
        }
    }

    /// Where `anchor` is in `items`, if it's still there.
    pub fn find(items: &[ToolItem], rows: &[ToolRow], anchor: &ToolAnchor) -> Option<usize> {
        items
            .iter()
            .position(|item| &ToolsState::anchor(item, rows) == anchor)
    }
}

// ----- presets --------------------------------------------------------------

/// One line of the presets tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetItem {
    Preset {
        name: String,
        open: bool,
    },
    /// Another preset this one includes.
    Extends {
        preset: String,
        name: String,
    },
    Tool {
        preset: String,
        name: String,
    },
    Package {
        preset: String,
        name: String,
    },
}

impl PresetItem {
    pub fn depth(&self) -> usize {
        match self {
            PresetItem::Preset { .. } => 0,
            _ => 1,
        }
    }

    /// The preset the line is, or sits under.
    pub fn preset(&self) -> &str {
        match self {
            PresetItem::Preset { name, .. } => name,
            PresetItem::Extends { preset, .. }
            | PresetItem::Tool { preset, .. }
            | PresetItem::Package { preset, .. } => preset,
        }
    }

    /// Identifies the line whether its preset is open or closed, so the
    /// cursor can follow it when the tree changes.
    pub fn key(&self) -> String {
        match self {
            PresetItem::Preset { name, .. } => name.clone(),
            PresetItem::Extends { preset, name } => format!("{preset}/extends/{name}"),
            PresetItem::Tool { preset, name } => format!("{preset}/tool/{name}"),
            PresetItem::Package { preset, name } => format!("{preset}/package/{name}"),
        }
    }
}

#[derive(Debug, Default)]
pub struct PresetsState {
    pub list: Scroller,
    /// Presets opened to show what they hold.
    pub open: BTreeSet<String>,
}

impl PresetsState {
    /// Every preset in name order, each followed by what it extends, its
    /// tools, and its packages when opened.
    pub fn items(&self, presets: &BTreeMap<String, PresetDef>) -> Vec<PresetItem> {
        let mut items = Vec::new();
        for (name, preset) in presets {
            let open = self.open.contains(name);
            items.push(PresetItem::Preset {
                name: name.clone(),
                open,
            });
            if !open {
                continue;
            }
            items.extend(preset.extends.iter().map(|parent| PresetItem::Extends {
                preset: name.clone(),
                name: parent.clone(),
            }));
            items.extend(preset.tools.iter().map(|tool| PresetItem::Tool {
                preset: name.clone(),
                name: tool.clone(),
            }));
            items.extend(preset.packages.iter().map(|package| PresetItem::Package {
                preset: name.clone(),
                name: package.clone(),
            }));
        }
        items
    }
}

// ----- dotfiles -------------------------------------------------------------

/// One line of the dotfiles panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DotRow {
    /// A problem from the last preview.
    Problem(usize),
    /// A rendered file edited in place (index into `edited`).
    Edited(usize),
    /// A target a deploy would change (index into `items`).
    Change(usize),
    /// Every target a deploy would leave alone, as one line.
    Current(usize),
    /// A declared package, with whether this host deploys it.
    Package {
        name: String,
        files: usize,
        open: bool,
        deployed: bool,
    },
    /// One source file of an opened package (index into the package's files).
    File {
        package: String,
        index: usize,
    },
    Palette,
    Font,
    Var(String),
}

impl DotRow {
    pub fn depth(&self) -> usize {
        match self {
            DotRow::File { .. } => 1,
            _ => 0,
        }
    }

    /// Identifies the line whether its package is open or closed, so the
    /// cursor can follow it when the list changes.
    pub fn key(&self) -> String {
        match self {
            DotRow::Package { name, .. } => format!("package:{name}"),
            other => format!("{other:?}"),
        }
    }
}

#[derive(Debug, Default)]
pub struct DotfilesState {
    /// None until the first dry run lands.
    pub items: Option<Vec<Item>>,
    pub edited: Vec<Edited>,
    pub problems: Vec<String>,
    /// Packages opened to show their files.
    pub open: BTreeSet<String>,
    pub list: Scroller,
}

impl DotfilesState {
    /// The panel's lines: what the last preview found, then every declared
    /// package (`deployed` holds the ones this host deploys, `files` each
    /// package's files), then the palette, font, and variables.
    pub fn rows(
        &self,
        packages: &[String],
        deployed: &BTreeSet<String>,
        files: &BTreeMap<String, Vec<Entry>>,
        has_palettes: bool,
        vars: &[String],
    ) -> Vec<DotRow> {
        let mut rows: Vec<DotRow> = (0..self.problems.len()).map(DotRow::Problem).collect();
        rows.extend((0..self.edited.len()).map(DotRow::Edited));
        let edited: BTreeSet<_> = self.edited.iter().map(|edit| &edit.target).collect();
        let items = self.items.as_deref().unwrap_or_default();
        let mut current = 0;
        for (index, item) in items.iter().enumerate() {
            if item.change == Change::Unchanged {
                current += 1;
            } else if !(item.change == Change::Skipped && edited.contains(&item.target)) {
                rows.push(DotRow::Change(index));
            }
        }
        if current > 0 {
            rows.push(DotRow::Current(current));
        }
        for name in packages {
            let count = files.get(name).map_or(0, Vec::len);
            let open = self.open.contains(name);
            rows.push(DotRow::Package {
                name: name.clone(),
                files: count,
                open,
                deployed: deployed.contains(name),
            });
            if open {
                rows.extend((0..count).map(|index| DotRow::File {
                    package: name.clone(),
                    index,
                }));
            }
        }
        if has_palettes {
            rows.push(DotRow::Palette);
        }
        rows.push(DotRow::Font);
        rows.extend(vars.iter().cloned().map(DotRow::Var));
        rows
    }

    /// Targets a deploy would leave alone.
    pub fn unchanged(&self) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .flatten()
            .filter(|item| item.change == Change::Unchanged)
    }
}

/// The font picker: a filter over every Nerd Font, with a cursor.
#[derive(Debug, Default)]
pub struct FontPicker {
    pub filter: Input,
    pub list: Scroller,
}

impl FontPicker {
    /// Opens with the cursor on `active`.
    pub fn new(active: Option<&Font>) -> Self {
        let mut picker = Self::default();
        picker.list.cursor = FONTS
            .iter()
            .position(|font| Some(font) == active)
            .unwrap_or(0);
        picker
    }

    /// The fonts the filter leaves.
    pub fn fonts(&self) -> Vec<&'static Font> {
        FONTS
            .iter()
            .filter(|font| font.matches(self.filter.text()))
            .collect()
    }

    pub fn current(&self) -> Option<&'static Font> {
        self.fonts().get(self.list.cursor).copied()
    }
}

// ----- repos ----------------------------------------------------------------

/// One line of the repos panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoRow {
    /// Index into the workspace's roots.
    Root(usize),
    Schedule,
}

#[derive(Debug, Default)]
pub struct ReposState {
    /// None until the first check lands.
    pub data: Option<(Vec<Incoming>, Vec<Outgoing>)>,
    pub schedule: Option<schedule::Status>,
    pub list: Scroller,
}

impl ReposState {
    pub fn incoming(&self, root: &str) -> Option<&Incoming> {
        self.data.as_ref()?.0.iter().find(|repo| repo.root == root)
    }

    pub fn outgoing(&self, root: &str) -> Option<&Outgoing> {
        self.data.as_ref()?.1.iter().find(|repo| repo.root == root)
    }
}

// ----- helpers --------------------------------------------------------------

/// Strips control characters from text that came from outside (log output,
/// diffs, config descriptions), so it can't move the cursor or inject escape
/// sequences into the terminal. Tabs become four spaces.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\t' => out.push_str("    "),
            character if character.is_control() => out.push('?'),
            character => out.push(character),
        }
    }
    out
}

/// What a planned action is called in the UI.
pub fn action_label(action: Action) -> &'static str {
    match action {
        Action::Install => "install",
        Action::Upgrade => "upgrade",
        Action::Reinstall => "reinstall",
        Action::Uninstall => "uninstall",
        Action::Keep => "keep",
        Action::Available => "available",
        Action::Error => "error",
    }
}
