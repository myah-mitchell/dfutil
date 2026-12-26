//! The tabs, the tree's lines, and each area's state: cursors, grouping, and
//! the data jobs delivered. Everything here is plain data with no terminal
//! attached.

use super::input::Input;
use crate::config::{PresetDef, StartTab, ToolDef, ToolsGroup};
use crate::deploy::{Change, Edited, Entry, Item};
use crate::fonts::{FONTS, Font};
use crate::gitops::{Incoming, Outgoing};
use crate::plan::{Action, Notes, Plan, ToolRow};
use crate::schedule;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

/// The areas the tabs show, one each. An area keeps its own list of lines
/// and its own cursor; the detail pane describes the line under the cursor
/// of the area on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Tools,
    Presets,
    Dotfiles,
    /// The repos, the options, and the template variables.
    Settings,
}

impl Panel {
    pub const ALL: [Panel; 4] = [
        Panel::Tools,
        Panel::Presets,
        Panel::Dotfiles,
        Panel::Settings,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Panel::Tools => "Tools",
            Panel::Presets => "Presets",
            Panel::Dotfiles => "Dotfiles",
            Panel::Settings => "Settings",
        }
    }
}

/// The tabs above the tree. To do is a list of its own, and each of the
/// rest shows one area as a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Todo,
    Tools,
    Presets,
    Dotfiles,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::Todo,
        Tab::Tools,
        Tab::Presets,
        Tab::Dotfiles,
        Tab::Settings,
    ];

    /// The tab a host's `start_tab` names.
    pub fn starting(start: StartTab) -> Tab {
        match start {
            StartTab::Todo => Tab::Todo,
            StartTab::Tools => Tab::Tools,
            StartTab::Presets => Tab::Presets,
            StartTab::Dotfiles => Tab::Dotfiles,
            StartTab::Settings => Tab::Settings,
        }
    }

    pub fn title(self) -> &'static str {
        match self.panel() {
            Some(panel) => panel.title(),
            None => "To do",
        }
    }

    /// The area a tab shows. The To do tab has none.
    pub fn panel(self) -> Option<Panel> {
        match self {
            Tab::Todo => None,
            Tab::Tools => Some(Panel::Tools),
            Tab::Presets => Some(Panel::Presets),
            Tab::Dotfiles => Some(Panel::Dotfiles),
            Tab::Settings => Some(Panel::Settings),
        }
    }

    /// The tab that shows `panel`.
    pub fn of(panel: Panel) -> Tab {
        match panel {
            Panel::Tools => Tab::Tools,
            Panel::Presets => Tab::Presets,
            Panel::Dotfiles => Tab::Dotfiles,
            Panel::Settings => Tab::Settings,
        }
    }

    pub fn index(self) -> usize {
        Tab::ALL
            .iter()
            .position(|tab| *tab == self)
            .expect("every tab is listed")
    }

    pub fn next(self) -> Tab {
        Tab::ALL[(self.index() + 1) % Tab::ALL.len()]
    }

    pub fn prev(self) -> Tab {
        Tab::ALL[(self.index() + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }
}

/// One line of the To do tab, with how many things it stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoRow {
    /// Problems with the config files, which stop anything being applied.
    Problems(usize),
    /// Tool changes the plan would apply.
    Tools(usize),
    /// Targets a deploy would change.
    Deploy(usize),
    /// Rendered files edited in place.
    Edited(usize),
    /// Commits the repos haven't pulled.
    Incoming(usize),
    /// One target a deploy would change, by its place in the last preview.
    Change(usize),
    /// One rendered file edited in place, by its place among them.
    EditedFile(usize),
}

/// The To do lines that open to a line for each file they count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TodoGroup {
    Deploy,
    Edited,
}

impl TodoRow {
    pub fn count(self) -> usize {
        match self {
            TodoRow::Problems(count)
            | TodoRow::Tools(count)
            | TodoRow::Deploy(count)
            | TodoRow::Edited(count)
            | TodoRow::Incoming(count) => count,
            TodoRow::Change(_) | TodoRow::EditedFile(_) => 1,
        }
    }

    /// The area whose tab shows what the line counts.
    pub fn panel(self) -> Panel {
        match self {
            TodoRow::Tools(_) => Panel::Tools,
            TodoRow::Deploy(_)
            | TodoRow::Edited(_)
            | TodoRow::Change(_)
            | TodoRow::EditedFile(_) => Panel::Dotfiles,
            TodoRow::Problems(_) | TodoRow::Incoming(_) => Panel::Settings,
        }
    }

    /// The files this line opens to, for a line that holds some.
    pub fn group(self) -> Option<TodoGroup> {
        match self {
            TodoRow::Deploy(_) => Some(TodoGroup::Deploy),
            TodoRow::Edited(_) => Some(TodoGroup::Edited),
            _ => None,
        }
    }

    /// The line a file's line is under.
    pub fn parent(self) -> Option<TodoGroup> {
        match self {
            TodoRow::Change(_) => Some(TodoGroup::Deploy),
            TodoRow::EditedFile(_) => Some(TodoGroup::Edited),
            _ => None,
        }
    }

    /// How far in the line sits: a file's is one step under its group's.
    pub fn depth(self) -> usize {
        usize::from(self.parent().is_some())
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
        self.window_at(self.cursor, height, len)
    }

    /// The same for a cursor kept elsewhere, as the tree's is: each area
    /// has its own.
    pub fn window_at(&self, cursor: usize, height: usize, len: usize) -> std::ops::Range<usize> {
        let height = height.max(1);
        // An offset left by a longer list never hides lines that fit.
        let mut offset = self.offset.get().min(len.saturating_sub(height));
        if cursor < offset {
            offset = cursor;
        } else if cursor >= offset + height {
            offset = cursor + 1 - height;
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
    /// No groups: every tool, and every package no tool brings, by name.
    Name,
}

impl Grouping {
    pub const ALL: [Grouping; 4] = [
        Grouping::Status,
        Grouping::Preset,
        Grouping::Category,
        Grouping::Name,
    ];

    /// The grouping a host's `tools_group` names.
    pub fn starting(group: ToolsGroup) -> Grouping {
        match group {
            ToolsGroup::Status => Grouping::Status,
            ToolsGroup::Preset => Grouping::Preset,
            ToolsGroup::Category => Grouping::Category,
            ToolsGroup::Name => Grouping::Name,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Grouping::Status => "status",
            Grouping::Preset => "preset",
            Grouping::Category => "category",
            Grouping::Name => "name",
        }
    }

    pub fn next(self) -> Grouping {
        match self {
            Grouping::Status => Grouping::Preset,
            Grouping::Preset => Grouping::Category,
            Grouping::Category => Grouping::Name,
            Grouping::Name => Grouping::Status,
        }
    }

    /// How far left its lines sit of where [`ToolItem::depth`] puts them:
    /// with no group lines over them, tools start at the edge.
    pub fn lift(self) -> usize {
        usize::from(self == Grouping::Name)
    }
}

/// What a group under a tool lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolPart {
    /// The files of the dotfile packages the tool brings with it.
    Files,
    /// The binaries it links into the bin directory.
    Binaries,
    /// The tools it needs installed first.
    Requires,
}

impl ToolPart {
    pub fn label(self) -> &'static str {
        match self {
            ToolPart::Files => "Config files",
            ToolPart::Binaries => "Binaries",
            ToolPart::Requires => "Requires",
        }
    }
}

/// One line of the tools list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolItem {
    Header {
        /// Grouping-qualified key, such as `status:current`, for open
        /// state. The group of packages no tool brings has
        /// [`ToolItem::OTHER_DOTFILES`].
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
    /// One kind of thing an opened tool has, heading its lines of that
    /// kind.
    Group {
        tool: String,
        part: ToolPart,
        count: usize,
        open: bool,
        /// Open because the filter matched files in it, so it can't be
        /// closed while it does.
        pinned: bool,
    },
    /// A dotfile package no tool brings with it, in the group of those.
    Package {
        name: String,
        files: usize,
        open: bool,
        /// Open because the filter matched files in it, so it can't be
        /// closed while it does.
        pinned: bool,
    },
    /// One file of a package (index into the package's files): under the
    /// tool that brings the package, or under the package's own line when
    /// no tool does.
    File {
        tool: Option<String>,
        package: String,
        index: usize,
    },
    /// A binary the tool links into the bin directory.
    Binary { tool: String, name: String },
    /// Another tool this one needs installed first.
    Requires { tool: String, name: String },
}

impl ToolItem {
    /// The open-state key of the group of packages no tool brings.
    pub const OTHER_DOTFILES: &'static str = "dotfiles:other";

    /// How far the line is nested: groups at 0, tools at 1, and so on.
    pub fn depth(&self) -> usize {
        match self {
            ToolItem::Header { .. } => 0,
            ToolItem::Tool(_) | ToolItem::Package { .. } => 1,
            ToolItem::Group { .. } | ToolItem::File { tool: None, .. } => 2,
            ToolItem::File { tool: Some(_), .. }
            | ToolItem::Binary { .. }
            | ToolItem::Requires { .. } => 3,
        }
    }

    /// The keys open state is stored under: a tool's, a group's under a
    /// tool, and a package's that no tool brings.
    pub fn tool_key(tool: &str) -> String {
        format!("tool:{tool}")
    }

    pub fn group_key(tool: &str, part: ToolPart) -> String {
        format!("group:{tool}/{}", part.label())
    }

    pub fn package_key(package: &str) -> String {
        format!("package:{package}")
    }
}

/// What the cursor sits on, so it can follow its item when the list changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolAnchor {
    Header(String),
    Tool(String),
    /// A line under a tool or in the group of packages no tool brings: a
    /// group as `tool/label`, a file as `tool/package/index` (the tool
    /// empty when there is none), a binary as `tool/bin:name`, a required
    /// tool as `tool/requires:name`, and a package as `/package`.
    Child(String),
}

#[derive(Debug)]
pub struct ToolsState {
    pub plan: Option<Plan>,
    /// What each update waiting in the plan brings, by tool name.
    pub notes: BTreeMap<String, Notes>,
    /// Why the last lookup failed, if it did.
    pub error: Option<String>,
    pub marked: BTreeSet<String>,
    pub grouping: Grouping,
    /// Groups opened or closed by hand; the rest use their default.
    pub open: BTreeMap<String, bool>,
    pub list: Scroller,
}

impl Default for ToolsState {
    fn default() -> Self {
        Self {
            plan: None,
            notes: BTreeMap::new(),
            error: None,
            marked: BTreeSet::new(),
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

    /// Whether a tool, or a package no tool brings, was opened by hand.
    /// Both start closed.
    pub fn is_open(&self, key: &str) -> bool {
        self.open.get(key).copied().unwrap_or(false)
    }

    /// Whether a group under a tool is open. Groups start open, so opening
    /// a tool shows everything it has.
    fn group_open(&self, tool: &str, part: ToolPart) -> bool {
        let key = ToolItem::group_key(tool, part);
        self.open.get(&key).copied().unwrap_or(true)
    }

    /// Whether a filter (`needle`, lower case) matches something under the
    /// tool: one of its packages by name, or a file of one by path. Such a
    /// tool is listed and held open while the filter stands.
    pub fn found_under(tool: &ToolDef, files: &BTreeMap<String, Vec<Entry>>, needle: &str) -> bool {
        !needle.is_empty()
            && tool.packages.iter().any(|package| {
                package.to_lowercase().contains(needle)
                    || files
                        .get(package)
                        .is_some_and(|entries| entries.iter().any(|entry| in_path(entry, needle)))
            })
    }

    /// The lines under a tool: a group for its config files, one for its
    /// binaries, and one for the tools it requires, each followed by its
    /// lines when open. Under a tool the filter holds open for what it
    /// found, the config files are only those that match, or whose package
    /// does.
    fn children(
        &self,
        name: &str,
        tool: &ToolDef,
        files: &BTreeMap<String, Vec<Entry>>,
        needle: &str,
    ) -> Vec<ToolItem> {
        let found = Self::found_under(tool, files, needle);
        // Opened by hand, and not narrowed by a filter that passed over
        // the tool's own name.
        let by_hand =
            self.is_open(&ToolItem::tool_key(name)) && name.to_lowercase().contains(needle);
        let mut items = Vec::new();
        let mut group = |part: ToolPart, pinned: bool, count: usize, lines: Vec<ToolItem>| {
            let open = pinned || self.group_open(name, part);
            items.push(ToolItem::Group {
                tool: name.to_string(),
                part,
                count,
                open,
                pinned,
            });
            if open {
                items.extend(lines);
            }
        };
        if !tool.packages.is_empty() {
            let mut count = 0;
            let mut lines = Vec::new();
            for package in &tool.packages {
                let entries = files.get(package).map_or(&[][..], Vec::as_slice);
                count += entries.len();
                let whole = !found || package.to_lowercase().contains(needle);
                lines.extend(
                    (0..entries.len())
                        .filter(|index| whole || in_path(&entries[*index], needle))
                        .map(|index| ToolItem::File {
                            tool: Some(name.to_string()),
                            package: package.clone(),
                            index,
                        }),
                );
            }
            group(ToolPart::Files, found, count, lines);
        }
        if by_hand && !tool.bins.is_empty() {
            let lines = tool.bins.iter().map(|binary| ToolItem::Binary {
                tool: name.to_string(),
                name: binary.split('=').next().unwrap_or(binary).to_string(),
            });
            group(ToolPart::Binaries, false, tool.bins.len(), lines.collect());
        }
        if by_hand && !tool.requires.is_empty() {
            let lines = tool.requires.iter().map(|required| ToolItem::Requires {
                tool: name.to_string(),
                name: required.clone(),
            });
            let count = tool.requires.len();
            group(ToolPart::Requires, false, count, lines.collect());
        }
        items
    }

    /// The packages no tool in `rows` brings with it, as the last group of
    /// the tree, so every package has a line there: each followed by its
    /// files when opened. With a `needle`, only the packages it matches by
    /// name or by a file's path, one holding a matching file pinned open to
    /// the files that match.
    /// The packages no tool brings that `needle` matches, each with its
    /// own line and, when it is open, its files' lines.
    fn other_packages(
        &self,
        needle: &str,
        tools: &BTreeMap<String, ToolDef>,
        files: &BTreeMap<String, Vec<Entry>>,
        packages: &[String],
    ) -> Vec<(String, Vec<ToolItem>)> {
        let under: BTreeSet<&String> = self
            .rows()
            .iter()
            .filter_map(|row| tools.get(&row.name))
            .flat_map(|tool| &tool.packages)
            .collect();
        let mut blocks = Vec::new();
        for name in packages.iter().filter(|name| !under.contains(name)) {
            let entries = files.get(name).map_or(&[][..], Vec::as_slice);
            let pinned = !needle.is_empty() && entries.iter().any(|entry| in_path(entry, needle));
            if !pinned && !name.to_lowercase().contains(needle) {
                continue;
            }
            let open = pinned || self.is_open(&ToolItem::package_key(name));
            let mut lines = vec![ToolItem::Package {
                name: name.clone(),
                files: entries.len(),
                open,
                pinned,
            }];
            if open {
                lines.extend(
                    (0..entries.len())
                        .filter(|index| !pinned || in_path(&entries[*index], needle))
                        .map(|index| ToolItem::File {
                            tool: None,
                            package: name.clone(),
                            index,
                        }),
                );
            }
            blocks.push((name.clone(), lines));
        }
        blocks
    }

    /// The group of packages no tool brings, under its own line.
    fn other_dotfiles(
        &self,
        blocks: Vec<(String, Vec<ToolItem>)>,
        filtered: bool,
    ) -> Vec<ToolItem> {
        let count = blocks.len();
        if count == 0 {
            return Vec::new();
        }
        let key = ToolItem::OTHER_DOTFILES.to_string();
        let open = filtered || self.open.get(&key).copied().unwrap_or(true);
        let mut items = vec![ToolItem::Header {
            key,
            label: "Other dotfiles".into(),
            count,
            attention: 0,
            active: None,
            open,
        }];
        if open {
            items.extend(blocks.into_iter().flat_map(|(_, lines)| lines));
        }
        items
    }

    /// The grouped tree of the tools `needle` matches (lower case; empty
    /// keeps all): by name, or by a package or file under them. The
    /// packages no tool brings follow as a last group. `tools` and
    /// `presets` are the config's, `active` the presets in effect on this
    /// host (extends included), `files` every package's files, and
    /// `packages` every declared package. Empty until a version lookup has
    /// listed the tools, so no package moves from the last group to a tool
    /// when it does.
    pub fn items(
        &self,
        needle: &str,
        tools: &BTreeMap<String, ToolDef>,
        presets: &BTreeMap<String, PresetDef>,
        active: &BTreeSet<String>,
        files: &BTreeMap<String, Vec<Entry>>,
        packages: &[String],
    ) -> Vec<ToolItem> {
        if self.plan.is_none() {
            return Vec::new();
        }
        let rows = self.rows();
        let found = |name: &str| {
            tools
                .get(name)
                .is_some_and(|tool| Self::found_under(tool, files, needle))
        };
        let shown: Vec<usize> = (0..rows.len())
            .filter(|index| {
                let name = &rows[*index].name;
                name.to_lowercase().contains(needle) || found(name)
            })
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
            Grouping::Name => {}
        }
        groups.retain(|(_, _, _, members)| !members.is_empty());

        // A tool's line, and under an open tool the lines it holds.
        let tool_lines = |index: usize| {
            let name = &rows[index].name;
            let mut lines = vec![ToolItem::Tool(index)];
            if let Some(tool) = tools.get(name)
                && (self.is_open(&ToolItem::tool_key(name)) || found(name))
            {
                lines.extend(self.children(name, tool, files, needle));
            }
            lines
        };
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
                items.extend(tool_lines(index));
            }
        }
        let mut other = self.other_packages(needle, tools, files, packages);
        if self.grouping == Grouping::Name {
            // One list: each tool and each of those packages, by name.
            let mut blocks: Vec<(String, Vec<ToolItem>)> = shown
                .iter()
                .map(|index| (rows[*index].name.clone(), tool_lines(*index)))
                .collect();
            blocks.append(&mut other);
            blocks.sort_by_cached_key(|(name, _)| name.to_lowercase());
            items.extend(blocks.into_iter().flat_map(|(_, lines)| lines));
        } else {
            items.extend(self.other_dotfiles(other, !needle.is_empty()));
        }
        items
    }

    pub fn anchor(item: &ToolItem, rows: &[ToolRow]) -> ToolAnchor {
        match item {
            ToolItem::Header { key, .. } => ToolAnchor::Header(key.clone()),
            ToolItem::Tool(index) => ToolAnchor::Tool(rows[*index].name.clone()),
            ToolItem::Group { tool, part, .. } => {
                ToolAnchor::Child(format!("{tool}/{}", part.label()))
            }
            ToolItem::Package { name, .. } => ToolAnchor::Child(format!("/{name}")),
            ToolItem::File {
                tool,
                package,
                index,
            } => {
                let tool = tool.as_deref().unwrap_or_default();
                ToolAnchor::Child(format!("{tool}/{package}/{index}"))
            }
            ToolItem::Binary { tool, name } => ToolAnchor::Child(format!("{tool}/bin:{name}")),
            ToolItem::Requires { tool, name } => {
                ToolAnchor::Child(format!("{tool}/requires:{name}"))
            }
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
        /// Open because the filter matched lines under it, so it can't be
        /// closed while it does.
        pinned: bool,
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

    /// The line's own name: the preset, or what the preset holds.
    pub fn name(&self) -> &str {
        match self {
            PresetItem::Preset { name, .. }
            | PresetItem::Extends { name, .. }
            | PresetItem::Tool { name, .. }
            | PresetItem::Package { name, .. } => name,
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
    /// tools, and its packages when opened. With a `needle` (lower case),
    /// only presets it matches by name or by what they hold. One holding a
    /// match is pinned open to the lines that matched.
    pub fn items(&self, presets: &BTreeMap<String, PresetDef>, needle: &str) -> Vec<PresetItem> {
        let matches = |text: &str| text.to_lowercase().contains(needle);
        let mut items = Vec::new();
        for (name, preset) in presets {
            let extends = preset.extends.iter().map(|parent| PresetItem::Extends {
                preset: name.clone(),
                name: parent.clone(),
            });
            let tools = preset.tools.iter().map(|tool| PresetItem::Tool {
                preset: name.clone(),
                name: tool.clone(),
            });
            let packages = preset.packages.iter().map(|package| PresetItem::Package {
                preset: name.clone(),
                name: package.clone(),
            });
            let mut held: Vec<PresetItem> = extends.chain(tools).chain(packages).collect();
            let pinned = !needle.is_empty() && held.iter().any(|item| matches(item.name()));
            if pinned {
                held.retain(|item| matches(item.name()));
            } else if !matches(name) {
                continue;
            }
            let open = pinned || self.open.contains(name);
            items.push(PresetItem::Preset {
                name: name.clone(),
                open,
                pinned,
            });
            if open {
                items.extend(held);
            }
        }
        items
    }
}

// ----- dotfiles -------------------------------------------------------------

/// One line of the dotfiles area.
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
        /// Open because the filter matched files in it, so it can't be
        /// closed while it does.
        pinned: bool,
        deployed: bool,
    },
    /// One source file of an opened package (index into the package's files).
    File {
        package: String,
        index: usize,
    },
    Palette,
    Font,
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

/// What the dotfiles area lists besides the last preview, as the session
/// has it.
pub struct DotSources<'a> {
    pub home: &'a std::path::Path,
    /// Every declared package.
    pub packages: &'a [String],
    /// The packages this host deploys.
    pub deployed: &'a BTreeSet<String>,
    /// Each package's files.
    pub files: &'a BTreeMap<String, Vec<Entry>>,
    pub has_palettes: bool,
}

impl DotfilesState {
    /// The area's lines: what the last preview found, then every declared
    /// package, then the palette and font. With a `needle`
    /// (lower case), only the lines whose path or name contains it. A
    /// package holding a match is pinned open to the files that matched.
    /// Targets match by their path under the home directory, as drawn.
    pub fn rows(&self, sources: DotSources, needle: &str) -> Vec<DotRow> {
        let DotSources {
            home,
            packages,
            deployed,
            files,
            has_palettes,
        } = sources;
        let matches = |text: &str| text.to_lowercase().contains(needle);
        let path = |path: &std::path::Path| matches(&path.display().to_string());
        let target = |target: &std::path::Path| path(target.strip_prefix(home).unwrap_or(target));
        let mut rows: Vec<DotRow> = (0..self.problems.len())
            .filter(|index| matches(&self.problems[*index]))
            .map(DotRow::Problem)
            .collect();
        rows.extend(
            (0..self.edited.len())
                .filter(|index| target(&self.edited[*index].target))
                .map(DotRow::Edited),
        );
        let edited: BTreeSet<_> = self.edited.iter().map(|edit| &edit.target).collect();
        let items = self.items.as_deref().unwrap_or_default();
        let mut current = 0;
        for (index, item) in items.iter().enumerate() {
            if item.change == Change::Unchanged {
                current += 1;
            } else if !(item.change == Change::Skipped && edited.contains(&item.target))
                && target(&item.target)
            {
                rows.push(DotRow::Change(index));
            }
        }
        if current > 0 && needle.is_empty() {
            rows.push(DotRow::Current(current));
        }
        for name in packages {
            let entries = files.get(name).map_or(&[][..], Vec::as_slice);
            let mut shown: Vec<usize> = (0..entries.len()).collect();
            let pinned = !needle.is_empty() && entries.iter().any(|entry| path(&entry.relative));
            if pinned {
                shown.retain(|index| path(&entries[*index].relative));
            } else if !matches(name) {
                continue;
            }
            let open = pinned || self.open.contains(name);
            rows.push(DotRow::Package {
                name: name.clone(),
                files: entries.len(),
                open,
                pinned,
                deployed: deployed.contains(name),
            });
            if open {
                rows.extend(shown.into_iter().map(|index| DotRow::File {
                    package: name.clone(),
                    index,
                }));
            }
        }
        if has_palettes && matches("palette") {
            rows.push(DotRow::Palette);
        }
        if matches("font") {
            rows.push(DotRow::Font);
        }
        rows
    }

    /// How many targets a deploy would change.
    pub fn pending(&self) -> usize {
        self.pending_places().count()
    }

    /// Where in `items` the targets a deploy would change are.
    pub fn pending_places(&self) -> impl Iterator<Item = usize> + '_ {
        let items = self.items.iter().flatten().enumerate();
        items
            .filter(|(_, item)| !matches!(item.change, Change::Unchanged | Change::Skipped))
            .map(|(place, _)| place)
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

// ----- settings -------------------------------------------------------------

/// One line of the Settings tab's Repos section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoRow {
    /// Index into the workspace's roots.
    Root(usize),
    Schedule,
}

/// The sections of the Settings tab, each a line that opens to its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// What is wrong with the config files, listed only while something is.
    Problems,
    Repos,
    Options,
    Variables,
}

impl Section {
    pub const ALL: [Section; 4] = [
        Section::Problems,
        Section::Repos,
        Section::Options,
        Section::Variables,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::Problems => "Problems",
            Section::Repos => "Repos",
            Section::Options => "Options",
            Section::Variables => "Variables",
        }
    }
}

/// A setting the Options section lists and changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    StartTab,
    ToolsGroup,
    KeepVersions,
    Palette,
    Font,
    Scope,
    Build,
    Pull,
    CacheTime,
}

impl Setting {
    pub const ALL: [Setting; 9] = [
        Setting::StartTab,
        Setting::ToolsGroup,
        Setting::KeepVersions,
        Setting::Palette,
        Setting::Font,
        Setting::Scope,
        Setting::Build,
        Setting::Pull,
        Setting::CacheTime,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Setting::StartTab => "start tab",
            Setting::ToolsGroup => "tools grouping",
            Setting::KeepVersions => "old versions kept",
            Setting::Palette => "palette",
            Setting::Font => "font",
            Setting::Scope => "scope",
            Setting::Build => "build",
            Setting::Pull => "pull",
            Setting::CacheTime => "cache time",
        }
    }

    /// The key it is saved under: in `host.toml`, or for a
    /// [shared](Setting::shared) one in `[settings]` of `dfutil.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Setting::StartTab => "start_tab",
            Setting::ToolsGroup => "tools_group",
            Setting::KeepVersions => "keep_versions",
            Setting::Palette => "palette",
            Setting::Font => "font",
            Setting::Scope => "scope",
            Setting::Build => "build",
            Setting::Pull => "pull",
            Setting::CacheTime => "cache_ttl",
        }
    }

    /// Whether it is saved in the main repo, for every host that uses it,
    /// and not in this host's `host.toml`.
    pub fn shared(self) -> bool {
        matches!(self, Setting::Pull | Setting::CacheTime)
    }

    /// Whether its value is a whole number typed in, not one of a list.
    pub fn is_number(self) -> bool {
        matches!(self, Setting::KeepVersions | Setting::CacheTime)
    }

    pub fn describe(self) -> &'static str {
        match self {
            Setting::StartTab => "The tab dfutil opens on.",
            Setting::ToolsGroup => {
                "How the Tools tab groups its tools when dfutil opens. g on that tab changes it until dfutil closes."
            }
            Setting::KeepVersions => {
                "How many older versions of each tool stay installed to roll back to. A tool drops the versions over this number the next time it is installed or upgraded. With 0, none is kept and no tool can be rolled back."
            }
            Setting::Palette => {
                "The colors templates are rendered with. Choosing one deploys the dotfiles again."
            }
            Setting::Font => {
                "The Nerd Font installed and named in templates. Choosing one installs it and deploys the dotfiles again."
            }
            Setting::Scope => {
                "Where tools are installed: under ~/.local for this user, or under /usr/local for every user, which needs write access there. Tools installed under the other scope stay where they are, and dfutil stops tracking them."
            }
            Setting::Build => {
                "Whether tools that have a crate are downloaded prebuilt or built from source."
            }
            Setting::Pull => {
                "How a sync brings in upstream commits: rebase local commits on top of them, or only fast-forward and stop when the two have diverged."
            }
            Setting::CacheTime => {
                "How many seconds a looked-up release list stays fresh before dfutil asks again. It applies from the next time dfutil starts."
            }
        }
    }
}

/// One line of the Settings tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsRow {
    Section {
        section: Section,
        /// How many lines it holds, after the filter.
        count: usize,
        open: bool,
        /// Held open by the filter, so it can't be closed.
        pinned: bool,
    },
    /// A problem with a config file, by its place among them.
    Problem(usize),
    Repo(RepoRow),
    Option(Setting),
    /// A template variable, by name.
    Variable(String),
}

impl SettingsRow {
    pub fn depth(&self) -> usize {
        usize::from(!matches!(self, SettingsRow::Section { .. }))
    }

    /// The section the line is, or is under.
    pub fn section(&self) -> Section {
        match self {
            SettingsRow::Section { section, .. } => *section,
            SettingsRow::Problem(_) => Section::Problems,
            SettingsRow::Repo(_) => Section::Repos,
            SettingsRow::Option(_) => Section::Options,
            SettingsRow::Variable(_) => Section::Variables,
        }
    }
}

#[derive(Debug, Default)]
pub struct SettingsState {
    pub list: Scroller,
    /// The sections closed over their lines. They start open.
    pub closed: BTreeSet<Section>,
}

#[derive(Debug, Default)]
pub struct ReposState {
    /// None until the first check lands.
    pub data: Option<(Vec<Incoming>, Vec<Outgoing>)>,
    pub schedule: Option<schedule::Status>,
}

impl ReposState {
    pub fn incoming(&self, root: &str) -> Option<&Incoming> {
        self.data.as_ref()?.0.iter().find(|repo| repo.root == root)
    }

    pub fn outgoing(&self, root: &str) -> Option<&Outgoing> {
        self.data.as_ref()?.1.iter().find(|repo| repo.root == root)
    }

    /// Commits no repo has pulled yet, over every repo.
    pub fn incoming_commits(&self) -> usize {
        self.data.as_ref().map_or(0, |(incoming, _)| {
            incoming.iter().map(|repo| repo.commits.len()).sum()
        })
    }
}

// ----- helpers --------------------------------------------------------------

/// Whether a filter (`needle`, lower case) matches a package file's path.
fn in_path(entry: &Entry, needle: &str) -> bool {
    let path = entry.relative.display().to_string();
    path.to_lowercase().contains(needle)
}

/// What stands in for a secret variable's value anywhere it would be shown.
pub const MASKED: &str = "********";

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
