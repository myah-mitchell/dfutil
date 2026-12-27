//! The pictures of the terminal UI in the docs. Each one opens the app on a
//! demo home, drives it with the keys and the mouse a person would use, and
//! draws what the terminal would show. The app does the drawing, so a
//! picture changes whenever the screen it shows does.

use super::app::Effect;
use super::job::{self, JobEvent};
use super::tests::{Fixture, position_of};
use crate::images::Picture;
use crate::images::demo::{Demo, SHOWN_HOME};
use crate::images::svg::{Animation, Frame, Look, Screen};
use ratatui::crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use ratatui::style::Color;
use std::sync::Mutex;
use std::time::Instant;

/// How wide the terminal is in a picture, unless the picture is of a
/// narrow one.
const COLUMNS: u16 = 100;

/// How long a frame of an animation shows, and how long its last one does.
const FRAME_MILLISECONDS: u32 = 1400;
const LAST_FRAME_MILLISECONDS: u32 = 3200;

/// Every picture of the terminal UI.
pub(crate) fn pictures() -> Vec<Picture> {
    vec![
        tools_tab(),
        tool_files(),
        todo_tab(),
        presets_tab(),
        dotfiles_tab(),
        settings_tab(),
        action_menu(),
        action_search(),
        new_variable_form(),
        help(),
        config_problems(),
        narrow_layout(),
        mouse_menu(),
        navigate(),
        apply(),
        filter(),
        template_preview(),
    ]
}

/// The app open on a demo home, in a terminal of a fixed size.
struct Stage {
    fixture: Fixture,
    /// The demo home's own path, which no picture shows.
    home: String,
    /// The cell the mouse pointer is on, once the mouse has been used.
    pointer: Option<(u16, u16)>,
}

impl Stage {
    fn new(rows: u16) -> Self {
        Self::on(Demo::build(), COLUMNS, rows)
    }

    fn on(demo: Demo, columns: u16, rows: u16) -> Self {
        let home = demo.home().display().to_string();
        let mut fixture = Fixture::over(demo.into_home());
        // The app takes its editor from `$VISUAL` or `$EDITOR`, and a
        // file's detail reads another way with neither set. The pictures
        // are of a machine that has one, whatever machine draws them.
        fixture.app.editor = Some("nvim".into());
        fixture.width = columns;
        fixture.height = rows;
        fixture.settle();
        Self {
            fixture,
            home,
            pointer: None,
        }
    }

    /// What the terminal shows, with the demo home's path swapped for the
    /// one the docs use and the pointer drawn where the mouse is.
    fn screen(&self) -> Screen {
        let mut screen = Screen::of_buffer(&self.fixture.buffer());
        screen.replace(&self.home, SHOWN_HOME);
        if let Some((column, row)) = self.pointer {
            screen.point_at(row as usize, column as usize);
        }
        screen
    }

    fn still(&self, name: &'static str, title: &str) -> Picture {
        Picture {
            name,
            svg: self.screen().to_svg(title),
        }
    }

    /// Runs the job an action started, if it started one, and every
    /// refresh after it, as the event loop would.
    fn finish(&mut self, effect: Effect) {
        if let Effect::Start(request) = effect {
            self.fixture.run(request);
        }
        self.fixture.settle();
    }

    fn key(&mut self, code: KeyCode) {
        let effect = self.fixture.press(code);
        self.finish(effect);
    }

    fn ch(&mut self, character: char) {
        self.key(KeyCode::Char(character));
    }

    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.ch(character);
        }
    }

    /// The text of the line the cursor is on: the longest highlighted run
    /// on screen, which is the cursor bar and not a button.
    fn cursor_line(&self) -> String {
        let buffer = self.fixture.buffer();
        let area = buffer.area;
        (0..area.height)
            .map(|row| {
                (0..area.width)
                    .filter(|column| buffer[(*column, row)].style().bg == Some(Color::DarkGray))
                    .map(|column| buffer[(column, row)].symbol().to_string())
                    .collect::<String>()
            })
            .max_by_key(|line| line.chars().count())
            .unwrap_or_default()
    }

    /// Presses `code` until the cursor is on a line that holds `needle`.
    fn seek(&mut self, code: KeyCode, needle: &str) {
        for _ in 0..80 {
            if self.cursor_line().contains(needle) {
                return;
            }
            self.key(code);
        }
        panic!(
            "no line with {needle:?} to move the cursor to:\n{}",
            self.fixture.screen()
        );
    }

    fn down_to(&mut self, needle: &str) {
        self.seek(KeyCode::Down, needle);
    }

    fn up_to(&mut self, needle: &str) {
        self.seek(KeyCode::Up, needle);
    }

    /// Moves the mouse onto the first place `needle` shows, `along` cells
    /// into it.
    fn point_at(&mut self, needle: &str, along: u16) -> (u16, u16) {
        let (column, row) = position_of(&self.fixture.screen(), needle);
        let column = column + along;
        self.fixture.mouse(MouseEventKind::Moved, column, row);
        self.pointer = Some((column, row));
        (column, row)
    }

    /// Moves the mouse onto `needle` and presses `button` there.
    fn click(&mut self, button: MouseButton, needle: &str, along: u16) {
        let (column, row) = self.point_at(needle, along);
        let effect = self
            .fixture
            .mouse(MouseEventKind::Down(button), column, row);
        self.finish(effect);
    }
}

/// An animation in the making: the stage it films and the frames so far.
/// Each frame has a line under the screen saying what was just done.
struct Film {
    stage: Stage,
    frames: Vec<Frame>,
}

impl Film {
    fn new(stage: Stage) -> Self {
        Self {
            stage,
            frames: Vec::new(),
        }
    }

    /// Adds the screen as it is, captioned with the key or mouse button
    /// just used (empty for none) and what it did.
    fn shot(&mut self, input: &str, caption: &str) {
        let mut screen = self.stage.screen().with_row_below();
        let row = screen.rows() - 1;
        let mut column = 1;
        if !input.is_empty() {
            let label = format!(" {input} ");
            screen.print(row, column, &label, Look::ansi(4).bold().reversed());
            column += label.chars().count() + 1;
        }
        screen.print(row, column, caption, Look::ansi(7));
        self.frames.push(Frame {
            screen,
            milliseconds: FRAME_MILLISECONDS,
        });
    }

    /// Presses a key and adds the screen after it.
    fn key(&mut self, code: KeyCode, input: &str, caption: &str) {
        self.stage.key(code);
        self.shot(input, caption);
    }

    /// The finished animation. Its last frame shows longer, and is the
    /// one shown where motion is turned off.
    fn finish(mut self, name: &'static str, title: &str) -> Picture {
        let last = self.frames.len() - 1;
        self.frames[last].milliseconds = LAST_FRAME_MILLISECONDS;
        Picture {
            name,
            svg: Animation::new(self.frames, last).to_svg(title),
        }
    }
}

// ----- stills -------------------------------------------------------------------

fn tools_tab() -> Picture {
    let mut stage = Stage::new(28);
    stage.down_to("Up to date");
    stage.key(KeyCode::Right);
    stage.up_to("ripgrep");
    stage.still(
        "tools-tab",
        "The Tools tab: a tree of tools grouped by status, and the detail of a tool with an update waiting above its release notes",
    )
}

fn tool_files() -> Picture {
    let mut stage = Stage::new(28);
    stage.down_to("Up to date");
    stage.key(KeyCode::Right);
    stage.down_to("starship");
    stage.key(KeyCode::Right);
    stage.down_to(".config/starship");
    stage.still(
        "tool-files",
        "A tool opened to its config files and binaries, with the selected file previewed in the detail pane",
    )
}

fn todo_tab() -> Picture {
    let mut stage = Stage::new(24);
    stage.ch('1');
    stage.down_to(".gitconfig");
    stage.still(
        "todo-tab",
        "The To do tab: tool changes, dotfiles to deploy, and a file edited in place, with the lines a deploy would change in the selected file",
    )
}

fn presets_tab() -> Picture {
    let mut stage = Stage::new(20);
    stage.ch('3');
    stage.down_to("] dev");
    stage.key(KeyCode::Right);
    stage.still(
        "presets-tab",
        "The Presets tab: each preset with a mark for whether this host uses it, opened to the tools it holds",
    )
}

fn dotfiles_tab() -> Picture {
    let mut stage = Stage::new(30);
    stage.ch('4');
    stage.down_to("▸ zsh");
    stage.key(KeyCode::Right);
    stage.down_to(".zshrc");
    stage.still(
        "dotfiles-tab",
        "The Dotfiles tab: waiting changes, then every package as a tree of its files, with the selected file previewed",
    )
}

fn settings_tab() -> Picture {
    let mut stage = Stage::new(26);
    stage.ch('5');
    stage.down_to("api_token");
    stage.still(
        "settings-tab",
        "The Settings tab: the repos, the options, and the template variables, with a secret variable's value hidden",
    )
}

fn action_menu() -> Picture {
    let mut stage = Stage::new(24);
    stage.down_to("ripgrep");
    stage.key(KeyCode::Enter);
    stage.still(
        "action-menu",
        "The menu Enter opens on a tool, listing the actions that apply to it",
    )
}

fn action_search() -> Picture {
    let mut stage = Stage::new(24);
    stage.ch(':');
    stage.type_text("dep");
    stage.still(
        "action-search",
        "The list of every action, narrowed by typing part of a name",
    )
}

fn new_variable_form() -> Picture {
    let mut stage = Stage::new(24);
    stage.ch('5');
    stage.down_to("api_token");
    stage.ch('n');
    stage.type_text("work_email");
    stage.still(
        "new-variable-form",
        "The form that declares a new template variable",
    )
}

fn help() -> Picture {
    let mut stage = Stage::new(36);
    stage.ch('?');
    stage.still("help", "The list of keys and mouse actions that ? opens")
}

fn config_problems() -> Picture {
    let demo = Demo::build();
    demo.break_config();
    let mut stage = Stage::on(demo, COLUMNS, 22);
    // A deploy is asked for through the action search, and refused.
    stage.ch(':');
    stage.type_text("deploy");
    stage.key(KeyCode::Enter);
    stage.still(
        "config-problems",
        "The Settings tab on a config with a mistake: the problem is listed first, and a deploy is refused",
    )
}

fn narrow_layout() -> Picture {
    let mut stage = Stage::on(Demo::build(), 72, 34);
    stage.down_to("ripgrep");
    stage.still(
        "narrow-layout",
        "The Tools tab in a terminal 72 columns wide, with the detail pane under the tree",
    )
}

fn mouse_menu() -> Picture {
    let mut stage = Stage::new(24);
    stage.click(MouseButton::Left, "Up to date", 2);
    stage.click(MouseButton::Right, "● starship ▸", 4);
    stage.point_at("Reinstall", 4);
    stage.still(
        "mouse-menu",
        "A right click on a tool opens its actions beside the pointer",
    )
}

// ----- animations ---------------------------------------------------------------

fn navigate() -> Picture {
    let mut film = Film::new(Stage::new(24));
    film.shot("", "dfutil opens on the Tools tab");
    film.key(KeyCode::Down, "Down", "moves the cursor down a line");
    film.key(KeyCode::Down, "Down", "the detail pane follows the cursor");
    film.key(KeyCode::Down, "Down", "a closed group");
    film.key(KeyCode::Right, "Right", "opens it");
    film.stage.down_to("starship");
    film.shot("Down", "moves on to a tool");
    film.key(KeyCode::Right, "Right", "opens the tool to its files");
    film.stage.down_to(".config/starship");
    film.shot("Down", "previews a file");
    film.key(KeyCode::Left, "Left", "goes back to the line above it");
    film.key(KeyCode::Char('4'), "4", "shows the Dotfiles tab");
    film.finish(
        "navigate",
        "Moving through the Tools tab with the arrow keys: down the tree, into a group and a tool, onto a file, and across to another tab",
    )
}

fn apply() -> Picture {
    let mut film = Film::new(Stage::new(24));
    film.key(
        KeyCode::Char('1'),
        "1",
        "shows what is waiting on this host",
    );
    let asked = film.stage.fixture.ch('a');
    assert!(matches!(asked, Effect::None), "a asks before it applies");
    film.shot("a", "asks before applying the tool changes");
    let Effect::Start(request) = film.stage.fixture.ch('y') else {
        panic!("y confirms, and the apply starts");
    };
    // The job runs here, on this thread, and the app is shown its log
    // lines afterwards. Its clock is held at the start so the seconds
    // counted don't depend on how fast this machine is.
    let lines = Mutex::new(Vec::new());
    let context = film.stage.fixture.app.context();
    let result = job::run(request, &context, &|line: String| {
        lines.lock().unwrap().push(line)
    })
    .map_err(|error| format!("{error:#}"));
    let lines = lines.into_inner().unwrap();
    let app = &mut film.stage.fixture.app;
    app.job.as_mut().expect("the apply is running").started = Instant::now();
    film.shot("y", "confirms, and the job line shows the work");
    for line in lines {
        let app = &mut film.stage.fixture.app;
        app.frame += 3;
        app.on_event(JobEvent::Log(line));
        app.job.as_mut().unwrap().started = Instant::now();
        film.shot("", "each step is logged as it happens");
    }
    film.stage.fixture.app.on_event(JobEvent::Done(result));
    film.stage.fixture.settle();
    film.shot("", "the tools are installed and the dotfiles deployed");
    film.finish(
        "apply",
        "Applying tool changes from the To do tab: a asks first, y confirms, the job line follows the work, and the list empties",
    )
}

fn filter() -> Picture {
    let mut film = Film::new(Stage::new(24));
    film.shot("", "the Tools tab, grouped by status");
    film.key(KeyCode::Char('/'), "/", "starts a filter");
    film.key(KeyCode::Char('g'), "g", "the tree narrows as you type");
    film.key(KeyCode::Char('i'), "i", "groups open to show what matches");
    film.key(KeyCode::Char('t'), "t", "tools and files that match stay");
    film.key(
        KeyCode::Enter,
        "Enter",
        "keeps the filter and returns to the tree",
    );
    film.key(KeyCode::Esc, "Esc", "clears it");
    film.finish(
        "filter",
        "Filtering the Tools tab by typing: the tree narrows to the lines that match, and Esc clears the filter",
    )
}

fn template_preview() -> Picture {
    let mut film = Film::new(Stage::new(26));
    film.key(KeyCode::Char('4'), "4", "shows the Dotfiles tab");
    film.stage.down_to("▸ git");
    film.stage.key(KeyCode::Right);
    film.stage.down_to(".gitconfig");
    film.shot("Down", "a template is previewed as its source");
    film.key(
        KeyCode::Char('v'),
        "v",
        "shows it as it renders on this host",
    );
    film.finish(
        "template-preview",
        "Previewing a template on the Dotfiles tab: v switches from the source to the file as it renders on this host",
    )
}
