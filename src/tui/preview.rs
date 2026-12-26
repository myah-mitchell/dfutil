//! The preview under the detail: a file's text, what a change does to one,
//! or the release notes of a tool's update, with its syntax highlighted in
//! the terminal's own colors.
//!
//! Highlighting is lazy. A [`Preview`] keeps the text and highlights only as
//! far down as it has been asked to show, so opening a long file costs what
//! its first screen costs and scrolling pays for the rest a line at a time.

use super::state::{MASKED, clean};
use crate::config::Workspace;
use crate::deploy::template::{self, Vars};
use crate::deploy::{Change, Edited, Entry, Item, takes_a_secret};
use crate::remote::ReleaseNote;
use crate::state::DeployState;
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
/// How many unchanged lines a change shows on each side of what changed.
const CONTEXT: usize = 3;
/// The longest a change is compared for. Past it, the comparison settles
/// for a coarser list of what changed.
const COMPARE_FOR: std::time::Duration = std::time::Duration::from_millis(250);
/// What stands in for removed lines that aren't shown.
pub const HIDDEN: &str = "not shown: a secret's value may be among them";

/// Which lines of a change are counted in place of shown.
#[derive(Clone, Copy, Default)]
pub struct Hide<'a> {
    /// Every removed line.
    pub removed: bool,
    /// The lines added where a removed line this holds for was.
    pub added_for: Option<&'a dyn Fn(&str) -> bool>,
}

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
    /// The text lists what changes in a document, and isn't one: its
    /// lines have no numbers of their own.
    pub changes: bool,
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
            changes: false,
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

    /// What a change does to the document called `name`: the lines that
    /// change, each with a few of those around it, a removed line behind a
    /// `-` and an added one behind a `+`. With no `before` there is no
    /// document yet, and the new one is shown whole, in its own syntax.
    /// The lines `hide` names are counted and not shown.
    pub fn change(name: &str, before: Option<&str>, after: Option<&str>, hide: Hide) -> Self {
        let (before, after) = match (before, after) {
            (None, None) => return Self::note("There is nothing to show for this change."),
            (None, Some(after)) => return Self::new(name, after),
            (Some(before), after) => (before, after.unwrap_or_default()),
        };
        if before == after {
            return Self::note("The text stays as it is. Only the link changes.");
        }
        let diff = similar::TextDiff::configure()
            .timeout(COMPARE_FOR)
            .diff_lines(before, after);
        let mut lines: Vec<String> = Vec::new();
        for hunk in diff.unified_diff().context_radius(CONTEXT).iter_hunks() {
            lines.push(hunk.header().to_string());
            let operations = hunk.ops();
            let unchanged =
                |operation: &similar::DiffOp| operation.tag() == similar::DiffTag::Equal;
            let mut next = 0;
            while next < operations.len() {
                // The operations with no unchanged line between them are
                // one change: what it removes, then what it adds.
                let same = unchanged(&operations[next]);
                let rest = operations[next..].iter();
                let length = rest
                    .take_while(|operation| unchanged(operation) == same)
                    .count();
                let run = &operations[next..next + length];
                next += length;
                let changes = || {
                    let operations = run.iter();
                    operations.flat_map(|operation| diff.iter_changes(operation))
                };
                let removed: usize = run
                    .iter()
                    .map(|operation| operation.old_range().len())
                    .sum();
                let added: usize = run
                    .iter()
                    .map(|operation| operation.new_range().len())
                    .sum();
                let hide_removed = !same && hide.removed && removed > 0;
                let hide_added = !same
                    && added > 0
                    && hide.added_for.is_some_and(|holds| {
                        changes().any(|change| {
                            change.tag() == similar::ChangeTag::Delete && holds(change.value())
                        })
                    });
                if hide_removed {
                    lines.push(format!("-{removed} line(s) {HIDDEN}"));
                }
                for change in changes() {
                    let sign = match change.tag() {
                        similar::ChangeTag::Delete if hide_removed => continue,
                        similar::ChangeTag::Insert if hide_added => continue,
                        similar::ChangeTag::Delete => '-',
                        similar::ChangeTag::Insert => '+',
                        similar::ChangeTag::Equal => ' ',
                    };
                    let text = change.value().trim_end_matches(['\n', '\r']);
                    lines.push(format!("{sign}{text}"));
                }
                if hide_added {
                    lines.push(format!("+{added} line(s) {HIDDEN}"));
                }
            }
        }
        let mut preview = Self::new("changes.diff", &lines.join("\n"));
        preview.changes = true;
        preview
    }

    /// A preview with nothing to show but the reason why.
    pub fn note(note: impl Into<String>) -> Self {
        let mut preview = Self::new("", "");
        preview.note = Some(clean(&note.into()));
        preview
    }

    /// Notes that the text was read only as far as [`MAX_BYTES`], unless
    /// there is something else to say about it.
    fn say_cut(&mut self) {
        if self.note.is_none() {
            self.note = Some(format!("the first {} KiB", MAX_BYTES / 1024));
        }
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
    let (text, cut) = match source_text(entry, root, vars) {
        Ok(read) => read,
        Err(reason) => return Preview::note(reason),
    };
    let mut preview = Preview::new(&file_name(entry), &text);
    if cut {
        preview.say_cut();
    }
    preview
}

/// The name a package file's syntax follows from.
fn file_name(entry: &Entry) -> String {
    let name = entry.relative.file_name();
    name.map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The text of a package file as [`load`] shows it, and whether it was cut
/// short, or the reason there is none to show.
fn source_text(
    entry: &Entry,
    root: Option<&Path>,
    vars: Option<&Result<Vars, String>>,
) -> Result<(String, bool), String> {
    if let Ok(file) = std::fs::canonicalize(&entry.source) {
        let root = root.and_then(|root| std::fs::canonicalize(root).ok());
        if !root.is_some_and(|root| file.starts_with(root)) {
            return Err(
                "This file is a link to somewhere outside its repo, so it isn't previewed.".into(),
            );
        }
    }
    let (text, cut) = read(&entry.source)?;
    let Some(vars) = vars else {
        return Ok((text, cut));
    };
    let label = entry.relative.display().to_string();
    vars.clone()
        .and_then(|vars| {
            template::render(&text, &vars, &label).map_err(|error| format!("{error:#}"))
        })
        .map(|text| (text, cut))
        .map_err(|error| format!("This template doesn't render: {error}"))
}

/// Whether `path` leads to a file under one of the content repos.
fn in_a_repo(workspace: &Workspace, path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|file| {
        workspace
            .roots
            .iter()
            .any(|root| std::fs::canonicalize(&root.path).is_ok_and(|root| file.starts_with(root)))
    })
}

/// `text` with the value of every secret variable replaced by [`MASKED`].
/// Without the variables there is no telling what to replace, and nothing
/// is shown.
fn mask(workspace: &Workspace, text: String) -> Result<String, String> {
    let vars = template::workspace_vars(workspace)
        .map_err(|error| format!("The variables can't be read, so this isn't shown: {error:#}"))?;
    let secrets = workspace.config.vars.iter();
    let secrets = secrets.filter(|(_, definition)| definition.is_secret());
    let mut values: Vec<&String> = secrets
        .filter_map(|(name, _)| vars.get(name).filter(|value| !value.is_empty()))
        .collect();
    // The longest first: a value inside another would leave the rest of
    // the longer one in place.
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    let mut text = text;
    for value in values {
        text = text.replace(value.as_str(), MASKED);
    }
    Ok(text)
}

/// What is at a deploy's target today, the "before" of a change.
struct Standing {
    text: String,
    /// The text was cut short.
    cut: bool,
    /// Its lines are kept off the screen.
    hide: bool,
    /// A file of the user's own: not a link, and not a rendered copy.
    own: bool,
}

/// What is at a deploy's target today. `None` when nothing is there, or a
/// link that leads nowhere.
///
/// A link is followed only into the rendered directory or a content repo.
/// One to anywhere else can point at anything the user can read, and a
/// change is shown without being asked for. The lines of a rendered copy,
/// reached by a link or named itself, are kept off the screen unless the
/// deploy state says no secret went into it. So are those of a file
/// standing where the state says a copy a secret may be in was linked:
/// what replaced the link was most likely written from the copy.
fn at_target(
    workspace: &Workspace,
    state: &DeployState,
    target: &Path,
) -> Result<Option<Standing>, String> {
    let metadata = match std::fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("What is there now can't be read: {error}")),
    };
    let link = metadata.file_type().is_symlink();
    let file = match std::fs::canonicalize(target) {
        Ok(file) => file,
        Err(_) if link => return Ok(None),
        Err(error) => return Err(format!("What is there now can't be read: {error}")),
    };
    let standing = |hide: bool, own: bool| {
        let (text, cut) = read(&file)?;
        Ok(Some(Standing {
            text,
            cut,
            hide,
            own,
        }))
    };
    let copies = || {
        state
            .links
            .values()
            .filter_map(|record| record.rendered.as_ref())
    };
    let rendered = std::fs::canonicalize(&workspace.paths.rendered_dir);
    if rendered.is_ok_and(|rendered| file.starts_with(rendered)) {
        let plain = copies()
            .filter(|copy| std::fs::canonicalize(&copy.output).is_ok_and(|copy| copy == file))
            .map(|copy| copy.secret)
            .reduce(|left, right| if left == right { left } else { None })
            .flatten()
            == Some(false);
        return standing(!plain, false);
    }
    if !link {
        let record = state.links.get(target);
        let copy = record.and_then(|record| record.rendered.as_ref());
        return standing(copy.is_some_and(|copy| copy.secret != Some(false)), true);
    }
    if in_a_repo(workspace, &file) {
        return standing(false, false);
    }
    Err(
        "A link to somewhere outside the repos is in the way, so what it leads to isn't shown."
            .into(),
    )
}

/// What a deploy would do to the document at `item`'s target: see
/// [`Preview::change`]. `entry` is the package file that deploys there, if
/// this host has one, and `vars` are the variables a template renders
/// with, every secret's value already replaced.
///
/// No secret's value is shown. The new text of a template is rendered with
/// `vars`, and every secret's value is replaced in the text on both sides.
/// Since a secret may have had another value when the text at the target
/// was written, its removed lines are also kept off the screen where
/// [`at_target`] says so, and where a template that uses a secret deploys.
pub fn load_change(
    workspace: &Workspace,
    state: &DeployState,
    item: &Item,
    entry: Option<&Entry>,
    vars: &Result<Vars, String>,
) -> Preview {
    deploy_change(workspace, state, item, entry, vars).unwrap_or_else(Preview::note)
}

fn deploy_change(
    workspace: &Workspace,
    state: &DeployState,
    item: &Item,
    entry: Option<&Entry>,
    vars: &Result<Vars, String>,
) -> Result<Preview, String> {
    let before = at_target(workspace, state, &item.target)?;
    if item.change == Change::Pruned {
        let Some(before) = before else {
            return Err("This link leads nowhere any more. Deploy removes it.".into());
        };
        if before.own {
            return Err("The file there isn't a link of dfutil's. Deploy leaves it alone.".into());
        }
        let hide = Hide {
            removed: before.hide,
            ..Hide::default()
        };
        let mut preview = Preview::change("", Some(&mask(workspace, before.text)?), None, hide);
        if before.cut {
            preview.say_cut();
        }
        return Ok(preview);
    }
    let entry = entry.ok_or("The file that deploys here isn't in a package of this host.")?;
    let root = workspace.roots.iter().find(|root| root.name == entry.root);
    let (after, cut_after) = source_text(
        entry,
        root.map(|root| root.path.as_path()),
        entry.template.then_some(vars),
    )?;
    let after = mask(workspace, after)?;
    // A template that takes a secret deploys where the secret already is.
    // One too long to read whole is taken to.
    let takes_a_secret = entry.template
        && read(&entry.source).is_ok_and(|(text, cut)| cut || takes_a_secret(workspace, &text));
    let mut cut = cut_after;
    let mut hide = Hide::default();
    let before = match before {
        Some(before) => {
            cut |= before.cut;
            hide.removed = before.hide || takes_a_secret;
            Some(mask(workspace, before.text)?)
        }
        None => None,
    };
    let mut preview = Preview::change(&file_name(entry), before.as_deref(), Some(&after), hide);
    if cut {
        preview.say_cut();
    }
    Ok(preview)
}

/// What capturing `edit` would do to its template: see [`Preview::change`].
///
/// An edit to a line that renders a secret may be the secret's next value,
/// which nothing knows to replace, so what stands in place of a template
/// line that names a secret is counted and not shown.
pub fn load_capture(workspace: &Workspace, edit: &Edited) -> Preview {
    capture_change(workspace, edit).unwrap_or_else(Preview::note)
}

fn capture_change(workspace: &Workspace, edit: &Edited) -> Result<Preview, String> {
    if let Some(problem) = &edit.problem {
        return Err(format!("This edit can't be captured: {problem}"));
    }
    let captured = edit.captured.clone();
    let captured = captured.ok_or("There is nothing to capture from this file.")?;
    if !in_a_repo(workspace, &edit.template) {
        return Err("The template isn't in a content repo, so it isn't shown.".into());
    }
    let (template, cut) = read(&edit.template)?;
    let name = edit.template.file_name().unwrap_or_default();
    let name = name.to_string_lossy();
    let names_a_secret = |line: &str| takes_a_secret(workspace, line);
    let mut preview = Preview::change(
        name.trim_end_matches(".tmpl"),
        Some(&mask(workspace, template)?),
        Some(&mask(workspace, captured)?),
        Hide {
            removed: false,
            added_for: Some(&names_a_secret),
        },
    );
    if cut {
        preview.say_cut();
    }
    Ok(preview)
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
