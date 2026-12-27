//! Terminal UI: a full-screen view of tabs, a tree, and a detail pane over the
//! same [`Session`] API the CLI uses.
//!
//! The pieces are split so none of the logic needs a terminal to be tested:
//! [`App`] holds state and turns keys and job messages into state changes,
//! [`ui::draw`] renders an `&App`, [`job`] runs the slow work on a worker
//! thread, and `run` below is the thin event loop gluing them together.

mod app;
#[cfg(test)]
pub(crate) mod images;
mod input;
mod job;
mod mouse;
mod preview;
mod state;
#[cfg(test)]
mod tests;
mod ui;

pub use app::{App, Effect};
pub use job::{JobEvent, JobRequest};

use crate::ops::Session;
use anyhow::{Context, Result};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

/// Opens the UI on `session` and runs until the user quits.
pub fn run(session: Session) -> Result<()> {
    let mut app = App::new(session);
    let (sender, receiver) = mpsc::channel();
    let mut terminal =
        ratatui::try_init().context("starting the terminal UI (is stdout a terminal?)")?;
    // `try_init` made the panic hook restore the terminal. A panic on a worker
    // thread is caught and reported as a failed job, so it must not tear the
    // screen down; leave the hook to every other thread.
    let restoring = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() != Some(job::JOB_THREAD) {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
            restoring(info);
        }
    }));
    let result = execute!(std::io::stdout(), EnableMouseCapture)
        .context("turning on mouse reporting")
        .and_then(|()| event_loop(&mut terminal, &mut app, &sender, &receiver));
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    drop(std::panic::take_hook());
    result
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    sender: &Sender<JobEvent>,
    receiver: &Receiver<JobEvent>,
) -> Result<()> {
    let start = |request: JobRequest, app: &App| {
        job::spawn(request, app.context(), sender.clone());
    };
    loop {
        if let Effect::Start(request) = app.pump() {
            start(request, app);
        }
        terminal.draw(|frame| ui::draw(frame, app))?;
        if event::poll(Duration::from_millis(100))? {
            let effect = match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => app.handle_key(key),
                Event::Mouse(mouse) => app.handle_mouse(mouse),
                _ => Effect::None,
            };
            match effect {
                Effect::Quit => return Ok(()),
                Effect::Start(request) => start(request, app),
                Effect::Edit(path) => {
                    let result = run_editor(terminal, app.editor.as_deref(), &path);
                    app.after_edit(&path, result);
                }
                Effect::None => {}
            }
        }
        while let Ok(event) = receiver.try_recv() {
            app.on_event(event);
        }
        app.frame = app.frame.wrapping_add(1);
    }
}

/// Runs the editor on `path` with the terminal handed back to it: the UI
/// leaves the alternate screen and stops reading the mouse, waits for the
/// editor to exit, then takes the screen back and redraws from scratch.
fn run_editor(
    terminal: &mut DefaultTerminal,
    editor: Option<&str>,
    path: &Path,
) -> Result<(), String> {
    // `$EDITOR` may carry arguments, as in `code --wait`.
    let mut words = editor.unwrap_or_default().split_whitespace();
    let program = words.next().ok_or("no editor is set")?;
    let describe = |error: std::io::Error| error.to_string();
    disable_raw_mode().map_err(describe)?;
    let _ = execute!(std::io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
    let status = Command::new(program).args(words).arg(path).status();
    let restored = enable_raw_mode()
        .and_then(|()| execute!(std::io::stdout(), EnterAlternateScreen, EnableMouseCapture))
        .and_then(|()| terminal.clear());
    let status = status.map_err(|error| format!("running {program}: {error}"))?;
    restored.map_err(describe)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}
