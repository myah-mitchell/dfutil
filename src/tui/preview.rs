//! The preview under the detail: a file's text, or the release notes of a
//! tool's update, with its syntax highlighted in the terminal's own colors.
//!
//! Highlighting is lazy. A [`Preview`] keeps the text and highlights only as
//! far down as it has been asked to show, so opening a long file costs what
//! its first screen costs and scrolling pays for the rest a line at a time.

use super::state::clean;
use crate::deploy::Entry;
use crate::deploy::template::{self, Vars};
use crate::remote::ReleaseNote;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{self, FontStyle, Theme};
use syntect::parsing::SyntaxSet;
use two_face::theme::EmbeddedThemeName;

/// The most of a file a preview reads.
pub const MAX_BYTES: usize = 512 * 1024;
/// The most lines a preview shows.
pub const MAX_LINES: usize = 5000;
/// Longer lines are cut and marked, so one minified line can't stall the
/// highlighter.
pub const MAX_COLUMNS: usize = 400;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// A theme that names the terminal's own sixteen colors in place of fixed
/// ones, so a preview follows the terminal's theme. See [`terminal_color`].
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    two_face::theme::extra()
        .get(EmbeddedThemeName::Ansi)
        .clone()
});

/// The terminal's sixteen colors, by palette index.
const TERMINAL_COLORS: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];

/// How many terminal columns `text` takes: two for a wide character such
/// as an emoji, none for a combining mark.
fn columns(text: &str) -> usize {
    Span::raw(text).width()
}

/// Wraps one line of Markdown to `width` columns. Lines after the first
/// keep the line's indent, and sit under the text of a list item, not
/// under its marker. A word longer than a line is broken, so nothing is
/// lost off the edge. Inside a code fence (`fenced`) the line is broken
/// by columns alone, since its spacing means something.
fn wrap_markdown(line: &str, width: usize, fenced: bool) -> Vec<String> {
    let width = width.max(16);
    if columns(line) <= width {
        return vec![line.to_string()];
    }
    let (first, hanging, words) = if fenced {
        (0, 0, vec![line])
    } else {
        let rest = line.trim_start_matches(' ');
        let indent = line.len() - rest.len();
        let marker = match rest.split_once(' ') {
            Some((first, _)) if matches!(first, "-" | "*" | "+" | ">") => first.len() + 1,
            Some((first, _))
                if first.len() > 1
                    && first.ends_with('.')
                    && first[..first.len() - 1]
                        .bytes()
                        .all(|byte| byte.is_ascii_digit()) =>
            {
                first.len() + 1
            }
            _ => 0,
        };
        // Deep nesting in a narrow pane still leaves room for words.
        (
            indent.min(width / 2),
            (indent + marker).min(width / 2),
            rest.split_whitespace().collect(),
        )
    };
    let mut lines = Vec::new();
    let mut current = " ".repeat(first);
    let mut used = first;
    let mut words_on_line = 0;
    for word in words {
        if words_on_line > 0 && used + 1 + columns(word) > width {
            lines.push(std::mem::replace(&mut current, " ".repeat(hanging)));
            used = hanging;
            words_on_line = 0;
        }
        if words_on_line > 0 {
            current.push(' ');
            used += 1;
        }
        // A word longer than the line goes on across lines.
        for character in word.chars() {
            let wide = columns(character.encode_utf8(&mut [0; 4]));
            if used + wide > width {
                lines.push(std::mem::replace(&mut current, " ".repeat(hanging)));
                used = hanging;
            }
            current.push(character);
            used += wide;
        }
        words_on_line += 1;
    }
    lines.push(current);
    lines
}

/// The text of one file, highlighted as far as it has been shown.
pub struct Preview {
    /// The name of the syntax the text is highlighted as.
    pub syntax: String,
    /// What to say about the text: that it was cut short, or why there is
    /// none to show.
    pub note: Option<String>,
    text: Vec<String>,
    lines: Vec<Line<'static>>,
    highlighter: HighlightLines<'static>,
}

impl std::fmt::Debug for Preview {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Preview")
            .field("syntax", &self.syntax)
            .field("note", &self.note)
            .field("lines", &self.text.len())
            .finish_non_exhaustive()
    }
}

impl Preview {
    /// A preview of `text`, the content of a file called `name`. The syntax
    /// follows from the name, else from the first line, else it is plain
    /// text. Control characters are replaced, so nothing in the file can
    /// reach the terminal as an escape sequence.
    pub fn new(name: &str, text: &str) -> Self {
        let syntaxes = &*SYNTAXES;
        let extension = Path::new(name)
            .extension()
            .map(|extension| extension.to_string_lossy());
        let syntax = syntaxes
            .find_syntax_by_extension(name)
            .or_else(|| {
                extension.and_then(|extension| syntaxes.find_syntax_by_extension(&extension))
            })
            .or_else(|| syntaxes.find_syntax_by_first_line(text.lines().next().unwrap_or_default()))
            .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
        let total = text.lines().count();
        let text: Vec<String> = text
            .lines()
            .take(MAX_LINES)
            .map(|line| {
                let line = clean(line);
                match line.char_indices().nth(MAX_COLUMNS) {
                    // The mark says the line goes on, so a cut is never
                    // mistaken for the line's end.
                    Some((end, _)) => format!("{}…", &line[..end]),
                    None => line,
                }
            })
            .collect();
        let note = if total > MAX_LINES {
            Some(format!("the first {MAX_LINES} of {total} lines"))
        } else if total == 0 {
            Some("This file is empty.".into())
        } else {
            None
        };
        Self {
            syntax: syntax.name.clone(),
            note,
            text,
            lines: Vec::new(),
            highlighter: HighlightLines::new(syntax, &THEME),
        }
    }

    /// The notes of the releases an update brings, newest first, as one
    /// Markdown text: each release under a heading with its tag and the
    /// day it was published, its lines wrapped to `width` columns. The
    /// notes are a stranger's text, and go through the same cleaning as a
    /// file's.
    pub fn release_notes(notes: &[ReleaseNote], width: usize) -> Self {
        let mut lines: Vec<String> = Vec::new();
        for note in notes {
            // More than a preview shows, which says so itself.
            if lines.len() > MAX_LINES {
                break;
            }
            // The day of an RFC 3339 time.
            let day = note.candidate.published_at.as_deref();
            let day = day.and_then(|time| time.get(..10)).unwrap_or_default();
            let heading = format!("# {}  {day}", note.candidate.tag);
            lines.push(heading.trim_end().to_string());
            lines.push(String::new());
            let body = note.body.trim();
            if body.is_empty() {
                lines.push("No notes were published with this release.".into());
            }
            let mut fenced = false;
            for line in body.lines() {
                if line.trim_start().starts_with("```") {
                    fenced = !fenced;
                }
                // Cleaned first, so the wrap measures what is drawn.
                lines.extend(wrap_markdown(&clean(line), width, fenced));
            }
            lines.push(String::new());
        }
        if lines.is_empty() {
            return Self::note("There are no release notes to show.");
        }
        Self::new("notes.md", lines.join("\n").trim_end())
    }

    /// A preview with nothing to show but the reason why.
    pub fn note(note: impl Into<String>) -> Self {
        let mut preview = Self::new("", "");
        preview.note = Some(clean(&note.into()));
        preview
    }

    /// How many lines there are to show.
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// The lines in `range`, highlighting down to its end when no earlier
    /// call went that far.
    pub fn lines(&mut self, range: Range<usize>) -> &[Line<'static>] {
        let end = range.end.min(self.text.len());
        while self.lines.len() < end {
            let text = &self.text[self.lines.len()];
            // The grammars match on line ends, so each line gets its own back.
            let spans = match self
                .highlighter
                .highlight_line(&format!("{text}\n"), &SYNTAXES)
            {
                Ok(pieces) => pieces
                    .into_iter()
                    .map(|(style, piece)| {
                        Span::styled(
                            piece.trim_end_matches('\n').to_string(),
                            terminal_style(style),
                        )
                    })
                    .filter(|span| !span.content.is_empty())
                    .collect(),
                Err(_) => vec![Span::raw(text.clone())],
            };
            self.lines.push(Line::from(spans));
        }
        &self.lines[range.start.min(end)..end]
    }
}

/// The preview of a package file: its source as it is in the repo, or with
/// `vars` the file a template renders to. A template that doesn't render
/// shows the error.
///
/// A file that is a link out of its content repo, `root`, isn't read. Such a
/// link can point at anything the user can read, a private key say, and a
/// preview appears without being asked for.
pub fn load(entry: &Entry, root: Option<&Path>, vars: Option<&Result<Vars, String>>) -> Preview {
    if let Ok(file) = std::fs::canonicalize(&entry.source) {
        let root = root.and_then(|root| std::fs::canonicalize(root).ok());
        if !root.is_some_and(|root| file.starts_with(root)) {
            return Preview::note(
                "This file is a link to somewhere outside its repo, so it isn't previewed.",
            );
        }
    }
    let (text, cut) = match read(&entry.source) {
        Ok(read) => read,
        Err(reason) => return Preview::note(reason),
    };
    let text = match vars {
        None => text,
        Some(vars) => {
            let label = entry.relative.display().to_string();
            let rendered = vars.clone().and_then(|vars| {
                template::render(&text, &vars, &label).map_err(|error| format!("{error:#}"))
            });
            match rendered {
                Ok(text) => text,
                Err(error) => {
                    return Preview::note(format!("This template doesn't render: {error}"));
                }
            }
        }
    };
    let name = entry
        .relative
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let mut preview = Preview::new(&name, &text);
    if cut && preview.note.is_none() {
        preview.note = Some(format!("the first {} KiB", MAX_BYTES / 1024));
    }
    preview
}

/// Reads a file for a preview: its text, and whether it was cut at
/// [`MAX_BYTES`], which it is at the end of a line. A file that can't be
/// read, or that isn't text, gives the reason to show in its place.
fn read(path: &Path) -> Result<(String, bool), String> {
    let unreadable = |error| format!("This file can't be read: {error}");
    // Opening anything else, a named pipe for one, could wait forever.
    if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err("This isn't a regular file, so there is nothing to preview.".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(unreadable)?;
    let cut = bytes.len() > MAX_BYTES;
    if cut {
        bytes.truncate(MAX_BYTES);
        let line_end = bytes.iter().rposition(|byte| *byte == b'\n');
        bytes.truncate(line_end.map_or(MAX_BYTES, |position| position + 1));
    }
    if bytes.contains(&0) {
        return Err("This file isn't text, so there is nothing to preview.".into());
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), cut))
}

fn terminal_style(style: highlighting::Style) -> Style {
    let mut out = Style::default().fg(terminal_color(style.foreground));
    for (font, modifier) in [
        (FontStyle::BOLD, Modifier::BOLD),
        (FontStyle::ITALIC, Modifier::ITALIC),
        (FontStyle::UNDERLINE, Modifier::UNDERLINED),
    ] {
        if style.font_style.contains(font) {
            out = out.add_modifier(modifier);
        }
    }
    out
}

/// The terminal color a color of the [`THEME`] stands for. That theme puts
/// a palette index in the red channel and marks it with an alpha of zero;
/// every other color means the terminal's default.
fn terminal_color(color: highlighting::Color) -> Color {
    match TERMINAL_COLORS.get(color.r as usize) {
        Some(terminal) if color.a == 0 => *terminal,
        _ => Color::Reset,
    }
}
