//! Tests drive [`App`] with key presses and mouse clicks and render it into a
//! `TestBackend`. Every fixture lives in a temp directory used as `$HOME`, and
//! tools are `script` kinds, so nothing touches the network or the real home.

use super::app::{App, Effect, Modal, Tone};
use super::job::{self, JobEvent, JobOutput, JobRequest};
use super::mouse::{Hit, Scroll};
use super::state::{
    DotRow, Grouping, Panel, PresetItem, RepoRow, ToolItem, scroll_position, tree_guide,
};
use super::ui;
use crate::gitops::{Incoming, Outgoing};
use crate::ops::{self, Session};
use crate::schedule;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::style::{Color, Modifier};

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

struct Fixture {
    home: tempfile::TempDir,
    app: App,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        let write = |relative: &str, text: &str| {
            let path = repo.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("dfutil.toml", REPO);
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
        let session = Session::load(&host, Some(home.path()), true).unwrap();
        Self {
            home,
            app: App::new(session),
        }
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.home.path().join("dotfiles/dfutil.toml")).unwrap()
    }

    fn host_text(&self) -> String {
        std::fs::read_to_string(self.home.path().join(".config/dfutil/host.toml")).unwrap()
    }

    /// Runs one job to completion on this thread, as the worker would.
    fn run(&mut self, request: JobRequest) {
        let context = self.app.context();
        let result =
            job::run(request, &context, &|_line: String| {}).map_err(|error| format!("{error:#}"));
        self.app.on_event(JobEvent::Done(result));
    }

    /// Runs every queued refresh, standing in for the event loop's `pump`.
    /// The schedule lookup is faked: it would read the real systemd units.
    fn settle(&mut self) {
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
    fn refresh_dotfiles(&mut self) {
        self.app.want(JobRequest::LoadDotfiles);
        self.settle();
    }

    fn press(&mut self, code: KeyCode) -> Effect {
        self.app.handle_key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ))
    }

    fn ch(&mut self, character: char) -> Effect {
        self.press(KeyCode::Char(character))
    }

    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.ch(character);
        }
    }

    fn screen(&self) -> String {
        buffer_text(&draw(&self.app, WIDTH, HEIGHT))
    }

    fn status(&self) -> String {
        self.app
            .status
            .as_ref()
            .map(|status| status.text.clone())
            .unwrap_or_default()
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> Effect {
        // Draw first, as the event loop does, so the hit map is current.
        draw(&self.app, WIDTH, HEIGHT);
        self.app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// Left-clicks the first cell where `needle` appears on screen.
    fn click_text(&mut self, needle: &str) -> Effect {
        let (column, row) = position_of(&self.screen(), needle);
        self.mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    /// Left-clicks the region the last frame drew for `hit`.
    fn click_hit(&mut self, hit: Hit) -> Effect {
        draw(&self.app, WIDTH, HEIGHT);
        let rect = self
            .app
            .hits
            .rect_of(&hit)
            .unwrap_or_else(|| panic!("{hit:?} not drawn"));
        self.mouse(MouseEventKind::Down(MouseButton::Left), rect.x, rect.y)
    }

    fn wheel_at(&mut self, needle: &str, down: bool) -> Effect {
        let (column, row) = position_of(&self.screen(), needle);
        let kind = if down {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        self.mouse(kind, column, row)
    }

    /// Opens every tool group, so each tool has a line.
    fn open_all_groups(&mut self) {
        for item in self.app.tool_items() {
            if let ToolItem::Header { key, .. } = item {
                self.app.tools.open.insert(key, true);
            }
        }
    }

    /// Moves the Tools cursor onto `name`, opening its group if needed.
    fn select_tool(&mut self, name: &str) {
        self.app.focus = Panel::Tools;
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

    /// Moves the Dotfiles cursor onto `row`.
    fn select_dot(&mut self, row: DotRow) {
        self.app.focus = Panel::Dotfiles;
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
fn position_of(screen: &str, needle: &str) -> (u16, u16) {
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
fn every_panel_renders_with_a_detail_pane() {
    let mut fixture = Fixture::new();
    fixture.settle();

    let screen = fixture.screen();
    for text in [
        " dfutil ",
        "base",
        "palette mocha",
        "1 Tools",
        "2 Presets",
        "3 Dotfiles",
        "4 Repos",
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

    fixture.ch('2');
    let screen = fixture.screen();
    assert!(screen.contains("the basics"), "{screen}");

    fixture.ch('3');
    let screen = fixture.screen();
    assert!(screen.contains("~/.zshrc"), "{screen}");
    assert!(screen.contains("will link"));
    assert!(screen.contains("palette  mocha  of 2"), "{screen}");
    assert!(screen.contains("editor = nvim"), "{screen}");

    fixture.ch('4');
    fixture.ch('G');
    let screen = fixture.screen();
    assert!(screen.contains("Schedule and host"), "{screen}");
    assert!(screen.contains("valid: 2 tools"), "{screen}");
    assert!(screen.contains("No scheduled update"));
}

#[test]
fn small_terminals_do_not_panic() {
    let mut fixture = Fixture::new();
    fixture.settle();
    for panel in Panel::ALL {
        fixture.app.focus = panel;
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
    fixture.ch('1');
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
fn narrow_terminals_put_the_detail_pane_under_the_panels() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    let wide = buffer_text(&draw(&fixture.app, 120, 40));
    let narrow = buffer_text(&draw(&fixture.app, 80, 40));
    let (_, tools_wide) = position_of(&wide, "1 Tools");
    let (_, detail_wide) = position_of(&wide, "says hello");
    let (_, repos_narrow) = position_of(&narrow, "4 Repos");
    let (_, detail_narrow) = position_of(&narrow, "says hello");
    assert!(detail_wide - tools_wide < 8, "side by side:\n{wide}");
    assert!(detail_narrow > repos_narrow, "stacked:\n{narrow}");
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
fn g_switches_between_status_preset_and_category_groups() {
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
    assert_eq!(fixture.app.tools.grouping, Grouping::Status);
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
    assert!(!fixture.app.tools.filtering);
    assert_eq!(fixture.tool_lines(), ["extra"]);
    assert!(matches!(fixture.press(KeyCode::Esc), Effect::None));
    assert!(fixture.app.tools.filter.text().is_empty());
    assert_eq!(fixture.tool_lines(), ["hello"]);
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
fn a_second_job_is_refused_while_one_runs() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('3');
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
    fixture.ch('3');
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
    fixture.ch('3');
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
                let Ok(JobOutput::Plan(plan)) = result else {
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
    fixture.ch('1');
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
    fixture.ch('2');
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
    fixture.ch('2');
    fixture.ch('n');
    assert!(fixture.app.modal.is_none(), "no marked tools yet");
    assert!(fixture.status().contains("mark tools"));

    fixture.select_tool("hello");
    fixture.ch(' ');
    fixture.select_tool("extra");
    fixture.ch(' ');
    fixture.ch('2');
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
    fixture.ch('3');
    match start_request(fixture.ch('p')) {
        JobRequest::SetPalette(name) => assert_eq!(name, "latte"),
        other => panic!("{other:?}"),
    }
    fixture.run(JobRequest::SetPalette("latte".into()));
    assert!(fixture.host_text().contains("latte"));
    fixture.settle();
    assert!(fixture.screen().contains("palette latte"));

    fixture.select_dot(DotRow::Palette);
    match start_request(fixture.press(KeyCode::Enter)) {
        JobRequest::SetPalette(name) => assert_eq!(name, "mocha"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn secret_variables_stay_hidden_everywhere() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot(DotRow::Var("token".into()));
    let screen = fixture.screen();
    assert!(!screen.contains("s3cretvalue"), "{screen}");

    fixture.press(KeyCode::Enter);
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
    fixture.ch('3');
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
    fixture.ch('3');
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

    fixture.press(KeyCode::Enter);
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
    fixture.ch('3');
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
    fixture.ch('4');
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
    fixture.ch('4');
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
    fixture.ch('4');
    fixture.ch('G');
    assert!(matches!(
        fixture.app.current_repo(),
        Some(RepoRow::Schedule)
    ));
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
fn tab_keys_and_digits_move_focus_between_panels() {
    let mut fixture = Fixture::new();
    fixture.press(KeyCode::Tab);
    assert_eq!(fixture.app.focus, Panel::Presets);
    fixture.press(KeyCode::BackTab);
    fixture.press(KeyCode::BackTab);
    assert_eq!(fixture.app.focus, Panel::Repos);
    fixture.ch('3');
    assert_eq!(fixture.app.focus, Panel::Dotfiles);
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
fn clicking_a_panel_focuses_it() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.click_text("3 Dotfiles");
    assert_eq!(fixture.app.focus, Panel::Dotfiles);
    fixture.click_text("4 Repos");
    assert_eq!(fixture.app.focus, Panel::Repos);
    fixture.click_hit(Hit::Focus(Panel::Presets));
    assert_eq!(fixture.app.focus, Panel::Presets);
}

#[test]
fn clicking_tool_lines_selects_marks_and_opens_groups() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('2');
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
    assert!(fixture.app.tools.filtering);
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
fn a_tool_opens_to_its_packages_files_and_binaries() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_tool("hello");
    let tool = fixture.app.tools.list.cursor;
    assert!(fixture.screen().contains("hello ▸"));
    fixture.press(KeyCode::Right);
    let items = fixture.app.tool_items();
    assert!(matches!(
        &items[tool + 1],
        ToolItem::Package { name, files: 2, open: false, .. } if name == "zsh"
    ));
    assert!(matches!(&items[tool + 2], ToolItem::Binary { name, .. } if name == "hello"));
    let screen = fixture.screen();
    assert!(screen.contains("hello ▾"), "{screen}");
    assert!(screen.contains("├─ ▸ zsh  package, 2 file(s)"), "{screen}");
    assert!(screen.contains("└─ hello  binary"), "{screen}");

    // Enter opens the package to its files; the template is marked.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    let screen = fixture.screen();
    assert!(
        screen.contains("│  ├─ .config/zsh/theme.zsh  template"),
        "{screen}"
    );
    assert!(screen.contains("│  └─ .zshrc"), "{screen}");
    assert_eq!(fixture.app.tool_items().len(), items.len() + 2);

    // Left walks back up: file to package, close it, package to tool, close it.
    fixture.press(KeyCode::Down);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::File { .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Package { open: true, .. })
    ));
    fixture.press(KeyCode::Left);
    assert!(matches!(
        fixture.app.current_item(),
        Some(ToolItem::Package { open: false, .. })
    ));
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tools.list.cursor, tool);
    fixture.press(KeyCode::Left);
    assert_eq!(fixture.app.tool_items().len(), items.len() - 2);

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
        Some(ToolItem::Package { .. })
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
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    let binary = fixture.app.current_item();
    assert!(matches!(binary, Some(ToolItem::Binary { .. })));
    // Closing the group above moves every line up by one group's worth.
    fixture.app.tools.open.insert("status:off".into(), false);
    fixture.run(JobRequest::LoadPlan);
    assert_eq!(fixture.app.current_item(), binary);

    // Turning a preset on reloads the session; both cursors hold.
    fixture.app.focus = Panel::Presets;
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
    fixture.ch('2');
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

    // Enter opens a preset too, showing what it extends.
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Enter);
    assert!(fixture.screen().contains("├─ base  extends this preset"));
}

#[test]
fn the_font_picker_filters_and_picks() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.select_dot(DotRow::Font);
    assert!(fixture.screen().contains("font  (none)"));
    fixture.press(KeyCode::Enter);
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
    fixture.ch('3');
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
    fixture.ch('3');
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
    fixture.ch('3');
    // Wheel over the same list cell both times: the detail pane changes with
    // the selection and could show the same text.
    let (column, row) = position_of(&fixture.screen(), "~/.zshrc");
    fixture.mouse(MouseEventKind::ScrollDown, column, row);
    assert_eq!(fixture.app.focus, Panel::Dotfiles);
    assert_eq!(fixture.app.dotfiles.list.cursor, 1);
    fixture.mouse(MouseEventKind::ScrollUp, column, row);
    assert_eq!(fixture.app.dotfiles.list.cursor, 0);

    fixture.ch('4');
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    fixture.wheel_at("abc1234 fix the thing", true);
    assert!(fixture.app.detail_scroll > 0);
    assert_eq!(
        fixture.app.focus,
        Panel::Repos,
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
    /// Focuses the Dotfiles panel with the cursor on the line with this key.
    fn select_dot_key(&mut self, key: &str) {
        self.app.focus = Panel::Dotfiles;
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
    for key in [KeyCode::Char('e'), KeyCode::Enter] {
        match fixture.press(key) {
            Effect::Edit(path) => assert_eq!(path, source),
            _ => panic!("{key:?} should open the editor"),
        }
    }

    // A file under a tool in the Tools tree opens the same way.
    fixture.app.focus = Panel::Tools;
    fixture.select_tool("hello");
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Down);
    assert!(matches!(fixture.press(KeyCode::Enter), Effect::Edit(_)));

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
    fixture.ch('3');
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
    fixture.ch('3');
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
fn arrows_cross_panels_at_the_ends_of_a_list_and_the_wheel_does_not() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('1');
    fixture.press(KeyCode::Up);
    assert_eq!(fixture.app.focus, Panel::Tools, "nothing is above Tools");

    fixture.press(KeyCode::End);
    let last = fixture.app.tools.list.cursor;
    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.focus, Panel::Presets);
    assert_eq!(fixture.app.presets.list.cursor, 0);
    fixture.press(KeyCode::Up);
    assert_eq!(fixture.app.focus, Panel::Tools);
    assert_eq!(fixture.app.tools.list.cursor, last);

    // The wheel stops at the end of the list it is over.
    fixture.screen();
    let line = fixture
        .app
        .hits
        .rect_of(&Hit::ToolItem(last))
        .expect("the last line is drawn");
    fixture.mouse(MouseEventKind::ScrollDown, line.x + 8, line.y);
    assert_eq!(fixture.app.focus, Panel::Tools);
    assert_eq!(fixture.app.tools.list.cursor, last);

    fixture.ch('4');
    fixture.press(KeyCode::End);
    fixture.press(KeyCode::Down);
    assert_eq!(fixture.app.focus, Panel::Repos, "nothing is below Repos");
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
    assert!(fixture.screen().contains("back to the list"));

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

    // Moving to another panel takes the keys back, and so does a click.
    fixture.press(KeyCode::Right);
    fixture.press(KeyCode::Tab);
    assert!(!fixture.app.detail_focus);
    fixture.click_hit(Hit::Detail);
    assert!(fixture.app.detail_focus);
    fixture.click_text("3 Dotfiles");
    assert!(!fixture.app.detail_focus);
}

#[test]
fn arrows_scroll_a_focused_detail_pane() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('4');
    fixture.app.on_event(JobEvent::Done(Ok(sync_data())));
    fixture.screen();
    let row = fixture.app.repos.list.cursor;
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
    assert_eq!(fixture.app.repos.list.cursor, row, "the list stays put");
    assert_eq!(fixture.app.focus, Panel::Repos);
}

#[test]
fn arrows_move_between_form_fields_and_change_a_choice() {
    let mut fixture = Fixture::new();
    fixture.settle();
    fixture.ch('3');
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
    fixture.ch('4');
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
    fixture.ch('3');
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
        fixture.app.focus = Panel::Tools;
        fixture.app.detail_focus = false;
        fixture.press(key);
    }

    // A filter that matches nothing empties the list too.
    fixture.settle();
    fixture.app.focus = Panel::Tools;
    fixture.ch('/');
    fixture.type_text("nothing-matches");
    fixture.press(KeyCode::Enter);
    assert!(fixture.app.tool_items().is_empty());
    fixture.press(KeyCode::Left);
    fixture.press(KeyCode::Right);
}
