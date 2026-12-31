//! Tests drive [`App`] with key presses and mouse clicks and render it into a
//! `TestBackend`. Every fixture lives in a temp directory used as `$HOME`, and
//! tools are `script` kinds, so nothing touches the network or the real home.

use super::app::{App, Effect, Modal, Tone};
use super::job::{self, JobEvent, JobOutput, JobRequest};
use super::mouse::{Hit, Scroll};
use super::preview::{self, Hide, Preview};
use super::state::{
    DotRow, Grouping, Panel, PresetItem, RepoRow, Scroller, Section, Setting, SettingsRow, Tab,
    TodoRow, ToolItem, ToolPart, scroll_position, tree_guide,
};
use super::ui;
use crate::gitops::{Incoming, Outgoing};
use crate::ops::{self, Session};
use crate::plan::{Action, Notes};
use crate::remote::ReleaseNote;
use crate::schedule;
use crate::version::Candidate;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::style::{Color, Modifier};
use std::collections::HashSet;

const REPO: &str = r#"
[settings]
palette = "mocha"

[vars]
editor = "nvim"
token = { value = "s3cretvalue", secret = true }

[packages]
zsh = {}

[tools.hello]
kind = "script"
category = "greet"
description = "says hello"
install = "mkdir -p \"$DFUTIL_TOOL_DIR\" && printf '#!/bin/sh\necho hi\n' > \"$DFUTIL_TOOL_DIR/hello\" && chmod +x \"$DFUTIL_TOOL_DIR/hello\""
version = "echo 1.0.0"
bins = ["hello=hello"]
packages = ["zsh"]

[tools.extra]
kind = "script"
install = "true"
version = "echo 2.0.0"

[presets.base]
description = "the basics"
tools = ["hello"]
packages = ["zsh"]

[presets.more]
extends = ["base"]
tools = ["extra"]
"#;

const WIDTH: u16 = 140;
const HEIGHT: u16 = 44;

pub(super) struct Fixture {
    pub(super) home: tempfile::TempDir,
    pub(super) app: App,
    /// The size of the terminal the app is drawn into.
    pub(super) width: u16,
    pub(super) height: u16,
}

impl Fixture {
    fn new() -> Self {
        Self::with_config(REPO, &[])
    }

    /// A fixture whose repo holds `config` as its `dfutil.toml`, and
    /// `files` (path in the repo, text) beside the usual ones.
    fn with_config(config: &str, files: &[(&str, &str)]) -> Self {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        let write = |relative: &str, text: &str| {
            let path = repo.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("dfutil.toml", config);
        for (relative, text) in files {
            write(relative, text);
        }
        write("zsh/.zshrc", "plain\n");
        write(
            "zsh/.config/zsh/theme.zsh.tmpl",
            "export EDITOR={{ editor }}\nplain line\n",
        );
        write("palettes/mocha.toml", "base = \"#111111\"\n");
        write("palettes/latte.toml", "base = \"#eeeeee\"\n");
        let host = home.path().join(".config/dfutil/host.toml");
        let quiet = |_: String| {};
        ops::init(
            &host,
            home.path(),
            "~/dotfiles",
            None,
            vec!["base".into()],
            None,
            &quiet,
        )
        .unwrap();
        Self::over(home)
    }

    /// A fixture on a home that is set up already, its `host.toml` in the
    /// usual place.
    pub(super) fn over(home: tempfile::TempDir) -> Self {
        let host = home.path().join(".config/dfutil/host.toml");
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        Self {
            home,
            app: App::new(session),
            width: WIDTH,
            height: HEIGHT,
        }
    }

    /// Starts the UI again on the files as they are, as a new run would.
    pub(super) fn reopen(&mut self) {
        let host = self.home.path().join(".config/dfutil/host.toml");
        let session = Session::load(&host, Some(self.home.path()), true).unwrap();
        self.app = App::new(session);
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.home.path().join("dotfiles/dfutil.toml")).unwrap()
    }

    fn host_text(&self) -> String {
        std::fs::read_to_string(self.home.path().join(".config/dfutil/host.toml")).unwrap()
    }

    /// Runs one job to completion on this thread, as the worker would.
    pub(super) fn run(&mut self, request: JobRequest) {
        let context = self.app.context();
        let result =
            job::run(request, &context, &|_line: String| {}).map_err(|error| format!("{error:#}"));
        self.app.on_event(JobEvent::Done(result));
    }

    /// Runs every queued refresh, standing in for the event loop's `pump`.
    /// The schedule lookup is faked: it would read the real systemd units.
    pub(super) fn settle(&mut self) {
        for _ in 0..20 {
            match self.app.pump() {
                Effect::Start(JobRequest::LoadSchedule) => {
                    self.app
                        .on_event(JobEvent::Done(Ok(JobOutput::Schedule(schedule::Status {
                            installed: false,
                            schedule: None,
                            next_run: None,
                            last_result: None,
                        }))));
                }
                Effect::Start(request) => self.run(request),
                _ => return,
            }
        }
        panic!("refreshes kept coming");
    }

    /// Re-reads the dotfiles preview, as the app does after a change.
    pub(super) fn refresh_dotfiles(&mut self) {
        self.app.want(JobRequest::LoadDotfiles);
        self.settle();
    }

    pub(super) fn press(&mut self, code: KeyCode) -> Effect {
        self.app.handle_key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ))
    }

    pub(super) fn ch(&mut self, character: char) -> Effect {
        self.press(KeyCode::Char(character))
    }

    pub(super) fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.ch(character);
        }
    }

    pub(super) fn screen(&self) -> String {
        buffer_text(&self.buffer())
    }

    /// The app as the terminal would show it.
    pub(super) fn buffer(&self) -> Buffer {
        draw(&self.app, self.width, self.height)
    }

    fn status(&self) -> String {
        self.app
            .status
            .as_ref()
            .map(|status| status.text.clone())
            .unwrap_or_default()
    }

    pub(super) fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> Effect {
        // Draw first, as the event loop does, so the hit map is current.
        self.buffer();
        self.app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// Left-clicks the first cell where `needle` appears on screen.
    pub(super) fn click_text(&mut self, needle: &str) -> Effect {
        let (column, row) = position_of(&self.screen(), needle);
        self.mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    /// Left-clicks the region the last frame drew for `hit`.
    pub(super) fn click_hit(&mut self, hit: Hit) -> Effect {
        self.buffer();
        let rect = self
            .app
            .hits
            .rect_of(&hit)
            .unwrap_or_else(|| panic!("{hit:?} not drawn"));
        self.mouse(MouseEventKind::Down(MouseButton::Left), rect.x, rect.y)
    }

    pub(super) fn wheel_at(&mut self, needle: &str, down: bool) -> Effect {
        let (column, row) = position_of(&self.screen(), needle);
        let kind = if down {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        self.mouse(kind, column, row)
    }

    /// Shows `panel`'s tab, the cursor on the line that area's own cursor
    /// is on.
    pub(super) fn area(&mut self, panel: Panel) {
        self.app.tab = Tab::of(panel);
        self.app.focus = panel;
    }

    /// Enter on a line that lists its actions, then Enter on the first.
    fn act(&mut self) -> Effect {
        self.press(KeyCode::Enter);
        assert!(
            matches!(self.app.modal, Some(Modal::Menu(_))),
            "Enter lists the line's actions"
        );
        self.press(KeyCode::Enter)
    }

    /// The labels of the open menu's lines, as filtered.
    fn menu_labels(&self) -> Vec<String> {
        match &self.app.modal {
            Some(Modal::Menu(menu)) => menu
                .shown()
                .into_iter()
                .map(|index| menu.items[index].label.clone())
                .collect(),
            other => panic!("expected a menu, got {other:?}"),
        }
    }

    /// Opens every tool group, so each tool has a line.
    pub(super) fn open_all_groups(&mut self) {
        for item in self.app.tool_items() {
            if let ToolItem::Header { key, .. } = item {
                self.app.tools.open.insert(key, true);
            }
        }
    }

    /// Moves the Tools cursor onto `name`, opening its group if needed.
    pub(super) fn select_tool(&mut self, name: &str) {
        self.area(Panel::Tools);
        self.open_all_groups();
        let rows = self.app.tools.rows().to_vec();
        let index = self
            .app
            .tool_items()
            .iter()
            .position(|item| matches!(item, ToolItem::Tool(row) if rows[*row].name == name))
            .unwrap_or_else(|| panic!("no tool line {name}"));
        self.app.tools.list.cursor = index;
    }

    /// The tool names that have a line in the list, in order.
    fn tool_lines(&self) -> Vec<String> {
        let rows = self.app.tools.rows();
        self.app
            .tool_items()
            .iter()
            .filter_map(|item| match item {
                ToolItem::Tool(index) => Some(rows[*index].name.clone()),
                _ => None,
            })
            .collect()
    }

    fn header_labels(&self) -> Vec<String> {
        self.app
            .tool_items()
            .iter()
            .filter_map(|item| match item {
                ToolItem::Header { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect()
    }

    /// Shows the Settings tab with the cursor on `row`.
    pub(super) fn select_setting(&mut self, row: SettingsRow) {
        self.area(Panel::Settings);
        let index = self
            .app
            .settings_rows()
            .iter()
            .position(|other| *other == row)
            .unwrap_or_else(|| panic!("no settings line {row:?}"));
        self.app.settings.list.cursor = index;
    }

    /// Shows the Settings tab with the cursor on the variable `name`.
    pub(super) fn select_var(&mut self, name: &str) {
        self.select_setting(SettingsRow::Variable(name.into()));
    }

    /// The lines of the Settings tab that aren't a section's own.
    fn settings_lines(&self) -> Vec<SettingsRow> {
        self.app
            .settings_rows()
            .into_iter()
            .filter(|row| !matches!(row, SettingsRow::Section { .. }))
            .collect()
    }

    /// The lines under the tools of the tree: groups, files, and the rest.
    fn lines_under_tools(&self) -> Vec<ToolItem> {
        self.app
            .tool_items()
            .into_iter()
            .filter(|item| item.depth() > 1)
            .collect()
    }

    /// Moves the Dotfiles cursor onto `row`.
    pub(super) fn select_dot(&mut self, row: DotRow) {
        self.area(Panel::Dotfiles);
        let index = self
            .app
            .dot_rows()
            .iter()
            .position(|candidate| *candidate == row)
            .unwrap_or_else(|| panic!("no dotfiles row {row:?}"));
        self.app.dotfiles.list.cursor = index;
    }
}

fn draw(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_text(buffer: &Buffer) -> String {
    let area = buffer.area;
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The column and row of the first place `needle` appears in `screen`.
pub(super) fn position_of(screen: &str, needle: &str) -> (u16, u16) {
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{screen}"));
    let column = line[..line.find(needle).unwrap()].chars().count();
    (column as u16, row as u16)
}

/// The foreground color of the first cell where `needle` appears on screen.
fn color_of(app: &App, needle: &str) -> Option<Color> {
    let buffer = draw(app, WIDTH, HEIGHT);
    let (column, row) = position_of(&buffer_text(&buffer), needle);
    buffer[(column, row)].style().fg
}

fn start_request(effect: Effect) -> JobRequest {
    match effect {
        Effect::Start(request) => request,
        other => panic!("expected a job to start, got {other:?}"),
    }
}

fn confirm_request(app: &App) -> Option<&JobRequest> {
    match &app.modal {
        Some(Modal::Confirm(confirm)) => confirm.request.as_ref(),
        _ => panic!("expected a confirm dialog"),
    }
}

// ----- rendering ----------------------------------------------------------

#[test]
fn every_tab_renders_with_a_detail_pane() {
    let mut fixture = Fixture::new();
    fixture.settle();

    let screen = fixture.screen();
    for text in [
        "palette mocha",
        "1 To do",
        "2 Tools",
        "3 Presets",
        "4 Dotfiles",
        "5 Settings",
        "╭ Tools",
        "Needs attention",
        "Not selected",
        "? help",
    ] {
        assert!(screen.contains(text), "{text:?} missing:\n{screen}");
    }
    fixture.select_tool("hello");
    let screen = fixture.screen();
    assert!(screen.contains("says hello"), "{screen}");
    assert!(screen.contains("greet"), "category");
    assert!(screen.contains("Install on this host") || screen.contains("Install"));

    fixture.ch('3');
    let screen = fixture.screen();
    assert!(screen.contains("the basics"), "{screen}");

    fixture.ch('4');
    let screen = fixture.screen();
    assert!(screen.contains("~/.zshrc"), "{screen}");
    assert!(screen.contains("will link"));
    assert!(screen.contains("palette  mocha  of 2"), "{screen}");
    assert!(!screen.contains("editor = nvim"), "{screen}");

    fixture.ch('5');
    let screen = fixture.screen();
    assert!(screen.contains("╭ Settings"), "{screen}");
    assert!(screen.contains("▾ Variables  2"), "{screen}");
    assert!(screen.contains("editor = nvim"), "{screen}");

    fixture.select_setting(SettingsRow::Repo(RepoRow::Schedule));
    let screen = fixture.screen();
    assert!(screen.contains("Schedule and host"), "{screen}");
    assert!(screen.contains("valid: 2 tools"), "{screen}");
    assert!(screen.contains("No scheduled update"));
}

#[test]
fn small_terminals_do_not_panic() {
    let mut fixture = Fixture::new();
    fixture.settle();
    for tab in Tab::ALL {
        fixture.ch(char::from(b'1' + tab.index() as u8));
        for (width, height) in [
            (1, 1),
            (10, 3),
            (20, 5),
            (30, 8),
            (60, 12),
            (89, 24),
            (90, 24),
            (200, 60),
        ] {
            draw(&fixture.app, width, height);
        }
    }
    assert!(buffer_text(&draw(&fixture.app, 20, 5)).contains("dfutil"));
    fixture.ch('2');
    for modal in ['?', 'L'] {
        fixture.ch(modal);
        draw(&fixture.app, 30, 8);
        draw(&fixture.app, 31, 9);
        fixture.press(KeyCode::Esc);
    }
    fixture.ch('n');
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    draw(&fixture.app, 30, 8);
}

#[test]
fn narrow_terminals_put_the_detail_pane_under_the_tree() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    let wide = buffer_text(&draw(&fixture.app, 120, 40));
    let narrow = buffer_text(&draw(&fixture.app, 80, 40));
    let (_, tree_wide) = position_of(&wide, "╭ Tools");
    let (_, detail_wide) = position_of(&wide, "says hello");
    let (_, tree_narrow) = position_of(&narrow, "Not selected");
    let (_, detail_narrow) = position_of(&narrow, "says hello");
    assert!(detail_wide.abs_diff(tree_wide) < 8, "side by side:\n{wide}");
    assert!(detail_narrow > tree_narrow, "stacked:\n{narrow}");
}

#[test]
fn tool_lines_show_a_status_glyph() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.open_all_groups();
    let screen = fixture.screen();
    assert!(screen.contains("[ ] + hello"), "{screen}");
    assert!(screen.contains("[ ] ○ extra"), "{screen}");
}

// ----- grouping, groups, and filtering ----------------------------------

#[test]
fn g_switches_between_status_preset_category_and_name() {
    let mut fixture = Fixture::new();
    fixture.settle();
    assert_eq!(fixture.app.tools.grouping, Grouping::Status);
    assert_eq!(fixture.header_labels(), ["Needs attention", "Not selected"]);

    fixture.ch('g');
    assert_eq!(fixture.app.tools.grouping, Grouping::Preset);
    let labels = fixture.header_labels();
    assert!(labels.iter().any(|label| label == "base"), "{labels:?}");
    assert!(labels.iter().any(|label| label == "more"), "{labels:?}");
    assert!(fixture.status().contains("grouped by preset"));

    fixture.ch('g');
    assert_eq!(fixture.app.tools.grouping, Grouping::Category);
    let labels = fixture.header_labels();
    assert!(labels.iter().any(|label| label == "greet"), "{labels:?}");
    assert_eq!(labels.len(), 2, "{labels:?}");

    fixture.ch('g');
    assert_eq!(fixture.app.tools.grouping, Grouping::Name);
    assert!(fixture.header_labels().is_empty());
    assert_eq!(fixture.tool_lines(), ["extra", "hello"]);
    assert!(fixture.status().contains("grouped by name"));

    fixture.ch('g');
    assert_eq!(fixture.app.tools.grouping, Grouping::Status);
}

/// The names on the tool and package lines of the Tools tree, in order.
fn names_in_the_tools_tree(fixture: &Fixture) -> Vec<String> {
    let rows = fixture.app.tools.rows();
    fixture
        .app
        .tool_items()
        .iter()
        .filter_map(|item| match item {
            ToolItem::Tool(index) => Some(rows[*index].name.clone()),
            ToolItem::Package { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_name_grouping_is_one_list_with_no_group_lines() {
    let config = REPO.replace("zsh = {}", "zsh = {}\ngit = {}");
    let mut fixture = Fixture::with_config(&config, &[("git/.gitconfig", "[user]\n")]);
    fixture.settle();
    fixture.click_hit(Hit::Grouping(Grouping::Name));
    assert_eq!(fixture.app.tools.grouping, Grouping::Name);
    // Tools and the package no tool brings share the list, by name.
    assert!(fixture.header_labels().is_empty());
    assert_eq!(names_in_the_tools_tree(&fixture), ["extra", "git", "hello"]);
    let screen = fixture.screen();
    assert!(!screen.contains("Other dotfiles"), "{screen}");
    assert!(!screen.contains("Needs attention"), "{screen}");
    // With no group line over them, the lines start at the edge.
    for line in ["[ ] ○ extra", "▸ git  1 file(s)", "[ ] + hello"] {
        let found = screen
            .lines()
            .find(|row| row.contains(line))
            .unwrap_or_else(|| panic!("no {line}: {screen}"));
        let before = found.split(line).next().unwrap();
        assert!(!before.contains('─'), "{found}");
    }

    // A tool opens to the same lines, one step in.
    fixture.select_tool("hello");
    let tool = fixture.app.tools.list.cursor;
    fixture.press(KeyCode::Right);
    let screen = fixture.screen();
    assert!(screen.contains("├─ ▾ Config files 2"), "{screen}");
    assert!(screen.contains("│  └─ ~/.zshrc"), "{screen}");
    assert!(!screen.contains("│  ├─ ▾ Config files 2"), "{screen}");
    // Left walks from a file to its group, and from there to the tool.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { .. })
    ));
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tools.list.cursor, tool);
    // Left on a line at the edge has nowhere to go.
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");

    // The package opens to its files.
    fixture.press(KeyCode::Up);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Package { name, open: false, .. }) if name == "git"
    ));
    fixture.press(KeyCode::Right);
    assert!(
        fixture.screen().contains("└─ .gitconfig"),
        "{}",
        fixture.screen()
    );

    // Marks and the filter work on the list as they do under a grouping.
    fixture.ch('m');
    assert_eq!(fixture.app.tools.marked.len(), 2);
    fixture.ch('m');
    fixture.ch('/');
    fixture.type_text("gitconfig");
    assert_eq!(names_in_the_tools_tree(&fixture), ["git"]);
    fixture.press(KeyCode::Esc);
    fixture.ch('/');
    fixture.type_text("zshrc");
    assert_eq!(names_in_the_tools_tree(&fixture), ["hello"]);
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    // Clearing the filter leaves the cursor on the line it found.
    fixture.press(KeyCode::Esc);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { tool: Some(tool), .. }) if tool == "hello"
    ));
    assert_eq!(names_in_the_tools_tree(&fixture), ["extra", "git", "hello"]);
}

#[test]
fn a_click_on_a_tool_line_opens_and_closes_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_text("Not selected");
    assert_eq!(
        fixture.app.tool_open(0).or(fixture.app.tool_open(1)),
        Some(false)
    );
    // Past the mark box, a click opens the tool's lines.
    let (column, row) = position_of(&fixture.screen(), "[ ] + hello");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 6, row);
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");
    assert!(fixture.app.tools.marked.is_empty());
    assert!(fixture.screen().contains("hello ▾"), "{}", fixture.screen());
    assert!(fixture.screen().contains("Config files 2"));
    // A second click right after closes it: it isn't Enter there.
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 6, row);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.screen().contains("hello ▸"), "{}", fixture.screen());
    // The mark box marks and leaves the tool closed.
    fixture.click_text("[ ] + hello");
    assert!(fixture.app.tools.marked.contains("hello"));
    assert!(fixture.screen().contains("hello ▸"), "{}", fixture.screen());

    // A tool with nothing under it is selected, and a double click on it
    // is Enter.
    let (column, row) = position_of(&fixture.screen(), "[ ] ○ extra");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 6, row);
    assert_eq!(fixture.app.current_tool().unwrap().name, "extra");
    assert!(fixture.app.modal.is_none());
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 6, row);
    assert!(fixture.app.modal.is_some(), "the action menu opens");

    // A tool the filter holds open has nothing for a click to close, so a
    // double click on it is Enter too.
    fixture.press(KeyCode::Esc);
    fixture.ch('/');
    fixture.type_text("zshrc");
    fixture.press(KeyCode::Enter);
    let (column, row) = position_of(&fixture.screen(), "+ hello");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 2, row);
    assert!(fixture.screen().contains(".zshrc"));
    assert!(fixture.app.modal.is_none());
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 2, row);
    assert!(fixture.app.modal.is_some(), "the action menu opens");
}

#[test]
fn groups_open_and_close_from_the_keyboard() {
    let mut fixture = Fixture::new();
    fixture.settle();
    // What needs attention starts open; the rest starts closed.
    assert_eq!(fixture.tool_lines(), ["hello"]);
    let header = fixture
        .app
        .tool_items()
        .iter()
        .position(|item| matches!(item, ToolItem::Header { label, .. } if label == "Not selected"))
        .unwrap();
    fixture.area(Panel::Tools);
    fixture.app.tools.list.cursor = header;
    fixture.ch('l');
    assert_eq!(fixture.tool_lines(), ["hello", "extra"]);
    fixture.ch('h');
    assert_eq!(fixture.tool_lines(), ["hello"]);
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.tool_lines(), ["hello", "extra"]);
    fixture.ch(' ');
    assert_eq!(fixture.tool_lines(), ["hello"]);
}

#[test]
fn filter_narrows_the_list_and_escape_clears_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('/');
    fixture.type_text("xtr");
    // A filter shows matches even in closed groups.
    assert_eq!(fixture.tool_lines(), ["extra"]);
    assert!(fixture.screen().contains("/xtr"));
    // Typing `q` while filtering edits the filter instead of quitting.
    assert!(matches!(fixture.ch('q'), Effect::None));
    assert!(fixture.tool_lines().is_empty());
    fixture.press(KeyCode::Backspace);
    fixture.press(KeyCode::Enter);
    assert!(!fixture.app.filtering);
    assert_eq!(fixture.tool_lines(), ["extra"]);
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::None));
    assert!(fixture.app.filter.text().is_empty());
    // The group of the tool the filter found opens, so the cursor stays
    // on it.
    assert_eq!(fixture.tool_lines(), ["hello", "extra"]);
    assert_eq!(fixture.app.current_tool().unwrap().name, "extra");
}

#[test]
fn space_marks_tools_and_m_marks_all_shown() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    fixture.ch(' ');
    assert!(fixture.app.tools.marked.contains("hello"));
    assert!(fixture.screen().contains("[x] + hello"));
    fixture.ch('m');
    fixture.ch('m');
    let marked = fixture.app.tools.marked.len();
    assert!(marked == 0 || marked == 2, "m toggles all shown: {marked}");
    if marked == 0 {
        fixture.ch('m');
    }
    assert_eq!(fixture.app.tools.marked.len(), 2);
    // Esc clears marks before it would quit.
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::None));
    assert!(fixture.app.tools.marked.is_empty());
    assert!(fixture.status().contains("marks cleared"));
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::Quit));
}

// ----- confirm dialogs and jobs -------------------------------------------

#[test]
fn apply_asks_first_and_then_starts_the_confirmed_plan() {
    let mut fixture = Fixture::new();
    fixture.settle();

    assert!(matches!(fixture.ch('a'), Effect::None));
    let screen = fixture.screen();
    assert!(screen.contains("Apply 1 change(s)?"), "{screen}");
    assert!(screen.contains("y Confirm") && screen.contains("n Cancel"));

    // Declining starts nothing.
    assert!(matches!(fixture.ch('n'), Effect::None));
    assert!(fixture.app.modal.is_none() && fixture.app.job.is_none());

    fixture.ch('a');
    match start_request(fixture.ch('y')) {
        JobRequest::Apply(plan) => {
            let names: Vec<&str> = plan.changes().map(|row| row.name.as_str()).collect();
            assert_eq!(names, ["hello"]);
        }
        other => panic!("wrong request: {other:?}"),
    }
    assert!(fixture.app.modal.is_none());
    assert!(fixture.app.job.is_some());
}

#[test]
fn applying_with_no_tool_to_change_runs_without_asking() {
    let mut fixture = Fixture::new();
    fixture.settle();
    // Installing the one tool alone leaves its dotfiles to deploy.
    fixture.select_tool("hello");
    fixture.ch('u');
    let request = start_request(fixture.ch('y'));
    assert!(matches!(request, JobRequest::Install(_)), "{request:?}");
    fixture.run(request);
    fixture.settle();
    let plan = fixture.app.tools.plan.as_ref().unwrap();
    assert_eq!(plan.changes().count(), 0);
    assert!(fixture.app.dotfiles.pending() > 0);

    // With nothing to install there is nothing to ask about. It is still
    // the whole run, so the tools' `post_apply` commands follow the deploy.
    let request = start_request(fixture.ch('a'));
    match &request {
        JobRequest::Apply(plan) => assert_eq!(plan.changes().count(), 0),
        other => panic!("wrong request: {other:?}"),
    }
    assert_eq!(request.label(), "applying");
    assert!(fixture.app.modal.is_none());
    fixture.run(request);
    fixture.settle();
    assert_eq!(fixture.app.dotfiles.pending(), 0);

    // With nothing waiting at all it is still a run, since `post_apply`
    // commands run on every apply. The status line says nothing changed.
    let request = start_request(fixture.ch('a'));
    assert!(matches!(request, JobRequest::Apply(_)), "{request:?}");
    fixture.run(request);
    fixture.settle();
    assert!(
        fixture.status().contains("applying: done, nothing changed"),
        "{}",
        fixture.status()
    );
}

#[test]
fn the_apply_dialog_says_the_order_the_run_keeps() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('a');
    let screen = fixture.screen();
    assert!(screen.contains("Dotfiles are deployed first."), "{screen}");
}

#[test]
fn a_second_job_is_refused_while_one_runs() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    assert!(matches!(fixture.ch('d'), Effect::Start(JobRequest::Deploy)));
    assert!(fixture.app.job.is_some());

    assert!(matches!(fixture.ch('d'), Effect::None));
    let status = fixture.app.status.clone().unwrap();
    assert!(
        status.tone == Tone::Error && status.text.contains("busy"),
        "{status:?}"
    );
    assert!(
        fixture
            .app
            .log
            .iter()
            .any(|line| line.error && line.text.contains("busy"))
    );

    // Queued refreshes wait for the worker.
    assert!(matches!(fixture.app.pump(), Effect::None));
    fixture.run(JobRequest::Deploy);
    assert!(fixture.app.job.is_none());
    assert!(matches!(fixture.app.pump(), Effect::Start(_)));
}

#[test]
fn quitting_needs_two_presses_while_a_job_runs() {
    let mut fixture = Fixture::new();
    assert!(
        matches!(fixture.ch('q'), Effect::Quit),
        "idle quits at once"
    );

    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    start_request(fixture.ch('d'));
    assert!(matches!(fixture.ch('q'), Effect::None));
    assert!(fixture.status().contains("press q again"));
    assert!(matches!(fixture.ch('q'), Effect::Quit));
}

#[test]
fn control_c_quits_like_q() {
    let mut fixture = Fixture::new();
    let effect = fixture
        .app
        .handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(matches!(effect, Effect::Quit));
}

#[test]
fn update_reinstall_uninstall_and_rollback_build_the_right_requests() {
    let mut fixture = Fixture::new();
    fixture.settle();

    fixture.select_tool("hello");
    fixture.ch('u');
    assert!(fixture.screen().contains("Update 1 tool(s)?"));
    match confirm_request(&fixture.app) {
        Some(JobRequest::Install(names)) => assert_eq!(names, &["hello"]),
        other => panic!("{other:?}"),
    }
    fixture.ch('n');

    // An unselected tool is added as a one-off.
    fixture.select_tool("extra");
    fixture.ch('u');
    match confirm_request(&fixture.app) {
        Some(JobRequest::Install(names)) => assert_eq!(names, &["extra"]),
        other => panic!("{other:?}"),
    }
    fixture.ch('n');

    // Reinstall works on selected tools only.
    fixture.select_tool("extra");
    fixture.ch('r');
    assert!(fixture.app.modal.is_none());
    assert!(
        fixture
            .status()
            .contains("reinstall works on selected tools")
    );
    fixture.select_tool("hello");
    fixture.ch('r');
    match confirm_request(&fixture.app) {
        Some(JobRequest::Reinstall(names)) => assert_eq!(names, &["hello"]),
        other => panic!("{other:?}"),
    }
    assert!(fixture.screen().contains("Reinstall 1 tool(s)?"));
    fixture.ch('n');

    // Marked tools win over the highlighted one.
    fixture.select_tool("hello");
    fixture.ch(' ');
    fixture.select_tool("extra");
    fixture.ch('x');
    match confirm_request(&fixture.app) {
        Some(JobRequest::Uninstall(names)) => assert_eq!(names, &["hello"]),
        other => panic!("{other:?}"),
    }
    assert!(fixture.screen().contains("Uninstall 1 tool(s)?"));
    assert!(fixture.screen().contains("deselect, not installed"));
    fixture.ch('n');

    // Rollback needs a kept previous version.
    fixture.press(KeyCode::Esc);
    fixture.select_tool("hello");
    fixture.ch('b');
    assert!(fixture.app.modal.is_none());
    assert!(fixture.status().contains("no previous version"));
}

#[test]
fn applying_installs_a_tool_and_refreshes_the_views() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('a');
    let request = start_request(fixture.ch('y'));
    fixture.run(request);
    assert!(fixture.app.job.is_none());
    assert!(fixture.home.path().join(".local/bin/hello").exists());
    let status = fixture.app.status.clone().unwrap();
    assert_eq!(status.tone, Tone::Success, "{status:?}");
    assert!(
        fixture
            .app
            .log
            .iter()
            .any(|line| line.text.contains("hello: install ok"))
    );

    fixture.settle();
    fixture.select_tool("hello");
    let screen = fixture.screen();
    assert!(screen.contains("1.0.0"), "{screen}");
    assert!(screen.contains("● hello"), "{screen}");
}

#[test]
fn a_failed_job_is_reported_and_unblocks_the_ui() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    start_request(fixture.ch('d'));
    fixture
        .app
        .on_event(JobEvent::Done(Err("disk on fire".into())));
    assert!(fixture.app.job.is_none());
    let status = fixture.app.status.clone().unwrap();
    assert!(status.tone == Tone::Error && status.text.contains("disk on fire"));
    assert!(fixture.screen().contains("disk on fire"));
    assert_eq!(color_of(&fixture.app, "disk on fire"), Some(Color::Red));
    assert!(matches!(fixture.app.pump(), Effect::Start(_)));
}

#[test]
fn worker_threads_deliver_logs_and_results() {
    let fixture = Fixture::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    job::spawn(JobRequest::LoadPlan, fixture.app.context(), sender);
    loop {
        match receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the worker answers")
        {
            JobEvent::Log(_) => {}
            JobEvent::Done(result) => {
                let Ok(JobOutput::Plan { plan, .. }) = result else {
                    panic!("expected a plan");
                };
                assert_eq!(plan.rows.len(), 2);
                break;
            }
        }
    }
}

#[test]
fn a_job_that_cannot_load_its_session_reports_an_error() {
    let fixture = Fixture::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut context = fixture.app.context();
    context.host_path = fixture.home.path().join("missing.toml");
    job::spawn(JobRequest::Deploy, context, sender);
    let JobEvent::Done(result) = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap()
    else {
        panic!("expected the result");
    };
    assert!(result.unwrap_err().contains("missing.toml"));
}

// ----- add-tool form ---------------------------------------------------------

fn tab_forward(fixture: &mut Fixture, count: usize) {
    for _ in 0..count {
        fixture.press(KeyCode::Tab);
    }
}

fn open_add_form(fixture: &mut Fixture) {
    fixture.ch('2');
    fixture.ch('n');
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
}

fn form_error(fixture: &Fixture) -> String {
    match &fixture.app.modal {
        Some(Modal::Form(form)) => form.error.clone().expect("the form shows an error"),
        _ => panic!("the form closed"),
    }
}

#[test]
fn add_tool_form_rejects_bad_input_and_writes_nothing() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let before = fixture.config_text();
    open_add_form(&mut fixture);
    let screen = fixture.screen();
    assert!(
        screen.contains("enter Save") && screen.contains("esc Cancel"),
        "{screen}"
    );

    fixture.press(KeyCode::Enter);
    assert!(form_error(&fixture).starts_with("name:"));
    fixture.type_text("hello");
    fixture.press(KeyCode::Enter);
    assert!(form_error(&fixture).contains("already exists"));
    for _ in 0..5 {
        fixture.press(KeyCode::Backspace);
    }
    fixture.type_text("fd");
    fixture.press(KeyCode::Enter);
    assert_eq!(
        form_error(&fixture),
        "give a repo or a crate, or pick a kind"
    );

    // A click outside keeps the form; Esc leaves the config untouched.
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), 0, 0);
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    fixture.press(KeyCode::Esc);
    assert!(fixture.app.modal.is_none());
    assert_eq!(fixture.config_text(), before);
}

#[test]
fn add_tool_form_writes_the_definition_with_a_category() {
    let mut fixture = Fixture::new();
    fixture.settle();
    open_add_form(&mut fixture);
    let labels: Vec<String> = match &fixture.app.modal {
        Some(Modal::Form(form)) => form.fields.iter().map(|f| f.label.clone()).collect(),
        _ => unreachable!(),
    };
    let at = |name: &str| {
        labels
            .iter()
            .position(|label| label.starts_with(name))
            .unwrap_or_else(|| panic!("no field {name} in {labels:?}"))
    };
    let (repo, asset, category, install) = (at("repo"), at("asset"), at("category"), at("install"));

    fixture.type_text("fd");
    tab_forward(&mut fixture, repo);
    fixture.type_text("sharkdp/fd");
    tab_forward(&mut fixture, asset - repo);
    fixture.type_text("fd-*-linux.tar.gz");
    tab_forward(&mut fixture, category - asset);
    fixture.type_text("search");
    tab_forward(&mut fixture, install - category);
    fixture.ch(' ');
    let effect = fixture.press(KeyCode::Enter);

    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    match start_request(effect) {
        JobRequest::Install(names) => assert_eq!(names, ["fd"]),
        other => panic!("{other:?}"),
    }
    let tool = &fixture.app.session.workspace.config.tools["fd"];
    assert_eq!(tool.repo.as_deref(), Some("sharkdp/fd"));
    assert_eq!(tool.category.as_deref(), Some("search"));
    let text = fixture.config_text();
    assert!(text.contains("[tools.fd]") && text.contains("category = \"search\""));
    assert!(text.contains("[tools.hello]"));
}

// ----- presets ----------------------------------------------------------------

#[test]
fn space_toggles_a_preset_on_this_host() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('3');
    assert_eq!(fixture.app.current_preset().as_deref(), Some("base"));
    fixture.ch(' ');
    assert!(fixture.app.session.workspace.host.presets.is_empty());
    assert!(!fixture.host_text().contains("\"base\""));

    fixture.ch('j');
    assert_eq!(fixture.app.current_preset().as_deref(), Some("more"));
    fixture.ch(' ');
    assert_eq!(fixture.app.session.workspace.host.presets, ["more"]);
    assert_eq!(fixture.app.status.as_ref().unwrap().tone, Tone::Success);
    assert!(fixture.screen().contains("Extends"));
}

#[test]
fn n_creates_a_preset_from_the_marked_tools() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('3');
    fixture.ch('n');
    assert!(fixture.app.modal.is_none(), "no marked tools yet");
    assert!(fixture.status().contains("mark tools"));

    fixture.select_tool("hello");
    fixture.ch(' ');
    fixture.select_tool("extra");
    fixture.ch(' ');
    fixture.ch('3');
    fixture.ch('n');
    fixture.type_text("mine");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    let preset = &fixture.app.session.workspace.config.presets["mine"];
    assert_eq!(preset.tools, ["extra", "hello"]);
    assert!(fixture.config_text().contains("[presets.mine]"));
}

// ----- dotfiles -----------------------------------------------------------------

#[test]
fn p_and_the_palette_row_switch_to_the_next_palette() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    match start_request(fixture.ch('p')) {
        JobRequest::SetPalette(name) => assert_eq!(name, "latte"),
        other => panic!("{other:?}"),
    }
    fixture.run(JobRequest::SetPalette("latte".into()));
    assert!(fixture.host_text().contains("latte"));
    fixture.settle();
    assert!(fixture.screen().contains("palette latte"));

    fixture.select_dot(DotRow::Palette);
    match start_request(fixture.act()) {
        JobRequest::SetPalette(name) => assert_eq!(name, "mocha"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn secret_variables_stay_hidden_everywhere() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_var("token");
    let screen = fixture.screen();
    assert!(screen.contains("$token"), "{screen}");
    assert!(!screen.contains("s3cretvalue"), "{screen}");

    fixture.act();
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    fixture.type_text("hunter2hunter2");
    assert!(!fixture.screen().contains("hunter2"));
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    assert!(fixture.host_text().contains("hunter2hunter2"));
    let screen = fixture.screen();
    assert!(!screen.contains("hunter2") && !screen.contains("s3cretvalue"));
    assert!(
        fixture
            .app
            .log
            .iter()
            .all(|line| !line.text.contains("hunter2"))
    );
}

#[test]
fn editing_a_plain_variable_saves_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    // The Dotfiles tab lists no variables, so e there edits none.
    fixture.ch('4');
    fixture.ch('e');
    assert!(fixture.app.modal.is_none());
    fixture.select_var("editor");
    fixture.ch('e');
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    fixture.type_text("x");
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.app.session.workspace.host.vars["editor"], "nvimx");
    assert!(fixture.status().contains("press d"));
}

#[test]
fn deploying_and_capturing_walk_through_a_confirm_dialog() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.ch('c');
    assert!(fixture.status().contains("no rendered files"));

    fixture.run(JobRequest::Deploy);
    let rendered = fixture.home.path().join(".config/zsh/theme.zsh");
    assert_eq!(
        std::fs::read_to_string(&rendered).unwrap(),
        "export EDITOR=nvim\nplain line\n"
    );
    std::fs::write(&rendered, "export EDITOR=nvim\nplain line\nadded by hand\n").unwrap();
    fixture.refresh_dotfiles();

    fixture.select_dot(DotRow::Edited(0));
    let screen = fixture.screen();
    assert!(screen.contains("+added by hand"), "{screen}");
    assert_eq!(color_of(&fixture.app, "+added by hand"), Some(Color::Green));

    fixture.act();
    assert!(matches!(
        confirm_request(&fixture.app),
        Some(JobRequest::Capture)
    ));
    let request = start_request(fixture.ch('y'));
    fixture.run(request);
    let template = std::fs::read_to_string(
        fixture
            .home
            .path()
            .join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl"),
    )
    .unwrap();
    assert_eq!(
        template,
        "export EDITOR={{ editor }}\nplain line\nadded by hand\n"
    );
    fixture.refresh_dotfiles();
    assert!(fixture.app.dotfiles.edited.is_empty());
}

#[test]
fn deployed_files_fold_into_one_row() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.run(JobRequest::Deploy);
    fixture.refresh_dotfiles();
    fixture.ch('4');
    let screen = fixture.screen();
    assert!(
        screen.contains("2 files deployed and current")
            || screen.contains("2 file(s) deployed and current"),
        "{screen}"
    );
    assert!(
        !fixture
            .app
            .dot_rows()
            .iter()
            .any(|row| matches!(row, DotRow::Change(_)))
    );
}

// ----- repos and schedule -----------------------------------------------------------

fn sync_data() -> JobOutput {
    let mut diff = String::from("diff --git a/f b/f\n@@ -1 +1 @@\n");
    for n in 0..40 {
        diff.push_str(&format!("+added line {n}\n"));
    }
    diff.push_str("-removed line\n");
    JobOutput::Sync {
        incoming: vec![Incoming {
            root: "main".into(),
            upstream: Some("origin/main".into()),
            commits: vec!["abc1234 fix the thing".into()],
            diff,
            ..Incoming::default()
        }],
        outgoing: vec![Outgoing {
            root: "main".into(),
            status: vec![" M zsh/.zshrc".into()],
            commits: vec!["def5678 local work".into()],
            diff: "+local edit\x1b[31m\n".into(),
            ..Outgoing::default()
        }],
    }
}

#[test]
fn the_repos_panel_counts_changes_and_the_detail_shows_the_diffs() {
    let mut fixture = Fixture::new();
    fixture.select_setting(SettingsRow::Repo(RepoRow::Root(0)));
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));

    let screen = fixture.screen();
    assert!(screen.contains("↓1 ↑1"), "{screen}");
    assert!(screen.contains("abc1234 fix the thing"));
    assert!(screen.contains("def5678 local work"));
    assert_eq!(color_of(&fixture.app, "+added line 3"), Some(Color::Green));

    let control = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    for _ in 0..10 {
        fixture.app.handle_key(control);
    }
    assert!(fixture.app.detail_scroll > 0);
    assert!(fixture.app.detail_scroll <= fixture.app.detail_max.get());
    assert_eq!(color_of(&fixture.app, "-removed line"), Some(Color::Red));
    let screen = fixture.screen();
    assert!(!screen.contains('\x1b'));
}

#[test]
fn sync_starts_a_job_and_update_asks_first() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('5');
    assert!(matches!(fixture.ch('U'), Effect::None));
    assert!(fixture.screen().contains("Update everything now?"));
    assert!(matches!(
        confirm_request(&fixture.app),
        Some(JobRequest::Update)
    ));
    fixture.ch('n');
    assert!(fixture.app.job.is_none());
    assert!(matches!(fixture.ch('s'), Effect::Start(JobRequest::Sync)));
}

#[test]
fn the_schedule_row_shows_the_scheduled_update() {
    let mut fixture = Fixture::new();
    fixture.select_setting(SettingsRow::Repo(RepoRow::Schedule));
    fixture
        .app
        .on_event(JobEvent::Done(Ok(JobOutput::Schedule(schedule::Status {
            installed: true,
            schedule: Some("weekly".into()),
            next_run: Some("Mon 04:17".into()),
            last_result: Some("success".into()),
        }))));
    let screen = fixture.screen();
    assert!(screen.contains("weekly"), "{screen}");
    assert!(screen.contains("Mon 04:17"));
    assert!(screen.contains("success"));
}

// ----- help, log, focus ----------------------------------------------------------

#[test]
fn the_help_dialog_cuts_no_line_off() {
    let words =
        |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
    let written: Vec<String> = ui::HELP
        .iter()
        .flat_map(|(keys, what)| [words(keys), words(what)].concat())
        .collect();
    // Narrow, the old fixed width, and wider than any line.
    for width in [40, 72, 200] {
        let lines: Vec<String> = ui::help_lines(width)
            .iter()
            .map(|line| line.to_string())
            .collect();
        for line in &lines {
            assert!(line.chars().count() <= width, "{width}: {line:?}");
        }
        let shown: Vec<String> = lines.iter().flat_map(|line| words(line)).collect();
        assert_eq!(shown, written, "at {width} columns");
    }

    // On a terminal wide enough, the longest line is whole on the screen.
    let mut fixture = Fixture::new();
    fixture.ch('?');
    let longest = ui::HELP.iter().map(|(_, what)| *what);
    let longest = longest.max_by_key(|what| what.chars().count()).unwrap();
    let mut screen = fixture.screen();
    // The dialog is taller than the screen, and the line may be below it.
    for _ in 0..100 {
        if screen.contains(longest) {
            break;
        }
        fixture.ch('j');
        screen = fixture.screen();
    }
    assert!(screen.contains(longest), "{screen}");
}

#[test]
fn help_scrolls_within_its_bounds_and_any_other_key_closes_it() {
    let mut fixture = Fixture::new();
    fixture.ch('?');
    assert!(fixture.screen().contains("Keys and mouse"));
    draw(&fixture.app, 80, 20);
    for _ in 0..100 {
        fixture.ch('j');
        draw(&fixture.app, 80, 20);
    }
    let Some(Modal::Help { scroll }) = fixture.app.modal else {
        panic!("help closed");
    };
    assert!(scroll > 0 && scroll == fixture.app.modal_max.get());
    fixture.ch('x');
    assert!(fixture.app.modal.is_none());
}

#[test]
fn the_log_opens_on_the_newest_lines() {
    let mut fixture = Fixture::new();
    for n in 0..100 {
        fixture.app.on_event(JobEvent::Log(format!("line {n}")));
    }
    fixture.ch('L');
    let screen = fixture.screen();
    assert!(screen.contains("following"), "{screen}");
    assert!(screen.contains("line 99") && !screen.contains("line 0 "));
}

#[test]
fn tab_keys_and_digits_show_a_tab() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.app.tab, Tab::Tools);
    fixture.press(KeyCode::Tab);
    assert_eq!(fixture.app.tab, Tab::Presets);
    fixture.press(KeyCode::BackTab);
    fixture.press(KeyCode::BackTab);
    assert_eq!(fixture.app.tab, Tab::Todo);
    fixture.press(KeyCode::BackTab);
    assert_eq!(fixture.app.tab, Tab::Settings, "the tabs wrap around");
    fixture.press(KeyCode::Tab);
    assert_eq!(fixture.app.tab, Tab::Todo);
    for (digit, tab) in ('1'..='5').zip(Tab::ALL) {
        fixture.ch(digit);
        assert_eq!(fixture.app.tab, tab);
        // An area's tab puts the cursor in that area.
        if let Some(panel) = tab.panel() {
            assert_eq!(fixture.app.focus, panel);
        }
    }
}

#[test]
fn log_text_from_jobs_is_sanitized() {
    let mut fixture = Fixture::new();
    fixture
        .app
        .on_event(JobEvent::Log("ok\x1b]0;title\x07\ttabbed".into()));
    let line = fixture.app.log.back().unwrap();
    assert!(!line.text.contains('\x1b') && !line.text.contains('\x07'));
    assert!(line.text.contains("tabbed"));
}

#[test]
fn log_keeps_only_the_most_recent_lines() {
    let mut fixture = Fixture::new();
    for n in 0..1500 {
        fixture.app.on_event(JobEvent::Log(format!("line {n}")));
    }
    assert!(fixture.app.log.len() < 1500);
    assert_eq!(fixture.app.log.back().unwrap().text, "line 1499");
}

#[test]
fn the_fixture_keeps_everything_under_its_temp_home() {
    let fixture = Fixture::new();
    let paths = &fixture.app.session.workspace.paths;
    assert!(paths.home.starts_with(fixture.home.path()));
    assert!(paths.tool_state.starts_with(fixture.home.path()));
    assert!(paths.state_dir.starts_with(fixture.home.path()));
}

// ----- mouse ----------------------------------------------------------------

#[test]
fn clicking_a_tab_shows_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_text("4 Dotfiles");
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    assert_eq!(fixture.app.focus, Panel::Dotfiles);
    fixture.click_text("5 Settings");
    assert_eq!(fixture.app.tab, Tab::Settings);
    fixture.click_text("3 Presets");
    assert_eq!(fixture.app.tab, Tab::Presets);
    fixture.click_hit(Hit::Tab(Tab::Settings));
    assert_eq!(fixture.app.tab, Tab::Settings);
    assert_eq!(fixture.app.focus, Panel::Settings);
}

#[test]
fn clicking_tool_lines_selects_marks_and_opens_groups() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_text("Not selected");
    assert_eq!(fixture.app.focus, Panel::Tools);
    assert_eq!(fixture.tool_lines(), ["hello", "extra"]);
    // The tool's name is past its mark box.
    let (column, row) = position_of(&fixture.screen(), "[ ] ○ extra");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 6, row);
    assert_eq!(fixture.app.current_tool().unwrap().name, "extra");
    assert!(fixture.app.tools.marked.is_empty());
    fixture.click_text("[ ] + hello");
    assert!(fixture.app.tools.marked.contains("hello"));
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");
    fixture.click_text("[x] + hello");
    assert!(fixture.app.tools.marked.is_empty());
}

#[test]
fn clicking_the_grouping_switch_and_filter() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_hit(Hit::Grouping(Grouping::Category));
    assert_eq!(fixture.app.tools.grouping, Grouping::Category);
    fixture.click_hit(Hit::Grouping(Grouping::Preset));
    assert_eq!(fixture.app.tools.grouping, Grouping::Preset);
    fixture.click_hit(Hit::Filter);
    assert!(fixture.app.filtering);
    fixture.type_text("ext");
    assert_eq!(fixture.tool_lines(), ["extra"]);
}

#[test]
fn clicking_hint_chips_and_dialog_buttons_presses_their_keys() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_text("apply all (1)");
    assert!(matches!(
        confirm_request(&fixture.app),
        Some(JobRequest::Apply(_))
    ));
    fixture.click_text("n Cancel");
    assert!(fixture.app.modal.is_none());
    fixture.click_text("apply all (1)");
    assert!(matches!(
        fixture.click_text("y Confirm"),
        Effect::Start(JobRequest::Apply(_))
    ));
}

#[test]
fn clicking_detail_buttons_runs_the_action() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("extra");
    fixture.click_text("Install on this host");
    match confirm_request(&fixture.app) {
        Some(JobRequest::Install(names)) => assert_eq!(names, &["extra"]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_click_outside_a_dialog_closes_it() {
    let mut fixture = Fixture::new();
    fixture.click_text("? help");
    assert!(matches!(fixture.app.modal, Some(Modal::Help { .. })));
    fixture.click_text("Keys and mouse");
    assert!(fixture.app.modal.is_some(), "a click inside keeps it open");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), 0, HEIGHT - 1);
    assert!(fixture.app.modal.is_none());
}

#[test]
fn clicking_preset_lines_selects_toggles_and_opens() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('3');
    // The name selects; the arrow and the box before it have their own clicks.
    fixture.click_text("more  1 tool(s)");
    assert_eq!(fixture.app.focus, Panel::Presets);
    assert_eq!(fixture.app.current_preset().as_deref(), Some("more"));
    assert_eq!(fixture.app.session.workspace.host.presets, ["base"]);
    fixture.click_hit(Hit::PresetToggle(1));
    assert!(
        fixture
            .app
            .session
            .workspace
            .host
            .presets
            .contains(&"more".to_string())
    );
    fixture.click_hit(Hit::PresetOpen(0));
    assert_eq!(
        fixture.app.preset_items()[1],
        PresetItem::Tool {
            preset: "base".into(),
            name: "hello".into()
        }
    );
    fixture.click_hit(Hit::PresetOpen(0));
    assert_eq!(fixture.app.preset_items().len(), 2);
}

// ----- trees ------------------------------------------------------------------

#[test]
fn tree_guides_follow_depth_and_last_siblings() {
    let depths = [0, 1, 2, 3, 2, 1, 0, 1];
    let guides: Vec<String> = (0..depths.len())
        .map(|index| tree_guide(&depths, index))
        .collect();
    assert_eq!(
        guides,
        ["", "├─ ", "│  ├─ ", "│  │  └─ ", "│  └─ ", "└─ ", "", "└─ "]
    );
}

#[test]
fn a_tool_opens_to_its_config_files_and_binaries() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    let tool = fixture.app.tools.list.cursor;
    assert!(fixture.screen().contains("hello ▸"));
    fixture.press(KeyCode::Right);
    let items = fixture.app.tool_items();
    // The groups start open, and no line names the package.
    assert!(
        matches!(
            &items[tool + 1..tool + 6],
            [
                ToolItem::Group { part: ToolPart::Files, count: 2, open: true, .. },
                ToolItem::File { tool: Some(owner), package, index: 0 },
                ToolItem::File { index: 1, .. },
                ToolItem::Group { part: ToolPart::Binaries, count: 1, open: true, .. },
                ToolItem::Binary { name, .. },
            ] if owner == "hello" && package == "zsh" && name == "hello"
        ),
        "{items:?}"
    );
    assert!(
        !items
            .iter()
            .any(|item| matches!(item, ToolItem::Package { .. } | ToolItem::Requires { .. }))
    );
    let screen = fixture.screen();
    assert!(screen.contains("hello ▾"), "{screen}");
    assert!(screen.contains("├─ ▾ Config files 2"), "{screen}");
    // A file is named by where it goes; the template is marked.
    assert!(
        screen.contains("│  ├─ ~/.config/zsh/theme.zsh  template"),
        "{screen}"
    );
    assert!(screen.contains("│  └─ ~/.zshrc"), "{screen}");
    assert!(screen.contains("└─ ▾ Binaries 1"), "{screen}");
    assert!(!screen.contains("zsh  package"), "{screen}");

    // A group closes and stays as it was left while the tool is closed.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group {
            part: ToolPart::Files,
            open: false,
            ..
        })
    ));
    assert_eq!(fixture.app.tool_items().len(), items.len() - 2);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tools.list.cursor, tool);
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Right);
    assert_eq!(fixture.app.tool_items().len(), items.len() - 2);

    // Left walks back up: file to group, close it, group to tool, close it.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { open: true, .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { open: false, .. })
    ));
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tools.list.cursor, tool);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tool_items().len(), items.len() - 5);

    // A tool with nothing under it is a leaf.
    fixture.select_tool("extra");
    let before = fixture.app.tool_items().len();
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.app.tool_items().len(), before);
    assert!(!fixture.screen().contains("extra ▸"));
}

#[test]
fn lines_under_a_tool_act_on_the_tool_and_are_never_marked() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { .. })
    ));
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");
    assert_eq!(fixture.app.tool_targets(), ["hello"]);

    // The filter keeps an opened tool's lines, and m marks tools only.
    fixture.ch('/');
    fixture.type_text("hel");
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.tool_lines(), ["hello"]);
    assert!(
        fixture
            .app
            .tool_items()
            .iter()
            .any(|item| matches!(item, ToolItem::Binary { .. }))
    );
    fixture.ch('m');
    assert_eq!(
        fixture.app.tools.marked.iter().collect::<Vec<_>>(),
        ["hello"]
    );
    fixture.ch('m');
    assert!(fixture.app.tools.marked.is_empty());
}

#[test]
fn the_cursor_stays_on_its_line_when_the_trees_are_read_again() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    // Past the files and their group, onto the binary.
    for _ in 0..5 {
        fixture.press(KeyCode::Down);
    }
    let binary = fixture.app.current_item();
    assert!(matches!(binary, Some(ToolItem::Binary { .. })));
    // Closing the group above moves every line up by one group's worth.
    fixture.app.tools.open.insert("status:off".into(), false);
    fixture.run(JobRequest::LoadPlan);
    assert_eq!(fixture.app.current_item(), binary);

    // Turning a preset on reloads the session; both cursors hold.
    fixture.area(Panel::Presets);
    fixture.app.presets.list.cursor = 0;
    fixture.press(KeyCode::Right);
    fixture.app.presets.list.cursor = 3;
    assert_eq!(fixture.app.current_preset().as_deref(), Some("more"));
    fixture.ch(' ');
    assert_eq!(fixture.app.current_preset().as_deref(), Some("more"));
    assert_eq!(fixture.app.current_item(), binary);
}

#[test]
fn a_preset_opens_to_what_it_holds() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('3');
    fixture.press(KeyCode::Right);
    let kinds: Vec<String> = fixture
        .app
        .preset_items()
        .iter()
        .map(PresetItem::key)
        .collect();
    assert_eq!(
        kinds,
        ["base", "base/tool/hello", "base/package/zsh", "more"]
    );
    let screen = fixture.screen();
    assert!(screen.contains("▾ [x] base"), "{screen}");
    assert!(screen.contains("├─ hello  tool"), "{screen}");
    assert!(screen.contains("└─ zsh  package"), "{screen}");
    assert!(
        screen.contains("▸ [+] more") || screen.contains("▸ [ ] more"),
        "{screen}"
    );

    // Space on a line under a preset changes nothing; Left goes back up.
    fixture.press(KeyCode::Down);
    fixture.ch(' ');
    assert_eq!(fixture.app.session.workspace.host.presets, ["base"]);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.presets.list.cursor, 0);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.preset_items().len(), 2);

    // Enter lists what a preset takes, and opening it is on the list.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert_eq!(
        fixture.menu_labels(),
        ["Turn on", "New preset from marked tools", "Open"]
    );
    fixture.press(KeyCode::Right);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.screen().contains("├─ base  extends this preset"));
}

#[test]
fn the_font_picker_filters_and_picks() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot(DotRow::Font);
    assert!(fixture.screen().contains("font  (none)"));
    fixture.act();
    fixture.type_text("caskaydia");
    let screen = fixture.screen();
    assert!(screen.contains("CaskaydiaCove Nerd Font"), "{screen}");
    assert!(!screen.contains("Agave"), "{screen}");
    fixture.press(KeyCode::Down);
    match start_request(fixture.press(KeyCode::Enter)) {
        JobRequest::SetFont(name) => assert_eq!(name, "CascadiaMono"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_font_picker_works_with_the_mouse_and_survives_no_match() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.ch('f');
    // The first click highlights, the second picks.
    assert!(matches!(
        fixture.click_text("AdwaitaMono Nerd Font"),
        Effect::None
    ));
    match start_request(fixture.click_text("AdwaitaMono Nerd Font")) {
        JobRequest::SetFont(name) => assert_eq!(name, "AdwaitaMono"),
        other => panic!("{other:?}"),
    }

    let mut fixture = Fixture::new();
    fixture.ch('4');
    fixture.ch('f');
    fixture.wheel_at("Agave", true);
    fixture.type_text("zzzz");
    assert!(fixture.screen().contains("No font matches."));
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::None));
    draw(&fixture.app, 30, 8);
    draw(&fixture.app, 1, 1);
    fixture.press(KeyCode::Esc);
    assert!(fixture.app.modal.is_none());
}

#[test]
fn clicking_the_palette_switches_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    match start_request(fixture.click_hit(Hit::Palette)) {
        JobRequest::SetPalette(name) => assert_eq!(name, "latte"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn clicking_the_job_strip_opens_the_log() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_hit(Hit::Key(KeyCode::Char('L')));
    assert!(matches!(fixture.app.modal, Some(Modal::Log { .. })));
}

#[test]
fn the_wheel_moves_the_list_under_the_pointer_and_scrolls_the_detail() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    // Wheel over the same list cell both times: the detail pane changes with
    // the selection and could show the same text.
    let (column, row) = position_of(&fixture.screen(), "~/.zshrc");
    fixture.mouse(MouseEventKind::ScrollDown, column, row);
    assert_eq!(fixture.app.focus, Panel::Dotfiles);
    assert_eq!(fixture.app.dotfiles.list.cursor, 1);
    fixture.mouse(MouseEventKind::ScrollUp, column, row);
    assert_eq!(fixture.app.dotfiles.list.cursor, 0);

    fixture.select_setting(SettingsRow::Repo(RepoRow::Root(0)));
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    fixture.wheel_at("abc1234 fix the thing", true);
    assert!(fixture.app.detail_scroll > 0);
    assert_eq!(
        fixture.app.focus,
        Panel::Settings,
        "the detail doesn't take focus"
    );
}

#[test]
fn clicking_form_fields_focuses_and_toggles() {
    let mut fixture = Fixture::new();
    fixture.settle();
    open_add_form(&mut fixture);
    let (count, check) = match &fixture.app.modal {
        Some(Modal::Form(form)) => (
            form.fields.len(),
            form.fields
                .iter()
                .position(|field| matches!(field.kind, super::input::FieldKind::Check(_)))
                .unwrap(),
        ),
        _ => unreachable!(),
    };
    fixture.click_hit(Hit::FormField(2));
    let focus = |fixture: &Fixture| match &fixture.app.modal {
        Some(Modal::Form(form)) => form.focus,
        _ => panic!("the form closed"),
    };
    assert_eq!(focus(&fixture), 2);
    fixture.click_hit(Hit::FormField(check));
    match &fixture.app.modal {
        Some(Modal::Form(form)) => assert!(form.checked(check)),
        _ => panic!("the form closed"),
    }
    assert!(check < count);
    fixture.click_text("esc Cancel");
    assert!(fixture.app.modal.is_none());
}

impl Fixture {
    /// Shows the Dotfiles tab with the cursor on the line with this key.
    fn select_dot_key(&mut self, key: &str) {
        self.area(Panel::Dotfiles);
        let index = self
            .app
            .dot_rows()
            .iter()
            .position(|row| row.key() == key)
            .unwrap_or_else(|| panic!("no dotfiles line {key}"));
        self.app.dotfiles.list.cursor = index;
    }

    fn form_error(&self) -> String {
        match &self.app.modal {
            Some(Modal::Form(form)) => form.error.clone().expect("the form shows an error"),
            other => panic!("expected a form, got {other:?}"),
        }
    }
}

#[test]
fn a_package_opens_to_its_files_in_the_dotfiles_panel() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot_key("package:zsh");
    let screen = fixture.screen();
    assert!(screen.contains("▸ zsh  2 file(s)"), "{screen}");
    assert!(!screen.contains("└─ .zshrc"), "{screen}");

    fixture.press(KeyCode::Right);
    let screen = fixture.screen();
    assert!(screen.contains("▾ zsh  2 file(s)"), "{screen}");
    assert!(screen.contains("├─ .config/zsh/theme.zsh"), "{screen}");
    assert!(screen.contains("└─ .zshrc"), "{screen}");

    // Left on a file goes up to the package; Left again closes it.
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::File { index: 0, .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: true, .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: false, .. })
    ));
}

#[test]
fn a_package_file_opens_in_the_editor() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot_key("package:zsh");
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);

    fixture.app.editor = None;
    assert!(matches!(fixture.ch('e'), Effect::None));
    assert!(fixture.status().contains("$VISUAL or $EDITOR"));

    fixture.app.editor = Some("true".into());
    let source = fixture.home.path().join("dotfiles/zsh/.zshrc");
    // `e` edits straight away; Enter lists Edit first.
    for effect in [fixture.ch('e'), fixture.act()] {
        match effect {
            Effect::Edit(path) => assert_eq!(path, source),
            other => panic!("expected the editor to open, got {other:?}"),
        }
    }

    // A file under a tool in the tools tree opens the same way.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { index: 1, .. })
    ));
    for effect in [fixture.ch('e'), fixture.act()] {
        match effect {
            Effect::Edit(path) => assert_eq!(path, source),
            other => panic!("expected the editor to open, got {other:?}"),
        }
    }

    // Coming back from the editor reads the dotfiles again.
    fixture.app.after_edit(&source, Ok(()));
    assert!(fixture.status().contains("edited"));
    fixture
        .app
        .after_edit(&source, Err("vi exited with 1".into()));
    assert!(fixture.status().contains("vi exited with 1"));
    fixture.settle();
}

#[test]
fn a_new_package_is_declared_created_and_deployed_here() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.ch('P');
    fixture.type_text("git");
    fixture.press(KeyCode::Tab);
    fixture.type_text("git settings");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    assert!(fixture.config_text().contains("[packages.git]"));
    assert!(fixture.home.path().join("dotfiles/git").is_dir());
    assert!(fixture.host_text().contains("\"git\""));
    assert!(fixture.app.session.selection.packages.contains("git"));
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { name, deployed: true, .. }) if name == "git"
    ));

    // The same name again is refused, and the form stays open.
    fixture.ch('P');
    fixture.type_text("git");
    fixture.press(KeyCode::Enter);
    assert!(fixture.form_error().contains("already exists"));
}

#[test]
fn a_new_file_is_created_in_the_package_and_opened() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.app.editor = Some("true".into());
    fixture.select_dot_key("package:zsh");
    fixture.ch('n');
    fixture.press(KeyCode::Tab);
    fixture.type_text(".config/zsh/aliases.zsh");
    let file = fixture
        .home
        .path()
        .join("dotfiles/zsh/.config/zsh/aliases.zsh");
    match fixture.press(KeyCode::Enter) {
        Effect::Edit(path) => assert_eq!(path, file),
        _ => panic!("the new file should open in the editor"),
    }
    assert!(file.is_file());
    assert!(fixture.app.modal.is_none());
    let screen = fixture.screen();
    assert!(screen.contains(".config/zsh/aliases.zsh"), "{screen}");

    // A path that leaves the package is refused.
    fixture.ch('n');
    fixture.press(KeyCode::Tab);
    fixture.type_text("../escape");
    fixture.press(KeyCode::Enter);
    assert!(fixture.form_error().contains("without `.` or `..`"));
}

#[test]
fn adopting_a_file_moves_it_into_the_package_and_links_it_back() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let original = fixture.home.path().join(".gitconfig");
    std::fs::write(&original, "[user]\n").unwrap();

    fixture.select_dot_key("package:zsh");
    fixture.ch('A');
    // The field starts at "~/".
    fixture.type_text("missing");
    fixture.press(KeyCode::Enter);
    assert!(!fixture.form_error().is_empty());
    assert!(original.is_file());
    fixture.press(KeyCode::Esc);

    fixture.ch('A');
    fixture.type_text(".gitconfig");
    match fixture.press(KeyCode::Enter) {
        Effect::Start(JobRequest::Deploy) => fixture.run(JobRequest::Deploy),
        _ => panic!("adopting should start a deploy"),
    }
    let moved = fixture.home.path().join("dotfiles/zsh/.gitconfig");
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), "[user]\n");
    assert!(original.symlink_metadata().unwrap().is_symlink());
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "[user]\n");
}

#[test]
fn adopting_into_an_unselected_package_selects_it_on_this_host() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.ch('P');
    fixture.type_text("git");
    // Leave "deploy here" off.
    fixture.press(KeyCode::Tab);
    fixture.press(KeyCode::Tab);
    fixture.ch(' ');
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    assert!(!fixture.app.session.selection.packages.contains("git"));
    assert!(fixture.screen().contains("not deployed here"));

    let original = fixture.home.path().join(".gitconfig");
    std::fs::write(&original, "[user]\n").unwrap();
    fixture.ch('A');
    fixture.type_text(".gitconfig");
    match fixture.press(KeyCode::Enter) {
        Effect::Start(JobRequest::Deploy) => fixture.run(JobRequest::Deploy),
        _ => panic!("adopting should start a deploy"),
    }
    assert!(fixture.app.session.selection.packages.contains("git"));
    assert!(original.symlink_metadata().unwrap().is_symlink());
}

#[test]
fn the_cursor_stays_inside_its_tab() {
    let mut fixture = Fixture::new();
    fixture.settle();
    assert_eq!(fixture.app.tab, Tab::Tools);
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    let len = fixture.app.tool_items().len();
    let cursor = |fixture: &Fixture| fixture.app.tools.list.cursor;

    fixture.press(KeyCode::Home);
    fixture.press(KeyCode::Up);
    assert_eq!(cursor(&fixture), 0, "nothing is above the first line");
    // Down goes line by line to the last one and stops there.
    for line in 1..len {
        fixture.press(KeyCode::Down);
        assert_eq!(cursor(&fixture), line);
    }
    fixture.press(KeyCode::Down);
    assert_eq!(cursor(&fixture), len - 1, "nothing is below the last line");
    assert_eq!(fixture.app.tab, Tab::Tools);

    fixture.press(KeyCode::Home);
    assert_eq!(cursor(&fixture), 0);
    fixture.press(KeyCode::End);
    assert_eq!(cursor(&fixture), len - 1);

    // The wheel moves the same cursor, a line at a time.
    fixture.wheel_at("Needs attention", false);
    assert_eq!(cursor(&fixture), len - 2);
    fixture.wheel_at("Needs attention", true);
    fixture.wheel_at("Needs attention", true);
    assert_eq!(cursor(&fixture), len - 1);

    // Left on a top-level line has nowhere to go.
    fixture.select_dot(DotRow::Palette);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    assert_eq!(fixture.app.current_dot(), Some(DotRow::Palette));
}

#[test]
fn right_opens_a_line_then_moves_to_the_detail_pane() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.open_all_groups();
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    assert_eq!(
        fixture.app.tool_open(fixture.app.tools.list.cursor),
        Some(true)
    );
    assert!(!fixture.app.detail_focus);
    fixture.press(KeyCode::Right);
    assert!(fixture.app.detail_focus);
    assert!(fixture.screen().contains("back to the tree"));

    // Left comes back without closing the tool; Left again closes it.
    fixture.press(KeyCode::Left);
    assert!(!fixture.app.detail_focus);
    assert_eq!(
        fixture.app.tool_open(fixture.app.tools.list.cursor),
        Some(true)
    );
    fixture.press(KeyCode::Left);
    assert_eq!(
        fixture.app.tool_open(fixture.app.tools.list.cursor),
        Some(false)
    );

    // Esc leaves the detail pane; it doesn't quit.
    fixture.select_tool("extra");
    fixture.press(KeyCode::Right);
    assert!(fixture.app.detail_focus, "a leaf has nothing to open");
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::None));
    assert!(!fixture.app.detail_focus);

    // Showing another tab takes the keys back, and so does a click.
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Tab);
    assert!(!fixture.app.detail_focus);
    fixture.click_hit(Hit::Detail);
    assert!(fixture.app.detail_focus);
    fixture.click_text("4 Dotfiles");
    assert!(!fixture.app.detail_focus);
}

#[test]
fn arrows_scroll_a_focused_detail_pane() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_setting(SettingsRow::Repo(RepoRow::Root(0)));
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    fixture.screen();
    let row = fixture.app.settings.list.cursor;
    fixture.press(KeyCode::Right);
    assert!(fixture.app.detail_focus);

    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.detail_scroll, 1);
    fixture.press(KeyCode::PageDown);
    assert_eq!(fixture.app.detail_scroll, 11);
    fixture.press(KeyCode::Up);
    assert_eq!(fixture.app.detail_scroll, 10);
    fixture.press(KeyCode::PageUp);
    assert_eq!(fixture.app.detail_scroll, 0);
    fixture.press(KeyCode::End);
    assert_eq!(fixture.app.detail_scroll, fixture.app.detail_max.get());
    assert_eq!(fixture.app.settings.list.cursor, row, "the list stays put");
    assert_eq!(fixture.app.focus, Panel::Settings);
}

#[test]
fn arrows_move_between_form_fields_and_change_a_choice() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.ch('P');
    fixture.type_text("git");
    fixture.press(KeyCode::Enter);
    fixture.ch('n');
    let form = |fixture: &Fixture| match &fixture.app.modal {
        Some(Modal::Form(form)) => (form.focus, form.value(0).to_string()),
        other => panic!("expected a form, got {other:?}"),
    };
    assert_eq!(form(&fixture), (0, "git".to_string()));
    fixture.press(KeyCode::Right);
    assert_eq!(form(&fixture), (0, "zsh".to_string()));
    fixture.press(KeyCode::Left);
    assert_eq!(form(&fixture), (0, "git".to_string()));
    fixture.press(KeyCode::Down);
    assert_eq!(form(&fixture).0, 1);
    // In a text field Left moves the text cursor, not the choice.
    fixture.type_text("ab");
    fixture.press(KeyCode::Left);
    assert_eq!(form(&fixture), (1, "git".to_string()));
    fixture.press(KeyCode::Up);
    assert_eq!(form(&fixture).0, 0);
}

#[test]
fn enter_in_a_confirm_dialog_presses_the_highlighted_button() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('U');
    assert!(confirm_request(&fixture.app).is_some());
    // The highlight starts on No.
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::None));
    assert!(fixture.app.modal.is_none());

    fixture.ch('U');
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Left);
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::None));
    assert!(fixture.app.modal.is_none());

    fixture.ch('U');
    fixture.press(KeyCode::Right);
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::Start(_)));
}

#[test]
fn a_double_click_on_a_line_is_enter() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.click_text("▸ zsh");
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: false, .. })
    ));
    fixture.click_text("▸ zsh");
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: true, .. })
    ));

    // Two clicks further apart are two single clicks.
    fixture.click_text("▾ zsh");
    let (hit, at) = fixture.app.last_click.take().expect("the click is kept");
    let earlier = at.checked_sub(std::time::Duration::from_secs(1)).unwrap();
    fixture.app.last_click = Some((hit, earlier));
    fixture.click_text("▾ zsh");
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: true, .. })
    ));
}

#[test]
fn a_scrollbar_click_or_drag_moves_what_it_scrolls() {
    assert_eq!(scroll_position(0, 10, 99), 0);
    assert_eq!(scroll_position(9, 10, 99), 99);
    assert_eq!(scroll_position(5, 11, 100), 50);
    assert_eq!(scroll_position(40, 10, 99), 99, "past the end is the end");
    assert_eq!(scroll_position(0, 1, 99), 0);
    assert_eq!(scroll_position(3, 10, 0), 0);

    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_setting(SettingsRow::Repo(RepoRow::Root(0)));
    fixture.screen();
    assert!(
        fixture
            .app
            .hits
            .rect_of(&Hit::Scrollbar(Scroll::Detail))
            .is_none(),
        "no scrollbar when everything fits"
    );
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    fixture.screen();
    let track = fixture
        .app
        .hits
        .rect_of(&Hit::Scrollbar(Scroll::Detail))
        .expect("a long detail draws a scrollbar");
    let bottom = track.y + track.height - 1;
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), track.x, bottom);
    assert_eq!(fixture.app.detail_scroll, fixture.app.detail_max.get());
    // A drag keeps following the pointer, even off the track's column.
    fixture.mouse(
        MouseEventKind::Drag(MouseButton::Left),
        track.x - 5,
        track.y,
    );
    assert_eq!(fixture.app.detail_scroll, 0);
    fixture.mouse(MouseEventKind::Up(MouseButton::Left), track.x, track.y);
    fixture.mouse(MouseEventKind::Drag(MouseButton::Left), track.x, bottom);
    assert_eq!(fixture.app.detail_scroll, 0, "the drag ended");
}

#[test]
fn the_line_under_the_pointer_is_marked() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    let (column, row) = position_of(&fixture.screen(), "▸ zsh");
    fixture.mouse(MouseEventKind::Moved, column + 2, row);
    assert!(matches!(fixture.app.hovered(), Some(Hit::DotRow(_))));
    assert_ne!(
        fixture.app.current_dot().map(|row| row.key()).as_deref(),
        Some("package:zsh")
    );
    let buffer = draw(&fixture.app, WIDTH, HEIGHT);
    assert!(
        buffer[(column + 2, row)]
            .modifier
            .contains(Modifier::UNDERLINED)
    );
    assert!(
        !buffer[(column + 2, row - 1)]
            .modifier
            .contains(Modifier::UNDERLINED)
    );
}

#[test]
fn tree_keys_are_safe_on_an_empty_tools_list() {
    // Before the first version lookup there are no tool lines at all.
    let mut fixture = Fixture::new();
    assert!(fixture.app.tool_items().is_empty());
    for key in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Enter,
        KeyCode::Char(' '),
        KeyCode::Up,
    ] {
        fixture.area(Panel::Tools);
        fixture.app.detail_focus = false;
        fixture.press(key);
    }

    // A filter that matches nothing empties the list too.
    fixture.settle();
    fixture.area(Panel::Tools);
    fixture.ch('/');
    fixture.type_text("nothing-matches");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.tool_items().is_empty());
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Right);
}

// ----- tabs, to do, and menus ----------------------------------------------------

#[test]
fn the_tab_bar_counts_what_is_waiting() {
    let mut fixture = Fixture::new();
    fixture.settle();
    assert_eq!(fixture.app.tab_count(Tab::Todo), 2, "two kinds of work");
    assert_eq!(fixture.app.tab_count(Tab::Tools), 1);
    assert_eq!(fixture.app.tab_count(Tab::Presets), 0);
    assert_eq!(fixture.app.tab_count(Tab::Dotfiles), 2);
    assert_eq!(fixture.app.tab_count(Tab::Settings), 0);
    let screen = fixture.screen();
    for text in [
        " 1 To do 2 ",
        " 2 Tools 1 ",
        " 3 Presets ",
        " 4 Dotfiles 2 ",
        " 5 Settings ",
    ] {
        assert!(screen.contains(text), "{text:?} missing:\n{screen}");
    }

    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    assert!(fixture.screen().contains(" 5 Settings 1 "));

    // The tabs are the screen's first line. What room they leave holds
    // the palette switch and the help key, and nothing lists the presets.
    let screen = fixture.screen();
    let first = screen.lines().next().unwrap();
    assert!(first.starts_with(" dfutil   1 To do "), "{screen}");
    assert!(first.ends_with("palette mocha ▾  ? help "), "{screen}");
    // Only the selected tab has a bar behind it, not the program's name.
    fixture.ch('1');
    let buffer = draw(&fixture.app, 120, 20);
    let (name, _) = position_of(&screen, "dfutil");
    let (tab, _) = position_of(&screen, "To do");
    assert_eq!(buffer[(name, 0)].bg, Color::Reset);
    assert_ne!(buffer[(tab, 0)].bg, Color::Reset);
    fixture.ch('2');
    assert!(!screen.contains("presets base"), "{screen}");
    assert!(screen.lines().nth(1).unwrap().starts_with('╭'), "{screen}");
    // The tabs come first: the palette goes, then the help key.
    let snug = buffer_text(&draw(&fixture.app, 80, 20));
    let first = snug.lines().next().unwrap();
    assert!(first.starts_with(" dfutil ") && first.contains(" 5 Settings 1 "));
    assert!(
        !first.contains("palette") && !first.contains("help"),
        "{snug}"
    );
    // The digits go before the program's name does.
    let tight = buffer_text(&draw(&fixture.app, 70, 20));
    let first = tight.lines().next().unwrap();
    assert!(first.starts_with(" dfutil   To do 3   Tools 1 "), "{tight}");
    assert!(first.contains(" Settings 1 ") && !first.contains("help"));

    // A terminal too narrow for the digits still shows every tab, and a
    // narrower one closes the gaps between them.
    let narrow = buffer_text(&draw(&fixture.app, 60, 20));
    assert!(narrow.contains(" To do 3   Tools 1 ") && narrow.contains(" Settings 1 "));
    assert!(!narrow.contains("1 To do"), "{narrow}");
    assert!(!narrow.contains("dfutil"), "the name goes next:\n{narrow}");
    let narrower = buffer_text(&draw(&fixture.app, 52, 20));
    assert!(
        narrower.contains(" To do 3  Tools 1 ") && narrower.contains(" Settings 1 "),
        "{narrower}"
    );
}

#[test]
fn each_tab_shows_one_area_and_keeps_its_own_cursor() {
    let mut fixture = Fixture::new();
    fixture.settle();
    assert_eq!(fixture.app.tab, Tab::Tools);
    fixture.select_tool("hello");
    let screen = fixture.screen();
    assert!(screen.contains("╭ Tools"), "{screen}");
    assert!(screen.contains("Needs attention"), "{screen}");
    assert!(!screen.contains("palette  mocha  of 2"), "{screen}");
    assert!(!screen.contains("editor = nvim"), "{screen}");

    fixture.select_dot(DotRow::Palette);
    let screen = fixture.screen();
    assert!(screen.contains("╭ Dotfiles 2 to deploy"), "{screen}");
    assert!(!screen.contains("Needs attention"), "{screen}");

    fixture.ch('3');
    assert_eq!(fixture.app.focus, Panel::Presets);
    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.current_preset().as_deref(), Some("more"));
    fixture.select_var("token");

    // Each tab is as it was left, whatever the others were moved to.
    fixture.ch('2');
    assert_eq!(fixture.app.focus, Panel::Tools);
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");
    fixture.ch('4');
    assert_eq!(fixture.app.current_dot(), Some(DotRow::Palette));
    fixture.ch('3');
    assert_eq!(fixture.app.current_preset().as_deref(), Some("more"));
    fixture.ch('5');
    assert_eq!(fixture.app.current_var().as_deref(), Some("token"));
}

#[test]
fn the_filter_narrows_every_tab_at_once() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('/');
    assert!(fixture.app.filtering);
    fixture.type_text("ZSH");
    assert!(fixture.screen().contains("keep filter"));
    fixture.press(KeyCode::Enter);
    assert!(!fixture.app.filtering);

    // No tool is named zsh, but one brings the package along: it is
    // listed, held open to the files of the package. The preset holding
    // the package is opened to the match as well.
    assert_eq!(fixture.tool_lines(), ["hello"]);
    let under = fixture.lines_under_tools();
    assert!(
        matches!(
            under.as_slice(),
            [
                ToolItem::Group {
                    part: ToolPart::Files,
                    open: true,
                    pinned: true,
                    ..
                },
                ToolItem::File { index: 0, .. },
                ToolItem::File { index: 1, .. },
            ]
        ),
        "{under:?}"
    );
    let presets: Vec<String> = fixture
        .app
        .preset_items()
        .iter()
        .map(PresetItem::key)
        .collect();
    assert_eq!(presets, ["base", "base/package/zsh"]);
    let dots: Vec<String> = fixture.app.dot_rows().iter().map(DotRow::key).collect();
    assert!(dots.contains(&"package:zsh".to_string()), "{dots:?}");
    assert!(fixture.app.settings_rows().is_empty());
    // The cursor is on the first match.
    assert_eq!(fixture.app.tab, Tab::Tools);
    assert_eq!(
        fixture.app.current_tool().map(|row| row.name.as_str()),
        Some("hello")
    );
    let screen = fixture.screen();
    assert!(screen.contains("/ZSH"), "{screen}");
    assert!(screen.contains("└─ ▾ Config files 2"), "{screen}");

    // The filter follows to every tab, which says so when nothing there
    // matches.
    fixture.ch('5');
    assert!(
        fixture
            .screen()
            .contains("No setting matches the filter. Esc clears it.")
    );
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::None));
    assert!(fixture.app.filter.is_empty());
    assert_eq!(fixture.tool_lines(), ["hello"]);

    // A variable is found by name, a repo line by its own, and an option
    // by what it is called. Each is under its section's line.
    fixture.ch('5');
    fixture.ch('/');
    fixture.type_text("editor");
    assert_eq!(
        fixture.settings_lines(),
        [SettingsRow::Variable("editor".into())]
    );
    assert_eq!(fixture.app.settings_rows().len(), 2);
    assert_eq!(fixture.app.current_var().as_deref(), Some("editor"));
    fixture.press(KeyCode::Esc);
    assert!(!fixture.app.filtering && fixture.app.filter.is_empty());
    fixture.ch('/');
    fixture.type_text("sched");
    assert_eq!(
        fixture.settings_lines(),
        [SettingsRow::Repo(RepoRow::Schedule)]
    );
    fixture.press(KeyCode::Esc);
    fixture.ch('/');
    fixture.type_text("cache");
    assert_eq!(
        fixture.settings_lines(),
        [SettingsRow::Option(Setting::CacheTime)]
    );
}

#[test]
fn the_to_do_tab_lists_what_is_waiting_and_leads_to_it() {
    let mut fixture = Fixture::new();
    fixture.ch('1');
    assert!(
        fixture
            .screen()
            .contains("Checking tools, dotfiles, and repos...")
    );
    fixture.settle();
    assert_eq!(
        fixture.app.todo_summary(),
        [TodoRow::Tools(1), TodoRow::Deploy(2)]
    );
    let screen = fixture.screen();
    assert!(screen.contains("╭ To do"), "{screen}");
    assert!(screen.contains("↑ 1 tool change(s) to apply"), "{screen}");
    assert!(screen.contains("↻ 2 dotfile(s) to deploy"), "{screen}");
    assert!(screen.contains("Apply 1 change(s)"), "{screen}");
    assert!(screen.contains("Show in the Tools tab"), "{screen}");

    // Enter lists the actions; it starts nothing by itself.
    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.current_todo(), Some(TodoRow::Deploy(2)));
    assert!(fixture.screen().contains("~/.zshrc"));
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::None));
    assert_eq!(
        fixture.menu_labels(),
        ["Deploy", "Show in the Dotfiles tab", "Close"]
    );
    fixture.press(KeyCode::Esc);

    // Right shows the line in its own tab, on the first thing waiting.
    fixture.press(KeyCode::Right);
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    assert!(matches!(fixture.app.current_dot(), Some(DotRow::Change(_))));
    fixture.ch('1');
    fixture.press(KeyCode::Up);
    fixture.click_text("Show in the Tools tab");
    assert_eq!(fixture.app.tab, Tab::Tools);
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");

    // Deploying and applying clear the list.
    fixture.ch('1');
    let request = start_request(fixture.ch('d'));
    assert!(matches!(request, JobRequest::Deploy));
    fixture.run(request);
    fixture.ch('a');
    let request = start_request(fixture.ch('y'));
    fixture.run(request);
    fixture.settle();
    assert!(fixture.app.todo_rows().is_empty());
    let screen = fixture.screen();
    assert!(screen.contains("Nothing to do"), "{screen}");
    assert!(screen.contains(" 1 To do "), "the tab stays:\n{screen}");

    // A file edited in place and an incoming commit each get a line.
    let rendered = fixture.home.path().join(".config/zsh/theme.zsh");
    std::fs::write(&rendered, "edited by hand\n").unwrap();
    fixture.refresh_dotfiles();
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    assert_eq!(
        fixture.app.todo_rows(),
        [
            TodoRow::Edited(1),
            TodoRow::EditedFile(0),
            TodoRow::Incoming(1)
        ]
    );
    assert!(matches!(fixture.ch('c'), Effect::None));
    assert!(matches!(
        confirm_request(&fixture.app),
        Some(JobRequest::Capture)
    ));
    fixture.press(KeyCode::Esc);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert!(fixture.screen().contains("abc1234 fix the thing"));
    assert!(matches!(fixture.ch('s'), Effect::Start(JobRequest::Sync)));
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));

    // The tab has nothing to filter, so / filters the tools.
    fixture.ch('/');
    assert_eq!(fixture.app.tab, Tab::Tools);
    fixture.ch('h');
    fixture.ch('e');
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.app.filter.text(), "he");
    assert_eq!(fixture.app.current_tool().unwrap().name, "hello");
}

/// Puts the To do cursor on `row`.
fn select_todo(fixture: &mut Fixture, row: TodoRow) {
    fixture.ch('1');
    let rows = fixture.app.todo_rows();
    let index = rows.iter().position(|other| *other == row);
    fixture.app.todo.cursor = index.unwrap_or_else(|| panic!("no {row:?} in {rows:?}"));
}

/// Puts the To do cursor on the line of the file a deploy would change at
/// `target`, a path under the home directory.
fn select_change(fixture: &mut Fixture, target: &str) {
    let target = fixture.home.path().join(target);
    let items = fixture.app.dotfiles.items.clone().unwrap_or_default();
    let place = items.iter().position(|item| item.target == target);
    let place = place.unwrap_or_else(|| panic!("no change at {}", target.display()));
    select_todo(fixture, TodoRow::Change(place));
}

/// Deploys for real, inside the fixture's home, and looks again.
fn deploy(fixture: &mut Fixture) {
    fixture.ch('1');
    let request = start_request(fixture.ch('d'));
    fixture.run(request);
    fixture.settle();
    assert_eq!(fixture.app.dotfiles.pending(), 0, "{}", fixture.screen());
}

#[test]
fn the_to_do_lines_that_count_files_open_to_a_line_for_each() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('1');
    assert_eq!(
        fixture.app.todo_rows(),
        [
            TodoRow::Tools(1),
            TodoRow::Deploy(2),
            TodoRow::Change(0),
            TodoRow::Change(1)
        ]
    );
    let screen = fixture.screen();
    // The tab still counts its kinds of thing, not its lines.
    assert!(screen.contains(" 1 To do 2 "), "{screen}");
    assert!(screen.contains("↻ 2 dotfile(s) to deploy ▾"), "{screen}");
    assert!(screen.contains("├─ ↻ ~/.config/zsh/theme.zsh"), "{screen}");
    assert!(screen.contains("└─ ↻ ~/.zshrc"), "{screen}");
    assert!(screen.contains("will link"), "{screen}");

    // Left closes the line and Right opens it again.
    fixture.press(KeyCode::Down);
    assert!(fixture.screen().contains("← Close"));
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.todo_rows().len(), 2);
    let screen = fixture.screen();
    assert!(screen.contains("↻ 2 dotfile(s) to deploy ▸"), "{screen}");
    assert!(screen.contains("→ Open"), "{screen}");
    fixture.press(KeyCode::Right);
    assert_eq!(fixture.app.tab, Tab::Todo);
    assert_eq!(fixture.app.todo_rows().len(), 4);
    // A click does the same, and two of them are not Enter.
    fixture.click_text("dotfile(s) to deploy");
    assert_eq!(fixture.app.todo_rows().len(), 2);
    fixture.click_text("dotfile(s) to deploy");
    assert_eq!(fixture.app.todo_rows().len(), 4);
    assert!(fixture.app.modal.is_none());

    // Left on a file's line goes to the line it is under.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.current_todo(), Some(TodoRow::Change(1)));
    assert!(fixture.screen().contains("d Deploy"));
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.current_todo(), Some(TodoRow::Deploy(2)));
    // Right on one shows that file on the Dotfiles tab.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Right);
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    assert_eq!(fixture.app.current_dot(), Some(DotRow::Change(1)));
    // Which shows the same pane under its detail.
    let screen = fixture.screen();
    assert!(screen.contains("New file"), "{screen}");
    assert!(screen.contains("1 plain"), "{screen}");
}

#[test]
fn a_file_that_is_not_there_yet_is_shown_whole() {
    let mut fixture = Fixture::new();
    fixture.settle();
    select_change(&mut fixture, ".zshrc");
    let screen = fixture.screen();
    assert!(screen.contains("~/.zshrc"), "{screen}");
    assert!(screen.contains("New file"), "{screen}");
    assert!(screen.contains("1 plain"), "{screen}");
    // A template is shown as it renders.
    select_change(&mut fixture, ".config/zsh/theme.zsh");
    let screen = fixture.screen();
    assert!(screen.contains("1 export EDITOR=nvim"), "{screen}");
    assert!(screen.contains("2 plain line"), "{screen}");
    // A pane too short for it keeps the detail alone.
    let short = buffer_text(&draw(&fixture.app, WIDTH, 18));
    assert!(!short.contains("New file"), "{short}");
}

#[test]
fn a_file_in_the_way_is_compared_with_the_one_that_replaces_it() {
    let mut fixture = Fixture::new();
    let mut theirs = String::from("first\n\u{1b}[31mmine\n");
    let mut ours = String::from("first\nplain\n");
    for line in 0..20 {
        theirs.push_str(&format!("same {line}\n"));
        ours.push_str(&format!("same {line}\n"));
    }
    theirs.push_str("last of mine\n");
    ours.push_str("last of the repo\n");
    std::fs::write(fixture.home.path().join(".zshrc"), theirs).unwrap();
    fixture.write_package_file(".zshrc", &ours);
    fixture.settle();
    select_change(&mut fixture, ".zshrc");
    let screen = fixture.screen();
    assert!(screen.contains("real file in the way"), "{screen}");
    assert!(screen.contains("Changes"), "{screen}");
    // Only the changed lines, each with three around it.
    for shown in [
        "@@ -1,5 +1,5 @@",
        " first",
        "+plain",
        " same 2",
        " same 17",
        "-last of mine",
        "+last of the repo",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    assert!(!screen.contains("same 3 "), "{screen}");
    assert!(!screen.contains("same 16"), "{screen}");
    // Nothing in the file reaches the terminal as an escape sequence.
    assert!(!screen.contains('\u{1b}'), "{screen}");
    assert!(screen.contains("mine"), "{screen}");
    // A removed line is red and an added one green.
    assert_eq!(color_of(&fixture.app, "-last of mine"), Some(Color::Red));
    assert_eq!(
        color_of(&fixture.app, "+last of the repo"),
        Some(Color::Green)
    );
    assert!(!screen.contains("J/K scrolls"), "{screen}");

    // What is there is read again when it changes, and a list longer than
    // the pane scrolls as a preview does.
    let longer: String = (0..60).map(|line| format!("other {line}\n")).collect();
    std::fs::write(fixture.home.path().join(".zshrc"), longer).unwrap();
    let screen = fixture.screen();
    assert!(screen.contains("-other 0 "), "{screen}");
    assert!(!screen.contains("-other 40"), "{screen}");
    assert!(screen.contains("J/K scrolls"), "{screen}");
    for _ in 0..30 {
        fixture.ch('J');
    }
    let screen = fixture.screen();
    assert!(!screen.contains("-other 0 "), "{screen}");
    assert!(screen.contains("-other 40"), "{screen}");
}

#[test]
fn a_link_to_somewhere_else_in_the_way_is_not_followed() {
    let mut fixture = Fixture::new();
    let private = fixture.home.path().join("private.txt");
    std::fs::write(&private, "TOPSECRET\n").unwrap();
    std::os::unix::fs::symlink(&private, fixture.home.path().join(".zshrc")).unwrap();
    fixture.settle();
    select_change(&mut fixture, ".zshrc");
    let screen = fixture.screen();
    assert!(screen.contains("A link to somewhere outside"), "{screen}");
    assert!(!screen.contains("TOPSECRET"), "{screen}");
}

#[test]
fn a_template_to_render_again_is_compared_with_its_copy() {
    let mut fixture = Fixture::new();
    fixture.settle();
    deploy(&mut fixture);
    fixture.write_package_file(
        ".config/zsh/theme.zsh.tmpl",
        "export EDITOR={{ editor }}\nanother line\n",
    );
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".config/zsh/theme.zsh");
    let screen = fixture.screen();
    assert!(screen.contains("will re-render"), "{screen}");
    for shown in [" export EDITOR=nvim", "-plain line", "+another line"] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }

    // A copy the state doesn't vouch for keeps its lines off the screen.
    let state = fixture.home.path().join(".local/state/dfutil/deploy.json");
    let text = std::fs::read_to_string(&state).unwrap();
    assert!(text.contains("\"secret\": false"), "{text}");
    std::fs::write(
        &state,
        text.replace("\"secret\": false", "\"secret\": null"),
    )
    .unwrap();
    let screen = fixture.screen();
    assert!(!screen.contains("-plain line"), "{screen}");
    assert!(screen.contains("-1 line(s) not shown"), "{screen}");
    assert!(screen.contains("+another line"), "{screen}");
}

#[test]
fn a_change_never_shows_a_secret() {
    let files = [("zsh/.netrc.tmpl", "login me\npassword {{ token }}\n")];
    let mut fixture = Fixture::with_config(REPO, &files);
    fixture.settle();
    // The file to come has the secret's place taken.
    select_change(&mut fixture, ".netrc");
    let screen = fixture.screen();
    assert!(screen.contains("2 password ********"), "{screen}");
    assert!(!screen.contains("s3cretvalue"), "{screen}");

    // A real file where the template deploys may hold the secret already,
    // under any value: its lines stay off the screen.
    let target = fixture.home.path().join(".netrc");
    std::fs::write(&target, "login me\npassword an-older-value\n").unwrap();
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".netrc");
    let screen = fixture.screen();
    assert!(screen.contains("-1 line(s) not shown"), "{screen}");
    assert!(screen.contains("+password ********"), "{screen}");
    assert!(!screen.contains("an-older-value"), "{screen}");
    std::fs::remove_file(&target).unwrap();
    fixture.refresh_dotfiles();

    // Nor do the lines of the copy the secret went into.
    deploy(&mut fixture);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "login me\npassword s3cretvalue\n"
    );
    fixture.write_package_file(".netrc.tmpl", "login you\npassword {{ token }}\n");
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".netrc");
    let screen = fixture.screen();
    assert!(screen.contains("-1 line(s) not shown"), "{screen}");
    assert!(screen.contains("+login you"), "{screen}");
    assert!(screen.contains(" password ********"), "{screen}");
    assert!(!screen.contains("login me"), "{screen}");
    assert!(!screen.contains("s3cretvalue"), "{screen}");
    // The Dotfiles tab shows the same pane, under the same rules.
    fixture.press(KeyCode::Right);
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    let screen = fixture.screen();
    assert!(screen.contains("-1 line(s) not shown"), "{screen}");
    assert!(!screen.contains("s3cretvalue"), "{screen}");
}

#[test]
fn text_that_may_hold_an_older_secret_stays_off_the_screen() {
    let files = [("zsh/.netrc.tmpl", "login me\npassword {{ token }}\n")];
    let mut fixture = Fixture::with_config(REPO, &files);
    fixture.settle();
    deploy(&mut fixture);
    let home = fixture.home.path().to_path_buf();

    // A copy in the rendered directory that no record vouches for, which
    // a deploy removes: it is named itself, with no link to it.
    let rendered = fixture.app.session.workspace.paths.rendered_dir.clone();
    let stray = rendered.join("main/zsh/stray");
    std::fs::write(&stray, "password an-older-value\n").unwrap();
    fixture.refresh_dotfiles();
    select_change(
        &mut fixture,
        stray.strip_prefix(&home).unwrap().to_str().unwrap(),
    );
    let screen = fixture.screen();
    assert!(screen.contains("-1 line(s) not shown"), "{screen}");
    assert!(!screen.contains("an-older-value"), "{screen}");
    std::fs::remove_file(&stray).unwrap();

    // A real file where the link to a copy with a secret was, after the
    // template stopped using the secret.
    let target = home.join(".netrc");
    std::fs::remove_file(&target).unwrap();
    std::fs::write(&target, "login me\npassword an-older-value\n").unwrap();
    fixture.write_package_file(".netrc.tmpl", "login {{ editor }}\n");
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".netrc");
    let screen = fixture.screen();
    assert!(screen.contains("real file in the way"), "{screen}");
    assert!(screen.contains("-2 line(s) not shown"), "{screen}");
    assert!(screen.contains("+login nvim"), "{screen}");
    assert!(!screen.contains("an-older-value"), "{screen}");

    // The secret's value written out in a package file is replaced on
    // both sides, so it isn't listed as a line that changes.
    std::fs::remove_file(&target).unwrap();
    std::fs::remove_file(home.join("dotfiles/zsh/.netrc.tmpl")).unwrap();
    fixture.write_package_file(".npmrc", "token=s3cretvalue\nnew=1\n");
    std::fs::write(home.join(".npmrc"), "token=s3cretvalue\n").unwrap();
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".npmrc");
    let screen = fixture.screen();
    assert!(screen.contains(" token=********"), "{screen}");
    assert!(screen.contains("+new=1"), "{screen}");
    assert!(!screen.contains("s3cretvalue"), "{screen}");
}

#[test]
fn a_file_that_is_no_longer_dfutils_is_not_shown_going() {
    let mut fixture = Fixture::new();
    fixture.settle();
    deploy(&mut fixture);
    // Something replaced the link with a file of its own, and the package
    // no longer has the file: the deploy leaves what is there alone.
    let target = fixture.home.path().join(".zshrc");
    std::fs::remove_file(&target).unwrap();
    std::fs::write(&target, "export TOKEN=refreshed\n").unwrap();
    std::fs::remove_file(fixture.home.path().join("dotfiles/zsh/.zshrc")).unwrap();
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".zshrc");
    let screen = fixture.screen();
    assert!(screen.contains("Deploy leaves it alone"), "{screen}");
    assert!(!screen.contains("refreshed"), "{screen}");
}

#[test]
fn a_secret_edited_in_place_is_not_shown() {
    let files = [(
        "zsh/.netrc.tmpl",
        "login me\nmachine example.com\npassword {{ token }}\n",
    )];
    let mut fixture = Fixture::with_config(REPO, &files);
    fixture.settle();
    deploy(&mut fixture);
    // The password is changed where it is deployed: its next value, which
    // nothing knows to replace. What is added in its line's place is
    // counted, and a change that touches no secret is listed.
    let rendered = std::fs::canonicalize(fixture.home.path().join(".netrc")).unwrap();
    std::fs::write(
        &rendered,
        "login you\nmachine example.com\npassword brand-new\n",
    )
    .unwrap();
    fixture.refresh_dotfiles();
    select_todo(&mut fixture, TodoRow::EditedFile(0));
    let screen = fixture.screen();
    for shown in [
        "-login me",
        "+login you",
        "-password {{ token }}",
        "+1 line(s) not shown",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    assert!(!screen.contains("brand-new"), "{screen}");
    // Nor where the detail lists the changes itself.
    let short = buffer_text(&draw(&fixture.app, WIDTH, 18));
    assert!(!short.contains("Changes"), "{short}");
    assert!(short.contains("+login you"), "{short}");
    assert!(!short.contains("brand-new"), "{short}");
}

#[test]
fn a_config_that_stops_loading_takes_its_changes_off_the_screen() {
    let files = [(
        "zsh/.netrc.tmpl",
        "login me\nmachine example.com\npassword {{ token }}\n",
    )];
    let mut fixture = Fixture::with_config(REPO, &files);
    fixture.settle();
    deploy(&mut fixture);
    let rendered = std::fs::canonicalize(fixture.home.path().join(".netrc")).unwrap();
    std::fs::write(
        &rendered,
        "login me\nmachine example.com\npassword brand-new\n",
    )
    .unwrap();
    fixture.refresh_dotfiles();
    select_todo(&mut fixture, TodoRow::EditedFile(0));
    assert!(!fixture.screen().contains("brand-new"));

    // The config breaks, and a job that ends reads it again. With no
    // variables known, none is known to be secret, so the change read
    // before isn't drawn, even before the dotfiles are listed again.
    let main = fixture.home.path().join("dotfiles/dfutil.toml");
    let context = fixture.app.context();
    let late = job::run(JobRequest::LoadDotfiles, &context, &|_line: String| {})
        .map_err(|error| format!("{error:#}"));
    std::fs::write(&main, format!("{REPO}\n[tools.hello\n")).unwrap();
    assert!(matches!(fixture.ch('s'), Effect::Start(JobRequest::Sync)));
    fixture.app.on_event(JobEvent::Done(Err("stopped".into())));
    assert!(fixture.app.session.workspace.is_bad());
    assert!(fixture.app.dotfiles.edited.is_empty());
    for height in [HEIGHT, 18] {
        let screen = buffer_text(&draw(&fixture.app, WIDTH, height));
        assert!(!screen.contains("brand-new"), "{screen}");
    }

    // A listing read while the config still loaded arrives late. Its lines
    // are back, and what they would change still isn't drawn.
    fixture.app.on_event(JobEvent::Done(late));
    assert!(!fixture.app.dotfiles.edited.is_empty());
    select_todo(&mut fixture, TodoRow::EditedFile(0));
    for height in [HEIGHT, 18] {
        let screen = buffer_text(&draw(&fixture.app, WIDTH, height));
        assert!(!screen.contains("brand-new"), "{screen}");
    }
}

#[test]
fn a_change_is_read_again_when_the_dotfiles_are() {
    let mut fixture = Fixture::new();
    fixture.settle();
    deploy(&mut fixture);
    let rendered = fixture.home.path().join(".config/zsh/theme.zsh");
    std::fs::write(&rendered, "export EDITOR=nvim\nfirst edit\n").unwrap();
    fixture.refresh_dotfiles();
    select_todo(&mut fixture, TodoRow::EditedFile(0));
    assert!(fixture.screen().contains("+first edit"));
    // A frame drawn between the next edit and the refresh that reads it
    // doesn't leave the pane on what capturing would have written before.
    std::fs::write(&rendered, "export EDITOR=nvim\nsecond edit\n").unwrap();
    fixture.screen();
    fixture.refresh_dotfiles();
    let screen = fixture.screen();
    assert!(screen.contains("+second edit"), "{screen}");
    assert!(!screen.contains("first edit"), "{screen}");
}

#[test]
fn a_change_compares_the_file_this_host_deploys() {
    // Two packages hold a file for the same target, and this host takes
    // the one named first.
    let config = REPO.replace("zsh = {}", "zsh = {}\nzsh-other = {}");
    let files = [("zsh-other/.zshrc", "from the other package\n")];
    let mut fixture = Fixture::with_config(&config, &files);
    fixture.settle();
    select_change(&mut fixture, ".zshrc");
    let screen = fixture.screen();
    assert!(screen.contains("New file"), "{screen}");
    assert!(screen.contains("1 plain"), "{screen}");
    assert!(!screen.contains("from the other package"), "{screen}");
}

#[test]
fn a_target_a_deploy_fails_on_has_nothing_to_compare() {
    let mut fixture = Fixture::new();
    fixture.write_package_file(
        ".config/zsh/theme.zsh.tmpl",
        "export EDITOR={{ missing }}\n",
    );
    fixture.settle();
    select_change(&mut fixture, ".config/zsh/theme.zsh");
    let screen = fixture.screen();
    assert!(screen.contains("unknown variable"), "{screen}");
    assert!(!screen.contains("╭ Changes"), "{screen}");
    assert!(!screen.contains("╭ New file"), "{screen}");
    // The file beside it still has its pane.
    select_change(&mut fixture, ".zshrc");
    assert!(fixture.screen().contains("╭ New file"));
}

#[test]
fn a_file_a_deploy_removes_is_shown_going() {
    let mut fixture = Fixture::new();
    fixture.settle();
    deploy(&mut fixture);
    let source = fixture.home.path().join("dotfiles/zsh/.zshrc");
    std::fs::remove_file(&source).unwrap();
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".zshrc");
    let screen = fixture.screen();
    assert!(screen.contains("will remove"), "{screen}");
    assert!(screen.contains("This link leads nowhere"), "{screen}");

    // A template's copy is still there to show.
    let source = fixture
        .home
        .path()
        .join("dotfiles/zsh/.config/zsh/theme.zsh.tmpl");
    std::fs::remove_file(&source).unwrap();
    fixture.refresh_dotfiles();
    select_change(&mut fixture, ".config/zsh/theme.zsh");
    let screen = fixture.screen();
    assert!(screen.contains("-export EDITOR=nvim"), "{screen}");
    assert!(screen.contains("-plain line"), "{screen}");
}

#[test]
fn an_edited_file_is_shown_as_what_capturing_changes() {
    let mut fixture = Fixture::new();
    fixture.settle();
    deploy(&mut fixture);
    let rendered = fixture.home.path().join(".config/zsh/theme.zsh");
    std::fs::write(&rendered, "export EDITOR=nvim\nedited by hand\n").unwrap();
    fixture.refresh_dotfiles();
    select_todo(&mut fixture, TodoRow::EditedFile(0));
    let screen = fixture.screen();
    assert!(screen.contains("✎ 1 file(s) edited in place ▾"), "{screen}");
    assert!(screen.contains("└─ ✎ ~/.config/zsh/theme.zsh"), "{screen}");
    assert!(screen.contains("Changes"), "{screen}");
    assert!(screen.contains("Template"), "{screen}");
    // The template's own text, with its variable in place.
    for shown in [
        " export EDITOR={{ editor }}",
        "-plain line",
        "+edited by hand",
        "c Capture into the templates",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    // Without room for the pane, the detail lists the changes itself.
    let short = buffer_text(&draw(&fixture.app, WIDTH, 18));
    assert!(!short.contains("Changes"), "{short}");
    assert!(short.contains("+edited by hand"), "{short}");
}

#[test]
fn a_change_lists_only_what_changes() {
    let numbered = |changed: &str| {
        let lines = (1..=30).map(|line| match line {
            15 => changed.to_string(),
            _ => format!("line {line}"),
        });
        lines.collect::<Vec<_>>().join("\n") + "\n"
    };
    let (before, after) = (numbered("old"), numbered("new"));
    let lines = |mut preview: Preview| -> Vec<String> {
        let len = preview.len();
        let lines = preview.lines(0..len).iter();
        lines.map(|line| line.to_string()).collect()
    };
    let preview = Preview::change("notes.txt", Some(&before), Some(&after), Hide::default());
    assert!(preview.changes);
    assert_eq!(
        lines(preview),
        [
            "@@ -12,7 +12,7 @@",
            " line 12",
            " line 13",
            " line 14",
            "-old",
            "+new",
            " line 16",
            " line 17",
            " line 18",
        ]
    );
    // Removed lines can be counted in place of shown.
    let removed = Hide {
        removed: true,
        ..Hide::default()
    };
    let hidden = lines(Preview::change("", Some(&before), Some(&after), removed));
    assert_eq!(
        hidden[4],
        format!("-1 line(s) {}", preview::HIDDEN),
        "{hidden:?}"
    );
    assert_eq!(hidden[5], "+new");
    assert!(
        !hidden.iter().any(|line| line.contains("old")),
        "{hidden:?}"
    );
    // A document with nothing before it is shown whole, as itself.
    let new = Preview::change("notes.md", None, Some("# title\n"), removed);
    assert!(!new.changes);
    assert_eq!(new.syntax, "Markdown");
    // One that goes is all removed lines.
    let gone = lines(Preview::change(
        "",
        Some("one\ntwo\n"),
        None,
        Hide::default(),
    ));
    assert_eq!(gone, ["@@ -1,2 +0,0 @@", "-one", "-two"]);
    // The same text on both sides has nothing to list.
    let same = Preview::change("", Some("one\n"), Some("one\n"), Hide::default());
    assert_eq!(same.len(), 0);
    assert!(same.note.unwrap().contains("Only the link changes"));
}

#[test]
fn o_and_the_check_box_choose_the_tab_dfutil_opens_on() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let host = fixture.home.path().join(".config/dfutil/host.toml");
    let text = format!("# keep this comment\n{}", fixture.host_text());
    std::fs::write(&host, text).unwrap();
    assert!(!fixture.app.starts_on_todo());

    fixture.ch('1');
    assert!(fixture.screen().contains("[ ] Open on this tab"));
    fixture.ch('o');
    assert!(fixture.app.starts_on_todo());
    assert!(fixture.status().contains("To do tab"));
    assert!(fixture.screen().contains("[x] Open on this tab"));
    let text = fixture.host_text();
    assert!(text.contains("start_tab = \"todo\""), "{text}");
    assert!(text.contains("# keep this comment"), "{text}");

    // The next start reads it and opens there.
    let session = Session::load(&host, Some(fixture.home.path()), true).unwrap();
    assert_eq!(App::new(session).tab, Tab::Todo);

    fixture.click_hit(Hit::StartTab);
    assert!(!fixture.app.starts_on_todo());
    assert!(fixture.status().contains("Tools tab"));
    let text = fixture.host_text();
    assert!(!text.contains("start_tab"), "{text}");
    assert!(text.contains("# keep this comment"), "{text}");
    let session = Session::load(&host, Some(fixture.home.path()), true).unwrap();
    assert_eq!(App::new(session).tab, Tab::Tools);

    // The key belongs to the To do tab alone.
    fixture.ch('2');
    fixture.ch('o');
    assert!(!fixture.app.starts_on_todo());
}

#[test]
fn enter_lists_a_lines_actions_and_never_starts_a_job() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot(DotRow::Change(0));
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::None));
    assert!(fixture.app.job.is_none());
    let labels = fixture.menu_labels();
    assert_eq!(labels[0], "Deploy");
    assert!(
        labels.iter().all(|label| !label.contains("tab")),
        "{labels:?}"
    );
    let screen = fixture.screen();
    assert!(screen.contains("enter runs, esc closes"), "{screen}");

    // Down and Up choose, Esc closes without doing anything.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Up);
    fixture.press(KeyCode::Up);
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::None));
    assert!(fixture.app.modal.is_none());

    // Enter on a menu line runs it, and so does the line's own key.
    assert!(matches!(fixture.act(), Effect::Start(JobRequest::Deploy)));
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot(DotRow::Change(0));
    fixture.press(KeyCode::Enter);
    assert!(matches!(fixture.ch('d'), Effect::Start(JobRequest::Deploy)));
    assert!(fixture.app.modal.is_none());

    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("extra");
    fixture.press(KeyCode::Enter);
    // A click on a menu line runs it.
    fixture.click_text("Install on this host");
    match confirm_request(&fixture.app) {
        Some(JobRequest::Install(names)) => assert_eq!(names, &["extra"]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_right_click_lists_the_actions_of_the_line_under_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    let (column, row) = position_of(&fixture.screen(), "palette  mocha");
    fixture.mouse(MouseEventKind::Down(MouseButton::Right), column, row);
    assert_eq!(fixture.app.current_dot(), Some(DotRow::Palette));
    assert_eq!(fixture.menu_labels()[0], "Next palette");
    // The menu opens beside the pointer.
    let (_, menu_row) = position_of(&fixture.screen(), "Next palette");
    assert!(
        menu_row.abs_diff(row) <= 2,
        "menu at {menu_row}, click at {row}"
    );
    // A click outside closes it; a right click elsewhere does nothing more.
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), 0, HEIGHT - 1);
    assert!(fixture.app.modal.is_none());

    // A line that Enter would open or close still gets its menu.
    fixture.ch('4');
    let (column, row) = position_of(&fixture.screen(), "▸ zsh");
    fixture.mouse(MouseEventKind::Down(MouseButton::Right), column + 2, row);
    assert_eq!(fixture.menu_labels()[0], "Open");
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: false, .. })
    ));
    fixture.press(KeyCode::Enter);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: true, .. })
    ));

    // Nothing but a line takes a right click.
    fixture.mouse(MouseEventKind::Down(MouseButton::Right), 0, 0);
    assert!(fixture.app.modal.is_none());
}

#[test]
fn the_action_search_finds_and_runs_any_action() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("extra");
    fixture.ch(':');
    let all = fixture.menu_labels();
    for label in [
        "extra: Install on this host",
        "Tools: New tool",
        "Dotfiles: Deploy",
        "Settings: Sync now",
        "Settings: New variable",
        "Apply every planned tool change",
        "Go to the To do tab",
        "Go to the Settings tab",
    ] {
        assert!(all.iter().any(|have| have == label), "{label:?} in {all:?}");
    }
    assert!(fixture.screen().contains("Actions"));

    // Typing narrows the list, letters included, and Enter runs the first.
    fixture.type_text("sync");
    assert_eq!(
        fixture.menu_labels(),
        [
            "Settings: Sync now",
            "Update everything: sync, deploy, apply"
        ]
    );
    assert!(matches!(
        fixture.press(KeyCode::Enter),
        Effect::Start(JobRequest::Sync)
    ));
    fixture.app.on_event(JobEvent::Done(Err("stop".into())));

    fixture.ch(':');
    fixture.type_text("go to the dot");
    assert_eq!(fixture.menu_labels(), ["Go to the Dotfiles tab"]);
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.app.tab, Tab::Dotfiles);

    fixture.ch(':');
    fixture.type_text("zzzz");
    assert!(fixture.menu_labels().is_empty());
    assert!(fixture.screen().contains("No action matches."));
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::None));
    fixture.press(KeyCode::Esc);
    assert!(fixture.app.modal.is_none());

    // An area's command runs from any tab.
    fixture.ch('5');
    fixture.ch(':');
    fixture.type_text("new tool");
    fixture.press(KeyCode::Enter);
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
}

#[test]
fn a_group_line_takes_only_the_general_keys_of_its_tab() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    fixture.press(KeyCode::Home);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Header { open: true, .. })
    ));

    // Keys meant for a tool don't reach the tool the cursor was last on.
    for key in ['u', 'r', 'x', 'b', 'e'] {
        assert!(matches!(fixture.ch(key), Effect::None));
        assert!(fixture.app.modal.is_none(), "{key} opened a dialog");
    }
    fixture.ch(' ');
    assert!(fixture.app.tools.marked.is_empty());
    assert!(
        matches!(
            fixture.app.current_item(),
            Some(ToolItem::Header { open: false, .. })
        ),
        "space closes it"
    );
    fixture.ch(' ');

    // The tab's general keys still work there.
    fixture.ch('g');
    assert_eq!(fixture.app.tools.grouping, Grouping::Preset);
    fixture.ch('n');
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    fixture.press(KeyCode::Esc);

    // On a line, the letter keys act without the menu.
    fixture.select_tool("extra");
    fixture.ch('u');
    match confirm_request(&fixture.app) {
        Some(JobRequest::Install(names)) => assert_eq!(names, &["extra"]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_tree_scrollbar_moves_the_cursor() {
    let mut fixture = Fixture::new();
    fixture.settle();
    draw(&fixture.app, WIDTH, HEIGHT);
    assert!(
        fixture
            .app
            .hits
            .rect_of(&Hit::Scrollbar(Scroll::Tree))
            .is_none(),
        "no scrollbar when every line fits"
    );

    // A short terminal doesn't fit the tree of an opened tool.
    let short = 14;
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    let len = fixture.app.tool_items().len();
    let mouse = |fixture: &mut Fixture, kind: MouseEventKind, column: u16, row: u16| {
        draw(&fixture.app, WIDTH, short);
        fixture.app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    };
    draw(&fixture.app, WIDTH, short);
    let track = fixture
        .app
        .hits
        .rect_of(&Hit::Scrollbar(Scroll::Tree))
        .expect("a long tree draws a scrollbar");
    let bottom = track.y + track.height - 1;
    mouse(
        &mut fixture,
        MouseEventKind::Down(MouseButton::Left),
        track.x,
        bottom,
    );
    assert_eq!(fixture.app.tools.list.cursor, len - 1);
    assert!(buffer_text(&draw(&fixture.app, WIDTH, short)).contains("Not selected"));
    mouse(
        &mut fixture,
        MouseEventKind::Drag(MouseButton::Left),
        track.x + 9,
        track.y,
    );
    assert_eq!(fixture.app.tools.list.cursor, 0);
    mouse(
        &mut fixture,
        MouseEventKind::Up(MouseButton::Left),
        track.x,
        track.y,
    );
    mouse(
        &mut fixture,
        MouseEventKind::Drag(MouseButton::Left),
        track.x,
        bottom,
    );
    assert_eq!(fixture.app.tools.list.cursor, 0, "the drag ended");
}

#[test]
fn arrow_buttons_work_while_the_detail_pane_has_the_keys() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot_key("package:zsh");
    fixture.click_hit(Hit::Detail);
    assert!(fixture.app.detail_focus);
    fixture.click_text("→ Open");
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: true, .. })
    ));
    fixture.click_hit(Hit::Detail);
    assert!(fixture.app.detail_focus);
    fixture.press(KeyCode::Enter);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { open: false, .. })
    ));

    fixture.ch('1');
    fixture.click_hit(Hit::Detail);
    assert!(fixture.app.detail_focus);
    fixture.click_text("Show in the Tools tab");
    assert_eq!(fixture.app.tab, Tab::Tools);
}

#[test]
fn a_filter_pins_open_what_holds_a_match_and_changes_nothing_under_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('/');
    fixture.type_text("extra");
    fixture.press(KeyCode::Enter);
    // The preset holding the match is open to it and can't be closed.
    let items = fixture.app.preset_items();
    assert!(
        matches!(&items[0], PresetItem::Preset { name, open: true, pinned: true } if name == "more"),
        "{items:?}"
    );
    assert_eq!(items.len(), 2, "{items:?}");
    fixture.area(Panel::Presets);
    fixture.app.presets.list.cursor = 0;
    assert!(!fixture.screen().contains("Close"));
    fixture.press(KeyCode::Left);
    assert!(fixture.app.presets.open.is_empty());
    assert_eq!(fixture.app.preset_items().len(), 2);
    // Clearing the filter leaves the line under the cursor as it was shown.
    fixture.press(KeyCode::Esc);
    assert!(fixture.app.presets.open.contains("more"));
    fixture.press(KeyCode::Left);
    assert!(fixture.app.presets.open.is_empty());

    // A preset found by its own name opens and closes as usual.
    fixture.ch('/');
    fixture.type_text("more");
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.app.preset_items().len(), 1);
    assert_eq!(fixture.app.tab, Tab::Presets);
    fixture.press(KeyCode::Right);
    assert_eq!(fixture.app.preset_items().len(), 3);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.preset_items().len(), 1);
}

#[test]
fn the_filter_matches_a_target_by_its_path_under_home() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let home = fixture
        .home
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    fixture.ch('/');
    fixture.type_text(&home);
    let rows = fixture.app.dot_rows();
    assert!(rows.is_empty(), "{rows:?}");
    fixture.press(KeyCode::Esc);
    fixture.ch('/');
    fixture.type_text("zshrc");
    let rows = fixture.app.dot_rows();
    assert!(
        rows.iter().any(|row| matches!(row, DotRow::Change(_))),
        "{rows:?}"
    );
}

#[test]
fn clearing_the_filter_keeps_the_cursor_on_the_line_it_found() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('/');
    fixture.type_text("zshrc");
    fixture.press(KeyCode::Enter);
    // The file is under the tool that brings its package along.
    let file = fixture
        .app
        .tool_items()
        .iter()
        .position(|item| matches!(item, ToolItem::File { .. }))
        .expect("the filter opens the tool and its files to the match");
    fixture.app.tools.list.cursor = file;
    assert!(!fixture.app.tools.is_open(&ToolItem::tool_key("hello")));
    fixture.press(KeyCode::Esc);
    assert!(fixture.app.filter.is_empty());
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { package, index: 1, .. }) if package == "zsh"
    ));

    // The same on the Dotfiles tab, where the package is closed.
    fixture.ch('4');
    assert!(fixture.app.dotfiles.open.is_empty());
    fixture.ch('/');
    fixture.type_text("zshrc");
    fixture.press(KeyCode::Enter);
    let file = fixture
        .app
        .dot_rows()
        .iter()
        .position(|row| matches!(row, DotRow::File { .. }))
        .expect("the filter opens the package to the file");
    fixture.app.dotfiles.list.cursor = file;
    assert!(fixture.app.dotfiles.open.is_empty());
    fixture.press(KeyCode::Esc);
    assert!(
        matches!(fixture.app.current_dot(), Some(DotRow::File { package, .. }) if package == "zsh")
    );

    // A line found while typing, here the last of the repos.
    fixture.ch('5');
    fixture.ch('/');
    fixture.type_text("sched");
    fixture.press(KeyCode::Esc);
    assert_eq!(fixture.app.tab, Tab::Settings);
    assert!(fixture.app.settings_rows().len() > 2);
    assert_eq!(fixture.app.current_repo(), Some(RepoRow::Schedule));
}

#[test]
fn the_filters_own_chips_keep_it_and_clear_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('/');
    fixture.type_text("xtr");
    assert!(matches!(fixture.click_text("keep filter"), Effect::None));
    assert!(!fixture.app.filtering);
    assert_eq!(fixture.app.filter.text(), "xtr");
    assert!(fixture.app.modal.is_none());
    fixture.press(KeyCode::Esc);

    // With nothing typed, the clear chip ends filtering; it doesn't quit.
    fixture.ch('/');
    assert!(matches!(fixture.click_text("clear filter"), Effect::None));
    assert!(!fixture.app.filtering);
    assert!(!fixture.app.quit_armed);
}

#[test]
fn a_short_list_is_drawn_from_its_top_after_a_long_one() {
    let list = Scroller::default();
    assert_eq!(list.window_at(29, 10, 30), 20..30);
    // The offset the long list left would hide the first line.
    assert_eq!(list.window_at(1, 10, 2), 0..2);
    // A taller pane fills up instead of leaving lines hidden above.
    assert_eq!(list.window_at(24, 10, 25), 15..25);
    assert_eq!(list.window_at(22, 20, 25), 5..25);
}

impl Fixture {
    /// Rewrites a file of the `zsh` package in the repo.
    fn write_package_file(&self, relative: &str, content: impl AsRef<[u8]>) {
        std::fs::write(
            self.home.path().join("dotfiles/zsh").join(relative),
            content,
        )
        .unwrap();
    }

    /// Puts the cursor on the `zsh` package's file with this index: 0 is
    /// the template `theme.zsh`, 1 is `.zshrc`.
    fn select_package_file(&mut self, index: usize) {
        let wanted =
            |row: &DotRow| matches!(row, DotRow::File { index: found, .. } if *found == index);
        self.select_dot_key("package:zsh");
        if !self.app.dot_rows().iter().any(wanted) {
            self.press(KeyCode::Right);
        }
        let line = self.app.dot_rows().iter().position(wanted);
        self.app.dotfiles.list.cursor = line.expect("the package holds the file");
        // A key that changes nothing lets the app notice its new line.
        self.ch('K');
    }
}

/// The foreground colors a preview gives the text of its first `count` lines.
fn preview_colors(preview: &mut Preview, count: usize) -> HashSet<Color> {
    preview
        .lines(0..count)
        .iter()
        .flat_map(|line| line.spans.iter())
        .filter(|span| !span.content.trim().is_empty())
        .filter_map(|span| span.style.fg)
        .collect()
}

#[test]
fn a_file_line_splits_the_detail_pane_for_a_preview() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot_key("package:zsh");
    assert!(!fixture.screen().contains("Preview"), "a package has none");

    fixture.select_package_file(0);
    let screen = fixture.screen();
    // The detail and its buttons stay on top, the file's text goes under.
    let (_, detail) = position_of(&screen, "Package");
    let (_, buttons) = position_of(&screen, "e Edit");
    let (_, preview) = position_of(&screen, "Preview");
    let (_, text) = position_of(&screen, "1 export EDITOR={{ editor }}");
    assert!(
        detail < buttons && buttons < preview && preview < text,
        "{screen}"
    );
    assert!(screen.contains("2 plain line"), "{screen}");

    // A file under a tool gets the same detail and preview.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { index: 0, .. })
    ));
    let screen = fixture.screen();
    assert!(screen.contains("╭ ~/.config/zsh/theme.zsh"), "{screen}");
    assert!(screen.contains("e Edit"), "{screen}");
    assert!(screen.contains("Preview"), "{screen}");
    assert!(screen.contains("1 export EDITOR={{ editor }}"), "{screen}");

    // v flips a template there as it does on the Dotfiles tab.
    fixture.ch('v');
    assert!(fixture.screen().contains("1 export EDITOR=nvim"));
    fixture.ch('v');
    assert!(fixture.screen().contains("1 export EDITOR={{ editor }}"));

    // Nothing else is previewed: not a tool, a group line, or the To do tab.
    fixture.select_tool("hello");
    assert!(!fixture.screen().contains("Preview"));
    fixture.select_package_file(1);
    fixture.ch('1');
    assert!(!fixture.screen().contains("Preview"));
}

#[test]
fn a_preview_is_highlighted_by_file_type_in_the_terminals_colors() {
    let shell = "# a comment\nexport EDITOR=\"nvim\"\nif [ -n \"$HOME\" ]; then\n  echo hi\nfi\n";
    for name in [".zshrc", ".bashrc", "theme.zsh", "install.sh"] {
        let mut preview = Preview::new(name, shell);
        let colors = preview_colors(&mut preview, 5);
        assert!(
            colors.len() > 2,
            "{name}: {} gives {colors:?}",
            preview.syntax
        );
        // Named colors only, which the terminal's own theme decides.
        assert!(
            colors
                .iter()
                .all(|color| !matches!(color, Color::Rgb(..) | Color::Indexed(_))),
            "{name}: {colors:?}"
        );
    }
    for (name, text, syntax) in [
        ("config.toml", "[section]\nkey = \"value\"\n", "TOML"),
        (".gitconfig", "[user]\n\tname = someone\n", "Git Config"),
        ("init.lua", "local x = 1 -- note\n", "Lua"),
        ("settings.json", "{\"key\": [1, true]}\n", "JSON"),
    ] {
        let mut preview = Preview::new(name, text);
        assert_eq!(preview.syntax, syntax, "{name}");
        assert!(preview_colors(&mut preview, 2).len() > 1, "{name}");
    }
    // The first line names the syntax when the file's name doesn't.
    assert_eq!(
        Preview::new("run", "#!/bin/sh\necho hi\n").syntax,
        Preview::new("a.sh", "").syntax
    );

    // Text of no known type is drawn plain, in the terminal's default color.
    let mut plain = Preview::new("notes.unheard-of", "export EDITOR=\"nvim\"\n");
    assert_eq!(plain.syntax, "Plain Text");
    assert_eq!(preview_colors(&mut plain, 1), HashSet::from([Color::Reset]));
}

#[test]
fn v_flips_a_template_preview_to_what_it_renders_with_secrets_masked() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.write_package_file(
        ".config/zsh/theme.zsh.tmpl",
        "export EDITOR={{ editor }}\nexport TOKEN={{ token }}\n",
    );
    fixture.select_package_file(0);
    let screen = fixture.screen();
    assert!(screen.contains("export TOKEN={{ token }}"), "{screen}");
    assert!(screen.contains(" source "), "{screen}");
    assert!(screen.contains("v Show rendered"), "{screen}");

    fixture.ch('v');
    let screen = fixture.screen();
    assert!(screen.contains("1 export EDITOR=nvim"), "{screen}");
    assert!(screen.contains("2 export TOKEN=********"), "{screen}");
    assert!(screen.contains(" rendered "), "{screen}");
    assert!(
        !screen.contains("s3cret"),
        "a secret's value is never drawn"
    );

    // The button and the action menu flip it too.
    fixture.click_text("v Show source");
    assert!(fixture.screen().contains("export TOKEN={{ token }}"));
    fixture.press(KeyCode::Enter);
    assert!(fixture.menu_labels().contains(&"Show rendered".to_string()));
    fixture.press(KeyCode::Esc);

    // A template that doesn't render says why in place of its text.
    fixture.ch('v');
    fixture.write_package_file(".config/zsh/theme.zsh.tmpl", "export NOPE={{ nope }}\n");
    let screen = fixture.screen();
    assert!(screen.contains("This template doesn't render"), "{screen}");
    assert!(screen.contains("unknown variable `nope`"), "{screen}");

    // A file that isn't a template has nothing to flip.
    fixture.select_package_file(1);
    let screen = fixture.screen();
    assert!(!screen.contains("Show source"), "{screen}");
    assert!(screen.contains("1 plain"), "{screen}");
    fixture.ch('v');
    assert!(fixture.app.preview_rendered, "v changes nothing here");
}

#[test]
fn the_preview_scrolls_with_the_detail_pane_and_starts_each_file_at_its_top() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let lines: String = (1..=100)
        .map(|number| format!("echo line-{number}\n"))
        .collect();
    fixture.write_package_file(".zshrc", lines);
    fixture.select_package_file(1);
    let screen = fixture.screen();
    assert!(screen.contains("  1 echo line-1 "), "{screen}");
    assert!(screen.contains("of 100  J/K scrolls"), "{screen}");
    let max = fixture.app.detail_max.get();
    assert!(max > 0 && max < 100);

    fixture.ch('J');
    fixture.ch('J');
    assert_eq!(fixture.app.detail_scroll, 2);
    let screen = fixture.screen();
    assert!(!screen.contains("echo line-2 "), "{screen}");
    assert!(screen.contains("  3 echo line-3 "), "{screen}");
    // The detail above it stays where it was.
    assert!(screen.contains("Package"), "{screen}");

    fixture.wheel_at("echo line-3 ", true);
    assert!(fixture.app.detail_scroll > 2);
    fixture
        .app
        .handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    let after_page = fixture.app.detail_scroll;
    assert!(after_page > 5);

    // Right hands the arrows to the pane, and they scroll the preview.
    fixture.press(KeyCode::Right);
    assert!(fixture.app.detail_focus);
    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.detail_scroll, after_page + 1);
    fixture.press(KeyCode::End);
    assert_eq!(fixture.app.detail_scroll, max);
    assert!(fixture.screen().contains("100 echo line-100"));
    fixture.press(KeyCode::Left);

    // Dragging the scrollbar scrolls it as well.
    let track = fixture
        .app
        .hits
        .rect_of(&Hit::Scrollbar(Scroll::Detail))
        .expect("an overflowing preview has a scrollbar");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), track.x, track.y);
    assert_eq!(fixture.app.detail_scroll, 0);

    fixture.ch('J');
    fixture.press(KeyCode::Up);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::File { index: 0, .. })
    ));
    assert_eq!(fixture.app.detail_scroll, 0, "a new file starts at its top");
}

#[test]
fn a_preview_shows_only_clean_text_and_says_what_it_cannot_show() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_package_file(1);

    // Escape sequences in a file are text, never sent to the terminal.
    fixture.write_package_file(".zshrc", "echo \x1b[31mred\x1b[0m\x07\n");
    let screen = fixture.screen();
    assert!(screen.contains("echo ?[31mred?[0m?"), "{screen}");
    assert!(!screen.contains('\x1b') && !screen.contains('\x07'));

    fixture.write_package_file(".zshrc", b"\x7fELF\x00\x01\x02binary");
    let screen = fixture.screen();
    assert!(screen.contains("This file isn't text"), "{screen}");
    assert!(!screen.contains("ELF"), "{screen}");

    fixture.write_package_file(".zshrc", "");
    assert!(fixture.screen().contains("This file is empty."));

    std::fs::remove_file(fixture.home.path().join("dotfiles/zsh/.zshrc")).unwrap();
    assert!(fixture.screen().contains("This file can't be read"));

    // A link out of the repo could show anything the user can read, so it
    // isn't followed; one that stays inside the repo is.
    let link = fixture.home.path().join("dotfiles/zsh/.zshrc");
    std::fs::write(fixture.home.path().join("private"), "outside the repo\n").unwrap();
    std::os::unix::fs::symlink("../../private", &link).unwrap();
    let screen = fixture.screen();
    assert!(
        screen.contains("a link to somewhere outside its repo"),
        "{screen}"
    );
    assert!(!screen.contains("outside the repo"), "{screen}");
    std::fs::remove_file(&link).unwrap();
    std::fs::write(
        fixture.home.path().join("dotfiles/shared"),
        "inside the repo\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("../shared", &link).unwrap();
    assert!(fixture.screen().contains("1 inside the repo"));

    // A long file is cut and says so; a long line is cut too.
    let mut long = Preview::new("long.txt", &"line\n".repeat(preview::MAX_LINES + 10));
    assert_eq!(long.len(), preview::MAX_LINES);
    assert!(
        long.note
            .as_deref()
            .is_some_and(|note| note.contains("the first 5000 of 5010"))
    );
    assert_eq!(long.lines(4998..6000).len(), 2);
    let mut wide = Preview::new("wide.txt", &"x".repeat(preview::MAX_COLUMNS * 2));
    let text: String = wide.lines(0..1)[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(text, format!("{}…", "x".repeat(preview::MAX_COLUMNS)));
}

#[test]
fn a_right_click_on_a_template_lists_its_preview_action() {
    let mut fixture = Fixture::new();
    fixture.settle();
    // Open the tool and its package, then go back up to the tool's line.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Right);
    fixture.select_tool("hello");
    // The last frame drew a tool's detail, and the click moves the cursor
    // and opens the menu before the next one.
    let (column, row) = position_of(&fixture.screen(), ".config/zsh/theme.zsh  template");
    fixture.mouse(MouseEventKind::Down(MouseButton::Right), column, row);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { index: 0, .. })
    ));
    assert!(fixture.menu_labels().contains(&"Show rendered".to_string()));
}

#[test]
fn the_preview_follows_the_file_on_disk() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_package_file(1);
    assert!(fixture.screen().contains("1 plain"));
    // What an editor leaves behind is what the next frame shows.
    fixture.write_package_file(".zshrc", "alias ll='ls -l'\nexport PAGER=less\n");
    let screen = fixture.screen();
    assert!(screen.contains("2 export PAGER=less"), "{screen}");
    assert!(!screen.contains("1 plain"), "{screen}");
}

#[test]
fn a_pane_too_short_for_a_preview_shows_the_detail_alone() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_package_file(1);
    let full = buffer_text(&draw(&fixture.app, WIDTH, HEIGHT));
    assert!(full.contains("Preview"), "{full}");
    fixture.select_package_file(0);
    assert!(fixture.screen().contains("v Show rendered"));
    // A pane with a few rows to spare keeps the preview, and the detail
    // keeps its fields and buttons.
    let medium = buffer_text(&draw(&fixture.app, WIDTH, 24));
    for shown in [
        "Package",
        "Target",
        "v Show rendered",
        "Preview",
        "2 plain line",
    ] {
        assert!(medium.contains(shown), "{shown}: {medium}");
    }
    assert!(!medium.contains("arrows scrolls"), "{medium}");
    let short = buffer_text(&draw(&fixture.app, WIDTH, 18));
    assert!(!short.contains("Preview"), "{short}");
    // With no preview there is nothing to flip, by button or by key.
    assert!(!short.contains("Show rendered"), "{short}");
    fixture.ch('v');
    assert!(!fixture.app.preview_rendered);
    assert!(
        short.contains("Package") && short.contains("e Edit"),
        "{short}"
    );
}

// ----- packages under their tool ----------------------------------------------

/// The keys of the Dotfiles lines the current tab shows.
fn dot_keys(app: &App) -> Vec<String> {
    app.dot_rows().iter().map(DotRow::key).collect()
}

#[test]
fn a_package_no_tool_names_is_listed_under_other_dotfiles() {
    let other = "Other dotfiles".to_string();
    let mut fixture = Fixture::new();
    // Until a version lookup lists the tools, the tree holds nothing.
    assert!(fixture.app.tools.plan.is_none());
    assert!(fixture.app.tool_items().is_empty());
    fixture.settle();
    // Every package here is named by a tool, so the group is absent.
    assert!(!fixture.header_labels().contains(&other));
    // The Dotfiles tab lists every package, with the rest of its lines.
    fixture.ch('4');
    assert!(dot_keys(&fixture.app).contains(&"package:zsh".to_string()));
    let rows = fixture.app.dot_rows();
    assert!(rows.contains(&DotRow::Palette) && rows.contains(&DotRow::Font));
    assert!(rows.iter().any(|row| matches!(row, DotRow::Change(_))));

    // A package made there, with a file in it, is no tool's.
    fixture.app.editor = Some("true".into());
    fixture.ch('P');
    fixture.type_text("git");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { name, .. }) if name == "git"
    ));
    fixture.ch('n');
    fixture.press(KeyCode::Tab);
    fixture.type_text(".gitconfig");
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::Edit(_)));
    assert_eq!(fixture.app.tab, Tab::Dotfiles);

    // The tools tree ends with the group, whatever the tools are grouped by.
    fixture.ch('2');
    for grouping in Grouping::ALL {
        assert_eq!(fixture.app.tools.grouping, grouping);
        // The list by name has no groups, this one included.
        let last = (grouping != Grouping::Name).then_some(&other);
        assert_eq!(fixture.header_labels().last(), last);
        fixture.ch('g');
    }
    let items = fixture.app.tool_items();
    let header = items.len() - 2;
    assert!(
        matches!(
            &items[header..],
            [
                ToolItem::Header { count: 1, open: true, .. },
                ToolItem::Package { name, files: 1, open: false, .. },
            ] if name == "git"
        ),
        "{items:?}"
    );
    let screen = fixture.screen();
    assert!(screen.contains("▾ Other dotfiles 1"), "{screen}");
    assert!(screen.contains("└─ ▸ git  1 file(s)"), "{screen}");

    // The package opens to its file, which is edited from there.
    fixture.app.tools.list.cursor = header + 1;
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { tool: None, package, index: 0 }) if package == "git"
    ));
    assert!(fixture.app.current_tool().is_none());
    let screen = fixture.screen();
    assert!(screen.contains("└─ .gitconfig"), "{screen}");
    assert!(screen.contains("╭ ~/.gitconfig"), "{screen}");
    // The hint bar offers the line's own key and none of a tool's.
    assert!(
        screen.contains("enter actions  e edit  g group"),
        "{screen}"
    );
    assert!(matches!(fixture.ch('e'), Effect::Edit(_)));
    // No tool key reaches a tool from a line of the group.
    assert!(fixture.app.tool_targets().is_empty());
    fixture.ch(' ');
    assert!(fixture.app.tools.marked.is_empty());

    // The filter finds the package by a file's path or by its own name,
    // and holds it open to the match.
    for needle in ["gitconf", "git"] {
        fixture.ch('/');
        fixture.type_text(needle);
        fixture.press(KeyCode::Enter);
        let items = fixture.app.tool_items();
        assert!(
            matches!(
                items.as_slice(),
                [
                    ToolItem::Header { .. },
                    ToolItem::Package { name, open: true, pinned: true, .. },
                    ToolItem::File { tool: None, index: 0, .. },
                ] if name == "git"
            ),
            "{needle}: {items:?}"
        );
        fixture.press(KeyCode::Esc);
    }
}

#[test]
fn a_form_shows_what_it_made_on_the_tab_it_was_opened_from() {
    let on_files = |app: &App| {
        app.tab == Tab::Tools
            && matches!(
                app.current_item(),
                Some(ToolItem::Group { tool, part: ToolPart::Files, open: true, .. })
                    if tool == "hello"
            )
    };

    // The file forms, found by search from a file under a tool, offer
    // that file's package first.
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.app.editor = Some("true".into());
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { .. })
    ));
    for (action, field) in [("dotfiles: new file", 0), ("dotfiles: adopt", 1)] {
        fixture.ch(':');
        fixture.type_text(action);
        fixture.press(KeyCode::Enter);
        match &fixture.app.modal {
            Some(Modal::Form(form)) => assert_eq!(form.value(field), "zsh", "{action}"),
            other => panic!("{action} opens a form, not {other:?}"),
        }
        fixture.press(KeyCode::Esc);
    }

    // A file made from the Tools tab is shown under its tool, the tool
    // and its files opened even when both were closed.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Left);
    fixture.ch(':');
    fixture.type_text("dotfiles: new file");
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Tab);
    fixture.type_text(".config/zsh/aliases.zsh");
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::Edit(_)));
    assert!(on_files(&fixture.app));
    let screen = fixture.screen();
    assert!(screen.contains("~/.config/zsh/aliases.zsh"), "{screen}");
    assert!(screen.contains("▾ Config files 3"), "{screen}");

    // One made from the Dotfiles tab is shown there.
    fixture.select_dot_key("package:zsh");
    fixture.ch('n');
    fixture.press(KeyCode::Tab);
    fixture.type_text(".zprofile");
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::Edit(_)));
    assert_eq!(fixture.app.tab, Tab::Dotfiles);
    assert!(matches!(
        fixture.app.current_dot(),
        Some(DotRow::Package { name, open: true, .. }) if name == "zsh"
    ));
    assert!(fixture.screen().contains(".zprofile"));
    // The Tools tab is as it was left.
    fixture.ch('2');
    assert!(on_files(&fixture.app));

    // A package made from the Tools tab is shown among the other dotfiles.
    fixture.ch(':');
    fixture.type_text("dotfiles: new package");
    fixture.press(KeyCode::Enter);
    fixture.type_text("git");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none(), "{:?}", fixture.app.modal);
    assert_eq!(fixture.app.tab, Tab::Tools);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Package { name, .. }) if name == "git"
    ));

    // From a line of a tool that is no file, the forms offer the tool's
    // package: not the first one declared, and not the one the Dotfiles
    // tab's cursor is on.
    fixture.select_tool("hello");
    for action in ["dotfiles: new file", "dotfiles: adopt"] {
        fixture.ch(':');
        fixture.type_text(action);
        fixture.press(KeyCode::Enter);
        let field = usize::from(action.ends_with("adopt"));
        match &fixture.app.modal {
            Some(Modal::Form(form)) => assert_eq!(form.value(field), "zsh", "{action}"),
            other => panic!("{action} opens a form, not {other:?}"),
        }
        fixture.press(KeyCode::Esc);
    }
}

#[test]
fn a_filter_finds_a_file_under_its_tool() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('/');
    fixture.type_text("zshrc");
    fixture.press(KeyCode::Enter);
    // The tool is listed for the file, held open to it alone: not the
    // package's other file, and not the tool's binary.
    let under = fixture.lines_under_tools();
    assert!(
        matches!(
            under.as_slice(),
            [
                ToolItem::Group {
                    part: ToolPart::Files,
                    open: true,
                    pinned: true,
                    ..
                },
                ToolItem::File { index: 1, .. },
            ]
        ),
        "{under:?}"
    );
    let screen = fixture.screen();
    assert!(screen.contains(".zshrc"), "{screen}");
    assert!(!screen.contains("theme.zsh"), "{screen}");

    // What the filter holds open can't be closed while it stands.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.lines_under_tools().len(), 2);
    let open = &fixture.app.tools.open;
    assert!(!open.contains_key(&ToolItem::tool_key("hello")), "{open:?}");
    assert!(
        !open.contains_key(&ToolItem::group_key("hello", ToolPart::Files)),
        "{open:?}"
    );

    // Nor does Enter or its menu offer to: the cursor stays on the group.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { pinned: true, .. })
    ));
    fixture.press(KeyCode::Enter);
    let labels = fixture.menu_labels();
    assert!(
        !labels.is_empty() && !labels.iter().any(|label| label.contains("Close")),
        "{labels:?}"
    );
    fixture.press(KeyCode::Esc);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { pinned: true, .. })
    ));

    // A filter that names the tool leaves it closed, as it was.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Esc);
    fixture.ch('/');
    fixture.type_text("hell");
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.tool_lines(), ["hello"]);
    assert!(fixture.lines_under_tools().is_empty());
}

#[test]
fn a_required_tool_is_listed_and_leads_to_its_line() {
    // `hello` brings two packages, and `extra` requires `hello`.
    let config = REPO
        .replace("zsh = {}", "zsh = {}\ngit = {}")
        .replace("packages = [\"zsh\"]", "packages = [\"zsh\", \"git\"]")
        .replace("[tools.extra]", "[tools.extra]\nrequires = [\"hello\"]");
    let mut fixture = Fixture::with_config(&config, &[("git/.gitconfig", "[user]\n")]);
    fixture.settle();

    // A tool that brings several packages says which each file is from.
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    let screen = fixture.screen();
    assert!(screen.contains("▾ Config files 3"), "{screen}");
    assert!(screen.contains("~/.zshrc  zsh"), "{screen}");
    assert!(
        screen.contains("~/.config/zsh/theme.zsh  zsh  template"),
        "{screen}"
    );
    assert!(screen.contains("~/.gitconfig  git"), "{screen}");
    assert!(!screen.contains("Other dotfiles"), "{screen}");
    fixture.press(KeyCode::Left);

    // `extra` opens to the tool it requires, with that tool's status.
    fixture.select_tool("extra");
    fixture.press(KeyCode::Right);
    let under = fixture.lines_under_tools();
    assert!(
        matches!(
            under.as_slice(),
            [
                ToolItem::Group { part: ToolPart::Requires, count: 1, open: true, .. },
                ToolItem::Requires { tool, name },
            ] if tool == "extra" && name == "hello"
        ),
        "{under:?}"
    );
    let screen = fixture.screen();
    assert!(screen.contains("└─ ▾ Requires 1"), "{screen}");
    assert!(screen.contains("└─ + hello"), "{screen}");

    // The line describes the tool it is under, and is never marked.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Requires { .. })
    ));
    assert_eq!(fixture.app.current_tool().unwrap().name, "extra");
    let screen = fixture.screen();
    assert!(screen.contains("╭ extra"), "{screen}");
    assert!(screen.contains("→ Go to hello"), "{screen}");
    assert!(screen.contains("→ go to tool  u update"), "{screen}");
    let requires = fixture.app.tools.list.cursor;

    // Right, Enter, and a double click each go to the required tool's
    // line, opening the group that holds it.
    let on_hello = |app: &App| {
        matches!(app.current_item(), Some(ToolItem::Tool(_)))
            && app.current_tool().unwrap().name == "hello"
            && !app.detail_focus
            && app.modal.is_none()
    };
    fixture.press(KeyCode::Right);
    assert!(on_hello(&fixture.app));
    fixture.app.tools.list.cursor = requires;
    fixture.press(KeyCode::Enter);
    assert!(on_hello(&fixture.app));
    fixture.app.tools.list.cursor = requires;
    let (column, row) = position_of(&fixture.screen(), "└─ + hello");
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 4, row);
    fixture.mouse(MouseEventKind::Down(MouseButton::Left), column + 4, row);
    assert!(on_hello(&fixture.app));

    fixture
        .app
        .tools
        .open
        .insert("status:attention".into(), false);
    assert!(!fixture.tool_lines().contains(&"hello".to_string()));
    let requires = fixture
        .app
        .tool_items()
        .iter()
        .position(|item| matches!(item, ToolItem::Requires { .. }))
        .unwrap();
    fixture.app.tools.list.cursor = requires;
    fixture.press(KeyCode::Right);
    assert!(on_hello(&fixture.app));

    // A filter that hides the required tool is dropped to show it.
    fixture.ch('/');
    fixture.type_text("extra");
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.tool_lines(), ["extra"]);
    let requires = fixture
        .app
        .tool_items()
        .iter()
        .position(|item| matches!(item, ToolItem::Requires { .. }))
        .expect("the tool is still open");
    fixture.app.tools.list.cursor = requires;
    fixture.press(KeyCode::Right);
    assert!(fixture.app.filter.is_empty());
    assert!(on_hello(&fixture.app));
}

// ----- release notes ----------------------------------------------------------

fn release_note(tag: &str, day: Option<&str>, body: &str) -> ReleaseNote {
    ReleaseNote {
        candidate: Candidate {
            tag: tag.into(),
            prerelease: false,
            published_at: day.map(|day| format!("{day}T08:30:00Z")),
        },
        body: body.into(),
    }
}

/// The text of every line of a preview.
fn preview_text(preview: &mut Preview) -> Vec<String> {
    let len = preview.len();
    preview
        .lines(0..len)
        .iter()
        .map(|line| line.spans.iter().map(|span| &*span.content).collect())
        .collect()
}

/// Delivers a version lookup that found `hello` installed at v1.0.0 with
/// v1.2.0 available, and `notes` as what it learned of the releases
/// between. `held` makes it an update held back, not one to apply.
fn offer_update(fixture: &mut Fixture, held: bool, notes: Option<Notes>) {
    fixture.settle();
    let mut plan = fixture.app.tools.plan.clone().expect("a plan");
    let row = plan
        .rows
        .iter_mut()
        .find(|row| row.name == "hello")
        .unwrap();
    row.installed = Some("v1.0.0".into());
    row.available = Some("v1.2.0".into());
    row.action = if held { Action::Keep } else { Action::Upgrade };
    row.held = held;
    fixture.app.want(JobRequest::LoadPlan);
    assert!(matches!(
        fixture.app.pump(),
        Effect::Start(JobRequest::LoadPlan)
    ));
    let notes = notes
        .map(|notes| ("hello".to_string(), notes))
        .into_iter()
        .collect();
    fixture
        .app
        .on_event(JobEvent::Done(Ok(JobOutput::Plan { plan, notes })));
    fixture.settle();
    fixture.select_tool("hello");
}

#[test]
fn a_tool_with_an_update_waiting_shows_its_release_notes() {
    let long = "- A change described at such length that it can't fit the pane in one line, so it has to be wrapped onto the lines after it, down to its last-word.";
    let notes = vec![
        release_note(
            "v1.2.0",
            Some("2026-04-01"),
            &format!("## Added\r\n\r\n{long}\r\n- `--fast` flag"),
        ),
        release_note("v1.1.0", None, "  \n"),
    ];
    let mut fixture = Fixture::new();
    offer_update(&mut fixture, false, Some(Ok(notes.clone())));
    let screen = fixture.screen();
    // The tool's detail and buttons stay on top, the notes go under.
    let (_, detail) = position_of(&screen, "Installed");
    let (_, title) = position_of(&screen, "Release notes v1.0.0 to v1.2.0");
    let (_, heading) = position_of(&screen, "# v1.2.0  2026-04-01");
    let (_, older) = position_of(&screen, "# v1.1.0");
    assert!(
        detail < title && title < heading && heading < older,
        "{screen}"
    );
    for shown in [
        "## Added",
        "- `--fast` flag",
        "No notes were published with this release.",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    // Wrapped, not cut off at the pane's edge, and under the item's text.
    assert!(!screen.contains(long) && screen.contains("last-word."));
    let (column, row) = position_of(&screen, "- A change described");
    let below: String = screen
        .lines()
        .nth(row as usize + 1)
        .unwrap()
        .chars()
        .skip(column as usize)
        .take(3)
        .collect();
    assert!(below.starts_with("  ") && !below.ends_with(' '), "{screen}");
    // Not numbered like a file's lines, and colored as Markdown.
    assert!(!screen.contains("1 # v1.2.0"), "{screen}");
    assert!(color_of(&fixture.app, "# v1.2.0").is_some());

    // An update held back after a rollback has notes too.
    let mut held = Fixture::new();
    offer_update(&mut held, true, Some(Ok(notes)));
    assert!(held.screen().contains("# v1.2.0  2026-04-01"));

    // Only a tool line with an update has them: not a tool without one,
    // a line under the tool, the same tool in a preset, or the To do tab.
    fixture.select_tool("extra");
    assert!(!fixture.screen().contains("Release notes"));
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Group { .. })
    ));
    assert!(!fixture.screen().contains("Release notes"));
    fixture.area(Panel::Presets);
    assert!(!fixture.screen().contains("Release notes"));
    fixture.select_tool("hello");
    fixture.ch('1');
    assert!(!fixture.screen().contains("Release notes"));
    // A pane too short for both shows the detail alone.
    fixture.ch('2');
    fixture.select_tool("hello");
    assert!(buffer_text(&draw(&fixture.app, WIDTH, 24)).contains("Release notes"));
    let short = buffer_text(&draw(&fixture.app, WIDTH, 18));
    assert!(!short.contains("Release notes"), "{short}");
    assert!(short.contains("Installed"), "{short}");
}

#[test]
fn release_notes_scroll_with_the_detail_pane() {
    let body: String = (1..=80).map(|line| format!("change {line}\n\n")).collect();
    let mut fixture = Fixture::new();
    offer_update(
        &mut fixture,
        false,
        Some(Ok(vec![release_note("v1.2.0", None, &body)])),
    );
    // A key that moves nothing, for the app to take in the new line.
    fixture.ch('K');
    let screen = fixture.screen();
    assert!(screen.contains("change 1") && !screen.contains("change 80"));
    assert!(screen.contains("J/K scrolls"), "{screen}");

    fixture.ch('J');
    assert_eq!(fixture.app.detail_scroll, 1);
    assert!(!fixture.screen().contains("# v1.2.0"));
    fixture.wheel_at("change 2", true);
    assert!(fixture.app.detail_scroll > 1);
    let page = fixture.app.detail_scroll;
    fixture
        .app
        .handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert!(fixture.app.detail_scroll > page + 1);
    for _ in 0..400 {
        fixture.ch('J');
    }
    // The end is as far as it goes, and the tool's detail hasn't moved.
    let screen = fixture.screen();
    assert_eq!(fixture.app.detail_scroll, fixture.app.detail_max.get());
    assert!(screen.contains("change 80") && screen.contains("Installed"));

    // Another line and back starts at the top again.
    fixture.press(KeyCode::Down);
    assert!(!fixture.screen().contains("Release notes"));
    fixture.press(KeyCode::Up);
    assert_eq!(fixture.app.detail_scroll, 0);
    assert!(fixture.screen().contains("# v1.2.0"));
}

#[test]
fn a_tool_with_no_release_notes_says_why() {
    let reason = "Release notes are read from GitHub releases, and hello has no `repo` set.";
    let mut fixture = Fixture::new();
    offer_update(&mut fixture, false, Some(Err(reason.into())));
    let screen = fixture.screen();
    let (_, title) = position_of(&screen, "Release notes v1.0.0 to v1.2.0");
    let (_, said) = position_of(&screen, "Release notes are read from GitHub");
    assert!(title < said, "{screen}");

    // A lookup that brought no word of the tool at all.
    let mut fixture = Fixture::new();
    offer_update(&mut fixture, false, None);
    let screen = fixture.screen();
    assert!(
        screen.contains("No release notes were looked up for this tool."),
        "{screen}"
    );

    // What a real lookup says of the fixture's tool: it has no `repo`.
    let mut fixture = Fixture::new();
    fixture.settle();
    let mut plan = fixture.app.tools.plan.clone().unwrap();
    let row = &mut plan.rows[1];
    assert_eq!(row.name, "hello");
    row.installed = Some("0.9".into());
    row.available = Some("1.0".into());
    row.action = Action::Upgrade;
    let notes = fixture.app.session.release_notes(&plan);
    assert_eq!(notes.len(), 1);
    assert!(notes["hello"].as_ref().unwrap_err().contains("no `repo`"));
}

#[test]
fn release_notes_cannot_write_to_the_terminal() {
    let body = "safe \u{1b}[2J\u{1b}[31mred\u{1b}]0;title\u{7} text\rover\u{8}\u{9b}31m";
    let notes = vec![release_note(
        "v1.2.0\u{1b}[5m",
        Some("2026\u{1b}[1m-"),
        body,
    )];
    let mut preview = Preview::release_notes(&notes, 60);
    let lines = preview_text(&mut preview);
    assert!(lines.iter().any(|line| line.contains("safe")), "{lines:?}");
    assert!(
        lines
            .iter()
            .flat_map(|line| line.chars())
            .all(|character| !character.is_control()),
        "{lines:?}"
    );

    let mut fixture = Fixture::new();
    offer_update(
        &mut fixture,
        false,
        Some(Err("no notes\u{1b}[2J for you".into())),
    );
    let screen = fixture.screen();
    assert!(screen.contains("no notes?[2J for you"), "{screen}");
    let mut fixture = Fixture::new();
    offer_update(&mut fixture, false, Some(Ok(notes)));
    let screen = fixture.screen();
    assert!(screen.contains("safe ?[2J?[31mred"), "{screen}");
    assert!(
        !screen
            .chars()
            .any(|character| character.is_control() && character != '\n')
    );
}

#[test]
fn release_notes_are_wrapped_to_the_pane() {
    let url = format!("https://example.com/{}", "path/".repeat(20));
    let body = format!(
        "A paragraph of plain words that is longer than thirty columns.\n\n\
         1. A numbered item that runs past the edge of a narrow pane\n\
         \x20\x20- A nested item that also runs past the edge of the pane\n\
         > A quoted line that is a good deal longer than the pane is\n\
         {url}\n\
         Wide: 🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀 done\n\
         ```sh\n\
         a-command   --with spacing   that matters   and   runs   long\n\
         ```\n\
         short"
    );
    let notes = vec![release_note("v2.0.0", Some("2026-06-01"), &body)];
    let mut preview = Preview::release_notes(&notes, 30);
    let lines = preview_text(&mut preview);
    for line in &lines {
        let columns = ratatui::text::Span::raw(line.as_str()).width();
        assert!(columns <= 30, "{columns} columns: {line:?}");
    }
    let at = |needle: &str| {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} in {lines:?}"))
    };
    assert_eq!(lines[0], "# v2.0.0  2026-06-01");
    assert_eq!(lines[at("A paragraph")], "A paragraph of plain words");
    assert_eq!(lines[at("A paragraph") + 1], "that is longer than thirty");
    assert_eq!(lines[at("A paragraph") + 2], "columns.");
    // Lines after an item's first sit under its text.
    assert!(lines[at("1. A numbered") + 1].starts_with("   "));
    assert!(!lines[at("1. A numbered") + 1].starts_with("    "));
    assert!(lines[at("  - A nested") + 1].starts_with("    "));
    assert!(lines[at("> A quoted") + 1].starts_with("  "));
    // Nothing is dropped: a word longer than the pane goes on below, and
    // a code line keeps its spacing.
    let joined = lines.concat();
    assert!(joined.contains(&url), "{lines:?}");
    assert_eq!(joined.matches('🚀').count(), 18);
    assert!(
        lines.contains(&"a-command   --with spacing   t".to_string()),
        "{lines:?}"
    );
    assert_eq!(lines.last().map(String::as_str), Some("short"));

    // The width it is wrapped for is the pane's: a wider one, fewer lines.
    assert!(Preview::release_notes(&notes, 100).len() < lines.len());
    // More releases than a preview shows are cut where a file would be.
    let many: Vec<ReleaseNote> = (0..3000)
        .map(|index| release_note(&format!("v1.0.{index}"), None, "a fix"))
        .collect();
    let preview = Preview::release_notes(&many, 60);
    assert_eq!(preview.len(), preview::MAX_LINES);
    assert!(
        preview
            .note
            .as_deref()
            .is_some_and(|note| note.contains("the first"))
    );
    assert_eq!(Preview::release_notes(&[], 60).len(), 0);
}

#[test]
fn a_detail_too_long_for_its_half_scrolls_before_the_notes() {
    let body: String = (1..=40).map(|line| format!("change {line}\n\n")).collect();
    let mut fixture = Fixture::new();
    offer_update(
        &mut fixture,
        false,
        Some(Ok(vec![release_note("v1.2.0", None, &body)])),
    );
    // A tool with a good deal to say about itself, in a short terminal.
    let plan = fixture.app.tools.plan.as_mut().unwrap();
    let row = plan
        .rows
        .iter_mut()
        .find(|row| row.name == "hello")
        .unwrap();
    row.notes = (1..=12).map(|note| format!("remark {note}")).collect();
    fixture.ch('K');
    let short = |fixture: &Fixture| buffer_text(&draw(&fixture.app, WIDTH, 26));
    let screen = short(&fixture);
    assert!(screen.contains("Release notes"), "{screen}");
    assert!(
        screen.contains("Installed") && !screen.contains("remark 12"),
        "{screen}"
    );
    assert!(screen.contains("# v1.2.0"), "{screen}");
    // The detail says there is more of it.
    assert!(screen.contains("arrows scrolls"), "{screen}");

    // Scrolling goes through the rest of the detail first, the notes
    // staying at their top, and then through the notes.
    let mut scrolls = 0;
    while !short(&fixture).contains("remark 12") {
        fixture.ch('J');
        scrolls += 1;
        assert!(scrolls < 30, "{}", short(&fixture));
    }
    let screen = short(&fixture);
    assert!(screen.contains("# v1.2.0") && screen.contains("change 1"));
    let detail_end = fixture.app.detail_scroll;
    assert!(fixture.app.detail_max.get() > detail_end);
    for _ in 0..4 {
        fixture.ch('J');
    }
    let screen = short(&fixture);
    assert!(screen.contains("remark 12") && !screen.contains("# v1.2.0"));
    assert_eq!(fixture.app.detail_scroll, detail_end + 4);

    // In a tall terminal the detail fits and only the notes scroll.
    fixture.ch('K');
    fixture.screen();
    for _ in 0..40 {
        fixture.ch('K');
    }
    let screen = fixture.screen();
    assert!(screen.contains("remark 12") && screen.contains("# v1.2.0"));
    assert!(!screen.contains("arrows scrolls"), "{screen}");
}

// ----- settings -----------------------------------------------------------

/// The sections of the Settings tab: which, how many lines, and whether
/// each is open.
fn sections(fixture: &Fixture) -> Vec<(Section, usize, bool)> {
    fixture
        .app
        .settings_rows()
        .iter()
        .filter_map(|row| match row {
            SettingsRow::Section {
                section,
                count,
                open,
                ..
            } => Some((*section, *count, *open)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_settings_tab_holds_repos_options_and_variables_in_sections() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('5');
    assert_eq!(
        sections(&fixture),
        [
            (Section::Repos, 2, true),
            (Section::Options, 9, true),
            (Section::Variables, 2, true)
        ]
    );
    let screen = fixture.screen();
    for text in [
        "╭ Settings",
        "▾ Repos  2",
        "└─ ◷ schedule",
        "▾ Options  9",
        "├─ start tab          Tools  default",
        "├─ old versions kept  1  default",
        "├─ palette            mocha  dfutil.toml",
        "├─ pull               rebase  every host",
        "▾ Variables  2",
        "├─ $ editor = nvim  default",
        "└─ $ token = ********",
    ] {
        assert!(screen.contains(text), "{text:?} missing:\n{screen}");
    }
    assert!(!screen.contains("s3cretvalue"), "{screen}");

    // Space and the arrows close and open a section, and Left on a line
    // under one goes to the section.
    assert!(matches!(
        fixture.app.current_settings_row(),
        Some(SettingsRow::Section {
            section: Section::Repos,
            ..
        })
    ));
    fixture.ch(' ');
    assert_eq!(sections(&fixture)[0], (Section::Repos, 2, false));
    assert!(fixture.screen().contains("▸ Repos  2"));
    assert_eq!(fixture.app.settings_rows().len(), 14);
    fixture.press(KeyCode::Right);
    assert_eq!(sections(&fixture)[0], (Section::Repos, 2, true));
    fixture.press(KeyCode::Enter);
    assert_eq!(sections(&fixture)[0], (Section::Repos, 2, false));
    fixture.press(KeyCode::Enter);

    fixture.select_var("token");
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_settings_row(),
        Some(SettingsRow::Section {
            section: Section::Variables,
            ..
        })
    ));
    fixture.press(KeyCode::Left);
    assert_eq!(sections(&fixture)[2], (Section::Variables, 2, false));
    // A click on a section's line opens it again.
    fixture.click_text("▸ Variables");
    assert_eq!(sections(&fixture)[2], (Section::Variables, 2, true));

    // A filter holds the sections it finds something in open, and a line
    // it found stays under the cursor when it is cleared.
    fixture.ch(' ');
    fixture.ch('/');
    fixture.type_text("tok");
    assert_eq!(sections(&fixture), [(Section::Variables, 1, true)]);
    assert_eq!(fixture.app.current_var().as_deref(), Some("token"));
    fixture.press(KeyCode::Esc);
    assert_eq!(fixture.app.current_var().as_deref(), Some("token"));
    assert_eq!(sections(&fixture)[2], (Section::Variables, 2, true));

    // Each section says what it is for.
    fixture.select_setting(SettingsRow::Option(Setting::KeepVersions));
    let screen = fixture.screen();
    assert!(
        screen.contains("stay installed to roll back to"),
        "{screen}"
    );
    assert!(screen.contains("keep_versions in host.toml"), "{screen}");
}

#[test]
fn options_are_changed_from_a_list_and_saved_for_this_host() {
    let mut fixture = Fixture::new();
    fixture.settle();

    // The tab dfutil opens on.
    fixture.select_setting(SettingsRow::Option(Setting::StartTab));
    fixture.press(KeyCode::Enter);
    assert_eq!(
        fixture.menu_labels(),
        ["To do", "Tools", "Presets", "Dotfiles", "Settings"]
    );
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.host_text().contains("start_tab = \"dotfiles\""));
    assert!(
        fixture
            .screen()
            .contains("start tab          Dotfiles  host.toml")
    );
    assert!(fixture.status().contains("start tab: Dotfiles"));
    // The one already set is left alone.
    fixture.ch('e');
    fixture.press(KeyCode::Enter);
    assert!(fixture.status().contains("already Dotfiles"));

    // How the Tools tab groups its tools, at once and from the next start.
    assert_eq!(fixture.app.tools.grouping, Grouping::Status);
    fixture.select_setting(SettingsRow::Option(Setting::ToolsGroup));
    fixture.ch('e');
    assert_eq!(
        fixture.menu_labels(),
        ["status", "preset", "category", "name"]
    );
    for _ in 0..3 {
        fixture.press(KeyCode::Down);
    }
    fixture.press(KeyCode::Enter);
    assert!(fixture.host_text().contains("tools_group = \"name\""));
    assert_eq!(fixture.app.tools.grouping, Grouping::Name);

    let host = fixture.home.path().join(".config/dfutil/host.toml");
    let session = Session::load(&host, Some(fixture.home.path()), true).unwrap();
    let again = App::new(session);
    assert_eq!(again.tab, Tab::Dotfiles);
    assert_eq!(again.focus, Panel::Dotfiles);
    assert_eq!(again.tools.grouping, Grouping::Name);

    // The build mode, and back to what the repo says.
    fixture.select_setting(SettingsRow::Option(Setting::Build));
    fixture.press(KeyCode::Enter);
    assert_eq!(
        fixture.menu_labels(),
        ["prebuilt", "source", "not set here"]
    );
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(fixture.host_text().contains("build = \"source\""));
    assert!(
        fixture
            .screen()
            .contains("build              source  host.toml")
    );
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(!fixture.host_text().contains("build ="));
    assert!(
        fixture
            .screen()
            .contains("build              prebuilt  default")
    );

    // Leaving what the repo says alone writes nothing.
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(fixture.status().contains("build is not set in host.toml"));

    // Pinning the scope in force writes it without a question.
    fixture.select_setting(SettingsRow::Option(Setting::Scope));
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.menu_labels(), ["user", "system", "not set here"]);
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.host_text().contains("scope = \"user\""));
    // A change of scope asks first, and Enter is on No.
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    let screen = fixture.screen();
    assert!(
        screen.contains("Change where tools are installed?"),
        "{screen}"
    );
    assert!(screen.contains("scope      user -> system"), "{screen}");
    assert!(
        screen.contains("y Confirm") && screen.contains("n Cancel"),
        "{screen}"
    );
    assert!(screen.contains("stops tracking them"), "{screen}");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.host_text().contains("scope = \"user\""));
    // Yes saves it: here, back to what the repo says, which is the same
    // scope.
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(fixture.screen().contains("scope      user -> not set here"));
    fixture.ch('y');
    assert!(fixture.app.modal.is_none());
    assert!(!fixture.host_text().contains("scope"));

    // The palette and the font go the way they do on the Dotfiles tab.
    fixture.select_setting(SettingsRow::Option(Setting::Palette));
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.menu_labels(), ["latte", "mocha"]);
    fixture.press(KeyCode::Up);
    assert!(matches!(
        fixture.press(KeyCode::Enter),
        Effect::Start(JobRequest::SetPalette(name)) if name == "latte"
    ));
    fixture.app.on_event(JobEvent::Done(Err("stop".into())));
    fixture.select_setting(SettingsRow::Option(Setting::Font));
    fixture.press(KeyCode::Enter);
    assert!(matches!(fixture.app.modal, Some(Modal::Fonts(_))));
}

#[test]
fn numbers_and_the_repos_own_settings_are_saved_where_they_live() {
    let mut fixture = Fixture::new();
    fixture.settle();

    // How many old versions of a tool stay installed.
    fixture.select_setting(SettingsRow::Option(Setting::KeepVersions));
    fixture.press(KeyCode::Enter);
    assert!(fixture.screen().contains("a whole number; 0 keeps none"));
    fixture.press(KeyCode::Backspace);
    fixture.type_text("lots");
    fixture.press(KeyCode::Enter);
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    assert!(fixture.screen().contains("type a whole number, 0 or more"));
    for _ in 0..4 {
        fixture.press(KeyCode::Backspace);
    }
    fixture.type_text("3");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.host_text().contains("keep_versions = 3"));
    assert_eq!(fixture.app.session.workspace.keep_versions(), 3);
    assert!(fixture.screen().contains("old versions kept  3  host.toml"));
    assert!(!fixture.config_text().contains("keep_versions"));

    // Pull and the cache time belong to the repo, for every host.
    fixture.select_setting(SettingsRow::Option(Setting::Pull));
    let screen = fixture.screen();
    assert!(
        screen.contains("[settings] pull in dfutil.toml, for every host"),
        "{screen}"
    );
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.menu_labels(), ["rebase", "ff-only"]);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(fixture.config_text().contains("pull = \"ff-only\""));
    assert!(!fixture.host_text().contains("pull"));
    assert!(
        fixture
            .screen()
            .contains("pull               ff-only  every host")
    );

    fixture.select_setting(SettingsRow::Option(Setting::CacheTime));
    fixture.ch('e');
    for _ in 0..4 {
        fixture.press(KeyCode::Backspace);
    }
    fixture.type_text("120");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.config_text().contains("cache_ttl = 120"));
    // A time past what four bytes hold is a number all the same.
    fixture.ch('e');
    for _ in 0..3 {
        fixture.press(KeyCode::Backspace);
    }
    fixture.type_text("5000000000");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    assert!(fixture.config_text().contains("cache_ttl = 5000000000"));
    fixture.ch('e');
    for _ in 0..10 {
        fixture.press(KeyCode::Backspace);
    }
    fixture.type_text("120");
    fixture.press(KeyCode::Enter);
    let config = fixture.config_text();
    assert!(config.contains("cache_ttl = 120"), "{config}");
    // The rest of the file is as it was.
    assert!(config.contains("palette = \"mocha\"") && config.contains("[tools.hello]"));
    assert_eq!(
        fixture.app.session.workspace.config.settings.cache_ttl,
        Some(120)
    );
    assert!(fixture.screen().contains("cache time         120 s"));
}

#[test]
fn a_variable_is_declared_from_the_settings_tab() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('5');
    fixture.ch('n');
    assert!(fixture.screen().contains("New variable"));

    // A name a template can't write is refused, and the form stays.
    fixture.type_text("my-name");
    fixture.press(KeyCode::Enter);
    assert!(matches!(fixture.app.modal, Some(Modal::Form(_))));
    assert!(!fixture.config_text().contains("my-name"));
    for _ in 0..7 {
        fixture.press(KeyCode::Backspace);
    }
    fixture.type_text("editor");
    fixture.press(KeyCode::Enter);
    assert!(fixture.screen().contains("editor is already declared"));
    for _ in 0..6 {
        fixture.press(KeyCode::Backspace);
    }

    fixture.type_text("work_domain");
    fixture.press(KeyCode::Tab);
    fixture.type_text("where work mail goes");
    fixture.press(KeyCode::Tab);
    fixture.press(KeyCode::Tab);
    fixture.type_text("example.com");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());
    let config = fixture.config_text();
    assert!(
        config.contains(
            "work_domain = { value = \"example.com\", description = \"where work mail goes\" }"
        ),
        "{config}"
    );
    assert!(!fixture.host_text().contains("work_domain"));
    // The cursor is on the new line.
    assert_eq!(fixture.app.current_var().as_deref(), Some("work_domain"));
    let screen = fixture.screen();
    assert!(
        screen.contains("$ work_domain = example.com  default"),
        "{screen}"
    );
    assert!(screen.contains("where work mail goes"), "{screen}");
    assert!(screen.contains("▾ Variables  3"), "{screen}");

    // One with only a name waits for each host to give it a value.
    fixture.ch('n');
    fixture.type_text("nickname");
    fixture.press(KeyCode::Enter);
    assert!(fixture.config_text().contains("nickname = {}"));
    assert!(
        fixture
            .screen()
            .contains("$ nickname = (unset)  needs a value")
    );
    assert!(fixture.screen().contains("1 variable(s) need a value"));
}

#[test]
fn a_new_secrets_value_stays_off_the_screen_and_out_of_the_repo() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('5');
    fixture.ch(':');
    fixture.type_text("new variable");
    fixture.press(KeyCode::Enter);
    fixture.type_text("api_key");
    fixture.press(KeyCode::Tab);
    fixture.press(KeyCode::Tab);
    fixture.ch(' ');
    assert!(
        fixture
            .screen()
            .contains("this host's value, saved to host.toml only")
            || {
                fixture.press(KeyCode::Tab);
                fixture
                    .screen()
                    .contains("this host's value, saved to host.toml only")
            }
    );
    fixture.type_text("hunter2secret");
    let screen = fixture.screen();
    assert!(!screen.contains("hunter2secret"), "{screen}");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.modal.is_none());

    assert!(
        fixture
            .config_text()
            .contains("api_key = { secret = true }")
    );
    assert!(!fixture.config_text().contains("hunter2secret"));
    assert!(fixture.host_text().contains("api_key = \"hunter2secret\""));
    let screen = fixture.screen();
    assert!(screen.contains("$ api_key = ********  host"), "{screen}");
    assert!(!screen.contains("hunter2secret"), "{screen}");
    assert!(
        fixture
            .app
            .log
            .iter()
            .all(|line| !line.text.contains("hunter2secret"))
    );
}

#[test]
fn a_variable_is_removed_only_when_no_template_names_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    crate::config_edit::host_var(
        &fixture.home.path().join(".config/dfutil/host.toml"),
        "token",
        "hostvalue",
    )
    .unwrap();
    fixture.app.session.reload().unwrap();

    // A template names editor, so it stays, and the dialog says which.
    fixture.select_var("editor");
    fixture.ch('x');
    let screen = fixture.screen();
    assert!(screen.contains("editor is still in use"), "{screen}");
    assert!(
        screen.contains("zsh/.config/zsh/theme.zsh.tmpl"),
        "{screen}"
    );
    // There is nothing to say yes to.
    assert!(
        screen.contains("esc Close") && !screen.contains("y Confirm"),
        "{screen}"
    );
    fixture.ch('y');
    assert!(matches!(fixture.app.modal, Some(Modal::Confirm(_))));
    fixture.press(KeyCode::Esc);
    assert!(fixture.config_text().contains("editor = \"nvim\""));

    // Nothing names token: it goes from the repo's config and this host's.
    fixture.select_var("token");
    fixture.ch('x');
    let screen = fixture.screen();
    assert!(screen.contains("Remove variable token?"), "{screen}");
    assert!(
        screen.contains("y Confirm") && screen.contains("n Cancel"),
        "{screen}"
    );
    assert!(!screen.contains("hostvalue") && !screen.contains("s3cretvalue"));
    fixture.press(KeyCode::Enter);
    assert!(fixture.config_text().contains("token"), "Enter is on No");
    fixture.ch('x');
    fixture.ch('y');
    assert!(fixture.app.modal.is_none());
    assert!(!fixture.config_text().contains("token"));
    assert!(!fixture.host_text().contains("token"));
    assert!(
        !fixture
            .app
            .session
            .workspace
            .config
            .vars
            .contains_key("token")
    );
    assert!(fixture.screen().contains("▾ Variables  1"));
    assert!(fixture.status().contains("removed token"));
    // The config still loads from disk.
    fixture.app.session.reload().unwrap();
}

#[test]
fn a_variable_another_repo_declares_is_not_removed_here() {
    let mut fixture = Fixture::new();
    fixture.settle();
    // As a second repo's config would add it.
    fixture
        .app
        .session
        .workspace
        .config
        .vars
        .insert("elsewhere".into(), crate::config::VarDef::Value("x".into()));
    fixture.select_var("elsewhere");
    fixture.ch('x');
    assert!(fixture.app.modal.is_none());
    assert!(
        fixture
            .status()
            .contains("declared in another repo's dfutil.toml")
    );
}

#[test]
fn a_variable_two_repos_declare_is_not_removed_here() {
    let mut fixture = Fixture::new();
    fixture.settle();
    // A second repo that declares a variable the main one declares too.
    let work = fixture.home.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("dfutil.toml"), "[vars]\nshared = \"theirs\"\n").unwrap();
    let main = fixture.home.path().join("dotfiles/dfutil.toml");
    let ours = crate::config::VarDef::Value("ours".into());
    crate::config_edit::add_var(&main, "shared", &ours).unwrap();
    let host = fixture.home.path().join(".config/dfutil/host.toml");
    let sources = "\n[sources.work]\nurl = \"https://example.com/work.git\"\npath = \"~/work\"\n";
    std::fs::write(&host, fixture.host_text() + sources).unwrap();
    crate::config_edit::host_var(&host, "shared", "mine").unwrap();
    fixture.app.session.reload().unwrap();

    fixture.select_var("shared");
    fixture.ch('x');
    assert!(fixture.app.modal.is_none());
    let status = fixture.status();
    assert!(status.contains("shared is also declared in"), "{status}");
    assert!(
        status.contains("work/dfutil.toml; remove it there"),
        "{status}"
    );
    assert!(fixture.config_text().contains("shared = \"ours\""));
    assert!(fixture.host_text().contains("shared = \"mine\""));
}

#[test]
fn the_settings_cursor_stays_on_its_line_when_the_config_is_read_again() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_var("token");
    // A variable that sorts ahead of it arrives from outside, as a pull
    // or an editor would bring it.
    let main = fixture.home.path().join("dotfiles/dfutil.toml");
    let early = crate::config::VarDef::Value("first".into());
    crate::config_edit::add_var(&main, "alpha", &early).unwrap();
    fixture.area(Panel::Presets);
    fixture.app.presets.list.cursor = 0;
    fixture.ch(' ');
    assert!(
        fixture
            .app
            .session
            .workspace
            .config
            .vars
            .contains_key("alpha")
    );
    assert_eq!(fixture.app.current_var().as_deref(), Some("token"));

    // A list of choices opened while a job runs closes when the job
    // ends and the config is read again: the list may have changed.
    fixture.ch(' ');
    fixture.settle();
    fixture.ch('2');
    fixture.ch('a');
    let request = start_request(fixture.ch('y'));
    fixture.select_setting(SettingsRow::Option(Setting::Palette));
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.menu_labels(), ["latte", "mocha"]);
    fixture.run(request);
    assert!(fixture.app.modal.is_none());
}

#[test]
fn a_section_the_filter_holds_open_offers_no_key_to_close_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let hints = |fixture: &Fixture| -> Vec<String> {
        let hints = fixture.app.hints();
        hints.iter().map(|hint| hint.label.clone()).collect()
    };
    let on_section = |fixture: &mut Fixture, section: Section| {
        fixture.area(Panel::Settings);
        let rows = fixture.app.settings_rows();
        let is_section = |row: &SettingsRow| matches!(row, SettingsRow::Section { section: own, .. } if *own == section);
        fixture.app.settings.list.cursor = rows.iter().position(is_section).unwrap();
    };
    on_section(&mut fixture, Section::Options);
    assert_eq!(hints(&fixture)[..2], ["actions", "open/close"]);
    on_section(&mut fixture, Section::Variables);
    assert_eq!(
        hints(&fixture)[..3],
        ["actions", "open/close", "new variable"]
    );

    fixture.ch('/');
    fixture.type_text("e");
    fixture.press(KeyCode::Enter);
    on_section(&mut fixture, Section::Options);
    let shown = hints(&fixture);
    assert!(!shown.contains(&"open/close".to_string()), "{shown:?}");
    assert!(!shown.contains(&"actions".to_string()), "{shown:?}");
    on_section(&mut fixture, Section::Variables);
    assert_eq!(hints(&fixture)[..2], ["actions", "new variable"]);
}

#[test]
fn rollback_lists_the_versions_a_tool_kept() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('a');
    let request = start_request(fixture.ch('y'));
    fixture.run(request);
    fixture.settle();

    // A tool run from a script has no directory of its own to go back to.
    fixture.ch('2');
    fixture.select_tool("hello");
    fixture.ch('b');
    assert!(fixture.app.modal.is_none());
    assert!(fixture.status().contains("no previous version"));

    // As a tool that unpacks into a directory for each version leaves it:
    // 3.0.0 in use, and the two before it kept.
    let paths = fixture.app.session.workspace.paths.clone();
    let tool_directory = paths.tools_dir.join("hello");
    let link = paths.bin_dir.join("hello");
    let installed = |version: &str| {
        let directory = tool_directory.join(version);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("hello"), version).unwrap();
        crate::state::InstalledVersion {
            version: version.into(),
            install_dir: Some(directory),
            links: vec![link.clone()],
            tag: None,
        }
    };
    let mut state = fixture.app.session.tool_state().unwrap();
    let record = state.tools.get_mut("hello").unwrap();
    record.current = installed("1.0.0");
    record.set_kept(vec![installed("0.9.0"), installed("0.8.0")]);
    std::fs::remove_file(&link).ok();
    std::os::unix::fs::symlink(tool_directory.join("1.0.0/hello"), &link).unwrap();
    crate::state::save(&paths.tool_state, &state).unwrap();
    fixture.run(JobRequest::LoadPlan);
    fixture.select_tool("hello");
    let screen = fixture.screen();
    assert!(screen.contains("Kept         0.9.0, 0.8.0"), "{screen}");

    // With more than one to go back to, b lists them.
    fixture.ch('b');
    assert_eq!(fixture.menu_labels(), ["0.9.0", "0.8.0"]);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    let screen = fixture.screen();
    assert!(screen.contains("Roll back hello?"), "{screen}");
    assert!(screen.contains("1.0.0 -> 0.8.0"), "{screen}");
    match confirm_request(&fixture.app) {
        Some(JobRequest::Rollback(name, version)) => {
            assert_eq!(name, "hello");
            assert_eq!(version.as_deref(), Some("0.8.0"));
        }
        other => panic!("{other:?}"),
    }
    let request = start_request(fixture.ch('y'));
    fixture.run(request);
    fixture.settle();
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "0.8.0");
    fixture.select_tool("hello");
    let row = fixture.app.current_tool().unwrap();
    assert_eq!(row.installed.as_deref(), Some("0.8.0"));
    assert_eq!(row.kept, ["1.0.0", "0.9.0"]);

    // With one, b asks at once, as it does without a list.
    let mut state = fixture.app.session.tool_state().unwrap();
    let record = state.tools.get_mut("hello").unwrap();
    record.older.clear();
    crate::state::save(&paths.tool_state, &state).unwrap();
    fixture.run(JobRequest::LoadPlan);
    fixture.select_tool("hello");
    fixture.ch('b');
    assert!(fixture.screen().contains("0.8.0 -> 1.0.0"));
    assert!(matches!(
        confirm_request(&fixture.app),
        Some(JobRequest::Rollback(_, Some(version))) if version == "1.0.0"
    ));
}

#[test]
fn a_config_with_a_problem_opens_on_it_and_applies_nothing_until_it_is_fixed() {
    let mut fixture = Fixture::new();
    let main = fixture.home.path().join("dotfiles/dfutil.toml");
    std::fs::write(&main, format!("{REPO}\n[tools.hello\n")).unwrap();
    fixture.reopen();
    fixture.settle();

    // The UI opens, on the problem.
    assert_eq!(fixture.app.tab, Tab::Settings);
    assert_eq!(
        fixture.app.current_settings_row(),
        Some(SettingsRow::Problem(0))
    );
    assert_eq!(sections(&fixture)[0], (Section::Problems, 1, true));
    let screen = fixture.screen();
    for text in ["▾ Problems", "✗ dfutil.toml: line", "config not loaded"] {
        assert!(screen.contains(text), "no {text:?} in:\n{screen}");
    }
    // Nothing of the repo's config is listed.
    assert!(fixture.app.tools.rows().is_empty());
    assert!(fixture.app.var_names().is_empty());

    // The To do tab counts it and leads back to it.
    fixture.ch('1');
    assert!(
        fixture
            .screen()
            .contains("1 config problem(s): nothing is applied")
    );
    fixture.press(KeyCode::Right);
    assert_eq!(
        fixture.app.current_settings_row(),
        Some(SettingsRow::Problem(0))
    );

    // What would change this host is refused before it starts.
    fixture.area(Panel::Dotfiles);
    assert!(matches!(fixture.ch('d'), Effect::None));
    assert!(
        fixture
            .status()
            .contains("nothing is applied until this is fixed"),
        "{}",
        fixture.status()
    );
    // Applying says the same, not that nothing is left to do.
    fixture.app.status = None;
    assert!(matches!(fixture.ch('a'), Effect::None));
    assert!(
        fixture
            .status()
            .contains("nothing is applied until this is fixed"),
        "{}",
        fixture.status()
    );
    assert!(fixture.app.modal.is_none());
    fixture.select_setting(SettingsRow::Problem(0));
    // A sync still pulls.
    assert!(matches!(fixture.ch('s'), Effect::Start(JobRequest::Sync)));
    fixture.app.on_event(JobEvent::Done(Err("stopped".into())));

    // R reads the files again, and says so when they are still wrong.
    fixture.ch('R');
    assert!(fixture.status().contains("1 config problem(s)"));

    // e opens the file, and closing the editor on a fixed file loads it.
    fixture.app.editor = Some("true".into());
    match fixture.ch('e') {
        Effect::Edit(path) => assert_eq!(path, main),
        other => panic!("{other:?}"),
    }
    std::fs::write(&main, REPO).unwrap();
    fixture.app.after_edit(&main, Ok(()));
    fixture.settle();
    assert_eq!(fixture.status(), "✓ the config loads again");
    assert_eq!(sections(&fixture)[0].0, Section::Repos);
    assert!(!fixture.app.tools.rows().is_empty());
    fixture.ch('1');
    assert!(!fixture.screen().contains("config problem"));
}

#[test]
fn a_config_that_breaks_while_the_ui_is_open_is_said_and_listed() {
    let mut fixture = Fixture::new();
    fixture.settle();
    let main = fixture.home.path().join("dotfiles/dfutil.toml");
    let broken = format!("{REPO}\n[tools.hello\n");
    let said = "1 config problem(s): nothing is applied until the config loads";

    // R on the Tools tab reads the config as well as the versions, and has
    // nothing to say about a config that was right and still is.
    fixture.area(Panel::Tools);
    // The worker is told to look past what is cached.
    assert_eq!(fixture.app.context().not_before, None);
    fixture.ch('R');
    assert_eq!(fixture.status(), "looking up tool versions again");
    assert!(fixture.app.context().not_before.is_some());
    fixture.settle();
    std::fs::write(&main, &broken).unwrap();
    fixture.ch('R');
    assert_eq!(fixture.status(), said);
    fixture.settle();
    assert_eq!(sections(&fixture)[0].0, Section::Problems);
    fixture.ch('1');
    assert!(fixture.screen().contains("1 config problem(s)"));

    // An edit made from the UI that finds the config broken says that, and
    // not that all went well.
    std::fs::write(&main, REPO).unwrap();
    fixture.area(Panel::Dotfiles);
    fixture.ch('R');
    fixture.settle();
    assert!(fixture.app.session.workspace.problems.is_empty());
    assert!(fixture.status().contains("the config loads again"));
    fixture.select_var("editor");
    fixture.ch('e');
    fixture.type_text("x");
    std::fs::write(&main, &broken).unwrap();
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.status(), said);
    assert!(fixture.host_text().contains("editor = \"nvimx\""));

    // One of two problems fixed outside is no new problem: an edit that
    // works says that it did.
    let host = fixture.home.path().join(".config/dfutil/host.toml");
    let host_text = fixture.host_text();
    std::fs::write(&host, format!("keep_versions = \"x\"\n{host_text}")).unwrap();
    fixture.area(Panel::Settings);
    fixture.ch('R');
    fixture.settle();
    assert_eq!(fixture.app.session.workspace.problems.len(), 2);
    std::fs::write(&main, REPO).unwrap();
    fixture.select_setting(SettingsRow::Option(Setting::Pull));
    fixture.press(KeyCode::Enter);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert_eq!(fixture.app.session.workspace.problems.len(), 1);
    assert!(fixture.status().starts_with('✓'), "{}", fixture.status());
    assert!(fixture.config_text().contains("pull = \"ff-only\""));
}

#[test]
fn a_newer_config_that_doesnt_load_offers_dfutils_own_update() {
    let config = format!("dfutil_version = \"999.0.0\"\n{REPO}\n[tools.later]\nkind = \"brew\"\n");
    let mut fixture = Fixture::new();
    let main = fixture.home.path().join("dotfiles/dfutil.toml");
    std::fs::write(&main, config).unwrap();
    fixture.reopen();
    fixture.settle();
    assert_eq!(
        fixture.app.current_settings_row(),
        Some(SettingsRow::Problem(0))
    );
    let screen = fixture.screen();
    for text in [
        "written by a newer dfutil",
        "from its own tool definition alone",
        "by hand",
    ] {
        assert!(screen.contains(text), "no {text:?} in:\n{screen}");
    }
    // The update is offered, and says what it is held to.
    fixture.ch('U');
    let screen = fixture.screen();
    for text in [
        "Sync and update dfutil now?",
        "If that fixes the config, everything",
        "only dfutil is updated",
    ] {
        assert!(screen.contains(text), "no {text:?} in:\n{screen}");
    }
}

#[test]
fn a_problem_fixed_outside_goes_away_when_the_config_is_read_again() {
    let mut fixture = Fixture::new();
    let host = fixture.home.path().join(".config/dfutil/host.toml");
    let text = fixture.host_text();
    let stamp = format!("dfutil_version = \"{}\"", crate::config::VERSION);
    assert!(text.contains(&stamp));
    let newer = text.replace(&stamp, "dfutil_version = \"99.0.0\"");
    std::fs::write(&host, newer).unwrap();
    fixture.reopen();
    fixture.settle();

    // A file a newer dfutil wrote is read: the tools are listed.
    assert_eq!(
        fixture.app.current_settings_row(),
        Some(SettingsRow::Problem(0))
    );
    let screen = fixture.screen();
    for text in [
        "↑ ",
        "written by dfutil 99.0.0",
        "written by a newer dfutil",
    ] {
        assert!(screen.contains(text), "no {text:?} in:\n{screen}");
    }
    assert!(!fixture.app.tools.rows().is_empty());
    // Nothing but dfutil's own update is applied.
    fixture.area(Panel::Dotfiles);
    assert!(matches!(fixture.ch('d'), Effect::None));
    assert!(fixture.status().contains("update dfutil to apply changes"));
    // A dialog for what would be refused doesn't open.
    fixture.select_tool("hello");
    fixture.ch('r');
    assert!(fixture.app.modal.is_none());
    assert!(fixture.status().contains("update dfutil to apply changes"));
    fixture.select_setting(SettingsRow::Problem(0));

    std::fs::write(&host, text).unwrap();
    fixture.ch('R');
    assert_eq!(fixture.status(), "✓ the config loads again");
    assert_eq!(sections(&fixture)[0].0, Section::Repos);
}

#[test]
fn home_and_end_reach_the_ends_of_a_menu() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_var("token");
    fixture.press(KeyCode::Enter);
    let last = fixture.menu_labels().len() - 1;
    assert!(last > 0);
    let cursor = |fixture: &Fixture| match &fixture.app.modal {
        Some(Modal::Menu(menu)) => menu.list.cursor,
        other => panic!("{other:?}"),
    };
    fixture.press(KeyCode::End);
    assert_eq!(cursor(&fixture), last);
    fixture.press(KeyCode::Home);
    assert_eq!(cursor(&fixture), 0);
}

#[test]
fn a_problem_is_the_same_one_wherever_it_is_in_its_file() {
    use super::app::without_place;
    let moved = without_place("/home/a/line 5/dfutil.toml: line 12, column 3: unknown tool `foo1`");
    assert_eq!(moved, "/home/a/line 5/dfutil.toml: unknown tool `foo1`");
    assert_eq!(
        moved,
        without_place("/home/a/line 5/dfutil.toml: line 40, column 9: unknown tool `foo1`")
    );
    // A name that differs only in a digit is another problem.
    assert_ne!(
        moved,
        without_place("/home/a/line 5/dfutil.toml: line 12, column 3: unknown tool `foo2`")
    );
    assert_eq!(without_place("no place here"), "no place here");
}
