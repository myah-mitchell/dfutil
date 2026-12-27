//! Application state, keys, and mouse handling. Nothing here touches the
//! terminal: [`App::handle_key`], [`App::handle_mouse`], and
//! [`App::on_event`] are plain state transitions, and the event loop in
//! `mod.rs` carries out the [`Effect`]s they return.

use super::input::{self, Field, FieldKind, Form, FormEvent, FormKind, Input};
use super::job::{JobContext, JobEvent, JobOutput, JobRequest};
use super::mouse::{Hit, HitMap, Scroll};
use super::preview::{self, Preview};
use super::state::*;
use crate::config::{
    BuildMode, PresetDef, PullMode, StartTab, ToolDef, ToolKind, VarDef, VarDetail, is_valid_name,
};
use crate::deploy::template::{self, Vars};
use crate::deploy::{self, Change, Edited, Entry, Item};
use crate::fonts::Font;
use crate::gitops::SyncResult;
use crate::ops::{self, ApplyReport, Session};
use crate::plan::{Action, Notes, Plan, ToolRow};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::cell::{Cell, RefCell, RefMut};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Lines kept in the log.
const LOG_CAP: usize = 1000;
/// Rows moved by Page Up and Page Down.
const PAGE: usize = 10;
/// Lines the scroll wheel moves a scrollable pane.
const WHEEL: usize = 3;
/// Two clicks on a line this close together are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Field positions in the add-tool form.
pub const F_NAME: usize = 0;
pub const F_KIND: usize = 1;
pub const F_REPO: usize = 2;
pub const F_PIN: usize = 3;
pub const F_CRATE: usize = 4;
pub const F_ASSET: usize = 5;
pub const F_BINS: usize = 6;
pub const F_CATEGORY: usize = 7;
pub const F_DESCRIPTION: usize = 8;
pub const F_INSTALL_NOW: usize = 9;

/// Kinds offered by the add-tool form. `script` tools need install commands
/// the form has no room for, so they stay a hand edit of `dfutil.toml`.
const KIND_CHOICES: [&str; 5] = ["auto", "github", "cargo", "npm", "uv"];

/// What the event loop must do after a key or an event.
#[derive(Debug)]
pub enum Effect {
    None,
    Quit,
    /// Run this job on a worker thread. The app has already marked it running.
    Start(JobRequest),
    /// Hand the terminal to the user's editor on this file, then call
    /// [`App::after_edit`].
    Edit(PathBuf),
}

/// A yes/no dialog. Without a request it only shows information.
#[derive(Debug)]
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    /// Which button Enter presses. It starts on No, so Enter alone never
    /// runs anything.
    pub yes: bool,
    pub request: Option<JobRequest>,
    /// What Yes does when it isn't a job.
    pub then: Option<Then>,
}

impl Confirm {
    /// Whether the dialog asks something, so it has a Yes and a No.
    pub fn asks(&self) -> bool {
        self.request.is_some() || self.then.is_some()
    }
}

/// What a confirmed dialog does at once, without a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Then {
    /// Takes a variable out of the main repo's config and this host's.
    RemoveVar(String),
    /// Saves a choice for a setting, by its place among the choices.
    Choose(Setting, usize),
}

#[derive(Debug)]
pub enum Modal {
    Help {
        scroll: usize,
    },
    /// The full log. `None` follows the newest line.
    Log {
        scroll: Option<usize>,
    },
    Confirm(Confirm),
    Form(Form),
    Fonts(FontPicker),
    Menu(Menu),
}

/// What choosing a menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// Press this key, as if the menu had never opened.
    Key(KeyCode),
    /// Send this key to an area, whatever line the cursor is on.
    Area(Panel, KeyCode),
    /// Show this tab.
    Tab(Tab),
    /// Save a choice for a setting, by its place among the choices.
    Choose(Setting, usize),
    /// Roll the tool under the cursor back to one of the versions it
    /// kept, by its place among them.
    RollBack(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub keys: String,
    pub label: String,
    pub run: Run,
}

/// A list of actions to choose from: the ones for a line, or with a
/// `filter`, a search over every action there is.
#[derive(Debug)]
pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
    pub list: Scroller,
    pub filter: Option<Input>,
    /// The cell to open beside: the pointer, or the selected line. Without
    /// one the menu sits in the middle of the screen.
    pub at: Option<(u16, u16)>,
}

impl Menu {
    /// The items the filter leaves, as indexes into `items`.
    pub fn shown(&self) -> Vec<usize> {
        let needle = self
            .filter
            .as_ref()
            .map(|filter| filter.text().to_lowercase())
            .unwrap_or_default();
        (0..self.items.len())
            .filter(|index| self.items[*index].label.to_lowercase().contains(&needle))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub text: String,
    pub error: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Error,
}

/// The message in the job strip; cleared by the next key press or click.
#[derive(Clone, Debug)]
pub struct StatusMessage {
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug)]
pub struct RunningJob {
    pub label: String,
    pub started: Instant,
    /// The newest log line, shown beside the spinner.
    pub last_line: Option<String>,
    /// Reload the session and refresh these views when the job ends.
    reload: bool,
    after: Vec<JobRequest>,
    /// Whether this was the version lookup, whose failure the Tools area shows.
    is_plan: bool,
}

/// A key chip in the hint bar, or a button in the detail pane. Clicking one
/// presses its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub keys: &'static str,
    pub code: KeyCode,
    pub label: String,
    pub primary: bool,
}

fn button(keys: &'static str, code: KeyCode, label: impl Into<String>) -> Button {
    Button {
        keys,
        code,
        label: label.into(),
        primary: false,
    }
}

fn primary(keys: &'static str, code: KeyCode, label: impl Into<String>) -> Button {
    Button {
        primary: true,
        ..button(keys, code, label)
    }
}

/// The button that opens or closes a line. Its key is an arrow, so Enter
/// can tell it from an action and press it without asking.
fn open_button(open: bool, what: &str) -> Button {
    if open {
        primary("←", KeyCode::Left, format!("Close{what}"))
    } else {
        primary("→", KeyCode::Right, format!("Open{what}"))
    }
}

/// The actions of an area that don't depend on the line the cursor is on.
pub fn area_commands(panel: Panel) -> Vec<Button> {
    match panel {
        Panel::Tools => vec![
            button("g", KeyCode::Char('g'), "Change the grouping"),
            button("n", KeyCode::Char('n'), "New tool"),
            button("m", KeyCode::Char('m'), "Mark or clear every shown tool"),
            button("R", KeyCode::Char('R'), "Look up versions again"),
        ],
        Panel::Presets => vec![button(
            "n",
            KeyCode::Char('n'),
            "New preset from marked tools",
        )],
        Panel::Dotfiles => vec![
            button("d", KeyCode::Char('d'), "Deploy"),
            button("c", KeyCode::Char('c'), "Capture edits"),
            button("P", KeyCode::Char('P'), "New package"),
            button("n", KeyCode::Char('n'), "New file"),
            button("A", KeyCode::Char('A'), "Adopt a file"),
            button("p", KeyCode::Char('p'), "Next palette"),
            button("f", KeyCode::Char('f'), "Pick a font"),
            button("R", KeyCode::Char('R'), "Check again"),
        ],
        Panel::Settings => vec![
            button("s", KeyCode::Char('s'), "Sync now"),
            button("R", KeyCode::Char('R'), "Check again"),
            button("n", KeyCode::Char('n'), "New variable"),
        ],
    }
}

/// A file preview and what it was made from, to tell when it is out of date.
struct CachedPreview {
    source: PathBuf,
    /// The file's modification time and size when it was read.
    stamp: Option<(SystemTime, u64)>,
    /// What a template was rendered with; `None` for a file's source.
    vars: Option<Result<Vars, String>>,
    preview: Preview,
}

/// A line that stands for one file's change: what a deploy would do at a
/// target, or what capturing an edit would do to a template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeLine {
    /// By its place in the last deploy preview's items.
    Deploy(usize),
    /// By its place among the files edited in place.
    Edited(usize),
}

/// When a file was last modified, and its size.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// What a change's preview was made from, to tell when it is out of date.
#[derive(PartialEq)]
struct ChangeSource {
    line: ChangeLine,
    target: PathBuf,
    /// What a deploy would do there; `None` for an edit to capture.
    change: Option<Change>,
    /// The files read: what is at the target, what goes there, and the
    /// deploy state.
    stamps: [Stamp; 3],
    vars: Result<Vars, String>,
}

struct CachedChange {
    source: ChangeSource,
    preview: Preview,
}

/// The release notes last drawn and what they were laid out for.
struct CachedNotes {
    tool: String,
    width: usize,
    preview: Preview,
}

/// What the detail pane shows under the detail, in a pane tall enough.
#[derive(Clone, Copy)]
pub enum Lower<'a> {
    /// A preview of the package file the cursor is on.
    File(&'a Entry),
    /// The release notes of the update waiting for the tool the cursor is
    /// on.
    Notes(&'a ToolRow),
    /// What the change on the cursor's line does to its file.
    Change(ChangeLine),
}

pub struct App {
    pub session: Session,
    pub tab: Tab,
    /// The area the tab shows as a tree, whose cursor the tree's is. On
    /// the To do tab, the area of the tab shown before it.
    pub focus: Panel,
    /// The tree's scroll offset. Its cursor is the cursor of `focus`.
    pub tree: Scroller,
    /// The To do tab's cursor.
    pub todo: Scroller,
    /// The text that narrows the tree to matching lines.
    pub filter: Input,
    pub filtering: bool,
    pub tools: ToolsState,
    pub presets: PresetsState,
    pub dotfiles: DotfilesState,
    pub settings: SettingsState,
    pub repos: ReposState,
    pub modal: Option<Modal>,
    pub log: VecDeque<LogLine>,
    pub status: Option<StatusMessage>,
    pub job: Option<RunningJob>,
    pub quit_armed: bool,
    /// Set when reading the config again found problems it didn't have, so
    /// they are said once the event that read it is done with the status.
    problems_appeared: bool,
    /// Animation frame for the running-job indicator.
    pub frame: usize,
    pub detail_scroll: usize,
    /// Set while the detail pane has the arrow keys in place of the tree.
    pub detail_focus: bool,
    /// The cell under the mouse pointer, for the hover highlight.
    pub hover: Option<(u16, u16)>,
    /// The last left click, to tell a double click.
    pub last_click: Option<(Hit, Instant)>,
    /// The scrollbar being dragged.
    drag: Option<Scroll>,
    /// The last scroll position the detail pane can use, set by the renderer.
    pub detail_max: Cell<usize>,
    /// The last scroll position the open dialog can use, set by the renderer.
    pub modal_max: Cell<usize>,
    /// The selection the detail pane was showing, so a new one starts at the top.
    detail_for: String,
    pub hits: HitMap,
    /// Every declared package's files, read when the session loads so the
    /// trees don't walk the repo on each frame.
    pub package_files: BTreeMap<String, Vec<Entry>>,
    /// The file this host deploys at each target. Two packages may hold a
    /// file for the same target, on hosts that take one or the other.
    deployed_files: BTreeMap<PathBuf, Entry>,
    /// The editor command, from `$VISUAL` or else `$EDITOR`.
    pub editor: Option<String>,
    /// Set to preview a template as the file it renders to, not its source.
    pub preview_rendered: bool,
    /// Whether the detail pane is tall enough to preview a file under the
    /// detail, set by the renderer. It depends on the pane and not on the
    /// line, so it still holds when a click moves the cursor and opens a
    /// menu before the next frame. Without room there is nothing for `v`
    /// to flip.
    pub preview_room: Cell<bool>,
    /// The preview last drawn, so a file is read once and highlighted only
    /// as far as it has been scrolled.
    preview: RefCell<Option<CachedPreview>>,
    /// The release notes last drawn, so they are wrapped once for a width
    /// and highlighted only as far as they have been scrolled.
    notes: RefCell<Option<CachedNotes>>,
    /// The change last drawn, so its files are read and compared once.
    change: RefCell<Option<CachedChange>>,
    /// The To do lines closed over their files. They start open.
    pub todo_closed: BTreeSet<TodoGroup>,
    /// Read-only refreshes waiting for the worker to be free.
    wanted: VecDeque<JobRequest>,
}

impl App {
    pub fn new(session: Session) -> Self {
        let host = &session.workspace.host;
        let tab = Tab::starting(host.start_tab.unwrap_or_default());
        let grouping = Grouping::starting(host.tools_group.unwrap_or_default());
        let mut app = Self {
            session,
            tab,
            focus: tab.panel().unwrap_or(Panel::Tools),
            tree: Scroller::default(),
            todo: Scroller::default(),
            filter: Input::default(),
            filtering: false,
            tools: ToolsState {
                grouping,
                ..ToolsState::default()
            },
            presets: PresetsState::default(),
            dotfiles: DotfilesState::default(),
            settings: SettingsState::default(),
            repos: ReposState::default(),
            modal: None,
            log: VecDeque::new(),
            status: None,
            job: None,
            quit_armed: false,
            problems_appeared: false,
            frame: 0,
            detail_scroll: 0,
            detail_focus: false,
            hover: None,
            last_click: None,
            drag: None,
            detail_max: Cell::new(0),
            modal_max: Cell::new(0),
            detail_for: String::new(),
            hits: HitMap::default(),
            package_files: BTreeMap::new(),
            deployed_files: BTreeMap::new(),
            editor: ["VISUAL", "EDITOR"]
                .into_iter()
                .filter_map(|name| std::env::var(name).ok())
                .find(|command| !command.trim().is_empty()),
            preview_rendered: false,
            preview_room: Cell::new(false),
            change: RefCell::new(None),
            todo_closed: BTreeSet::new(),
            preview: RefCell::new(None),
            notes: RefCell::new(None),
            wanted: VecDeque::new(),
        };
        app.refresh_package_files();
        app.want(JobRequest::LoadPlan);
        app.want(JobRequest::LoadDotfiles);
        app.want(JobRequest::LoadSchedule);
        app.want(JobRequest::LoadSync);
        let notes = app.session.workspace.notes.clone();
        for note in notes {
            app.log_line(format!("note: {note}"));
        }
        // A config that has a problem is the first thing to see.
        if !app.session.workspace.problems.is_empty() {
            app.show_problems();
            app.report_problems();
        }
        app
    }

    pub fn context(&self) -> JobContext {
        JobContext::from_session(&self.session)
    }

    // ----- log and status -------------------------------------------------

    pub fn log_line(&mut self, text: impl AsRef<str>) {
        self.push_log(text.as_ref(), false);
    }

    pub fn log_error(&mut self, text: impl AsRef<str>) {
        self.push_log(text.as_ref(), true);
    }

    fn push_log(&mut self, text: &str, error: bool) {
        for line in text.lines() {
            if self.log.len() >= LOG_CAP {
                self.log.pop_front();
            }
            self.log.push_back(LogLine {
                text: clean(line),
                error,
            });
        }
    }

    fn say(&mut self, text: impl Into<String>, tone: Tone) {
        self.status = Some(StatusMessage {
            text: clean(&text.into()),
            tone,
        });
    }

    fn info(&mut self, text: impl Into<String>) {
        self.say(text, Tone::Info);
    }

    /// An error message in the job strip and the log.
    fn fail(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.log_error(&text);
        self.say(text.lines().next().unwrap_or(""), Tone::Error);
    }

    // ----- jobs -----------------------------------------------------------

    /// Queues a read-only refresh for when the worker is free.
    pub fn want(&mut self, request: JobRequest) {
        let kind = std::mem::discriminant(&request);
        if !self
            .wanted
            .iter()
            .any(|queued| std::mem::discriminant(queued) == kind)
        {
            self.wanted.push_back(request);
        }
    }

    /// Starts the next queued refresh if no job is running.
    pub fn pump(&mut self) -> Effect {
        if self.job.is_some() {
            return Effect::None;
        }
        match self.wanted.pop_front() {
            Some(request) => self.begin(request),
            None => Effect::None,
        }
    }

    /// Starts a user-requested job, or refuses it while another runs.
    fn start(&mut self, request: JobRequest) -> Effect {
        if self.refuse_if_busy() {
            return Effect::None;
        }
        if let Some(refused) = self.refusal(&request) {
            self.fail(refused);
            return Effect::None;
        }
        self.begin(request)
    }

    fn refuse_if_busy(&mut self) -> bool {
        let Some(job) = &self.job else { return false };
        let message = format!(
            "busy: {} is still running; try again when it finishes",
            job.label
        );
        self.fail(message);
        true
    }

    fn begin(&mut self, request: JobRequest) -> Effect {
        let mut after = Vec::new();
        if request.mutates() {
            after.push(JobRequest::LoadPlan);
            after.push(JobRequest::LoadDotfiles);
            after.push(JobRequest::LoadSync);
        }
        let label = request.label();
        self.log_line(format!("> {label}"));
        self.job = Some(RunningJob {
            label,
            started: Instant::now(),
            last_line: None,
            reload: request.mutates(),
            after,
            is_plan: matches!(request, JobRequest::LoadPlan),
        });
        Effect::Start(request)
    }

    /// Applies a message from the worker.
    pub fn on_event(&mut self, event: JobEvent) {
        match event {
            JobEvent::Log(line) => {
                if let Some(job) = &mut self.job {
                    job.last_line = Some(clean(&line));
                }
                self.log_line(line);
            }
            JobEvent::Done(result) => {
                let job = self.job.take();
                let label = job.as_ref().map(|job| job.label.clone());
                match result {
                    Ok(output) => self.apply_output(output, label.as_deref()),
                    Err(error) => {
                        if let Some(job) = &job {
                            if job.is_plan {
                                self.tools.error = Some(error.clone());
                            }
                            self.fail(format!("{} failed: {error}", job.label));
                        } else {
                            self.fail(error);
                        }
                    }
                }
                if let Some(job) = job {
                    if job.reload {
                        self.reload_session();
                    }
                    for request in job.after {
                        self.want(request);
                    }
                }
            }
        }
        self.settle();
    }

    fn reload_session(&mut self) {
        if let Err(error) = self.reload_config() {
            self.fail(format!("reloading the config failed: {error}"));
        }
    }

    /// Closes a menu that lists choices by their place in a list that has
    /// since been read again, so a choice can't land on its neighbor.
    fn close_menu_of(&mut self, stale: impl Fn(&Run) -> bool) {
        if let Some(Modal::Menu(menu)) = &self.modal
            && menu.items.iter().any(|item| stale(&item.run))
        {
            self.modal = None;
        }
    }

    /// Makes a change that moves lines around, keeping each area's cursor
    /// on the line it was on.
    fn keeping_cursors(&mut self, change: impl FnOnce(&mut Self)) {
        let tool = self.tool_anchor();
        let preset = self.current_preset_item();
        let dot = self.current_dot();
        let setting = self.current_settings_row();
        change(self);
        self.restore_tool_anchor(tool);
        // A line that went away with its parent closed leaves the cursor
        // on the parent.
        if let Some(DotRow::File { package, .. }) = &dot {
            self.select_dot(Some(&format!("package:{package}")));
        }
        self.select_dot(dot.map(|row| row.key()).as_deref());
        if let Some(item) = preset {
            let items = self.preset_items();
            let same = items.iter().position(|other| other.key() == item.key());
            let parent = items
                .iter()
                .position(|other| other.depth() == 0 && other.preset() == item.preset());
            if let Some(index) = same.or(parent) {
                self.presets.list.cursor = index;
            }
        }
        if let Some(row) = setting {
            self.select_settings_row(&row);
        }
        self.clamp_lists();
    }

    /// Reads the files of every declared package from the content repos.
    fn refresh_package_files(&mut self) {
        let workspace = &self.session.workspace;
        let declared: BTreeSet<String> = workspace.config.packages.keys().cloned().collect();
        let mut files: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
        // A package that can't be read is reported by the deploy preview.
        let deployed = deploy::collect(workspace, &self.session.selection.packages);
        match deploy::collect(workspace, &declared) {
            Ok(entries) => {
                for entry in entries.into_values() {
                    files.entry(entry.package.clone()).or_default().push(entry);
                }
            }
            Err(error) => self.log_error(format!("reading the packages failed: {error:#}")),
        }
        for entries in files.values_mut() {
            entries.sort_by(|left, right| left.relative.cmp(&right.relative));
        }
        self.package_files = files;
        self.deployed_files = deployed.unwrap_or_default();
    }

    fn clamp_lists(&mut self) {
        for panel in Panel::ALL {
            let len = self.panel_len(panel);
            self.panel_list(panel).clamp(len);
        }
    }

    fn apply_output(&mut self, output: JobOutput, label: Option<&str>) {
        match output {
            JobOutput::Plan { plan, notes } => {
                let errors = plan.errors().count();
                if errors > 0 {
                    self.log_error(format!(
                        "{errors} tool(s) could not be looked up (see Needs attention)"
                    ));
                }
                self.set_plan(plan, notes);
            }
            JobOutput::Dotfiles {
                items,
                edited,
                problems,
            } => {
                for problem in &problems {
                    self.log_error(problem);
                }
                let tool = self.tool_anchor();
                // The first read leaves the cursor at the top; later ones
                // keep it on its line as changes come and go above it.
                let dot = self
                    .dotfiles
                    .items
                    .as_ref()
                    .and_then(|_| self.current_dot())
                    .map(|row| row.key());
                self.refresh_package_files();
                self.dotfiles.items = Some(items);
                self.dotfiles.edited = edited;
                self.dotfiles.problems = problems;
                // A change drawn from what was listed before is out of date
                // even when no file it read has changed since.
                *self.change.get_mut() = None;
                self.restore_tool_anchor(tool);
                self.select_dot(dot.as_deref());
                let len = self.dot_rows().len();
                self.dotfiles.list.clamp(len);
            }
            JobOutput::Sync { incoming, outgoing } => {
                self.repos.data = Some((incoming, outgoing));
                let len = self.settings_rows().len();
                self.settings.list.clamp(len);
            }
            JobOutput::Schedule(status) => self.repos.schedule = Some(status),
            JobOutput::Report(report) => self.show_report(&report, label.unwrap_or("job")),
            JobOutput::Deployed(items) => {
                let (lines, errors) = deploy_summary(&items);
                let changed = lines.len();
                for line in lines {
                    self.log_line(line);
                }
                if errors > 0 {
                    self.fail(format!(
                        "deploy finished with {errors} error(s); press L for the log"
                    ));
                } else {
                    self.say("✓ dotfiles deployed", Tone::Success);
                    if changed == 0 {
                        self.say("✓ dotfiles deployed, nothing changed", Tone::Success);
                    }
                }
            }
            JobOutput::Captured(edited) => {
                let mut problems = 0;
                for edit in &edited {
                    match &edit.problem {
                        None => self.log_line(format!(
                            "captured {} into {}",
                            edit.target.display(),
                            edit.template.display()
                        )),
                        Some(problem) => {
                            problems += 1;
                            self.log_error(format!("{}: {problem}", edit.target.display()));
                        }
                    }
                }
                if problems > 0 {
                    self.fail(format!("{problems} edit(s) could not be captured"));
                } else {
                    self.say(
                        format!("✓ captured {} edited file(s)", edited.len()),
                        Tone::Success,
                    );
                }
            }
            JobOutput::Message(text) => {
                self.log_line(&text);
                self.say(format!("✓ {text}"), Tone::Success);
            }
        }
    }

    fn show_report(&mut self, report: &ApplyReport, label: &str) {
        let mut done: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut failed = 0;
        for outcome in &report.tools {
            let line = format!(
                "{}: {} {}{}",
                outcome.name,
                action_label(outcome.action),
                if outcome.ok { "ok" } else { "FAILED" },
                if outcome.message.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", outcome.message)
                }
            );
            if outcome.ok {
                *done.entry(past_tense(outcome.action)).or_default() += 1;
                self.log_line(line);
            } else {
                failed += 1;
                self.log_error(line);
            }
        }
        for error in &report.resolve_errors {
            self.log_error(format!("could not look up {error}"));
        }
        let (lines, _) = deploy_summary(&report.dotfiles);
        for line in lines {
            self.log_line(line);
        }
        for sync in &report.sync {
            let line = format!("sync {}: {}", sync.root, ops::describe_sync(sync));
            if matches!(
                sync.result,
                SyncResult::RolledBack { .. } | SyncResult::Failed { .. }
            ) {
                self.log_error(line);
            } else {
                self.log_line(line);
            }
        }
        for note in &report.notes {
            self.log_line(format!("note: {note}"));
        }
        let counts: Vec<String> = done
            .iter()
            .map(|(verb, count)| format!("{count} {verb}"))
            .collect();
        let summary = if counts.is_empty() {
            String::new()
        } else {
            format!(": {}", counts.join(", "))
        };
        if report.failed() {
            let failures = failed + report.resolve_errors.len();
            self.fail(format!(
                "{label} finished with {} failure(s){summary}; press L for the log",
                failures.max(1)
            ));
        } else if report.changed() {
            self.say(format!("✓ {label}: done{summary}"), Tone::Success);
        } else {
            self.say(format!("✓ {label}: done, nothing changed"), Tone::Success);
        }
    }

    // ----- derived views ----------------------------------------------------

    /// Presets in effect on this host, including ones pulled in by `extends`.
    pub fn active_presets(&self) -> BTreeSet<String> {
        let workspace = &self.session.workspace;
        crate::selection::expand_presets(&workspace.host.presets, &workspace.config.presets)
            .into_iter()
            .collect()
    }

    /// The filter text, lower case, as the lists match it.
    fn needle(&self) -> String {
        self.filter.text().to_lowercase()
    }

    pub fn tool_items(&self) -> Vec<ToolItem> {
        let config = &self.session.workspace.config;
        self.tools.items(
            &self.needle(),
            &config.tools,
            &config.presets,
            &self.active_presets(),
            &self.package_files,
            &self.package_names(),
        )
    }

    pub fn current_item(&self) -> Option<ToolItem> {
        self.tool_items().get(self.tools.list.cursor).cloned()
    }

    /// The highlighted tool, or the tool the highlighted line sits under.
    pub fn current_tool(&self) -> Option<&ToolRow> {
        match self.current_item()? {
            ToolItem::Tool(index) => self.tools.rows().get(index),
            ToolItem::Header { .. }
            | ToolItem::Package { .. }
            | ToolItem::File { tool: None, .. } => None,
            ToolItem::Group { tool, .. }
            | ToolItem::File {
                tool: Some(tool), ..
            }
            | ToolItem::Binary { tool, .. }
            | ToolItem::Requires { tool, .. } => self.tools.row(&tool),
        }
    }

    /// The open-state key of a line that can be opened or closed, and
    /// whether it is open. Tools count only when they have something to
    /// show under them, and the groups of tools only without a filter,
    /// which holds every one open. A line the filter holds open for what
    /// it found there doesn't count either.
    fn tool_node(&self, item: &ToolItem) -> Option<(String, bool)> {
        match item {
            ToolItem::Header { .. } if !self.filter.is_empty() => None,
            ToolItem::Header { key, open, .. } => Some((key.clone(), *open)),
            ToolItem::Group { pinned: true, .. } | ToolItem::Package { pinned: true, .. } => None,
            ToolItem::Group {
                tool, part, open, ..
            } => Some((ToolItem::group_key(tool, *part), *open)),
            ToolItem::Package { name, open, .. } => Some((ToolItem::package_key(name), *open)),
            ToolItem::Tool(index) => {
                let (key, open, pinned) = self.tool_state(*index)?;
                (!pinned).then_some((key, open))
            }
            ToolItem::File { .. } | ToolItem::Binary { .. } | ToolItem::Requires { .. } => None,
        }
    }

    /// For the tool on line `index` of the plan, when it has config files,
    /// binaries, or required tools to show: its open-state key, whether it
    /// is open, and whether the filter is what holds it open.
    fn tool_state(&self, index: usize) -> Option<(String, bool, bool)> {
        let name = &self.tools.rows().get(index)?.name;
        let tool = self.session.workspace.config.tools.get(name)?;
        if tool.packages.is_empty() && tool.bins.is_empty() && tool.requires.is_empty() {
            return None;
        }
        let key = ToolItem::tool_key(name);
        let pinned = ToolsState::found_under(tool, &self.package_files, &self.needle());
        let open = pinned || self.tools.is_open(&key);
        Some((key, open, pinned))
    }

    /// Whether the tool on line `index` of the plan can be opened, and is.
    pub fn tool_open(&self, index: usize) -> Option<bool> {
        self.tool_state(index).map(|(_, open, _)| open)
    }

    /// Marked tool names, or the highlighted one when nothing is marked.
    pub fn tool_targets(&self) -> Vec<String> {
        if self.tools.marked.is_empty() {
            self.current_tool()
                .map(|row| vec![row.name.clone()])
                .unwrap_or_default()
        } else {
            self.tools.marked.iter().cloned().collect()
        }
    }

    fn tool_anchor(&self) -> Option<ToolAnchor> {
        let item = self.current_item()?;
        Some(ToolsState::anchor(&item, self.tools.rows()))
    }

    /// Puts the cursor back on `anchor` after the list changed, or on the
    /// header of the group it disappeared into.
    fn restore_tool_anchor(&mut self, anchor: Option<ToolAnchor>) {
        let items = self.tool_items();
        if let Some(anchor) = anchor
            && let Some(index) = ToolsState::find(&items, self.tools.rows(), &anchor)
        {
            self.tools.list.cursor = index;
        }
        self.tools.list.clamp(items.len());
    }

    /// Puts the Tools cursor on `anchor`, opening the group it is in when
    /// that group is closed. False when the tree has no such line.
    fn reveal_tool_line(&mut self, anchor: &ToolAnchor) -> bool {
        let closed: Vec<String> = self
            .tool_items()
            .into_iter()
            .filter_map(|item| match item {
                ToolItem::Header {
                    key, open: false, ..
                } => Some(key),
                _ => None,
            })
            .collect();
        // As the tree stands, then with each closed group opened in turn.
        for key in std::iter::once(None).chain(closed.into_iter().map(Some)) {
            let before = key
                .as_ref()
                .map(|key| self.tools.open.insert(key.clone(), true));
            let items = self.tool_items();
            if let Some(index) = ToolsState::find(&items, self.tools.rows(), anchor) {
                self.tools.list.cursor = index;
                return true;
            }
            match (key, before) {
                (Some(key), Some(Some(open))) => self.tools.open.insert(key, open),
                (Some(key), _) => self.tools.open.remove(&key),
                (None, _) => None,
            };
        }
        false
    }

    fn set_plan(&mut self, plan: Plan, notes: BTreeMap<String, Notes>) {
        let item = self.current_item();
        let anchor = self.tool_anchor();
        self.tools
            .marked
            .retain(|marked| plan.rows.iter().any(|row| &row.name == marked));
        self.tools.plan = Some(plan);
        self.close_menu_of(|run| matches!(run, Run::RollBack(_)));
        self.tools.notes = notes;
        *self.notes.borrow_mut() = None;
        self.tools.error = None;
        self.restore_tool_anchor(anchor.clone());
        // The tools a plan lists decide where a package's files are: under
        // a tool, or among the other dotfiles. The cursor follows a package
        // that moved.
        let (package, file) = match item {
            Some(ToolItem::Package { name, .. }) => (name, None),
            Some(ToolItem::File { package, index, .. }) => (package, Some(index)),
            _ => return,
        };
        if self.tool_anchor() != anchor {
            self.reveal_package(&package, file);
        }
    }

    pub fn preset_names(&self) -> Vec<String> {
        self.session
            .workspace
            .config
            .presets
            .keys()
            .cloned()
            .collect()
    }

    pub fn preset_items(&self) -> Vec<PresetItem> {
        self.presets
            .items(&self.session.workspace.config.presets, &self.needle())
    }

    pub fn current_preset_item(&self) -> Option<PresetItem> {
        self.preset_items().get(self.presets.list.cursor).cloned()
    }

    /// The highlighted preset, or the preset the highlighted line sits under.
    pub fn current_preset(&self) -> Option<String> {
        self.current_preset_item()
            .map(|item| item.preset().to_string())
    }

    pub fn palette_names(&self) -> Vec<String> {
        self.session.workspace.palettes.keys().cloned().collect()
    }

    pub fn var_names(&self) -> Vec<String> {
        self.session.workspace.config.vars.keys().cloned().collect()
    }

    pub fn package_names(&self) -> Vec<String> {
        let packages = &self.session.workspace.config.packages;
        packages.keys().cloned().collect()
    }

    /// The tool whose lines hold `package`: the first tool in the tools
    /// list that brings it along. `None` for a package no listed tool
    /// brings, which has a line of its own among the other dotfiles.
    fn package_tool(&self, package: &str) -> Option<&str> {
        let tools = &self.session.workspace.config.tools;
        self.tools
            .rows()
            .iter()
            .find(|row| {
                tools
                    .get(&row.name)
                    .is_some_and(|tool| tool.packages.iter().any(|name| name == package))
            })
            .map(|row| row.name.as_str())
    }

    pub fn dot_rows(&self) -> Vec<DotRow> {
        self.dotfiles.rows(
            DotSources {
                home: &self.session.workspace.paths.home,
                packages: &self.package_names(),
                deployed: &self.session.selection.packages,
                files: &self.package_files,
                has_palettes: !self.session.workspace.palettes.is_empty(),
            },
            &self.needle(),
        )
    }

    /// The lines of the Settings tab: each section, and under an open one
    /// its config problems, repos, options, or template variables. A filter leaves the
    /// lines it matches, under sections it holds open.
    pub fn settings_rows(&self) -> Vec<SettingsRow> {
        let needle = self.needle();
        let filtering = !needle.is_empty();
        let named = |name: &str| name.to_lowercase().contains(&needle);
        let roots = &self.session.workspace.roots;
        let problems = &self.session.workspace.problems;
        let mut rows = Vec::new();
        for section in Section::ALL {
            let lines: Vec<SettingsRow> = match section {
                Section::Problems => (0..problems.len())
                    .filter(|index| named(&problems[*index].message))
                    .map(SettingsRow::Problem)
                    .collect(),
                Section::Repos => (0..roots.len())
                    .filter(|index| named(&roots[*index].name))
                    .map(RepoRow::Root)
                    .chain("schedule".contains(&needle).then_some(RepoRow::Schedule))
                    .map(SettingsRow::Repo)
                    .collect(),
                Section::Options => Setting::ALL
                    .into_iter()
                    .filter(|setting| named(setting.label()))
                    .map(SettingsRow::Option)
                    .collect(),
                Section::Variables => self
                    .var_names()
                    .into_iter()
                    .filter(|name| named(name))
                    .map(SettingsRow::Variable)
                    .collect(),
            };
            // The Problems section is there only while something is wrong.
            if lines.is_empty() && (filtering || section == Section::Problems) {
                continue;
            }
            let open = filtering || !self.settings.closed.contains(&section);
            rows.push(SettingsRow::Section {
                section,
                count: lines.len(),
                open,
                pinned: filtering,
            });
            if open {
                rows.extend(lines);
            }
        }
        rows
    }

    pub fn current_settings_row(&self) -> Option<SettingsRow> {
        self.settings_rows().get(self.settings.list.cursor).cloned()
    }

    /// The template variable the cursor is on, by name.
    pub fn current_var(&self) -> Option<String> {
        match self.current_settings_row()? {
            SettingsRow::Variable(name) => Some(name),
            _ => None,
        }
    }

    pub fn current_setting(&self) -> Option<Setting> {
        match self.current_settings_row()? {
            SettingsRow::Option(setting) => Some(setting),
            _ => None,
        }
    }

    /// Puts the Settings cursor on `row`, or when its section is closed,
    /// on the section's line.
    fn select_settings_row(&mut self, row: &SettingsRow) {
        let section = row.section();
        let rows = self.settings_rows();
        let is_section = |other: &SettingsRow| matches!(other, SettingsRow::Section { section: own, .. } if *own == section);
        let same = rows
            .iter()
            .position(|other| other == row && !matches!(row, SettingsRow::Section { .. }));
        if let Some(index) = same.or_else(|| rows.iter().position(is_section)) {
            self.settings.list.cursor = index;
        }
    }

    /// Puts the Tools cursor where the tools tree has a package's files,
    /// opened, or on one of those files: under the tool that brings the
    /// package, or else on the package's own line among the other dotfiles.
    fn reveal_package(&mut self, package: &str, file: Option<usize>) {
        let line = match self.package_tool(package).map(str::to_string) {
            Some(tool) => {
                self.tools.open.insert(ToolItem::tool_key(&tool), true);
                let key = ToolItem::group_key(&tool, ToolPart::Files);
                self.tools.open.insert(key, true);
                match file {
                    Some(index) => format!("{tool}/{package}/{index}"),
                    None => format!("{tool}/{}", ToolPart::Files.label()),
                }
            }
            None => {
                self.tools.open.insert(ToolItem::package_key(package), true);
                match file {
                    Some(index) => format!("/{package}/{index}"),
                    None => format!("/{package}"),
                }
            }
        };
        self.reveal_tool_line(&ToolAnchor::Child(line));
    }

    /// Moves the cursor to a package's files: in the tools tree when the
    /// Tools tab is on screen and lists them, else on the Dotfiles tab.
    fn show_package(&mut self, package: &str) {
        if self.tab == Tab::Tools && self.tools.plan.is_some() {
            self.reveal_package(package, None);
        } else {
            self.show_tab(Tab::Dotfiles);
            self.open_package(package.to_string(), true);
        }
    }

    /// Puts the Dotfiles cursor on the line with this key, if it's there.
    fn select_dot(&mut self, key: Option<&str>) {
        let rows = self.dot_rows();
        if let Some(key) = key
            && let Some(index) = rows.iter().position(|row| row.key() == key)
        {
            self.dotfiles.list.cursor = index;
        }
        self.dotfiles.list.clamp(rows.len());
    }

    /// The package file a tree line stands for, in either tree.
    pub fn package_file(&self, package: &str, index: usize) -> Option<&Entry> {
        self.package_files.get(package)?.get(index)
    }

    /// The package file the cursor is on, which the detail pane previews.
    pub fn preview_entry(&self) -> Option<&Entry> {
        match self.tab.panel()? {
            Panel::Tools => match self.current_item()? {
                ToolItem::File { package, index, .. } => self.package_file(&package, index),
                _ => None,
            },
            Panel::Dotfiles => match self.current_dot()? {
                DotRow::File { package, index } => self.package_file(&package, index),
                _ => None,
            },
            Panel::Presets | Panel::Settings => None,
        }
    }

    /// The tool the cursor is on, when an update is waiting for it: the
    /// detail pane shows that update's release notes.
    fn notes_tool(&self) -> Option<&ToolRow> {
        if self.tab != Tab::Tools {
            return None;
        }
        let ToolItem::Tool(index) = self.current_item()? else {
            return None;
        };
        let row = self.tools.rows().get(index)?;
        row.update_waiting().map(|_| row)
    }

    /// The file change the cursor's line stands for, on the To do and
    /// Dotfiles tabs. A target a deploy fails on has nothing to compare.
    fn change_line(&self) -> Option<ChangeLine> {
        let line = match self.tab {
            Tab::Todo => match self.current_todo()? {
                TodoRow::Change(place) => ChangeLine::Deploy(place),
                TodoRow::EditedFile(place) => ChangeLine::Edited(place),
                _ => return None,
            },
            Tab::Dotfiles => match self.current_dot()? {
                DotRow::Change(place) => ChangeLine::Deploy(place),
                DotRow::Edited(place) => ChangeLine::Edited(place),
                _ => return None,
            },
            _ => return None,
        };
        let failed = matches!(line, ChangeLine::Deploy(place)
            if self.dotfiles.items.as_ref()?.get(place)?.change == Change::Error);
        (!failed).then_some(line)
    }

    /// What goes under the detail for the line the cursor is on.
    pub fn lower(&self) -> Option<Lower<'_>> {
        self.preview_entry()
            .map(Lower::File)
            .or_else(|| self.notes_tool().map(Lower::Notes))
            .or_else(|| self.change_line().map(Lower::Change))
    }

    /// What the change on `line` does to its file: the lines that change,
    /// or the reason there are none to show. The files behind it are read
    /// again only when one of them changes on disk, or a variable does.
    pub fn change_preview(&self, line: ChangeLine) -> RefMut<'_, Preview> {
        let workspace = &self.session.workspace;
        // A config that is bad names no secret variables, so a change read
        // while it loaded can't be shown with its secrets hidden.
        let known = !workspace.is_bad();
        let item = match line {
            ChangeLine::Deploy(place) if known => self
                .dotfiles
                .items
                .as_ref()
                .and_then(|items| items.get(place)),
            _ => None,
        };
        let edit = match line {
            ChangeLine::Edited(place) if known => self.dotfiles.edited.get(place),
            _ => None,
        };
        // The package file this host deploys at the target.
        let entry = item.and_then(|item| self.deployed_files.get(&item.target));
        let source = ChangeSource {
            line,
            target: match (item, edit) {
                (Some(item), _) => item.target.clone(),
                (None, Some(edit)) => edit.target.clone(),
                (None, None) => PathBuf::new(),
            },
            change: item.map(|item| item.change),
            stamps: match (entry, edit) {
                (_, Some(edit)) => [stamp(&edit.output), stamp(&edit.template), None],
                (entry, None) => [
                    item.and_then(|item| stamp(&item.target)),
                    entry.and_then(|entry| stamp(&entry.source)),
                    stamp(&workspace.paths.deploy_state),
                ],
            },
            vars: self.masked_vars(),
        };
        let mut cached = self.change.borrow_mut();
        if cached.as_ref().is_none_or(|cached| cached.source != source) {
            let preview = match (item, edit) {
                (Some(item), _) => {
                    // A state file that can't be read says nothing, and
                    // nothing is then taken to be free of secrets.
                    let state = crate::state::load(&workspace.paths.deploy_state);
                    let state = state.unwrap_or_default();
                    preview::load_change(workspace, &state, item, entry, &source.vars)
                }
                (None, Some(edit)) => preview::load_capture(workspace, edit),
                (None, None) => Preview::note("This change is no longer waiting."),
            };
            *cached = Some(CachedChange { source, preview });
        }
        RefMut::map(cached, |cached| {
            &mut cached.as_mut().expect("filled in above").preview
        })
    }

    /// The release notes of the update waiting for `row`'s tool, wrapped
    /// to `width` columns, or the reason there are none. They arrive with
    /// the plan, so drawing them reads nothing.
    pub fn release_notes(&self, row: &ToolRow, width: usize) -> RefMut<'_, Preview> {
        let mut cached = self.notes.borrow_mut();
        let current = cached
            .as_ref()
            .is_some_and(|cached| cached.tool == row.name && cached.width == width);
        if !current {
            let preview = match self.tools.notes.get(&row.name) {
                Some(Ok(notes)) => Preview::release_notes(notes, width),
                Some(Err(reason)) => Preview::note(reason),
                None => Preview::note("No release notes were looked up for this tool."),
            };
            *cached = Some(CachedNotes {
                tool: row.name.clone(),
                width,
                preview,
            });
        }
        RefMut::map(cached, |cached| {
            &mut cached.as_mut().expect("filled in above").preview
        })
    }

    /// Where the content repo with this name is checked out.
    fn root_path(&self, name: &str) -> Option<&Path> {
        let roots = &self.session.workspace.roots;
        let root = roots.iter().find(|root| root.name == name)?;
        Some(&root.path)
    }

    /// Whether a template's preview is on screen, to flip between its
    /// source and what it renders to.
    fn previews_template(&self) -> bool {
        self.preview_room.get() && self.preview_entry().is_some_and(|entry| entry.template)
    }

    /// The preview of `entry`: its source, or for a template with
    /// [`Self::preview_rendered`] set, what it renders to. The file is read
    /// again only when it changes on disk, or when a variable a rendered
    /// template could use does, so a preview is current after an edit
    /// without being rebuilt on every frame.
    pub fn preview(&self, entry: &Entry) -> RefMut<'_, Preview> {
        let stamp = std::fs::metadata(&entry.source)
            .ok()
            .and_then(|metadata| Some((metadata.modified().ok()?, metadata.len())));
        let vars = (self.preview_rendered && entry.template).then(|| self.masked_vars());
        let mut cached = self.preview.borrow_mut();
        let current = cached.as_ref().is_some_and(|cached| {
            cached.source == entry.source && cached.stamp == stamp && cached.vars == vars
        });
        if !current {
            *cached = Some(CachedPreview {
                source: entry.source.clone(),
                stamp,
                preview: preview::load(entry, self.root_path(&entry.root), vars.as_ref()),
                vars,
            });
        }
        RefMut::map(cached, |cached| {
            &mut cached.as_mut().expect("filled in above").preview
        })
    }

    /// The variables templates render with, each secret's value replaced by
    /// [`MASKED`], so a rendered preview can't put a secret on screen.
    fn masked_vars(&self) -> Result<Vars, String> {
        let workspace = &self.session.workspace;
        let mut vars = template::workspace_vars(workspace).map_err(|error| format!("{error:#}"))?;
        for (name, definition) in &workspace.config.vars {
            if definition.is_secret()
                && let Some(value) = vars.get_mut(name)
            {
                *value = MASKED.into();
            }
        }
        Ok(vars)
    }

    pub fn current_dot(&self) -> Option<DotRow> {
        self.dot_rows().get(self.dotfiles.list.cursor).cloned()
    }

    pub fn current_repo(&self) -> Option<RepoRow> {
        match self.current_settings_row()? {
            SettingsRow::Repo(row) => Some(row),
            _ => None,
        }
    }

    /// Identifies what the detail pane shows, so a new selection scrolls it
    /// back to the top.
    fn detail_key(&self) -> String {
        if self.tab == Tab::Todo {
            return format!("to do/{:?}", self.current_todo());
        }
        let which = match self.focus {
            Panel::Tools => format!("{:?}", self.tool_anchor()),
            Panel::Presets => format!("{:?}", self.current_preset_item()),
            Panel::Dotfiles => format!("{:?}", self.current_dot()),
            Panel::Settings => format!("{:?}", self.current_settings_row()),
        };
        format!("{:?}/{which}", self.focus)
    }

    fn settle(&mut self) {
        // Said last, over whatever the event said of its own success.
        if std::mem::take(&mut self.problems_appeared) {
            self.report_problems();
        }
        self.normalize();
        let key = self.detail_key();
        if key != self.detail_for {
            self.detail_for = key;
            self.detail_scroll = 0;
        }
    }

    // ----- keys -----------------------------------------------------------

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        let effect = self.key(key);
        self.settle();
        effect
    }

    fn key(&mut self, key: KeyEvent) -> Effect {
        let armed = std::mem::take(&mut self.quit_armed);
        self.status = None;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('c') {
            return self.request_quit(armed);
        }
        if let Some(modal) = self.modal.take() {
            return self.modal_key(modal, key);
        }
        if self.filtering {
            self.filter_key(key);
            return Effect::None;
        }
        if self.detail_focus && !control {
            let max = self.detail_max.get() as isize;
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => return self.scroll_detail(1),
                KeyCode::Up | KeyCode::Char('k') => return self.scroll_detail(-1),
                KeyCode::PageDown => return self.scroll_detail(PAGE as isize),
                KeyCode::PageUp => return self.scroll_detail(-(PAGE as isize)),
                KeyCode::Home => return self.scroll_detail(-max),
                KeyCode::End | KeyCode::Char('G') => return self.scroll_detail(max),
                KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc => {
                    self.detail_focus = false;
                    return Effect::None;
                }
                KeyCode::Right | KeyCode::Char('l') => return Effect::None,
                // Any other key acts on the tree's selection as usual.
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('d') if control => return self.scroll_detail(PAGE as isize),
            KeyCode::Char('u') if control => return self.scroll_detail(-(PAGE as isize)),
            _ if control => return Effect::None,
            KeyCode::Char('q') => return self.request_quit(armed),
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.clear_filter();
                } else if !self.tools.marked.is_empty() {
                    self.tools.marked.clear();
                    self.info("marks cleared");
                } else {
                    return self.request_quit(armed);
                }
            }
            KeyCode::Tab => self.show_tab(self.tab.next()),
            KeyCode::BackTab => self.show_tab(self.tab.prev()),
            KeyCode::Char(digit @ '1'..='5') => {
                self.show_tab(Tab::ALL[digit as usize - '1' as usize]);
            }
            KeyCode::Char('?') => self.modal = Some(Modal::Help { scroll: 0 }),
            KeyCode::Char('L') => self.modal = Some(Modal::Log { scroll: None }),
            KeyCode::Char('J') => return self.scroll_detail(1),
            KeyCode::Char('K') => return self.scroll_detail(-1),
            KeyCode::Char('v') if self.previews_template() => {
                self.preview_rendered = !self.preview_rendered;
            }
            KeyCode::Char('a') => return self.apply_all(),
            KeyCode::Char('U') => self.confirm_update(),
            KeyCode::Char(':') => self.open_search(),
            KeyCode::Char('/') => {
                // The To do tab has nothing to filter, so search the tools.
                if self.tab == Tab::Todo {
                    self.show_tab(Tab::Tools);
                }
                self.filtering = true;
            }
            KeyCode::Down | KeyCode::Char('j') => self.step(|at, _| at + 1),
            KeyCode::Up | KeyCode::Char('k') => self.step(|at, _| at.saturating_sub(1)),
            KeyCode::PageDown => self.step(|at, _| at + PAGE),
            KeyCode::PageUp => self.step(|at, _| at.saturating_sub(PAGE)),
            KeyCode::Home => self.step(|_, _| 0),
            KeyCode::End | KeyCode::Char('G') => self.step(|_, last| last),
            KeyCode::Enter => return self.enter(),
            _ => return self.line_key(key),
        }
        Effect::None
    }

    // ----- tabs and the tree ----------------------------------------------

    fn show_tab(&mut self, tab: Tab) {
        self.tab = tab;
        if let Some(panel) = tab.panel() {
            self.focus = panel;
        }
        self.detail_focus = false;
        self.filtering = false;
    }

    pub fn panel_len(&self, panel: Panel) -> usize {
        match panel {
            Panel::Tools => self.tool_items().len(),
            Panel::Presets => self.preset_items().len(),
            Panel::Dotfiles => self.dot_rows().len(),
            Panel::Settings => self.settings_rows().len(),
        }
    }

    fn panel_list(&mut self, panel: Panel) -> &mut Scroller {
        match panel {
            Panel::Tools => &mut self.tools.list,
            Panel::Presets => &mut self.presets.list,
            Panel::Dotfiles => &mut self.dotfiles.list,
            Panel::Settings => &mut self.settings.list,
        }
    }

    pub fn panel_cursor(&self, panel: Panel) -> usize {
        match panel {
            Panel::Tools => self.tools.list.cursor,
            Panel::Presets => self.presets.list.cursor,
            Panel::Dotfiles => self.dotfiles.list.cursor,
            Panel::Settings => self.settings.list.cursor,
        }
    }

    /// Moves the cursor of the tab's tree, or of the To do list. `target`
    /// gets where the cursor is and the last line, and says where it goes.
    fn step(&mut self, target: impl FnOnce(usize, usize) -> usize) {
        let Some(panel) = self.tab.panel() else {
            let last = self.todo_rows().len().saturating_sub(1);
            self.todo.cursor = target(self.todo.cursor.min(last), last).min(last);
            return;
        };
        let Some(last) = self.panel_len(panel).checked_sub(1) else {
            return;
        };
        let list = self.panel_list(panel);
        list.cursor = target(list.cursor.min(last), last).min(last);
    }

    /// Brings the cursors in line with what the tabs show, after anything
    /// that may have changed either.
    fn normalize(&mut self) {
        if let Some(panel) = self.tab.panel() {
            self.focus = panel;
        }
        self.clamp_lists();
        let rows = self.todo_rows().len();
        self.todo.clamp(rows);
    }

    /// Whether the line the cursor is on is open, when it can be opened or
    /// closed. One the filter pinned open can't.
    fn node_open(&self) -> Option<bool> {
        match self.focus {
            Panel::Tools => self
                .current_item()
                .and_then(|item| self.tool_node(&item))
                .map(|(_, open)| open),
            Panel::Presets => match self.current_preset_item() {
                Some(PresetItem::Preset {
                    open,
                    pinned: false,
                    ..
                }) => Some(open),
                _ => None,
            },
            Panel::Dotfiles => match self.current_dot() {
                Some(DotRow::Package {
                    open,
                    pinned: false,
                    ..
                }) => Some(open),
                _ => None,
            },
            Panel::Settings => match self.current_settings_row() {
                Some(SettingsRow::Section {
                    open,
                    pinned: false,
                    ..
                }) => Some(open),
                _ => None,
            },
        }
    }

    /// Sends a key to one area's handler.
    fn area_key(&mut self, panel: Panel, key: KeyEvent) -> Effect {
        match panel {
            Panel::Tools => self.tools_key(key),
            Panel::Presets => self.presets_key(key),
            Panel::Dotfiles => self.dotfiles_key(key),
            Panel::Settings => self.settings_key(key),
        }
    }

    /// A key for the line the cursor is on. Right on a line with nothing
    /// to open or go to moves to the detail pane; every other key is its
    /// area's.
    fn line_key(&mut self, key: KeyEvent) -> Effect {
        if self.tab == Tab::Todo {
            return self.todo_key(key);
        }
        let leads = matches!(self.current_item(), Some(ToolItem::Requires { .. }))
            && self.focus == Panel::Tools;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') if self.node_open() != Some(false) && !leads => {
                self.detail_focus = true;
                Effect::None
            }
            _ => self.area_key(self.focus, key),
        }
    }

    /// Enter opens or closes a line that does nothing else first, and
    /// otherwise lists what can be done with it. It never starts a job.
    fn enter(&mut self) -> Effect {
        // An option has one thing to do: change it.
        if self.tab == Tab::Settings
            && let Some(setting) = self.current_setting()
        {
            self.open_setting(setting);
            return Effect::None;
        }
        match self.menu_actions().first() {
            None => Effect::None,
            Some(first)
                if self.tab != Tab::Todo
                    && matches!(first.code, KeyCode::Left | KeyCode::Right) =>
            {
                self.press(first.code)
            }
            Some(_) => {
                self.open_menu(None);
                Effect::None
            }
        }
    }

    // ----- to do ----------------------------------------------------------

    /// The lines of the To do tab: what is waiting, one line per kind, and
    /// under the kinds that count files, when open, a line for each file.
    pub fn todo_rows(&self) -> Vec<TodoRow> {
        let mut rows = Vec::new();
        for row in self.todo_summary() {
            rows.push(row);
            match row
                .group()
                .filter(|group| !self.todo_closed.contains(group))
            {
                Some(TodoGroup::Deploy) => {
                    rows.extend(self.dotfiles.pending_places().map(TodoRow::Change));
                }
                Some(TodoGroup::Edited) => {
                    rows.extend((0..self.dotfiles.edited.len()).map(TodoRow::EditedFile));
                }
                None => {}
            }
        }
        rows
    }

    /// What is waiting, one line per kind, each with its count.
    pub fn todo_summary(&self) -> Vec<TodoRow> {
        let tools = self
            .tools
            .plan
            .as_ref()
            .map_or(0, |plan| plan.changes().count());
        [
            TodoRow::Problems(self.session.workspace.problems.len()),
            TodoRow::Tools(tools),
            TodoRow::Deploy(self.dotfiles.pending()),
            TodoRow::Edited(self.dotfiles.edited.len()),
            TodoRow::Incoming(self.repos.incoming_commits()),
        ]
        .into_iter()
        .filter(|row| row.count() > 0)
        .collect()
    }

    /// The number a tab shows beside its name: the To do tab's lines, or
    /// what is waiting in an area.
    pub fn tab_count(&self, tab: Tab) -> usize {
        let rows = self.todo_summary();
        match tab.panel() {
            None if tab == Tab::Todo => rows.len(),
            None => 0,
            Some(panel) => rows
                .iter()
                .filter(|row| row.panel() == panel)
                .map(|row| row.count())
                .sum(),
        }
    }

    pub fn current_todo(&self) -> Option<TodoRow> {
        self.todo_rows().get(self.todo.cursor).copied()
    }

    /// Whether this host opens the UI on the To do tab.
    pub fn starts_on_todo(&self) -> bool {
        self.session.workspace.host.start_tab == Some(StartTab::Todo)
    }

    fn todo_key(&mut self, key: KeyEvent) -> Effect {
        let row = self.current_todo();
        match key.code {
            // Right opens a closed line, and otherwise shows the line in
            // its own tab.
            KeyCode::Right | KeyCode::Char('l') => match row.and_then(TodoRow::group) {
                Some(group) if self.todo_closed.remove(&group) => {}
                _ => self.show_todo(),
            },
            // Left closes an open line, and on a file's goes to the line
            // it is under.
            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(group) = row.and_then(TodoRow::group) {
                    self.todo_closed.insert(group);
                } else if let Some(parent) = row.and_then(TodoRow::parent) {
                    let rows = self.todo_rows();
                    let above = rows.iter().position(|row| row.group() == Some(parent));
                    self.todo.cursor = above.unwrap_or(self.todo.cursor);
                }
            }
            KeyCode::Char('o') => self.toggle_start_tab(),
            KeyCode::Char('d' | 'c') => return self.dotfiles_key(key),
            KeyCode::Char('s') => return self.settings_key(key),
            KeyCode::Char('R') => {
                self.want(JobRequest::LoadPlan);
                self.want(JobRequest::LoadDotfiles);
                self.want(JobRequest::LoadSync);
                self.info("checking tools, dotfiles, and repos again");
                self.read_config_again();
            }
            _ => {}
        }
        Effect::None
    }

    /// Shows the config problems: the Settings tab, with the cursor on the
    /// first of them.
    fn show_problems(&mut self) {
        // A filter could be hiding the line.
        self.filter.clear();
        self.show_tab(Tab::Settings);
        self.settings.closed.remove(&Section::Problems);
        self.select_settings_row(&SettingsRow::Problem(0));
    }

    /// Shows what the highlighted To do line counts: its area's tab, with
    /// the cursor on the first line that is waiting.
    fn show_todo(&mut self) {
        let Some(row) = self.current_todo() else {
            return;
        };
        // A filter could be hiding the line.
        self.filter.clear();
        self.show_tab(Tab::of(row.panel()));
        let index = match row {
            TodoRow::Problems(_) => return self.show_problems(),
            TodoRow::Tools(_) => {
                let rows = self.tools.rows();
                self.tool_items().iter().position(|item| {
                    matches!(item, ToolItem::Tool(index) if rows[*index].action.changes_something())
                })
            }
            TodoRow::Deploy(_) => self
                .dot_rows()
                .iter()
                .position(|row| matches!(row, DotRow::Change(_))),
            TodoRow::Edited(_) => self
                .dot_rows()
                .iter()
                .position(|row| matches!(row, DotRow::Edited(_))),
            TodoRow::Change(place) => self
                .dot_rows()
                .iter()
                .position(|row| *row == DotRow::Change(place)),
            TodoRow::EditedFile(place) => self
                .dot_rows()
                .iter()
                .position(|row| *row == DotRow::Edited(place)),
            TodoRow::Incoming(_) => {
                self.settings.closed.remove(&Section::Repos);
                self.settings_rows().iter().position(|row| {
                    matches!(row, SettingsRow::Repo(RepoRow::Root(index)) if self
                        .repos
                        .incoming(&self.session.workspace.roots[*index].name)
                        .is_some_and(|repo| !repo.commits.is_empty()))
                })
            }
        };
        self.panel_list(row.panel()).cursor = index.unwrap_or(0);
    }

    /// Turns "open on the To do tab" on or off for this host.
    fn toggle_start_tab(&mut self) {
        // A job that changes things may be writing host.toml itself.
        if self.job.as_ref().is_some_and(|job| job.reload) {
            self.refuse_if_busy();
            return;
        }
        let on = !self.starts_on_todo();
        let value = on.then_some("todo");
        if let Err(error) =
            crate::config_edit::host_set(&self.session.host_path, "start_tab", value)
        {
            self.fail(format!("{error:#}"));
            return;
        }
        self.session.workspace.host.start_tab = on.then_some(StartTab::Todo);
        self.say(
            if on {
                "✓ dfutil opens on the To do tab from now on"
            } else {
                "✓ dfutil opens on the Tools tab from now on"
            },
            Tone::Success,
        );
    }

    // ----- menus ----------------------------------------------------------

    /// What the screen region of the line the cursor is on is recorded as.
    fn cursor_hit(&self) -> Hit {
        let Some(panel) = self.tab.panel() else {
            return Hit::Todo(self.todo.cursor);
        };
        let index = self.panel_cursor(panel);
        match panel {
            Panel::Tools => Hit::ToolItem(index),
            Panel::Presets => Hit::Preset(index),
            Panel::Dotfiles => Hit::DotRow(index),
            Panel::Settings => Hit::SettingsRow(index),
        }
    }

    /// A short name for the line the cursor is on, as a menu's title.
    fn selection_name(&self) -> String {
        if self.tab == Tab::Todo {
            return Tab::Todo.title().into();
        }
        let file_name = |package: &str, index: usize| {
            self.package_file(package, index)
                .map(|entry| entry.relative.display().to_string())
        };
        let name = match self.focus {
            Panel::Tools => match self.current_item() {
                Some(ToolItem::Header { label, .. }) => Some(label),
                Some(ToolItem::Group { part, .. }) => Some(part.label().into()),
                Some(
                    ToolItem::Package { name, .. }
                    | ToolItem::Binary { name, .. }
                    | ToolItem::Requires { name, .. },
                ) => Some(name),
                Some(ToolItem::File { package, index, .. }) => file_name(&package, index),
                Some(ToolItem::Tool(_)) => self.current_tool().map(|row| row.name.clone()),
                None => None,
            },
            Panel::Presets => self
                .current_preset_item()
                .map(|item| item.name().to_string()),
            Panel::Dotfiles => match self.current_dot() {
                Some(DotRow::Package { name, .. }) => Some(name),
                Some(DotRow::File { package, index }) => file_name(&package, index),
                Some(DotRow::Palette) => Some("Palette".into()),
                Some(DotRow::Font) => Some("Font".into()),
                Some(DotRow::Edited(_)) => Some("Edited file".into()),
                Some(DotRow::Change(_) | DotRow::Current(_) | DotRow::Problem(_)) | None => None,
            },
            Panel::Settings => match self.current_settings_row() {
                Some(SettingsRow::Section { section, .. }) => Some(section.title().into()),
                Some(SettingsRow::Problem(_)) => Some("Problem".into()),
                Some(SettingsRow::Repo(RepoRow::Root(index))) => {
                    Some(self.session.workspace.roots[index].name.clone())
                }
                Some(SettingsRow::Repo(RepoRow::Schedule)) => Some("Schedule".into()),
                Some(SettingsRow::Option(setting)) => Some(setting.label().into()),
                Some(SettingsRow::Variable(name)) => Some(name),
                None => None,
            },
        };
        name.unwrap_or_else(|| self.focus.title().into())
    }

    /// Everything that can be done with the line the cursor is on: the
    /// detail pane's buttons, plus marking, opening, and going to another
    /// line, which the pane leaves to the keys.
    pub fn menu_actions(&self) -> Vec<Button> {
        let mut actions = self.detail_actions();
        if self.tab == Tab::Todo {
            return actions;
        }
        match self.focus {
            Panel::Tools => match self.current_item() {
                Some(ToolItem::Tool(_)) => {
                    let marked = self
                        .current_tool()
                        .is_some_and(|row| self.tools.marked.contains(&row.name));
                    actions.push(button(
                        "space",
                        KeyCode::Char(' '),
                        if marked { "Unmark" } else { "Mark" },
                    ));
                    if let Some(open) = self.node_open() {
                        actions.push(open_button(open, ""));
                    }
                }
                Some(ToolItem::Group { .. }) => {
                    // A group the filter holds open can't be closed.
                    if let Some(open) = self.node_open() {
                        actions.insert(0, open_button(open, ""));
                    }
                }
                _ => {}
            },
            Panel::Presets => {
                if let Some(open) = self.node_open() {
                    actions.push(open_button(open, ""));
                }
            }
            Panel::Dotfiles | Panel::Settings => {}
        }
        actions
    }

    /// Opens the menu for the line the cursor is on, beside `at` or else
    /// beside the line.
    fn open_menu(&mut self, at: Option<(u16, u16)>) {
        let items: Vec<MenuItem> = self
            .menu_actions()
            .into_iter()
            .map(|action| MenuItem {
                keys: action.keys.into(),
                label: action.label,
                run: Run::Key(action.code),
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let beside = self
            .hits
            .rect_of(&self.cursor_hit())
            .map(|line| (line.x + 4, line.y));
        self.modal = Some(Modal::Menu(Menu {
            title: self.selection_name(),
            items,
            list: Scroller::default(),
            filter: None,
            at: at.or(beside),
        }));
    }

    /// Opens the search over every action: the line's own, each area's
    /// general ones, the ones that work anywhere, and the tabs.
    fn open_search(&mut self) {
        let mut items = Vec::new();
        if self.tab != Tab::Todo {
            let name = self.selection_name();
            items.extend(self.menu_actions().into_iter().map(|action| MenuItem {
                keys: action.keys.into(),
                label: format!("{name}: {}", action.label),
                run: Run::Key(action.code),
            }));
        }
        for panel in Panel::ALL {
            items.extend(area_commands(panel).into_iter().map(|command| MenuItem {
                keys: command.keys.into(),
                label: format!("{}: {}", panel.title(), command.label),
                run: Run::Area(panel, command.code),
            }));
        }
        let anywhere = [
            ("a", 'a', "Apply every planned tool change"),
            ("U", 'U', "Update everything: sync, deploy, apply"),
            ("/", '/', "Filter the tree"),
            ("L", 'L', "Show the log"),
            ("?", '?', "Show the keys"),
            ("q", 'q', "Quit"),
        ];
        items.extend(anywhere.into_iter().map(|(keys, code, label)| MenuItem {
            keys: keys.into(),
            label: label.into(),
            run: Run::Key(KeyCode::Char(code)),
        }));
        items.extend(Tab::ALL.into_iter().map(go_to));
        self.modal = Some(Modal::Menu(Menu {
            title: "Actions".into(),
            items,
            list: Scroller::default(),
            filter: Some(Input::default()),
            at: None,
        }));
    }

    fn run(&mut self, run: Run) -> Effect {
        match run {
            Run::Key(code) => self.press(code),
            Run::Area(panel, code) => self.area_key(panel, KeyEvent::new(code, KeyModifiers::NONE)),
            Run::Tab(tab) => {
                self.show_tab(tab);
                Effect::None
            }
            Run::Choose(setting, index) => self.choose_setting(setting, index),
            Run::RollBack(index) => {
                self.confirm_rollback(index);
                Effect::None
            }
        }
    }

    fn scroll_detail(&mut self, by: isize) -> Effect {
        let max = self.detail_max.get();
        self.detail_scroll = self.detail_scroll.saturating_add_signed(by).min(max);
        Effect::None
    }

    fn request_quit(&mut self, armed: bool) -> Effect {
        if self.job.is_some() && !armed {
            self.quit_armed = true;
            let label = self.job.as_ref().map(|job| job.label.clone());
            self.info(format!(
                "{} is still running; press q again to quit anyway",
                label.unwrap_or_default()
            ));
            return Effect::None;
        }
        Effect::Quit
    }

    fn modal_key(&mut self, modal: Modal, key: KeyEvent) -> Effect {
        match modal {
            Modal::Help { mut scroll } => {
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => scroll += 1,
                    KeyCode::Up | KeyCode::Char('k') => scroll = scroll.saturating_sub(1),
                    KeyCode::PageDown => scroll += PAGE,
                    KeyCode::PageUp => scroll = scroll.saturating_sub(PAGE),
                    _ => return Effect::None,
                }
                let scroll = scroll.min(self.modal_max.get());
                self.modal = Some(Modal::Help { scroll });
                Effect::None
            }
            Modal::Log { scroll } => {
                let last = self.modal_max.get();
                let at = scroll.unwrap_or(last);
                let scroll = match key.code {
                    KeyCode::Down | KeyCode::Char('j') => Some(at + 1),
                    KeyCode::Up | KeyCode::Char('k') => Some(at.saturating_sub(1)),
                    KeyCode::PageDown => Some(at + PAGE),
                    KeyCode::PageUp => Some(at.saturating_sub(PAGE)),
                    KeyCode::Home | KeyCode::Char('g') => Some(0),
                    KeyCode::End | KeyCode::Char('G') => None,
                    _ => return Effect::None,
                };
                // Scrolling to the end follows new lines again.
                let scroll = scroll.filter(|line| *line < last);
                self.modal = Some(Modal::Log { scroll });
                Effect::None
            }
            Modal::Confirm(mut confirm) => {
                match key.code {
                    KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Char('h' | 'l')
                        if confirm.asks() =>
                    {
                        confirm.yes = !confirm.yes;
                    }
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter
                        if confirm.asks() && (confirm.yes || key.code != KeyCode::Enter) =>
                    {
                        if let Some(then) = confirm.then.take() {
                            return self.confirmed(then);
                        }
                        if let Some(job) = &self.job {
                            // Keep the dialog so the choice isn't lost.
                            let label = job.label.clone();
                            self.info(format!(
                                "{label} is still running; confirm again when it finishes"
                            ));
                            self.modal = Some(Modal::Confirm(confirm));
                            return Effect::None;
                        }
                        let request = confirm.request.take().expect("checked above");
                        return self.start(request);
                    }
                    KeyCode::Down | KeyCode::Char('j') => confirm.scroll += 1,
                    KeyCode::Up | KeyCode::Char('k') => {
                        confirm.scroll = confirm.scroll.saturating_sub(1)
                    }
                    KeyCode::PageDown => confirm.scroll += PAGE,
                    KeyCode::PageUp => confirm.scroll = confirm.scroll.saturating_sub(PAGE),
                    KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => return Effect::None,
                    // Enter on No, or in a dialog that only informs.
                    KeyCode::Enter => return Effect::None,
                    _ => {}
                }
                confirm.scroll = confirm.scroll.min(self.modal_max.get());
                self.modal = Some(Modal::Confirm(confirm));
                Effect::None
            }
            Modal::Fonts(mut picker) => {
                let len = picker.fonts().len();
                match key.code {
                    KeyCode::Esc => return Effect::None,
                    KeyCode::Enter => {
                        if let Some(font) = picker.current() {
                            if self.job.is_none() {
                                return self.pick_font(font);
                            }
                            // Keep the picker so the choice isn't lost.
                            self.refuse_if_busy();
                        }
                    }
                    KeyCode::Down => picker.list.down(1, len),
                    KeyCode::Up => picker.list.up(1),
                    KeyCode::PageDown => picker.list.down(PAGE, len),
                    KeyCode::PageUp => picker.list.up(PAGE),
                    KeyCode::Home => picker.list.home(),
                    KeyCode::End => picker.list.end(len),
                    _ => {
                        let before = picker.filter.text().to_string();
                        picker.filter.handle(key);
                        if picker.filter.text() != before {
                            picker.list.home();
                        }
                    }
                }
                self.modal = Some(Modal::Fonts(picker));
                Effect::None
            }
            Modal::Menu(mut menu) => {
                let shown = menu.shown();
                let len = shown.len();
                match key.code {
                    KeyCode::Esc => return Effect::None,
                    KeyCode::Enter => {
                        return match shown.get(menu.list.cursor) {
                            Some(index) => self.run(menu.items[*index].run),
                            None => Effect::None,
                        };
                    }
                    KeyCode::Down => menu.list.down(1, len),
                    KeyCode::Up => menu.list.up(1),
                    KeyCode::PageDown => menu.list.down(PAGE, len),
                    KeyCode::PageUp => menu.list.up(PAGE),
                    KeyCode::Home => menu.list.home(),
                    KeyCode::End => menu.list.end(len),
                    _ => match &mut menu.filter {
                        Some(filter) => {
                            let before = filter.text().to_string();
                            filter.handle(key);
                            if filter.text() != before {
                                menu.list.home();
                            }
                        }
                        None => match key.code {
                            KeyCode::Char('j') => menu.list.down(1, len),
                            KeyCode::Char('k') => menu.list.up(1),
                            // An action's own key runs it from the menu too.
                            code => {
                                let chosen = menu.items.iter().find(|item| match item.run {
                                    Run::Key(own) | Run::Area(_, own) => own == code,
                                    Run::Tab(tab) => {
                                        KeyCode::Char((b'1' + tab.index() as u8) as char) == code
                                    }
                                    Run::Choose(..) | Run::RollBack(_) => false,
                                });
                                if let Some(item) = chosen {
                                    return self.run(item.run);
                                }
                            }
                        },
                    },
                }
                self.modal = Some(Modal::Menu(menu));
                Effect::None
            }
            Modal::Form(mut form) => match form.handle_key(key) {
                FormEvent::Pending => {
                    self.modal = Some(Modal::Form(form));
                    Effect::None
                }
                FormEvent::Cancel => Effect::None,
                FormEvent::Submit => match self.submit_form(&form) {
                    Ok(effect) => effect,
                    Err(message) => {
                        form.error = Some(message);
                        self.modal = Some(Modal::Form(form));
                        Effect::None
                    }
                },
            },
        }
    }

    // ----- mouse ----------------------------------------------------------

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Effect {
        let hit = self.hits.at(mouse.column, mouse.row);
        self.hover = Some((mouse.column, mouse.row));
        let effect = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.quit_armed = false;
                self.status = None;
                self.drag = None;
                let now = Instant::now();
                let double = self.last_click.take().is_some_and(|(last, at)| {
                    Some(&last) == hit.as_ref() && now.duration_since(at) <= DOUBLE_CLICK
                });
                match hit {
                    Some(Hit::Scrollbar(target)) if self.modal.is_none() => {
                        self.drag = Some(target);
                        self.scroll_to(target, mouse.row);
                        Effect::None
                    }
                    // The second click of a pair on a list line is Enter.
                    Some(hit) if double && self.is_plain_line(&hit) => {
                        self.click(hit);
                        self.press(KeyCode::Enter)
                    }
                    Some(hit) => {
                        self.last_click = Some((hit.clone(), now));
                        self.click(hit)
                    }
                    None => Effect::None,
                }
            }
            // A right click on a line lists what can be done with it.
            MouseEventKind::Down(MouseButton::Right) => {
                self.quit_armed = false;
                self.status = None;
                if self.modal.is_none()
                    && let Some(hit) = &hit
                    && self.select_hit(hit)
                {
                    self.filtering = false;
                    self.detail_focus = false;
                    self.open_menu(Some((mouse.column, mouse.row)));
                }
                Effect::None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(target) = self.drag {
                    self.scroll_to(target, mouse.row);
                }
                Effect::None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag = None;
                Effect::None
            }
            MouseEventKind::ScrollDown => self.wheel(hit, 1),
            MouseEventKind::ScrollUp => self.wheel(hit, -1),
            _ => Effect::None,
        };
        self.settle();
        effect
    }

    /// Presses a key on behalf of a button, a chip, or a menu line.
    fn press(&mut self, code: KeyCode) -> Effect {
        // An arrow here opens, closes, or shows a line, so it goes to the
        // tree even while the detail pane has the arrow keys.
        if matches!(code, KeyCode::Left | KeyCode::Right) {
            self.detail_focus = false;
        }
        self.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// The list line or scrollbar under the mouse pointer.
    pub fn hovered(&self) -> Option<Hit> {
        let (column, row) = self.hover?;
        self.hits.at(column, row)
    }

    /// Whether `hit` is a line that a click only selects, so a double click
    /// can stand for Enter. A line of the Tools tree that holds others
    /// already opens and closes on each click.
    fn is_plain_line(&self, hit: &Hit) -> bool {
        if self.modal.is_some() {
            return false;
        }
        match hit {
            Hit::ToolItem(index) => self
                .tool_items()
                .get(*index)
                .is_some_and(|item| match item {
                    ToolItem::Header { .. } | ToolItem::Group { .. } | ToolItem::Package { .. } => {
                        false
                    }
                    // One the filter holds open doesn't close on a click.
                    ToolItem::Tool(_) => self.tool_node(item).is_none(),
                    ToolItem::File { .. } | ToolItem::Binary { .. } | ToolItem::Requires { .. } => {
                        true
                    }
                }),
            Hit::Todo(index) => self
                .todo_rows()
                .get(*index)
                .is_some_and(|row| row.group().is_none()),
            Hit::SettingsRow(index) => self
                .settings_rows()
                .get(*index)
                .is_some_and(|row| !matches!(row, SettingsRow::Section { .. })),
            Hit::Preset(_) | Hit::DotRow(_) => true,
            _ => false,
        }
    }

    /// Moves the tree's cursor or the detail pane to where `row` falls on
    /// its scrollbar, as drawn in the last frame.
    fn scroll_to(&mut self, target: Scroll, row: u16) {
        let Some(track) = self.hits.rect_of(&Hit::Scrollbar(target)) else {
            return;
        };
        let offset = row.saturating_sub(track.y) as usize;
        let height = track.height as usize;
        match target {
            Scroll::Tree => {
                self.detail_focus = false;
                self.step(|_, last| scroll_position(offset, height, last));
            }
            Scroll::Detail => {
                self.detail_scroll = scroll_position(offset, height, self.detail_max.get());
            }
        }
    }

    /// Puts the cursor on the line `hit` is part of. False when `hit`
    /// isn't a line.
    fn select_hit(&mut self, hit: &Hit) -> bool {
        let (panel, index) = match *hit {
            Hit::Todo(index) => {
                self.todo.cursor = index;
                return true;
            }
            Hit::ToolItem(index) | Hit::ToolMark(index) => (Panel::Tools, index),
            Hit::Preset(index) | Hit::PresetToggle(index) | Hit::PresetOpen(index) => {
                (Panel::Presets, index)
            }
            Hit::DotRow(index) => (Panel::Dotfiles, index),
            Hit::SettingsRow(index) => (Panel::Settings, index),
            _ => return false,
        };
        self.panel_list(panel).cursor = index;
        true
    }

    fn click(&mut self, hit: Hit) -> Effect {
        if self.modal.is_some() {
            return self.modal_click(hit);
        }
        if self.filtering {
            match hit {
                Hit::Filter => {}
                // The filter's own chips: keep it or clear it.
                Hit::Key(code @ (KeyCode::Enter | KeyCode::Esc)) => return self.press(code),
                _ => self.filtering = false,
            }
        }
        // A click in the detail pane gives it the arrow keys, one on the
        // tree takes them back, and a button or chip leaves them where
        // they are.
        match hit {
            Hit::Detail => self.detail_focus = true,
            Hit::Key(_) | Hit::Palette => {}
            _ => self.detail_focus = false,
        }
        self.select_hit(&hit);
        match hit {
            Hit::Tab(tab) => self.show_tab(tab),
            Hit::ToolItem(index) => {
                // A line that holds others opens and closes on a click.
                if let Some(item) = self.tool_items().get(index)
                    && let Some((key, open)) = self.tool_node(item)
                {
                    self.set_open(key, !open);
                }
            }
            Hit::ToolMark(_) => self.toggle_mark(),
            Hit::Grouping(grouping) => self.change_tools(|tools| tools.grouping = grouping),
            Hit::Filter => self.filtering = true,
            Hit::PresetToggle(_) => self.toggle_preset(),
            Hit::PresetOpen(_) => self.open_preset(None),
            Hit::StartTab => self.toggle_start_tab(),
            Hit::Key(code) => return self.press(code),
            Hit::Palette => return self.cycle_palette(),
            Hit::Todo(_) => {
                // A line that holds files opens and closes on a click.
                if let Some(group) = self.current_todo().and_then(TodoRow::group)
                    && !self.todo_closed.remove(&group)
                {
                    self.todo_closed.insert(group);
                }
            }
            Hit::SettingsRow(_) => {
                // A section opens and closes on a click.
                if let Some(SettingsRow::Section {
                    section,
                    open,
                    pinned: false,
                    ..
                }) = self.current_settings_row()
                {
                    self.open_section(section, !open);
                }
            }
            Hit::Tree
            | Hit::Preset(_)
            | Hit::DotRow(_)
            | Hit::Detail
            | Hit::Scrollbar(_)
            | Hit::Backdrop
            | Hit::ModalBody
            | Hit::FormField(_)
            | Hit::FontItem(_)
            | Hit::MenuItem(_) => {}
        }
        Effect::None
    }

    fn modal_click(&mut self, hit: Hit) -> Effect {
        match hit {
            Hit::Key(code) => self.press(code),
            Hit::Backdrop => {
                // A click outside closes a dialog, but never throws away a
                // half-filled form.
                if !matches!(self.modal, Some(Modal::Form(_))) {
                    self.modal = None;
                }
                Effect::None
            }
            Hit::FontItem(index) => {
                if let Some(Modal::Fonts(picker)) = &mut self.modal {
                    if picker.list.cursor == index {
                        return self.press(KeyCode::Enter);
                    }
                    picker.list.cursor = index;
                }
                Effect::None
            }
            Hit::MenuItem(index) => {
                // A click on a menu item chooses it.
                let run = match &self.modal {
                    Some(Modal::Menu(menu)) => {
                        menu.shown().get(index).map(|shown| menu.items[*shown].run)
                    }
                    _ => None,
                };
                match run {
                    Some(run) => {
                        self.modal = None;
                        self.run(run)
                    }
                    None => Effect::None,
                }
            }
            Hit::FormField(index) => {
                if let Some(Modal::Form(form)) = &mut self.modal
                    && index < form.fields.len()
                {
                    let already = form.focus == index;
                    form.focus = index;
                    let field = &mut form.fields[index];
                    match &mut field.kind {
                        FieldKind::Choice { options, selected } if already => {
                            *selected = (*selected + 1) % options.len();
                        }
                        FieldKind::Check(value) => *value = !*value,
                        _ => {}
                    }
                    form.settle();
                }
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn wheel(&mut self, hit: Option<Hit>, direction: isize) -> Effect {
        if let Some(modal) = &mut self.modal {
            let by = WHEEL as isize * direction;
            let max = self.modal_max.get();
            match modal {
                Modal::Help { scroll } => *scroll = scroll.saturating_add_signed(by).min(max),
                Modal::Confirm(confirm) => {
                    confirm.scroll = confirm.scroll.saturating_add_signed(by).min(max);
                }
                Modal::Log { scroll } => {
                    let last = max;
                    let at = scroll.unwrap_or(last).saturating_add_signed(by);
                    *scroll = (at < last).then_some(at);
                }
                Modal::Form(_) => {}
                Modal::Fonts(picker) => {
                    let len = picker.fonts().len();
                    if direction > 0 {
                        picker.list.down(WHEEL, len);
                    } else {
                        picker.list.up(WHEEL);
                    }
                }
                Modal::Menu(menu) => {
                    let len = menu.shown().len();
                    if direction > 0 {
                        menu.list.down(1, len);
                    } else {
                        menu.list.up(1);
                    }
                }
            }
            return Effect::None;
        }
        let Some(hit) = hit else {
            return Effect::None;
        };
        match hit {
            Hit::Detail | Hit::Scrollbar(Scroll::Detail) => {
                return self.scroll_detail(WHEEL as isize * direction);
            }
            Hit::Tree
            | Hit::Todo(_)
            | Hit::StartTab
            | Hit::ToolItem(_)
            | Hit::ToolMark(_)
            | Hit::Grouping(_)
            | Hit::Filter
            | Hit::Preset(_)
            | Hit::PresetToggle(_)
            | Hit::PresetOpen(_)
            | Hit::DotRow(_)
            | Hit::SettingsRow(_)
            | Hit::Scrollbar(Scroll::Tree) => {}
            _ => return Effect::None,
        }
        self.detail_focus = false;
        if direction > 0 {
            self.step(|at, _| at + 1);
        } else {
            self.step(|at, _| at.saturating_sub(1));
        }
        Effect::None
    }

    // ----- hints and buttons --------------------------------------------------

    /// The hint bar for where the cursor is. Every chip is clickable.
    pub fn hints(&self) -> Vec<Button> {
        if self.filtering {
            return vec![
                button("enter", KeyCode::Enter, "keep filter"),
                button("esc", KeyCode::Esc, "clear filter"),
            ];
        }
        if self.detail_focus {
            return vec![
                button("↑/↓", KeyCode::Down, "scroll"),
                button("pgdn", KeyCode::PageDown, "page down"),
                button("pgup", KeyCode::PageUp, "page up"),
                button("←", KeyCode::Esc, "back to the tree"),
            ];
        }
        let mut hints = if self.tab == Tab::Todo {
            vec![
                button("enter", KeyCode::Enter, "actions"),
                button("→", KeyCode::Right, "show"),
                button("d", KeyCode::Char('d'), "deploy"),
                button("c", KeyCode::Char('c'), "capture edits"),
                button("s", KeyCode::Char('s'), "sync"),
                button("o", KeyCode::Char('o'), "open on this tab"),
            ]
        } else {
            // Enter has nothing to list on a line with no actions.
            let mut hints = Vec::new();
            if !self.menu_actions().is_empty() {
                hints.push(button("enter", KeyCode::Enter, "actions"));
            }
            hints.extend(match self.focus {
                Panel::Tools => {
                    // The line's own key first, then its tool's, if it
                    // has one.
                    let mut hints = match self.current_item() {
                        Some(ToolItem::Tool(_)) => {
                            vec![button("space", KeyCode::Char(' '), "mark")]
                        }
                        Some(ToolItem::File { .. }) => {
                            vec![button("e", KeyCode::Char('e'), "edit")]
                        }
                        Some(ToolItem::Requires { .. }) => {
                            vec![button("→", KeyCode::Right, "go to tool")]
                        }
                        Some(
                            ToolItem::Header { .. }
                            | ToolItem::Group { .. }
                            | ToolItem::Package { .. },
                        ) => vec![button("space", KeyCode::Char(' '), "open/close")],
                        Some(ToolItem::Binary { .. }) | None => Vec::new(),
                    };
                    if self.current_tool().is_some() {
                        hints.push(button("u", KeyCode::Char('u'), "update"));
                        hints.push(button("x", KeyCode::Char('x'), "uninstall"));
                    }
                    hints.push(button("g", KeyCode::Char('g'), "group"));
                    hints
                }
                Panel::Presets => vec![
                    button("space", KeyCode::Char(' '), "turn on/off"),
                    button("n", KeyCode::Char('n'), "new from marked"),
                ],
                Panel::Dotfiles => vec![
                    button("d", KeyCode::Char('d'), "deploy"),
                    button("c", KeyCode::Char('c'), "capture edits"),
                    button("e", KeyCode::Char('e'), "edit"),
                    button("n", KeyCode::Char('n'), "new file"),
                ],
                Panel::Settings => match self.current_settings_row() {
                    Some(SettingsRow::Problem(_)) => vec![
                        button("e", KeyCode::Char('e'), "edit the file"),
                        button("R", KeyCode::Char('R'), "read again"),
                    ],
                    Some(SettingsRow::Option(_)) => {
                        vec![button("e", KeyCode::Char('e'), "change")]
                    }
                    Some(SettingsRow::Variable(_)) => vec![
                        button("e", KeyCode::Char('e'), "edit value"),
                        button("n", KeyCode::Char('n'), "new variable"),
                        button("x", KeyCode::Char('x'), "remove"),
                    ],
                    Some(SettingsRow::Section {
                        section, pinned, ..
                    }) => {
                        // A section the filter holds open can't be closed.
                        let mut hints = Vec::new();
                        if !pinned {
                            hints.push(button("space", KeyCode::Char(' '), "open/close"));
                        }
                        match section {
                            Section::Problems => {
                                hints.push(button("R", KeyCode::Char('R'), "read again"));
                            }
                            Section::Repos => {
                                hints.push(button("s", KeyCode::Char('s'), "sync"));
                                hints.push(button("R", KeyCode::Char('R'), "check again"));
                            }
                            Section::Options => {}
                            Section::Variables => {
                                hints.push(button("n", KeyCode::Char('n'), "new variable"));
                            }
                        }
                        hints
                    }
                    _ => vec![
                        button("s", KeyCode::Char('s'), "sync"),
                        button("R", KeyCode::Char('R'), "check again"),
                    ],
                },
            });
            hints
        };
        let changes = self
            .tools
            .plan
            .as_ref()
            .map_or(0, |plan| plan.changes().count());
        if self.tab != Tab::Todo {
            hints.push(button("/", KeyCode::Char('/'), "filter"));
        }
        hints.push(button(":", KeyCode::Char(':'), "all actions"));
        hints.push(button(
            "a",
            KeyCode::Char('a'),
            format!("apply all ({changes})"),
        ));
        hints.push(button("U", KeyCode::Char('U'), "update everything"));
        hints.push(button("L", KeyCode::Char('L'), "log"));
        hints.push(button("?", KeyCode::Char('?'), "help"));
        hints.push(button("q", KeyCode::Char('q'), "quit"));
        hints
    }

    /// The buttons for the highlighted To do line: what clears it, then
    /// where to see it.
    fn todo_actions(&self) -> Vec<Button> {
        let Some(row) = self.current_todo() else {
            return Vec::new();
        };
        let mut actions = match row {
            TodoRow::Problems(_) => vec![button("R", KeyCode::Char('R'), "Read the config again")],
            TodoRow::Tools(count) => vec![primary(
                "a",
                KeyCode::Char('a'),
                format!("Apply {count} change(s)"),
            )],
            TodoRow::Deploy(_) | TodoRow::Change(_) => {
                vec![primary("d", KeyCode::Char('d'), "Deploy")]
            }
            TodoRow::Edited(_) | TodoRow::EditedFile(_) => vec![primary(
                "c",
                KeyCode::Char('c'),
                "Capture into the templates",
            )],
            TodoRow::Incoming(_) => vec![
                primary("s", KeyCode::Char('s'), "Sync now"),
                button("U", KeyCode::Char('U'), "Sync and apply"),
            ],
        };
        match row.group() {
            Some(group) if self.todo_closed.contains(&group) => {
                actions.push(button("→", KeyCode::Right, "Open"));
            }
            group => {
                actions.push(button(
                    "→",
                    KeyCode::Right,
                    format!("Show in the {} tab", row.panel().title()),
                ));
                if group.is_some() {
                    actions.push(button("←", KeyCode::Left, "Close"));
                }
            }
        }
        actions
    }

    /// Buttons under the detail pane for the line the cursor is on.
    pub fn detail_actions(&self) -> Vec<Button> {
        let mut actions = self.line_actions();
        if self.previews_template() {
            actions.push(button(
                "v",
                KeyCode::Char('v'),
                if self.preview_rendered {
                    "Show source"
                } else {
                    "Show rendered"
                },
            ));
        }
        actions
    }

    fn line_actions(&self) -> Vec<Button> {
        if self.tab == Tab::Todo {
            return self.todo_actions();
        }
        match self.focus {
            Panel::Tools => {
                let item = self.current_item();
                // A file's line and a required tool's lead with their own
                // action, ahead of the tool's.
                let mut buttons = match &item {
                    Some(ToolItem::File { .. }) => vec![primary("e", KeyCode::Char('e'), "Edit")],
                    Some(ToolItem::Requires { name, .. }) => {
                        vec![primary("→", KeyCode::Right, format!("Go to {name}"))]
                    }
                    _ => Vec::new(),
                };
                let leads = !buttons.is_empty();
                let Some(row) = self.current_tool() else {
                    // A group of tools, or a line among the other dotfiles.
                    let what = match item {
                        Some(ToolItem::Header { .. }) => " group",
                        _ => "",
                    };
                    let open = self.node_open().map(|open| open_button(open, what));
                    buttons.extend(open);
                    return buttons;
                };
                let available = row.available.clone().unwrap_or_default();
                buttons.extend(match Status::of(row) {
                    Status::Upgrade => {
                        vec![primary(
                            "u",
                            KeyCode::Char('u'),
                            format!("Update to {available}"),
                        )]
                    }
                    Status::Install => {
                        vec![primary(
                            "u",
                            KeyCode::Char('u'),
                            format!("Install {available}"),
                        )]
                    }
                    Status::Reinstall => vec![primary("u", KeyCode::Char('u'), "Reinstall now")],
                    Status::Off => {
                        vec![primary("u", KeyCode::Char('u'), "Install on this host")]
                    }
                    Status::Remove => vec![
                        primary("x", KeyCode::Char('x'), "Remove now"),
                        button("u", KeyCode::Char('u'), "Keep it on this host"),
                    ],
                    Status::Failed => {
                        vec![primary("R", KeyCode::Char('R'), "Look up again")]
                    }
                    Status::Held => vec![primary(
                        "r",
                        KeyCode::Char('r'),
                        format!("Reinstall {available}"),
                    )],
                    Status::Current => Vec::new(),
                });
                // Only one button leads.
                if leads {
                    for button in &mut buttons[1..] {
                        button.primary = false;
                    }
                }
                if row.installed.is_some() && Status::of(row) != Status::Held {
                    buttons.push(button("r", KeyCode::Char('r'), "Reinstall"));
                }
                if !row.kept.is_empty() {
                    buttons.push(button("b", KeyCode::Char('b'), "Roll back"));
                }
                if (row.selected || row.installed.is_some()) && Status::of(row) != Status::Remove {
                    buttons.push(button("x", KeyCode::Char('x'), "Uninstall"));
                }
                buttons
            }
            Panel::Presets => {
                let mut actions = Vec::new();
                // Only a preset's own line turns it on or off.
                if let Some(PresetItem::Preset { name, .. }) = self.current_preset_item() {
                    let on = self.session.workspace.host.presets.contains(&name);
                    actions.push(primary(
                        "space",
                        KeyCode::Char(' '),
                        if on { "Turn off" } else { "Turn on" },
                    ));
                }
                if self.current_preset_item().is_some() {
                    actions.push(button(
                        "n",
                        KeyCode::Char('n'),
                        "New preset from marked tools",
                    ));
                }
                actions
            }
            Panel::Dotfiles => match self.current_dot() {
                Some(DotRow::Edited(_)) => vec![
                    primary("c", KeyCode::Char('c'), "Capture into the template"),
                    button("d", KeyCode::Char('d'), "Deploy"),
                ],
                Some(DotRow::Palette) => vec![primary("p", KeyCode::Char('p'), "Next palette")],
                Some(DotRow::Font) => vec![primary("f", KeyCode::Char('f'), "Pick a font")],
                Some(DotRow::Package { .. }) => self
                    .node_open()
                    .map(|open| open_button(open, ""))
                    .into_iter()
                    .chain([
                        button("n", KeyCode::Char('n'), "New file"),
                        button("A", KeyCode::Char('A'), "Adopt a file"),
                    ])
                    .collect(),
                Some(DotRow::File { .. }) => vec![
                    primary("e", KeyCode::Char('e'), "Edit"),
                    button("d", KeyCode::Char('d'), "Deploy"),
                ],
                Some(_) => vec![primary("d", KeyCode::Char('d'), "Deploy")],
                None => Vec::new(),
            },
            Panel::Settings => match self.current_settings_row() {
                Some(SettingsRow::Section {
                    section,
                    open,
                    pinned,
                    ..
                }) => {
                    let mut actions = Vec::new();
                    if !pinned {
                        actions.push(open_button(open, ""));
                    }
                    match section {
                        Section::Problems => {
                            actions.push(button("R", KeyCode::Char('R'), "Read the config again"));
                        }
                        Section::Repos => {
                            actions.push(button("s", KeyCode::Char('s'), "Sync now"));
                            actions.push(button("R", KeyCode::Char('R'), "Check again"));
                        }
                        Section::Variables => {
                            actions.push(button("n", KeyCode::Char('n'), "New variable"));
                        }
                        Section::Options => {}
                    }
                    actions
                }
                Some(SettingsRow::Problem(_)) => vec![
                    primary("e", KeyCode::Char('e'), "Open the file in the editor"),
                    button("R", KeyCode::Char('R'), "Read the config again"),
                ],
                Some(SettingsRow::Repo(RepoRow::Root(_))) => vec![
                    primary("s", KeyCode::Char('s'), "Sync now"),
                    button("U", KeyCode::Char('U'), "Sync and apply"),
                    button("R", KeyCode::Char('R'), "Check again"),
                ],
                Some(SettingsRow::Repo(RepoRow::Schedule)) => {
                    vec![button("R", KeyCode::Char('R'), "Check again")]
                }
                Some(SettingsRow::Option(_)) => vec![primary("e", KeyCode::Char('e'), "Change")],
                Some(SettingsRow::Variable(_)) => vec![
                    primary("e", KeyCode::Char('e'), "Edit value"),
                    button("n", KeyCode::Char('n'), "New variable"),
                    button("x", KeyCode::Char('x'), "Remove"),
                ],
                None => Vec::new(),
            },
        }
    }

    // ----- tools ------------------------------------------------------------

    /// Changes the tools view while keeping the cursor on the same item.
    fn change_tools(&mut self, change: impl FnOnce(&mut ToolsState)) {
        let anchor = self.tool_anchor();
        change(&mut self.tools);
        self.restore_tool_anchor(anchor);
    }

    fn set_open(&mut self, key: String, open: bool) {
        self.change_tools(|tools| {
            tools.open.insert(key, open);
        });
    }

    fn filter_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => {
                self.filtering = false;
                self.clear_filter();
            }
            _ => {
                let before = self.filter.text().to_string();
                self.filter.handle(key);
                if self.filter.text() != before {
                    self.select_first_match();
                }
            }
        }
    }

    /// Drops the filter. What holds the line the cursor is on opens, so
    /// the cursor stays on the line the filter found.
    fn clear_filter(&mut self) {
        if self.tab != Tab::Todo && self.panel_len(self.focus) > 0 {
            match self.focus {
                Panel::Tools => {
                    let items = self.tool_items();
                    let cursor = self.tools.list.cursor.min(items.len() - 1);
                    let group = items[..=cursor].iter().rev().find_map(|item| match item {
                        ToolItem::Header { key, .. } => Some(key.clone()),
                        _ => None,
                    });
                    // A line found under a tool keeps the tool open, and a
                    // file whatever lists it.
                    let holders = match &items[cursor] {
                        ToolItem::Group { tool, .. } => vec![ToolItem::tool_key(tool)],
                        ToolItem::File {
                            tool: Some(tool), ..
                        } => vec![
                            ToolItem::tool_key(tool),
                            ToolItem::group_key(tool, ToolPart::Files),
                        ],
                        ToolItem::File {
                            tool: None,
                            package,
                            ..
                        } => vec![ToolItem::package_key(package)],
                        _ => Vec::new(),
                    };
                    for key in group.into_iter().chain(holders) {
                        self.tools.open.insert(key, true);
                    }
                }
                Panel::Presets => {
                    if let Some(item) = self.current_preset_item() {
                        self.presets.open.insert(item.preset().to_string());
                    }
                }
                Panel::Dotfiles => {
                    if let Some(DotRow::File { package, .. }) = self.current_dot() {
                        self.dotfiles.open.insert(package);
                    }
                }
                Panel::Settings => {
                    if let Some(row) = self.current_settings_row()
                        && row.depth() > 0
                    {
                        self.settings.closed.remove(&row.section());
                    }
                }
            }
        }
        self.keeping_cursors(|app| app.filter.clear());
    }

    /// Puts each area's cursor on the first line the filter left, passing
    /// over the group headers above it in the tools tree.
    fn select_first_match(&mut self) {
        for panel in Panel::ALL {
            self.panel_list(panel).home();
        }
        let first = self
            .tool_items()
            .iter()
            .position(|item| !matches!(item, ToolItem::Header { .. }));
        self.tools.list.cursor = first.unwrap_or(0);
        let first = self
            .settings_rows()
            .iter()
            .position(|row| !matches!(row, SettingsRow::Section { .. }));
        self.settings.list.cursor = first.unwrap_or(0);
    }

    fn toggle_mark(&mut self) {
        if !matches!(self.current_item(), Some(ToolItem::Tool(_))) {
            return;
        }
        if let Some(name) = self.current_tool().map(|row| row.name.clone())
            && !self.tools.marked.remove(&name)
        {
            self.tools.marked.insert(name);
        }
    }

    fn tools_key(&mut self, key: KeyEvent) -> Effect {
        let items = self.tool_items();
        let len = items.len();
        let current = items.get(self.tools.list.cursor).cloned();
        match key.code {
            KeyCode::Char(' ') if matches!(current, Some(ToolItem::Tool(_))) => {
                self.toggle_mark();
                self.tools.list.down(1, len);
            }
            KeyCode::Char(' ') => {
                if let Some((key, open)) = current.and_then(|item| self.tool_node(&item)) {
                    self.set_open(key, !open);
                }
            }
            KeyCode::Char('e') => {
                if let Some(ToolItem::File { package, index, .. }) = &current {
                    return self.edit_package_file(package, *index);
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                // Close an open line; from anywhere else, go up to the parent.
                match current.as_ref().and_then(|item| self.tool_node(item)) {
                    Some((key, true)) => self.set_open(key, false),
                    _ => {
                        let cursor = self.tools.list.cursor.min(len.saturating_sub(1));
                        let depth = current.map_or(0, |item| item.depth());
                        if let Some(parent) = items[..cursor]
                            .iter()
                            .rposition(|item| item.depth() < depth)
                        {
                            self.tools.list.cursor = parent;
                        }
                    }
                }
            }
            KeyCode::Right | KeyCode::Char('l') => match current {
                Some(ToolItem::Requires { name, .. }) => self.go_to_tool(&name),
                Some(item) => {
                    if let Some((key, false)) = self.tool_node(&item) {
                        self.set_open(key, true);
                    }
                }
                None => {}
            },
            KeyCode::Char('m') => {
                let names: Vec<String> = items
                    .iter()
                    .filter_map(|item| match item {
                        ToolItem::Tool(index) => Some(self.tools.rows()[*index].name.clone()),
                        _ => None,
                    })
                    .collect();
                if names.iter().all(|name| self.tools.marked.contains(name)) {
                    for name in &names {
                        self.tools.marked.remove(name);
                    }
                } else {
                    self.tools.marked.extend(names);
                }
            }
            KeyCode::Char('g') => {
                let next = self.tools.grouping.next();
                self.change_tools(|tools| tools.grouping = next);
                self.info(format!("tools grouped by {}", next.label()));
            }
            KeyCode::Char('R') => {
                self.want(JobRequest::LoadPlan);
                self.info("looking up tool versions again");
                self.read_config_again();
            }
            KeyCode::Char('u') => self.tools_update(),
            KeyCode::Char('r') => self.tools_reinstall(),
            KeyCode::Char('x') => self.tools_uninstall(),
            KeyCode::Char('b') => self.tools_rollback(),
            KeyCode::Char('n') => self.open_add_tool(),
            _ => {}
        }
        Effect::None
    }

    /// Moves the Tools cursor to the line of the tool called `name`,
    /// dropping a filter that hides it.
    fn go_to_tool(&mut self, name: &str) {
        let anchor = ToolAnchor::Tool(name.to_string());
        if self.reveal_tool_line(&anchor) {
            return;
        }
        if !self.filter.is_empty() {
            self.keeping_cursors(|app| app.filter.clear());
            if self.reveal_tool_line(&anchor) {
                return;
            }
        }
        self.info(format!("{name} is not in the tools list"));
    }

    /// Deploys the dotfiles and applies every planned tool change, after
    /// asking. With no tool to change and dotfiles waiting it runs without
    /// asking, as `dfutil apply` does: the deploy, then the tools'
    /// `post_apply` commands.
    fn apply_all(&mut self) -> Effect {
        if self.refuse_if_busy() {
            return Effect::None;
        }
        // A config with a problem plans nothing, which is not the same as
        // nothing being left to do.
        if let Some(refused) = self.refusal(&JobRequest::Deploy) {
            self.fail(refused);
            return Effect::None;
        }
        let Some(plan) = self.tools.plan.clone() else {
            self.fail("the tool list hasn't loaded yet");
            return Effect::None;
        };
        let count = plan.changes().count();
        if count == 0 {
            if self.dotfiles.pending() > 0 {
                return self.start(JobRequest::Apply(plan));
            }
            let errors = plan.errors().count();
            self.info(if errors > 0 {
                format!("nothing to apply ({errors} tool(s) could not be looked up)")
            } else {
                "nothing to apply: every selected tool is up to date and no dotfile is waiting"
                    .to_string()
            });
            return Effect::None;
        }
        let mut lines = plan_lines(&plan);
        lines.push(String::new());
        lines.push("Dotfiles are deployed first.".into());
        self.ask(Confirm {
            title: format!("Apply {count} change(s)?"),
            lines,
            scroll: 0,
            yes: false,
            request: Some(JobRequest::Apply(plan)),
            then: None,
        });
        Effect::None
    }

    /// Installs, upgrades, or keeps the marked or highlighted tools.
    fn tools_update(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        let mut names = Vec::new();
        let mut lines = Vec::new();
        let mut skipped = Vec::new();
        for name in self.tool_targets() {
            let Some(row) = self.tools.row(&name) else {
                continue;
            };
            let available = clean(row.available.as_deref().unwrap_or("newest"));
            let installed = clean(row.installed.as_deref().unwrap_or("-"));
            let (verb, detail) = match Status::of(row) {
                Status::Install => ("install", available),
                Status::Upgrade => ("upgrade", format!("{installed} -> {available}")),
                Status::Reinstall => ("reinstall", clean(&row.why)),
                Status::Off => ("add", format!("{available}, as a one-off on this host")),
                Status::Remove => ("keep", format!("{installed}, added to this host")),
                Status::Current | Status::Held | Status::Failed => {
                    skipped.push(name.clone());
                    continue;
                }
            };
            if !self.session.workspace.config.tools.contains_key(&name) {
                skipped.push(name.clone());
                continue;
            }
            lines.push(format!("{verb:<10} {name:<20} {detail}"));
            names.push(name);
        }
        if names.is_empty() {
            self.info(match skipped.as_slice() {
                [] => "nothing highlighted to update".to_string(),
                [one] => format!("{one} has nothing to update"),
                many => format!("none of the {} tools has anything to update", many.len()),
            });
            return;
        }
        if !skipped.is_empty() {
            lines.push(String::new());
            lines.push(format!(
                "Left alone (current, held, or failed): {}",
                skipped.join(", ")
            ));
        }
        self.ask(Confirm {
            title: format!("Update {} tool(s)?", names.len()),
            lines,
            scroll: 0,
            yes: false,
            request: Some(JobRequest::Install(names)),
            then: None,
        });
    }

    fn tools_reinstall(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        let names: Vec<String> = self
            .tool_targets()
            .into_iter()
            .filter(|name| self.tools.row(name).is_some_and(|row| row.selected))
            .collect();
        if names.is_empty() {
            self.fail("reinstall works on selected tools; mark some, or highlight one");
            return;
        }
        let lines = names
            .iter()
            .map(
                |name| match self.tools.row(name).and_then(|row| row.installed.clone()) {
                    Some(version) => format!("reinstall  {name:<20} installed {version}"),
                    None => format!("install    {name:<20} not installed yet"),
                },
            )
            .collect();
        self.ask(Confirm {
            title: format!("Reinstall {} tool(s)?", names.len()),
            lines,
            scroll: 0,
            yes: false,
            request: Some(JobRequest::Reinstall(names)),
            then: None,
        });
    }

    fn tools_uninstall(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        let names: Vec<String> = self
            .tool_targets()
            .into_iter()
            .filter(|name| {
                self.tools
                    .row(name)
                    .is_some_and(|row| row.selected || row.installed.is_some())
            })
            .collect();
        if names.is_empty() {
            self.fail("nothing to uninstall: the tool is neither selected nor installed");
            return;
        }
        let mut lines: Vec<String> = names
            .iter()
            .map(
                |name| match self.tools.row(name).and_then(|row| row.installed.clone()) {
                    Some(version) => format!("uninstall  {name:<20} installed {version}"),
                    None => format!("uninstall  {name:<20} deselect, not installed"),
                },
            )
            .collect();
        lines.push(String::new());
        lines.push(
            "The tools are dropped from this host's list, or excluded when a preset selects them."
                .into(),
        );
        self.ask(Confirm {
            title: format!("Uninstall {} tool(s)?", names.len()),
            lines,
            scroll: 0,
            yes: false,
            request: Some(JobRequest::Uninstall(names)),
            then: None,
        });
    }

    fn tools_rollback(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        let Some(row) = self.current_tool() else {
            self.info("highlight a tool to roll back");
            return;
        };
        match row.kept.len() {
            0 => {
                let name = row.name.clone();
                self.fail(format!("{name} has no previous version to roll back to"));
            }
            1 => self.confirm_rollback(0),
            _ => {
                let items = row
                    .kept
                    .iter()
                    .enumerate()
                    .map(|(index, version)| MenuItem {
                        keys: String::new(),
                        label: version.clone(),
                        run: Run::RollBack(index),
                    })
                    .collect();
                self.modal = Some(Modal::Menu(Menu {
                    title: format!("Roll back {} to", row.name),
                    items,
                    list: Scroller::default(),
                    filter: None,
                    at: None,
                }));
            }
        }
    }

    /// Asks before rolling the tool under the cursor back to one of the
    /// versions it kept, by its place among them.
    fn confirm_rollback(&mut self, index: usize) {
        let Some(row) = self.current_tool() else {
            return;
        };
        let Some(version) = row.kept.get(index).cloned() else {
            return;
        };
        let (name, installed) = (row.name.clone(), row.installed.clone().unwrap_or_default());
        self.ask(Confirm {
            title: format!("Roll back {name}?"),
            lines: vec![
                format!("rollback   {name:<20} {installed} -> {version}"),
                String::new(),
                "Updates skip the version you roll back from until a newer one is out.".into(),
            ],
            scroll: 0,
            yes: false,
            request: Some(JobRequest::Rollback(name, Some(version))),
            then: None,
        });
    }

    // ----- add-tool form --------------------------------------------------

    /// The key of the asset table entry the form writes (`linux-x86_64`).
    pub fn asset_key(&self) -> String {
        let [key, ..] = self.session.workspace.platform.asset_keys();
        key
    }

    fn open_add_tool(&mut self) {
        let key = self.asset_key();
        let fields = vec![
            Field::text("name", "letters, digits, . _ -", ""),
            Field::choice(
                "kind",
                "left/right or click to change; auto picks github from a repo, cargo from a crate",
                &KIND_CHOICES,
                0,
            ),
            Field::text("repo", "GitHub owner/name, for release downloads", ""),
            Field::text(
                "pin",
                "version pin, such as 15, 15.1, or v1.2.3; empty for newest",
                "",
            ),
            Field::text("crate", "crates.io crate, enables source builds", ""),
            Field::text(
                &format!("asset ({key})"),
                "release asset glob for this platform, such as tool-*-linux-x86_64.tar.gz",
                "",
            ),
            Field::text(
                "bins",
                "binaries to link, separated by spaces or commas",
                "",
            ),
            Field::text(
                "category",
                "optional group for the tools list, such as search or git",
                "",
            ),
            Field::text("description", "one line", ""),
            Field::check(
                "install now",
                "space or click toggles; installs after adding",
                false,
            ),
        ];
        self.modal = Some(Modal::Form(Form::new(
            FormKind::AddTool,
            "Add a tool",
            fields,
        )));
    }

    /// Builds the tool the form describes, or says what is wrong with it.
    pub fn tool_from_form(&self, form: &Form) -> Result<(String, ToolDef), String> {
        let name = form.value(F_NAME).to_string();
        if !is_valid_name(&name) {
            return Err(
                "name: use letters, digits, `.`, `_`, `-`, and don't start with `.`".into(),
            );
        }
        if self.session.workspace.config.tools.contains_key(&name) {
            return Err(format!("name: tools.{name} already exists"));
        }
        let optional = |index: usize| {
            let value = form.value(index);
            (!value.is_empty()).then(|| value.to_string())
        };
        let kind = match form.value(F_KIND) {
            "github" => Some(ToolKind::Github),
            "cargo" => Some(ToolKind::Cargo),
            "npm" => Some(ToolKind::Npm),
            "uv" => Some(ToolKind::Uv),
            _ => None,
        };
        let mut assets = BTreeMap::new();
        if let Some(glob) = optional(F_ASSET) {
            assets.insert(self.asset_key(), glob);
        }
        let bins = form
            .value(F_BINS)
            .split([' ', ','])
            .filter(|bin| !bin.is_empty())
            .map(str::to_string)
            .collect();
        let tool = ToolDef {
            kind,
            description: optional(F_DESCRIPTION),
            category: optional(F_CATEGORY),
            repo: optional(F_REPO),
            pin: optional(F_PIN),
            crate_name: optional(F_CRATE),
            assets,
            bins,
            ..ToolDef::default()
        };
        if tool.kind().is_none() {
            return Err("give a repo or a crate, or pick a kind".into());
        }
        // Let the engine's own checks judge the result before anything is written.
        let mut trial = self.session.workspace.clone();
        trial.config.tools.insert(name.clone(), tool.clone());
        let marker = format!("tools.{name}");
        let problems: Vec<String> = trial
            .validate()
            .into_iter()
            .filter_map(|problem| {
                problem
                    .find(&marker)
                    .map(|position| problem[position..].to_string())
            })
            .collect();
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        Ok((name, tool))
    }

    fn submit_form(&mut self, form: &Form) -> Result<Effect, String> {
        if let Some(job) = &self.job {
            return Err(format!(
                "{} is still running; wait for it to finish",
                job.label
            ));
        }
        match &form.kind {
            FormKind::AddTool => {
                let (name, tool) = self.tool_from_form(form)?;
                let file = self.session.workspace.main_config_file();
                crate::config_edit::add_tool(&file, &name, &tool)
                    .map_err(|error| format!("{error:#}"))?;
                self.reload_config().map_err(|error| {
                    format!("{error}\nthe new definition is in {}", file.display())
                })?;
                self.log_line(format!("added tools.{name} to {}", file.display()));
                self.say(format!("✓ added {name}"), Tone::Success);
                self.want(JobRequest::LoadPlan);
                if form.checked(F_INSTALL_NOW) {
                    return Ok(self.start(JobRequest::Install(vec![name])));
                }
                Ok(Effect::None)
            }
            FormKind::CreatePreset => {
                let name = form.value(0).to_string();
                if !is_valid_name(&name) {
                    return Err(
                        "name: use letters, digits, `.`, `_`, `-`, and don't start with `.`".into(),
                    );
                }
                if self.session.workspace.config.presets.contains_key(&name) {
                    return Err(format!("name: presets.{name} already exists"));
                }
                let tools: Vec<String> = self.tools.marked.iter().cloned().collect();
                if tools.is_empty() {
                    return Err("mark tools in the Tools panel first (space)".into());
                }
                if let Some(unknown) = tools
                    .iter()
                    .find(|tool| !self.session.workspace.config.tools.contains_key(*tool))
                {
                    return Err(format!("{unknown} isn't defined in the config"));
                }
                let description = form.value(1);
                let preset = PresetDef {
                    description: (!description.is_empty()).then(|| description.to_string()),
                    tools,
                    ..PresetDef::default()
                };
                let file = self.session.workspace.main_config_file();
                crate::config_edit::add_preset(&file, &name, &preset)
                    .map_err(|error| format!("{error:#}"))?;
                self.reload_config()
                    .map_err(|error| format!("{error}\nthe new preset is in {}", file.display()))?;
                self.log_line(format!("added presets.{name} to {}", file.display()));
                self.say(
                    format!("✓ created preset {name}; turn it on in the Presets panel"),
                    Tone::Success,
                );
                Ok(Effect::None)
            }
            FormKind::NewPackage => {
                let name = form.value(0).to_string();
                let description = form.value(1);
                let directory = deploy::author::create_package(
                    &self.session.workspace,
                    &name,
                    (!description.is_empty()).then_some(description),
                )
                .map_err(|error| format!("{error:#}"))?;
                self.log_line(format!("created package {name} at {}", directory.display()));
                if form.checked(2) {
                    self.deploy_package_here(&name)?;
                }
                self.reload_onto_package(&name)?;
                self.say(
                    format!("✓ created package {name}; press n to add a file or A to adopt one"),
                    Tone::Success,
                );
                Ok(Effect::None)
            }
            FormKind::NewFile => {
                let package = form.value(0).to_string();
                let file =
                    deploy::author::create_file(&self.session.workspace, &package, form.value(1))
                        .map_err(|error| format!("{error:#}"))?;
                self.log_line(format!("created {}", file.display()));
                self.reload_onto_package(&package)?;
                self.say(format!("✓ created {}", file.display()), Tone::Success);
                Ok(self.edit(file))
            }
            FormKind::Adopt => {
                let package = form.value(1).to_string();
                let home = self.session.workspace.paths.home.clone();
                let path = crate::util::home_path(form.value(0), &home);
                // The move comes first and the deploy after it, so a failed
                // deploy leaves the file in the package, never nowhere.
                let moved = deploy::author::adopt(&self.session.workspace, &path, &package)
                    .map_err(|error| format!("{error:#}"))?;
                self.log_line(format!("moved {} to {}", path.display(), moved.display()));
                self.deploy_package_here(&package)?;
                self.reload_onto_package(&package)?;
                Ok(self.start(JobRequest::Deploy))
            }
            FormKind::NewVar => self.add_var(form),
            FormKind::Setting(setting) => self.save_number(*setting, form.value(0)),
            FormKind::EditVar(name) => {
                let secret = self
                    .session
                    .workspace
                    .config
                    .vars
                    .get(name)
                    .is_some_and(|definition| definition.is_secret());
                let value = form.fields[0].input.text().to_string();
                if secret && value.is_empty() {
                    return Err("type a value, or press Esc to keep the current one".into());
                }
                crate::config_edit::host_var(&self.session.host_path, name, &value)
                    .map_err(|error| format!("{error:#}"))?;
                self.reload_config()?;
                self.log_line(format!("set variable {name}"));
                self.say(format!("✓ set {name}; press d to deploy"), Tone::Success);
                self.want(JobRequest::LoadDotfiles);
                Ok(Effect::None)
            }
        }
    }

    // ----- presets ----------------------------------------------------------

    fn presets_key(&mut self, key: KeyEvent) -> Effect {
        let items = self.preset_items();
        let current = items.get(self.presets.list.cursor).cloned();
        let open = match &current {
            Some(PresetItem::Preset {
                open,
                pinned: false,
                ..
            }) => Some(*open),
            _ => None,
        };
        match key.code {
            KeyCode::Char(' ') => self.toggle_preset(),
            KeyCode::Right | KeyCode::Char('l') => {
                if open == Some(false) {
                    self.open_preset(Some(true));
                }
            }
            KeyCode::Left | KeyCode::Char('h') => match (open, current) {
                (Some(true), _) => self.open_preset(Some(false)),
                // From a line under a preset, go up to the preset.
                (None, Some(item)) => {
                    let parent = items
                        .iter()
                        .position(|other| other.depth() == 0 && other.preset() == item.preset());
                    if let Some(parent) = parent {
                        self.presets.list.cursor = parent;
                    }
                }
                _ => {}
            },
            KeyCode::Char('n') => self.open_create_preset(),
            _ => {}
        }
        Effect::None
    }

    /// Opens or closes the highlighted preset; `None` flips it. Lines under
    /// a preset are left alone.
    fn open_preset(&mut self, open: Option<bool>) {
        let Some(PresetItem::Preset {
            name,
            open: was,
            pinned: false,
        }) = self.current_preset_item()
        else {
            return;
        };
        if open.unwrap_or(!was) {
            self.presets.open.insert(name);
        } else {
            self.presets.open.remove(&name);
        }
    }

    fn toggle_preset(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        // Only a preset's own line turns it on or off, so a stray space on
        // one of its tools changes nothing.
        let Some(PresetItem::Preset { name, .. }) = self.current_preset_item() else {
            return;
        };
        let selected = self.session.workspace.host.presets.contains(&name);
        let result =
            crate::config_edit::host_list(&self.session.host_path, "presets", &name, !selected);
        if let Err(error) = result {
            self.fail(format!("{error:#}"));
            return;
        }
        self.reload_session();
        self.want(JobRequest::LoadPlan);
        self.want(JobRequest::LoadDotfiles);
        let verb = if selected { "turned off" } else { "turned on" };
        self.log_line(format!("{verb} preset {name}"));
        self.say(
            format!(
                "✓ {verb} {name} in host.toml; the plan is being recomputed, then press a to apply"
            ),
            Tone::Success,
        );
    }

    fn open_create_preset(&mut self) {
        if self.tools.marked.is_empty() {
            self.fail("mark tools in the Tools panel first (space), then press n here");
            return;
        }
        let hint = format!(
            "{} marked tool(s) go into the preset",
            self.tools.marked.len()
        );
        self.modal = Some(Modal::Form(Form::new(
            FormKind::CreatePreset,
            "Create a preset from the marked tools",
            vec![
                Field::text("name", &hint, ""),
                Field::text("description", "one line, optional", ""),
            ],
        )));
    }

    // ----- dotfiles ---------------------------------------------------------

    fn dotfiles_key(&mut self, key: KeyEvent) -> Effect {
        let current = self.current_dot();
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(DotRow::Package {
                    name,
                    open: false,
                    pinned: false,
                    ..
                }) = current
                {
                    self.open_package(name, true);
                }
            }
            KeyCode::Left | KeyCode::Char('h') => match current {
                Some(DotRow::Package {
                    name,
                    open: true,
                    pinned: false,
                    ..
                }) => self.open_package(name, false),
                // From a file, go up to its package.
                Some(DotRow::File { package, .. }) => {
                    self.select_dot(Some(&format!("package:{package}")));
                }
                _ => {}
            },
            KeyCode::Char('n') => self.open_new_file(),
            KeyCode::Char('A') => self.open_adopt(),
            KeyCode::Char('P') => self.open_new_package(),
            KeyCode::Char('R') => {
                self.want(JobRequest::LoadDotfiles);
                self.info("checking dotfiles again");
                self.read_config_again();
            }
            KeyCode::Char('d') => return self.start(JobRequest::Deploy),
            KeyCode::Char('c') => self.dotfiles_capture(),
            KeyCode::Char('p') => return self.cycle_palette(),
            KeyCode::Char('f') => self.open_fonts(),
            KeyCode::Char('e') => {
                if let Some(DotRow::File { package, index }) = current {
                    return self.edit_package_file(&package, index);
                }
            }
            _ => {}
        }
        Effect::None
    }

    /// Opens or closes a package in the Dotfiles area, keeping the cursor on it.
    fn open_package(&mut self, name: String, open: bool) {
        let key = format!("package:{name}");
        if open {
            self.dotfiles.open.insert(name);
        } else {
            self.dotfiles.open.remove(&name);
        }
        self.select_dot(Some(&key));
    }

    // ----- editing and adding dotfiles ------------------------------------

    /// Asks the event loop to open a package file's source in the editor.
    fn edit_package_file(&mut self, package: &str, index: usize) -> Effect {
        match self.package_file(package, index) {
            Some(entry) => self.edit(entry.source.clone()),
            None => Effect::None,
        }
    }

    fn edit(&mut self, path: PathBuf) -> Effect {
        if self.editor.is_none() {
            self.fail("set $VISUAL or $EDITOR to edit files from here");
            return Effect::None;
        }
        Effect::Edit(path)
    }

    /// Records how an editor run on `path` went and re-reads the dotfiles,
    /// since the edit may change what a deploy would do.
    pub fn after_edit(&mut self, path: &Path, result: Result<(), String>) {
        let problems = &self.session.workspace.problems;
        let fixing = problems.iter().any(|problem| problem.file == path);
        match result {
            // The file was opened to fix the config, so see whether it did.
            Ok(()) if fixing => {
                self.log_line(format!("edited {}", path.display()));
                self.read_config_again();
            }
            Ok(()) => {
                self.log_line(format!("edited {}", path.display()));
                self.say(
                    format!("✓ edited {}; press d to deploy", path.display()),
                    Tone::Success,
                );
            }
            Err(error) => self.fail(format!("editing {} failed: {error}", path.display())),
        }
        self.want(JobRequest::LoadDotfiles);
        self.settle();
    }

    /// The package the cursor is on or in, as an index into the declared
    /// packages, for a form's package choice. On the Tools tab that is the
    /// package of the cursor's line, or the first package of the tool the
    /// line belongs to. Anywhere else, and on a line with no package behind
    /// it, it is the Dotfiles cursor's.
    fn current_package_index(&self) -> usize {
        let under_tool = match self.current_item() {
            _ if self.tab != Tab::Tools => None,
            Some(ToolItem::Package { name, .. }) => Some(name),
            Some(ToolItem::File { package, .. }) => Some(package),
            _ => self.current_tool().and_then(|row| {
                let tool = self.session.workspace.config.tools.get(&row.name)?;
                tool.packages.first().cloned()
            }),
        };
        let package = under_tool.or_else(|| match self.current_dot() {
            Some(DotRow::Package { name, .. }) => Some(name),
            Some(DotRow::File { package, .. }) => Some(package),
            _ => None,
        });
        self.package_names()
            .iter()
            .position(|name| Some(name) == package.as_ref())
            .unwrap_or(0)
    }

    /// A form's package choice, or a message when there's nothing to choose.
    fn package_field(&mut self) -> Option<Field> {
        let names = self.package_names();
        if names.is_empty() {
            self.info("this config declares no packages; press P to create one");
            return None;
        }
        let options: Vec<&str> = names.iter().map(String::as_str).collect();
        Some(Field::choice(
            "package",
            "left/right or click to change",
            &options,
            self.current_package_index(),
        ))
    }

    fn open_new_package(&mut self) {
        self.modal = Some(Modal::Form(Form::new(
            FormKind::NewPackage,
            "Create a dotfile package",
            vec![
                Field::text("name", "the package's directory in the repo", ""),
                Field::text("description", "one line, optional", ""),
                Field::check(
                    "deploy here",
                    "space or click toggles; adds the package to this host's host.toml",
                    true,
                ),
            ],
        )));
    }

    fn open_new_file(&mut self) {
        let Some(package) = self.package_field() else {
            return;
        };
        self.modal = Some(Modal::Form(Form::new(
            FormKind::NewFile,
            "Create a file in a package",
            vec![
                package,
                Field::text(
                    "path",
                    "relative to $HOME, such as .config/tool/config.toml; end it in .tmpl for a template",
                    "",
                ),
            ],
        )));
    }

    fn open_adopt(&mut self) {
        let Some(package) = self.package_field() else {
            return;
        };
        self.modal = Some(Modal::Form(Form::new(
            FormKind::Adopt,
            "Adopt a file from your home directory",
            vec![
                Field::text(
                    "file",
                    "such as ~/.config/tool/config.toml; it moves into the repo and is linked back. Don't adopt keys or tokens: the repo is pushed",
                    "~/",
                ),
                package,
            ],
        )));
    }

    /// Makes sure this host deploys `package`, adding it to `host.toml`.
    fn deploy_package_here(&mut self, package: &str) -> Result<(), String> {
        if self.session.selection.packages.contains(package) {
            return Ok(());
        }
        crate::config_edit::host_list(&self.session.host_path, "packages", package, true)
            .map_err(|error| format!("{error:#}"))?;
        self.log_line(format!("added package {package} to host.toml"));
        Ok(())
    }

    /// Reloads after a form changed the repo or `host.toml`, and puts the
    /// cursor on `package`, opened.
    fn reload_onto_package(&mut self, package: &str) -> Result<(), String> {
        self.reload_config()?;
        self.show_package(package);
        self.want(JobRequest::LoadDotfiles);
        Ok(())
    }

    fn pick_palette(&mut self, name: String) -> Effect {
        if self.session.workspace.palette_name() == Some(name.as_str()) {
            self.info(format!("{name} is already the active palette"));
            return Effect::None;
        }
        self.start(JobRequest::SetPalette(name))
    }

    fn cycle_palette(&mut self) -> Effect {
        let names = self.palette_names();
        if names.len() < 2 {
            self.info("there is no other palette to switch to");
            return Effect::None;
        }
        let current = self.session.workspace.palette_name();
        let next = match names.iter().position(|name| Some(name.as_str()) == current) {
            Some(index) => (index + 1) % names.len(),
            None => 0,
        };
        self.pick_palette(names[next].clone())
    }

    fn open_fonts(&mut self) {
        let active = self.session.workspace.font();
        self.modal = Some(Modal::Fonts(FontPicker::new(active)));
    }

    fn pick_font(&mut self, font: &Font) -> Effect {
        self.start(JobRequest::SetFont(font.name.to_string()))
    }

    fn dotfiles_capture(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        if self.dotfiles.edited.is_empty() {
            self.info("no rendered files were edited in place");
            return;
        }
        let mut lines = Vec::new();
        for edit in &self.dotfiles.edited {
            lines.extend(capture_preview(edit));
            lines.push(String::new());
        }
        let capturable = self
            .dotfiles
            .edited
            .iter()
            .filter(|edit| edit.problem.is_none())
            .count();
        let request = (capturable > 0).then_some(JobRequest::Capture);
        self.ask(Confirm {
            title: if capturable > 0 {
                format!("Capture {capturable} edited file(s) into their templates?")
            } else {
                "Edits that can't be captured".into()
            },
            lines,
            scroll: 0,
            yes: false,
            request,
            then: None,
        });
    }

    fn open_edit_var(&mut self, name: String) {
        let definition = self.session.workspace.config.vars.get(&name);
        let secret = definition.is_some_and(|definition| definition.is_secret());
        let describe = definition
            .and_then(|definition| definition.description())
            .unwrap_or("template variable");
        let field = if secret {
            Field::secret("value", &format!("{describe} (secret, shown as asterisks)"))
        } else {
            let current = self
                .session
                .workspace
                .host
                .vars
                .get(&name)
                .map(String::as_str)
                .or_else(|| definition.and_then(|definition| definition.default_value()))
                .unwrap_or("");
            Field::text("value", describe, current)
        };
        self.modal = Some(Modal::Form(Form::new(
            FormKind::EditVar(name.clone()),
            &format!("Set variable {name}"),
            vec![field],
        )));
    }

    // ----- settings ---------------------------------------------------------

    fn settings_key(&mut self, key: KeyEvent) -> Effect {
        let row = self.current_settings_row();
        match (key.code, row) {
            (KeyCode::Char('R'), _) => {
                self.want(JobRequest::LoadSync);
                self.want(JobRequest::LoadSchedule);
                self.info("checking the repos and the schedule");
                self.read_config_again();
            }
            (KeyCode::Char('e'), Some(SettingsRow::Problem(index))) => {
                if let Some(problem) = self.session.workspace.problems.get(index) {
                    return self.edit(problem.file.clone());
                }
            }
            (KeyCode::Char('s'), _) => return self.start(JobRequest::Sync),
            (KeyCode::Char('n'), _) => self.open_new_var(),
            (
                KeyCode::Right | KeyCode::Left | KeyCode::Char('l' | 'h' | ' '),
                Some(SettingsRow::Section {
                    section,
                    open,
                    pinned: false,
                    ..
                }),
            ) => {
                let wanted = match key.code {
                    KeyCode::Right | KeyCode::Char('l') => true,
                    KeyCode::Left | KeyCode::Char('h') => false,
                    _ => !open,
                };
                self.open_section(section, wanted);
            }
            // Left on a line goes to the section it is under.
            (KeyCode::Left | KeyCode::Char('h'), Some(row)) => {
                let section = SettingsRow::Section {
                    section: row.section(),
                    count: 0,
                    open: true,
                    pinned: false,
                };
                self.select_settings_row(&section);
            }
            (KeyCode::Char('e'), Some(SettingsRow::Variable(name))) => self.open_edit_var(name),
            (KeyCode::Char('e'), Some(SettingsRow::Option(setting))) => self.open_setting(setting),
            (KeyCode::Char('x'), Some(SettingsRow::Variable(name))) => {
                self.confirm_remove_var(name)
            }
            _ => {}
        }
        Effect::None
    }

    /// Opens or closes a section of the Settings tab, keeping the cursor
    /// on its line.
    fn open_section(&mut self, section: Section, open: bool) {
        if open {
            self.settings.closed.remove(&section);
        } else {
            self.settings.closed.insert(section);
        }
    }

    /// Whether a job that may be writing the config files is running, in
    /// which case it says so.
    fn config_is_busy(&mut self) -> bool {
        self.job.as_ref().is_some_and(|job| job.reload) && self.refuse_if_busy()
    }

    /// Reads every config file again and brings the trees in line, with
    /// each area's cursor on the line it was on.
    fn reload_config(&mut self) -> Result<(), String> {
        let mut result = Ok(());
        let before = self.session.workspace.problems.clone();
        // The lines are read before the config is, to find them again.
        self.keeping_cursors(|app| {
            result = app.session.reload().map_err(|error| format!("{error:#}"));
            if result.is_ok() {
                app.refresh_package_files();
            }
            // What the last preview listed was read from a config that no
            // longer loads.
            if app.session.workspace.is_bad() {
                if let Some(items) = &mut app.dotfiles.items {
                    items.clear();
                }
                app.dotfiles.edited.clear();
            }
        });
        result?;
        // A problem counts as new by what it says, not by where it is in
        // the list or on which line of its file.
        let said = |problem: &crate::config::Problem| {
            let message = without_place(&problem.message);
            (problem.kind, problem.file.clone(), message)
        };
        let known: Vec<_> = before.iter().map(said).collect();
        let problems = &self.session.workspace.problems;
        self.problems_appeared = problems
            .iter()
            .any(|problem| !known.contains(&said(problem)));
        self.close_menu_of(|run| matches!(run, Run::Choose(..)));
        Ok(())
    }

    /// Reads the config files again, for a change made outside dfutil: a
    /// fix to a problem, or a new one. Says which when it is either.
    fn read_config_again(&mut self) {
        let had_problems = !self.session.workspace.problems.is_empty();
        // A job that changes things reads the config itself when it ends.
        // Only a wait for a fix is worth a word about it.
        if self.job.as_ref().is_some_and(|job| job.reload) {
            if had_problems {
                self.refuse_if_busy();
            }
            return;
        }
        match self.reload_config() {
            Ok(()) if self.session.workspace.problems.is_empty() => {
                if had_problems {
                    self.say("✓ the config loads again", Tone::Success);
                }
            }
            // The same problems as before are said again.
            Ok(()) => self.problems_appeared = true,
            Err(error) => self.fail(format!("reading the config failed: {error}")),
        }
        self.want(JobRequest::LoadPlan);
        self.want(JobRequest::LoadDotfiles);
    }

    /// Says how many problems the config files have, and what that stops.
    fn report_problems(&mut self) {
        let workspace = &self.session.workspace;
        let count = workspace.problems.len();
        let stops = if workspace.is_bad() {
            "nothing is applied until the config loads"
        } else {
            "update dfutil to apply changes"
        };
        self.fail(format!("{count} config problem(s): {stops}"));
    }

    /// Why a job can't run while the config has a problem, when it can't.
    /// The job applies the same rule itself; asking first keeps a dialog
    /// from offering what would only fail.
    fn refusal(&self, request: &JobRequest) -> Option<String> {
        let only: Option<BTreeSet<String>> = match request {
            JobRequest::LoadPlan
            | JobRequest::LoadDotfiles
            | JobRequest::LoadSync
            | JobRequest::LoadSchedule
            | JobRequest::Sync
            | JobRequest::Update => return None,
            JobRequest::Reinstall(names) | JobRequest::Install(names) => {
                Some(names.iter().cloned().collect())
            }
            _ => None,
        };
        let refused = self.session.check(only.as_ref()).err()?;
        Some(format!("{refused:#}"))
    }

    /// Opens a yes/no dialog, unless it asks for a job the config's
    /// problems refuse, which it says instead.
    fn ask(&mut self, confirm: Confirm) {
        match confirm
            .request
            .as_ref()
            .and_then(|request| self.refusal(request))
        {
            Some(refused) => self.fail(refused),
            None => self.modal = Some(Modal::Confirm(confirm)),
        }
    }

    // ----- options ----------------------------------------------------------

    /// The value of a setting that is in force, and the file it comes
    /// from: "default" when no file sets it, and "every host" for one the
    /// dotfiles repo holds for all of them.
    pub fn setting_value(&self, setting: Setting) -> (String, &'static str) {
        const HOST: &str = "host.toml";
        const REPO: &str = "dfutil.toml";
        const DEFAULT: &str = "default";
        const SHARED: &str = "every host";
        let workspace = &self.session.workspace;
        let (host, settings) = (&workspace.host, &workspace.config.settings);
        let from = |host: bool, repo: bool| match (host, repo) {
            (true, _) => HOST,
            (false, true) => REPO,
            (false, false) => DEFAULT,
        };
        match setting {
            Setting::StartTab => (
                Tab::starting(host.start_tab.unwrap_or_default())
                    .title()
                    .into(),
                from(host.start_tab.is_some(), false),
            ),
            Setting::ToolsGroup => (
                Grouping::starting(host.tools_group.unwrap_or_default())
                    .label()
                    .into(),
                from(host.tools_group.is_some(), false),
            ),
            Setting::KeepVersions => (
                workspace.keep_versions().to_string(),
                from(host.keep_versions.is_some(), false),
            ),
            Setting::Palette => (
                workspace.palette_name().unwrap_or("none").into(),
                from(host.palette.is_some(), settings.palette.is_some()),
            ),
            Setting::Font => (
                workspace.font_name().unwrap_or("none").into(),
                from(host.font.is_some(), settings.font.is_some()),
            ),
            Setting::Scope => (
                workspace.paths.scope.to_string(),
                from(host.scope.is_some(), settings.scope.is_some()),
            ),
            Setting::Build => (
                build_name(workspace.build_mode()).into(),
                match (host.build, settings.build) {
                    (Some(_), _) => HOST,
                    (None, Some(build)) if build == workspace.build_mode() => REPO,
                    (None, _) if workspace.build_mode() == BuildMode::Source => "a preset",
                    (None, _) => DEFAULT,
                },
            ),
            // The file can't say whether it sets pull or leaves the default.
            Setting::Pull => (pull_name(settings.pull).into(), SHARED),
            Setting::CacheTime => (
                format!("{} s", settings.cache_ttl.unwrap_or(DEFAULT_CACHE_TTL)),
                SHARED,
            ),
        }
    }

    /// What a setting can be set to: what each choice is called, and the
    /// text saved for it. A choice that saves nothing takes the key out
    /// of `host.toml`, so the repo's own setting applies again.
    pub fn setting_choices(&self, setting: Setting) -> Vec<(String, Option<String>)> {
        let saved = |names: &[&str]| -> Vec<(String, Option<String>)> {
            names
                .iter()
                .map(|name| (name.to_string(), Some(name.to_string())))
                .collect()
        };
        let unset = ("not set here".to_string(), None);
        match setting {
            Setting::StartTab => Tab::ALL
                .into_iter()
                .zip(["todo", "tools", "presets", "dotfiles", "settings"])
                .map(|(tab, saved)| (tab.title().to_string(), Some(saved.to_string())))
                .collect(),
            Setting::ToolsGroup => saved(&Grouping::ALL.map(Grouping::label)),
            Setting::Palette => {
                let names = self.palette_names();
                saved(&names.iter().map(String::as_str).collect::<Vec<_>>())
            }
            Setting::Scope => saved(&["user", "system"])
                .into_iter()
                .chain([unset])
                .collect(),
            Setting::Build => saved(&["prebuilt", "source"])
                .into_iter()
                .chain([unset])
                .collect(),
            Setting::Pull => saved(&["rebase", "ff-only"]),
            Setting::Font | Setting::KeepVersions | Setting::CacheTime => Vec::new(),
        }
    }

    /// Opens what changes a setting: a list of its choices, the font
    /// picker, or a field for a number.
    fn open_setting(&mut self, setting: Setting) {
        if setting == Setting::Font {
            self.open_fonts();
            return;
        }
        if setting.is_number() {
            let workspace = &self.session.workspace;
            let (current, hint) = match setting {
                Setting::KeepVersions => (
                    workspace.keep_versions() as u64,
                    "a whole number; 0 keeps none",
                ),
                _ => (
                    workspace
                        .config
                        .settings
                        .cache_ttl
                        .unwrap_or(DEFAULT_CACHE_TTL),
                    "seconds, as a whole number",
                ),
            };
            self.modal = Some(Modal::Form(Form::new(
                FormKind::Setting(setting),
                &format!("Set {}", setting.label()),
                vec![Field::text(setting.label(), hint, &current.to_string())],
            )));
            return;
        }
        let choices = self.setting_choices(setting);
        if choices.is_empty() {
            self.info("this config has no palettes to choose from");
            return;
        }
        let (current, _) = self.setting_value(setting);
        let mut list = Scroller::default();
        list.cursor = choices
            .iter()
            .position(|(label, saved)| saved.is_some() && label.eq_ignore_ascii_case(&current))
            .unwrap_or(0);
        let items = choices
            .into_iter()
            .enumerate()
            .map(|(index, (label, _))| MenuItem {
                keys: String::new(),
                label,
                run: Run::Choose(setting, index),
            })
            .collect();
        self.modal = Some(Modal::Menu(Menu {
            title: format!("Set {}", setting.label()),
            items,
            list,
            filter: None,
            at: None,
        }));
    }

    /// Saves the choice at `index` for a setting. A change of scope asks
    /// first.
    fn choose_setting(&mut self, setting: Setting, index: usize) -> Effect {
        let Some((label, saved)) = self.setting_choices(setting).into_iter().nth(index) else {
            return Effect::None;
        };
        let (current, source) = self.setting_value(setting);
        let set_here = setting.shared() || source == "host.toml";
        // A config that is bad may show a value its file doesn't hold.
        let same = label.eq_ignore_ascii_case(&current) && !self.session.workspace.is_bad();
        if saved.is_some() && set_here && same {
            self.info(format!("{} is already {label}", setting.label()));
            return Effect::None;
        }
        if saved.is_none() && !set_here {
            self.info(format!("{} is not set in host.toml", setting.label()));
            return Effect::None;
        }
        match setting {
            Setting::Palette => self.pick_palette(label),
            // Only a scope other than the one in force moves anything.
            Setting::Scope if !same => {
                self.ask(Confirm {
                    title: "Change where tools are installed?".into(),
                    lines: vec![
                        format!("scope      {current} -> {label}"),
                        String::new(),
                        "Tools installed under the scope you leave stay where they are, and".into(),
                        "dfutil stops tracking them. The system scope installs under /usr/local"
                            .into(),
                        "and needs write access there.".into(),
                    ],
                    scroll: 0,
                    yes: false,
                    request: None,
                    then: Some(Then::Choose(setting, index)),
                });
                Effect::None
            }
            _ => self.save_choice(setting, &label, saved.as_deref()),
        }
    }

    /// Writes a setting's choice to the file it lives in, then reads the
    /// config again.
    fn save_choice(&mut self, setting: Setting, label: &str, saved: Option<&str>) -> Effect {
        if self.config_is_busy() {
            return Effect::None;
        }
        let written = match saved {
            Some(text) if setting.shared() => crate::config_edit::setting(
                &self.session.workspace.main_config_file(),
                setting.key(),
                text,
            ),
            saved => crate::config_edit::host_set(&self.session.host_path, setting.key(), saved),
        };
        if let Err(error) = written
            .map_err(|error| format!("{error:#}"))
            .and_then(|()| self.reload_config())
        {
            self.fail(error);
            return Effect::None;
        }
        self.after_setting(setting, label);
        Effect::None
    }

    /// Saves a number typed for a setting.
    fn save_number(&mut self, setting: Setting, text: &str) -> Result<Effect, String> {
        let written = match setting {
            Setting::KeepVersions => {
                let number: u32 = text
                    .parse()
                    .map_err(|_| "type a whole number, 0 or more".to_string())?;
                crate::config_edit::host_number(
                    &self.session.host_path,
                    setting.key(),
                    Some(number.into()),
                )
            }
            _ => {
                // As large as the file can hold a whole number.
                let seconds: i64 = text
                    .parse()
                    .ok()
                    .filter(|seconds| *seconds >= 0)
                    .ok_or_else(|| "type a whole number of seconds".to_string())?;
                crate::config_edit::setting(
                    &self.session.workspace.main_config_file(),
                    setting.key(),
                    seconds,
                )
            }
        };
        written.map_err(|error| format!("{error:#}"))?;
        self.reload_config()?;
        self.after_setting(setting, text);
        Ok(Effect::None)
    }

    /// Says a setting was saved, and brings what shows it up to date.
    fn after_setting(&mut self, setting: Setting, label: &str) {
        let file = if setting.shared() {
            "dfutil.toml"
        } else {
            "host.toml"
        };
        self.log_line(format!("set {} to {label} in {file}", setting.key()));
        self.say(format!("✓ {}: {label}", setting.label()), Tone::Success);
        match setting {
            Setting::ToolsGroup => {
                let host = &self.session.workspace.host;
                let grouping = Grouping::starting(host.tools_group.unwrap_or_default());
                self.change_tools(|tools| tools.grouping = grouping);
            }
            // What is installed, and what templates render to, follow.
            Setting::Scope | Setting::Build => {
                self.want(JobRequest::LoadPlan);
                self.want(JobRequest::LoadDotfiles);
            }
            _ => {}
        }
    }

    /// Carries out what a dialog asked about.
    fn confirmed(&mut self, then: Then) -> Effect {
        match then {
            Then::RemoveVar(name) => self.remove_var(&name),
            Then::Choose(setting, index) => {
                if let Some((label, saved)) = self.setting_choices(setting).into_iter().nth(index) {
                    return self.save_choice(setting, &label, saved.as_deref());
                }
            }
        }
        Effect::None
    }

    // ----- adding and removing variables ----------------------------------

    fn open_new_var(&mut self) {
        self.modal = Some(Modal::Form(Form::new(
            FormKind::NewVar,
            "New variable",
            vec![
                Field::text(
                    "name",
                    "letters, digits, and _; templates write {{ name }}",
                    "",
                ),
                Field::text("description", "what it is for (optional)", ""),
                Field::check(
                    "secret",
                    "a secret's value stays out of the repo, the screen, and the log",
                    false,
                ),
                Field::text("value", input::NEW_VAR_DEFAULT_HINT, ""),
            ],
        )));
    }

    /// Declares a variable in the main repo's config. A secret's value
    /// goes to this host's `host.toml` only.
    fn add_var(&mut self, form: &Form) -> Result<Effect, String> {
        let name = form.value(input::NEW_VAR_NAME).to_string();
        let description = Some(form.value(input::NEW_VAR_DESCRIPTION).to_string())
            .filter(|text| !text.is_empty());
        let secret = form.checked(input::NEW_VAR_SECRET);
        // A value keeps the spaces around it, as an edited one does.
        let value = form.fields[input::NEW_VAR_VALUE].input.text().to_string();
        if self.session.workspace.config.vars.contains_key(&name) {
            return Err(format!("{name} is already declared"));
        }
        let default = Some(value.clone()).filter(|text| !secret && !text.is_empty());
        let definition = match (&default, &description, secret) {
            (Some(default), None, false) => VarDef::Value(default.clone()),
            _ => VarDef::Detailed(VarDetail {
                value: default,
                description,
                secret,
            }),
        };
        let config = self.session.workspace.main_config_file();
        crate::config_edit::add_var(&config, &name, &definition)
            .map_err(|error| format!("{error:#}"))?;
        if secret && !value.is_empty() {
            crate::config_edit::host_var(&self.session.host_path, &name, &value)
                .map_err(|error| format!("{error:#}"))?;
        }
        self.reload_config()?;
        self.settings.closed.remove(&Section::Variables);
        self.select_settings_row(&SettingsRow::Variable(name.clone()));
        self.log_line(format!("added variable {name} to {}", config.display()));
        self.say(format!("✓ added {name}"), Tone::Success);
        self.want(JobRequest::LoadDotfiles);
        Ok(Effect::None)
    }

    /// Asks before removing a variable, or says why it can't go: a
    /// template still names it, or another repo declares it.
    fn confirm_remove_var(&mut self, name: String) {
        let workspace = &self.session.workspace;
        let users = deploy::templates_naming(workspace, &name);
        if !users.is_empty() {
            let mut lines = vec![
                format!("{} template(s) still name {name}:", users.len()),
                String::new(),
            ];
            lines.extend(users.iter().map(|path| path.display().to_string()));
            lines.push(String::new());
            lines.push("Take it out of them first, then remove it here.".into());
            self.ask(Confirm {
                title: format!("{name} is still in use"),
                lines,
                scroll: 0,
                yes: false,
                request: None,
                then: None,
            });
            return;
        }
        let config = workspace.main_config_file();
        let declaring = workspace.files_declaring_var(&name);
        // Removing it here would leave the other repo's declaration, and
        // take this host's value from under it.
        if let Some(other) = declaring.iter().find(|file| **file != config) {
            let also = if declaring.contains(&config) {
                "also "
            } else {
                ""
            };
            self.fail(format!(
                "{name} is {also}declared in {}; remove it there",
                other.display()
            ));
            return;
        }
        if declaring.is_empty() {
            self.fail(format!(
                "{name} is declared in another repo's dfutil.toml; remove it there"
            ));
            return;
        }
        self.ask(Confirm {
            title: format!("Remove variable {name}?"),
            lines: vec![
                format!("remove     {name}"),
                String::new(),
                format!("It is taken out of [vars] in {}", config.display()),
                "and this host's value out of host.toml. No template names it.".into(),
                String::new(),
                "Another host that still sets it in its own host.toml keeps the value".into(),
                "there, unused, and dfutil notes it.".into(),
            ],
            scroll: 0,
            yes: false,
            request: None,
            then: Some(Then::RemoveVar(name)),
        });
    }

    fn remove_var(&mut self, name: &str) {
        if self.config_is_busy() {
            return;
        }
        // A template may have picked the name up since the dialog opened.
        if !deploy::templates_naming(&self.session.workspace, name).is_empty() {
            self.fail(format!("a template names {name} now, so it stays"));
            return;
        }
        let config = self.session.workspace.main_config_file();
        let removed = crate::config_edit::remove_var(&config, name)
            .and_then(|_| crate::config_edit::remove_var(&self.session.host_path, name))
            .map_err(|error| format!("{error:#}"))
            .and_then(|_| self.reload_config());
        match removed {
            Ok(()) => {
                self.log_line(format!("removed variable {name} from {}", config.display()));
                self.say(format!("✓ removed {name}"), Tone::Success);
                self.want(JobRequest::LoadDotfiles);
            }
            Err(error) => self.fail(error),
        }
    }

    fn confirm_update(&mut self) {
        if self.refuse_if_busy() {
            return;
        }
        // With a problem in the config, dfutil's own update is all it does,
        // unless the sync brings the fix.
        let alone = !self.session.workspace.problems.is_empty();
        let mut lines = if alone {
            vec![
                "A config file has a problem, so update syncs every repo first (local".to_string(),
                "changes are stashed and reapplied). If that fixes the config, everything"
                    .to_string(),
                "is updated as usual. If not, only dfutil is updated.".to_string(),
            ]
        } else {
            vec![
                "Update syncs every repo (local changes are stashed and reapplied),".to_string(),
                "redeploys dotfiles, then installs whatever tool changes that brought.".to_string(),
            ]
        };
        if let Some((incoming, _)) = &self.repos.data {
            lines.push(String::new());
            for repo in incoming {
                lines.push(format!(
                    "{}: {} incoming commit(s)",
                    repo.root,
                    repo.commits.len()
                ));
            }
        }
        self.ask(Confirm {
            title: if alone {
                "Sync and update dfutil now?".into()
            } else {
                "Update everything now?".into()
            },
            lines,
            scroll: 0,
            yes: false,
            request: Some(JobRequest::Update),
            then: None,
        });
    }
}

/// How long a release list stays fresh when the config doesn't say.
const DEFAULT_CACHE_TTL: u64 = 3600;

fn build_name(build: BuildMode) -> &'static str {
    match build {
        BuildMode::Prebuilt => "prebuilt",
        BuildMode::Source => "source",
    }
}

fn pull_name(pull: PullMode) -> &'static str {
    match pull {
        PullMode::Rebase => "rebase",
        PullMode::FfOnly => "ff-only",
    }
}

/// The menu item that shows `tab`, chosen with the tab's digit.
fn go_to(tab: Tab) -> MenuItem {
    MenuItem {
        keys: (tab.index() + 1).to_string(),
        label: format!("Go to the {} tab", tab.title()),
        run: Run::Tab(tab),
    }
}

fn past_tense(action: Action) -> &'static str {
    match action {
        Action::Install => "installed",
        Action::Upgrade => "upgraded",
        Action::Reinstall => "reinstalled",
        Action::Uninstall => "removed",
        Action::Keep | Action::Available | Action::Error => "kept",
    }
}

/// One line per planned change, for the confirm dialog.
pub fn plan_lines(plan: &Plan) -> Vec<String> {
    let mut lines: Vec<String> = plan
        .changes()
        .map(|row| {
            let detail = match row.action {
                Action::Install => row.available.clone().unwrap_or_default(),
                _ => row.why.clone(),
            };
            format!(
                "{:<10} {:<20} {}",
                action_label(row.action),
                row.name,
                clean(&detail)
            )
        })
        .collect();
    let errors = plan.errors().count();
    if errors > 0 {
        lines.push(String::new());
        lines.push(format!(
            "{errors} tool(s) could not be looked up and are left alone."
        ));
    }
    lines
}

/// What would change when `edit` is captured, as unified-diff lines.
pub fn capture_preview(edit: &Edited) -> Vec<String> {
    let mut text = format!("{} was edited in place\n", edit.target.display());
    match (&edit.problem, &edit.captured) {
        (Some(problem), _) => text.push_str(&format!("  can't capture: {problem}\n")),
        (None, Some(captured)) => {
            let current = std::fs::read_to_string(&edit.template).unwrap_or_default();
            let diff = similar::TextDiff::from_lines(&current, captured);
            text.push_str(&format!("  would update {}:\n", edit.template.display()));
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
    text.lines().map(clean).collect()
}

/// Past-tense log lines for a deploy, plus the number of errors.
pub fn deploy_summary(items: &[Item]) -> (Vec<String>, usize) {
    let mut lines = Vec::new();
    let mut errors = 0;
    let mut changed = 0;
    for item in items {
        let verb = match item.change {
            Change::Unchanged | Change::Skipped => continue,
            Change::Error => {
                errors += 1;
                "error"
            }
            Change::Linked => "linked",
            Change::Rerendered => "re-rendered",
            Change::BackedUp => "backed up and linked",
            Change::Pruned => "removed",
        };
        if item.change != Change::Error {
            changed += 1;
        }
        let detail = if item.detail.is_empty() {
            String::new()
        } else {
            format!(" ({})", item.detail)
        };
        lines.push(format!("dotfile {verb}: {}{detail}", item.target.display()));
    }
    if changed == 0 && errors == 0 && !items.is_empty() {
        lines.push("dotfiles: nothing to change".into());
    }
    (lines, errors)
}

/// What a deploy would do to a dotfile target, in a few words.
pub fn change_verb(change: deploy::Change) -> &'static str {
    match change {
        Change::Unchanged => "linked",
        Change::Linked => "will link",
        Change::Rerendered => "will re-render",
        Change::BackedUp => "real file in the way",
        Change::Pruned => "will remove",
        Change::Skipped => "skipped",
        Change::Error => "error",
    }
}

/// A problem's message without its `line N, column N: `, which moves when a
/// line is added above the mistake.
pub(super) fn without_place(message: &str) -> String {
    let digits = |text: &str| {
        text.find(|character: char| !character.is_ascii_digit())
            .unwrap_or(text.len())
    };
    for (start, word) in message.match_indices("line ") {
        let line = &message[start + word.len()..];
        let Some(column) = line[digits(line)..].strip_prefix(", column ") else {
            continue;
        };
        let Some(rest) = column[digits(column)..].strip_prefix(": ") else {
            continue;
        };
        if digits(line) > 0 && digits(column) > 0 {
            return format!("{}{rest}", &message[..start]);
        }
    }
    message.to_string()
}
