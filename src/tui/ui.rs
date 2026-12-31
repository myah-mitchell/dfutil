//! Rendering. Every draw also refills the app's hit map, so a mouse click
//! lands on whatever the last frame showed at that cell.

use super::app::{
    App, Button, ChangeLine, Confirm, Lower, Menu, Modal, Tone, change_verb, plan_lines,
};
use super::input::{FieldKind, Form, Input};
use super::mouse::{Hit, Scroll};
use super::state::*;
use crate::config::{ProblemKind, VarDef};
use crate::deploy::{Change, Entry};
use crate::plan::ToolRow;
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Position;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use std::collections::BTreeSet;
use std::path::Path;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ACCENT: Color = Color::Magenta;
/// Below this width the detail pane goes under the tree instead of beside it.
const SIDE_BY_SIDE: u16 = 90;

fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

fn dim() -> Style {
    Style::default().add_modifier(Modifier::DIM)
}

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

fn accent() -> Style {
    fg(ACCENT).add_modifier(Modifier::BOLD)
}

/// The highlighted row of a list: a bar across the row when its pane has
/// the arrow keys, bold text when it doesn't.
fn cursor_style(focused: bool) -> Style {
    if focused {
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD)
    } else {
        bold()
    }
}

fn pill(text: &str, color: Color) -> Span<'static> {
    Span::styled(
        format!(" {text} "),
        Style::default()
            .fg(Color::Black)
            .bg(color)
            .add_modifier(Modifier::BOLD),
    )
}

fn status_color(status: Status) -> Color {
    match status {
        Status::Current => Color::Green,
        Status::Upgrade => Color::Yellow,
        Status::Install | Status::Reinstall => Color::Blue,
        Status::Remove | Status::Failed => Color::Red,
        Status::Held => Color::Cyan,
        Status::Off => Color::Gray,
    }
}

fn status_style(status: Status) -> Style {
    if status == Status::Off {
        dim()
    } else {
        fg(status_color(status))
    }
}

fn width_of(spans: &[Span]) -> u16 {
    spans.iter().map(|span| span.width() as u16).sum()
}

/// Cuts `text` to `max` columns, ending with `…` when it was cut.
fn fit(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Word-wraps prose to `width` columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let needed =
                line.chars().count() + usize::from(!line.is_empty()) + word.chars().count();
            if needed > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

fn tilde(home: &Path, path: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(relative) => format!("~/{}", relative.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The frame of the left pane: its title, then a summary of what it holds.
fn pane_block(app: &App, title: &str, extra: Vec<Span<'static>>) -> Block<'static> {
    let focused = !app.detail_focus;
    let mut title = vec![
        Span::raw(" "),
        Span::styled(
            title.to_string(),
            if focused { bold() } else { Style::default() },
        ),
        Span::raw(" "),
    ];
    if !extra.is_empty() {
        title.extend(extra);
        title.push(Span::raw(" "));
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if focused {
            fg(ACCENT)
        } else {
            fg(Color::DarkGray)
        })
        .title(Line::from(title))
}

// ----- frame ----------------------------------------------------------------

pub fn draw(frame: &mut Frame, app: &App) {
    app.hits.clear();
    let area = frame.area();
    if area.width < 30 || area.height < 8 {
        frame.render_widget(
            Paragraph::new("dfutil needs a terminal of at least 30x8"),
            area,
        );
        return;
    }
    let [tabs, body, strip, hints] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_tabs(frame, tabs, app);
    let [left, detail] = if body.width >= SIDE_BY_SIDE {
        let left = (body.width * 42 / 100)
            .clamp(44, 70)
            .min(body.width.saturating_sub(30));
        Layout::horizontal([Constraint::Length(left), Constraint::Min(20)]).areas(body)
    } else {
        let detail_height = (body.height * 2 / 5).max(6);
        Layout::vertical([Constraint::Min(6), Constraint::Length(detail_height)]).areas(body)
    };
    if app.tab == Tab::Todo {
        draw_todo(frame, left, app);
    } else {
        draw_tree(frame, left, app);
    }
    draw_detail(frame, detail, app);
    draw_strip(frame, strip, app);
    draw_hints(frame, hints, app);

    if let Some(modal) = &app.modal {
        // Only the dialog is clickable while one is open.
        app.hits.clear();
        app.hits.add(area, Hit::Backdrop);
        match modal {
            Modal::Help { scroll } => draw_help(frame, area, app, *scroll),
            Modal::Log { scroll } => draw_log(frame, area, app, *scroll),
            Modal::Confirm(confirm) => draw_confirm(frame, area, app, confirm),
            Modal::Form(form) => draw_form(frame, area, app, form),
            Modal::Fonts(picker) => draw_fonts(frame, area, app, picker),
            Modal::Menu(menu) => draw_menu(frame, area, app, menu),
        }
    }
}

/// Lays out spans left to right on one line, registering each clickable run.
struct Row<'a> {
    app: &'a App,
    area: Rect,
    spans: Vec<Span<'static>>,
    x: u16,
}

impl<'a> Row<'a> {
    fn new(app: &'a App, area: Rect) -> Self {
        Self {
            app,
            area,
            spans: Vec::new(),
            x: area.x,
        }
    }

    fn room(&self) -> u16 {
        (self.area.x + self.area.width).saturating_sub(self.x)
    }

    /// Adds spans as one unit, clickable as `hit`; false when they don't fit.
    fn push(&mut self, spans: Vec<Span<'static>>, hit: Option<Hit>) -> bool {
        let width = width_of(&spans);
        if width > self.room() {
            return false;
        }
        if let Some(hit) = hit {
            self.app
                .hits
                .add(Rect::new(self.x, self.area.y, width, 1), hit);
        }
        self.x += width;
        self.spans.extend(spans);
        true
    }

    /// Adds spans flush with the right edge, if they fit.
    fn push_right(&mut self, spans: Vec<Span<'static>>, hit: Option<Hit>) {
        let width = width_of(&spans);
        if width > self.room() {
            return;
        }
        let gap = self.room() - width;
        self.push(vec![Span::raw(" ".repeat(gap as usize))], None);
        self.push(spans, hit);
    }

    fn render(self, frame: &mut Frame) {
        frame.render_widget(Paragraph::new(Line::from(self.spans)), self.area);
    }
}

// ----- tabs -----------------------------------------------------------------

fn draw_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let label = |tab: Tab, digits: bool| -> Vec<Span<'static>> {
        let selected = app.tab == tab;
        let style = if selected {
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let aside = |color: Style| if selected { style } else { color };
        let mut spans = vec![Span::styled(" ", style)];
        if digits {
            spans.push(Span::styled(format!("{} ", tab.index() + 1), aside(dim())));
        }
        spans.push(Span::styled(tab.title(), style));
        let count = app.tab_count(tab);
        if count > 0 {
            spans.push(Span::styled(format!(" {count}"), aside(fg(Color::Yellow))));
        }
        spans.push(Span::styled(" ", style));
        spans
    };
    // A narrow terminal drops the digits that pick a tab, then the gaps
    // between the tabs, so that every tab stays on screen.
    let width = |digits: bool, gap: u16| -> u16 {
        Tab::ALL
            .into_iter()
            .map(|tab| width_of(&label(tab, digits)) + gap)
            .sum()
    };
    // The program's name leads the row, in the accent color with no bar
    // behind it: the bar marks the selected tab alone. In a narrow terminal
    // the tabs give up their digits to keep it, and it goes before the gaps
    // close.
    let name = vec![Span::styled(" dfutil ", accent()), Span::raw(" ")];
    let named = width(false, 1) + width_of(&name) <= area.width;
    let taken = if named { width_of(&name) } else { 0 };
    let digits = width(true, 1) + taken <= area.width;
    let gap = digits || width(false, 1) <= area.width;
    let mut row = Row::new(app, area);
    if named {
        row.push(name, None);
    }
    for tab in Tab::ALL {
        if !row.push(label(tab, digits), Some(Hit::Tab(tab))) {
            break;
        }
        if gap {
            row.push(vec![Span::raw(" ")], None);
        }
    }

    // What room the tabs leave goes to the palette switch and the help key,
    // flush right. The palette goes first when both don't fit.
    let help = vec![Span::styled("?", accent()), Span::styled(" help ", dim())];
    let palette = app.session.workspace.palette_name().map(|name| {
        vec![
            Span::styled("palette ", dim()),
            Span::styled(clean(name), fg(ACCENT)),
            Span::styled(" ▾  ", dim()),
        ]
    });
    if let Some(palette) = palette
        && let Some(gap) = row.room().checked_sub(width_of(&palette) + width_of(&help))
    {
        row.push(vec![Span::raw(" ".repeat(gap as usize))], None);
        row.push(palette, Some(Hit::Palette));
    }
    row.push_right(help, Some(Hit::Key(KeyCode::Char('?'))));
    row.render(frame);
}

// ----- tree -----------------------------------------------------------------

/// Pads a highlighted line so the cursor bar spans the whole row.
fn highlight(line: Line<'static>, focused: bool, width: usize) -> Line<'static> {
    let style = cursor_style(focused);
    let mut line = line.patch_style(style);
    let used = line.width();
    if used < width {
        line.spans
            .push(Span::styled(" ".repeat(width - used), style));
    }
    line
}

/// Styles one list line: the cursor bar on the selected line, an underline
/// on the one under the mouse pointer. `row` is where the line is drawn.
fn list_line(
    app: &App,
    line: Line<'static>,
    row: Rect,
    selected: bool,
    focused: bool,
) -> Line<'static> {
    if selected {
        highlight(line, focused, row.width as usize)
    } else if app.modal.is_none()
        && app
            .hover
            .is_some_and(|(column, y)| row.contains(Position::new(column, y)))
    {
        line.patch_style(Style::default().add_modifier(Modifier::UNDERLINED))
    } else {
        line
    }
}

/// Draws a scrollbar on `track` when `len` lines don't fit in it, with the
/// thumb at `position`, and registers the track for clicks and drags.
fn draw_scrollbar(
    frame: &mut Frame,
    app: &App,
    track: Rect,
    target: Scroll,
    len: usize,
    position: usize,
) {
    let height = track.height as usize;
    if len <= height || height == 0 {
        return;
    }
    let focused = match target {
        Scroll::Tree => !app.detail_focus,
        Scroll::Detail => app.detail_focus,
    };
    // No arrows at the ends, so the whole track maps onto the content.
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(None)
        .thumb_symbol("┃")
        .thumb_style(if focused { fg(ACCENT) } else { fg(Color::Gray) });
    let mut state = ScrollbarState::new(len)
        .viewport_content_length(height)
        .position(position);
    frame.render_stateful_widget(bar, track, &mut state);
    app.hits.add(track, Hit::Scrollbar(target));
}

/// The right border beside a list's rows, where its scrollbar goes.
fn track_of(list: Rect) -> Rect {
    Rect::new(list.right(), list.y, 1, list.height)
}

/// What an area holds, in a few words, for the frame of its tab.
fn area_summary(app: &App, panel: Panel) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    match panel {
        Panel::Tools => match &app.tools.plan {
            Some(plan) => {
                spans.push(Span::styled(format!("{} tool(s)", plan.rows.len()), dim()));
                let changes = plan.changes().count();
                if changes > 0 {
                    spans.push(Span::styled(
                        format!("  {changes} to apply"),
                        fg(Color::Yellow),
                    ));
                }
                if !app.tools.marked.is_empty() {
                    spans.push(Span::styled(
                        format!("  {} marked", app.tools.marked.len()),
                        fg(ACCENT),
                    ));
                }
            }
            None if app.tools.error.is_some() => {
                spans.push(Span::styled("lookup failed", fg(Color::Red)));
            }
            None => spans.push(Span::styled("looking up...", dim())),
        },
        Panel::Presets => {
            let on = app.session.workspace.host.presets.len();
            let total = app.preset_names().len();
            spans.push(Span::styled(format!("{on} of {total} on"), dim()));
        }
        Panel::Dotfiles => match &app.dotfiles.items {
            None => spans.push(Span::styled("checking...", dim())),
            Some(_) => {
                let pending = app.dotfiles.pending();
                if pending > 0 {
                    spans.push(Span::styled(
                        format!("{pending} to deploy"),
                        fg(Color::Blue),
                    ));
                } else {
                    spans.push(Span::styled("deployed", fg(Color::Green)));
                }
                if !app.dotfiles.edited.is_empty() {
                    spans.push(Span::styled(
                        format!("  {} edited", app.dotfiles.edited.len()),
                        fg(Color::Yellow),
                    ));
                }
            }
        },
        Panel::Settings => {
            match &app.repos.data {
                None => spans.push(Span::styled("checking the repos...", dim())),
                Some(_) => {
                    let down = app.repos.incoming_commits();
                    if down > 0 {
                        spans.push(Span::styled(format!("↓{down} incoming"), fg(Color::Blue)));
                    }
                }
            }
            let unset = unset_vars(app);
            if unset > 0 {
                spans.push(Span::styled(
                    format!("  {unset} variable(s) need a value"),
                    fg(Color::Yellow),
                ));
            }
        }
    }
    spans
}

/// How many template variables have neither a value on this host nor a
/// default.
fn unset_vars(app: &App) -> usize {
    let workspace = &app.session.workspace;
    workspace
        .config
        .vars
        .iter()
        .filter(|(name, definition)| {
            !workspace.host.vars.contains_key(*name) && definition.default_value().is_none()
        })
        .count()
}

/// The row above the tree: how the tools are grouped, on their tab, and
/// the filter.
fn draw_tree_bar(frame: &mut Frame, area: Rect, app: &App) {
    let mut row = Row::new(app, area);
    if app.tab == Tab::Tools {
        row.push(vec![Span::styled("group ", dim())], None);
        for grouping in Grouping::ALL {
            let style = if grouping == app.tools.grouping {
                Style::default()
                    .fg(Color::Black)
                    .bg(ACCENT)
                    .add_modifier(Modifier::BOLD)
            } else {
                dim()
            };
            row.push(
                vec![Span::styled(format!(" {} ", grouping.label()), style)],
                Some(Hit::Grouping(grouping)),
            );
        }
        row.push(vec![Span::raw("  ")], None);
    }
    let filter: Vec<Span<'static>> = if app.filtering {
        let mut spans = vec![Span::styled("/", accent())];
        spans.extend(input_spans(&app.filter, true, false));
        spans
    } else if !app.filter.is_empty() {
        vec![Span::styled(
            format!("/{}", clean(app.filter.text())),
            fg(Color::Yellow),
        )]
    } else {
        vec![Span::styled("/ filter", dim())]
    };
    row.push(filter, Some(Hit::Filter));
    row.render(frame);
}

/// What a tab says in place of a tree with no lines.
fn empty_message(app: &App, panel: Panel) -> Line<'static> {
    if panel == Panel::Tools && app.tools.plan.is_none() {
        return match &app.tools.error {
            Some(error) => Line::styled(
                format!("Version lookup failed: {}  (R retries)", clean(error)),
                fg(Color::Red),
            ),
            None => Line::styled("Looking up tool versions...", dim()),
        };
    }
    let text = match (panel, app.filter.is_empty()) {
        (Panel::Tools, true) => "This config defines no tools. Press n to add one.",
        (Panel::Tools, false) => "No tool or dotfile matches the filter. Esc clears it.",
        (Panel::Presets, true) => "This config defines no presets.",
        (Panel::Presets, false) => "No preset matches the filter. Esc clears it.",
        (Panel::Dotfiles, true) => "Nothing to show.",
        (Panel::Dotfiles, false) => "No dotfile matches the filter. Esc clears it.",
        (Panel::Settings, _) => "No setting matches the filter. Esc clears it.",
    };
    Line::styled(text, dim())
}

/// Every area's lines, built once for a frame.
struct Lists {
    tools: Vec<ToolItem>,
    tool_depths: Vec<usize>,
    presets: Vec<PresetItem>,
    preset_depths: Vec<usize>,
    dots: Vec<DotRow>,
    dot_depths: Vec<usize>,
    settings: Vec<SettingsRow>,
    settings_depths: Vec<usize>,
    active: BTreeSet<String>,
}

impl Lists {
    fn new(app: &App) -> Self {
        let tools = app.tool_items();
        let presets = app.preset_items();
        let dots = app.dot_rows();
        let settings = app.settings_rows();
        let lift = app.tools.grouping.lift();
        Self {
            tool_depths: tools.iter().map(|item| item.depth() - lift).collect(),
            preset_depths: presets.iter().map(PresetItem::depth).collect(),
            dot_depths: dots.iter().map(DotRow::depth).collect(),
            tools,
            presets,
            dots,
            settings_depths: settings.iter().map(SettingsRow::depth).collect(),
            settings,
            active: app.active_presets(),
        }
    }
}

fn draw_tree(frame: &mut Frame, area: Rect, app: &App) {
    // The To do tab draws its own list.
    let Some(panel) = app.tab.panel() else {
        return;
    };
    let block = pane_block(app, app.tab.title(), area_summary(app, panel));
    let inner = block.inner(area);
    app.hits.add(area, Hit::Tree);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let [bar, list] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    draw_tree_bar(frame, bar, app);
    if list.height == 0 {
        return;
    }
    let len = app.panel_len(panel);
    if len == 0 {
        let text = empty_message(app, panel);
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), list);
        return;
    }
    let lists = Lists::new(app);
    let cursor = app.panel_cursor(panel).min(len - 1);
    let range = app.tree.window_at(cursor, list.height as usize, len);
    let mut lines = Vec::new();
    for (line, index) in range.enumerate() {
        let row = Rect::new(list.x, list.y + line as u16, list.width, 1);
        let out = tree_line(app, &lists, panel, index, row);
        lines.push(list_line(app, out, row, index == cursor, !app.detail_focus));
    }
    frame.render_widget(Paragraph::new(lines), list);
    draw_scrollbar(frame, app, track_of(list), Scroll::Tree, len, cursor);
}

/// Line `index` of an area's tree, drawn on `row`, with the clicks it
/// takes.
fn tree_line(app: &App, lists: &Lists, panel: Panel, index: usize, row: Rect) -> Line<'static> {
    match panel {
        Panel::Tools => {
            app.hits.add(row, Hit::ToolItem(index));
            tool_tree_line(app, lists, index, row)
        }
        Panel::Presets => {
            app.hits.add(row, Hit::Preset(index));
            let item = &lists.presets[index];
            // The arrow and the box of a preset take their own clicks.
            if matches!(item, PresetItem::Preset { .. }) && row.width >= 5 {
                app.hits
                    .add(Rect::new(row.x, row.y, 2, 1), Hit::PresetOpen(index));
                app.hits
                    .add(Rect::new(row.x + 2, row.y, 3, 1), Hit::PresetToggle(index));
            }
            let guide = tree_guide(&lists.preset_depths, index);
            preset_line(app, item, guide, &lists.active)
        }
        Panel::Dotfiles => {
            app.hits.add(row, Hit::DotRow(index));
            let guide = tree_guide(&lists.dot_depths, index);
            dot_line(app, &lists.dots[index], &guide, row.width as usize)
        }
        Panel::Settings => {
            app.hits.add(row, Hit::SettingsRow(index));
            let guide = tree_guide(&lists.settings_depths, index);
            settings_line(app, &lists.settings[index], guide, row.width as usize)
        }
    }
}

/// A line of the Settings tab: a section, or under its guide a repo, an
/// option, or a template variable.
fn settings_line(app: &App, row: &SettingsRow, guide: String, width: usize) -> Line<'static> {
    let room = width.saturating_sub(guide.chars().count());
    let line = match row {
        SettingsRow::Section {
            section,
            count,
            open,
            ..
        } => {
            return Line::from(vec![
                Span::styled(if *open { "▾ " } else { "▸ " }, dim()),
                Span::styled(section.title(), bold()),
                Span::styled(format!("  {count}"), dim()),
            ]);
        }
        SettingsRow::Problem(index) => problem_line(app, *index, room),
        SettingsRow::Repo(row) => repo_line(app, row),
        SettingsRow::Option(setting) => option_line(app, *setting, room),
        SettingsRow::Variable(name) => var_line(app, name, room),
    };
    let mut spans = vec![Span::styled(guide, dim())];
    spans.extend(line.spans);
    Line::from(spans)
}

/// An option, the value in force, and the file the value comes from.
fn option_line(app: &App, setting: Setting, width: usize) -> Line<'static> {
    const LABEL: usize = 19;
    let (value, source) = app.setting_value(setting);
    let value = clean(&value);
    let source = format!("  {source}");
    Line::from(vec![
        Span::raw(format!("{:<LABEL$}", setting.label())),
        Span::styled(
            fit(&value, width.saturating_sub(LABEL + source.len())),
            bold(),
        ),
        Span::styled(source, dim()),
    ])
}

/// A line of the tools tree, drawn on `row`.
fn tool_tree_line(app: &App, lists: &Lists, index: usize, row: Rect) -> Line<'static> {
    let state = &app.tools;
    let width = row.width as usize;
    let guide = tree_guide(&lists.tool_depths, index);
    match &lists.tools[index] {
        ToolItem::Header {
            label,
            count,
            attention,
            active,
            open,
            ..
        } => {
            let mut spans = vec![
                Span::styled(if *open { "▾ " } else { "▸ " }, fg(ACCENT)),
                Span::styled(clean(label), bold()),
                Span::styled(format!(" {count}"), dim()),
            ];
            if *attention > 0 && state.grouping != Grouping::Status {
                spans.push(Span::styled(
                    format!("  {attention} to apply"),
                    fg(Color::Yellow),
                ));
            }
            match active {
                Some(true) => spans.push(Span::styled("  on", fg(Color::Green))),
                Some(false) => spans.push(Span::styled("  off", dim())),
                None => {}
            }
            Line::from(spans)
        }
        ToolItem::Tool(plan_row) => {
            let open = app.tool_open(*plan_row);
            let tool = &state.rows()[*plan_row];
            let mark = row.x + guide.chars().count() as u16;
            app.hits
                .add(Rect::new(mark, row.y, 3, 1), Hit::ToolMark(index));
            tool_line(tool, state.marked.contains(&tool.name), open, &guide, width)
        }
        ToolItem::Group {
            part, count, open, ..
        } => Line::from(vec![
            Span::styled(guide, dim()),
            Span::styled(if *open { "▾ " } else { "▸ " }, fg(ACCENT)),
            Span::raw(part.label()),
            Span::styled(format!(" {count}"), dim()),
        ]),
        ToolItem::Package {
            name, files, open, ..
        } => Line::from(vec![
            Span::styled(guide, dim()),
            Span::styled(if *open { "▾ " } else { "▸ " }, fg(ACCENT)),
            Span::raw(clean(name)),
            Span::styled(format!("  {files} file(s)"), dim()),
        ]),
        ToolItem::File {
            tool: None,
            package,
            index: file,
        } => file_line(&app.package_files[package][*file], &guide, width),
        // No package line sits over a tool's files, so each is named by
        // where it goes, and by its package when the tool brings several.
        ToolItem::File {
            tool: Some(tool),
            package,
            index: file,
        } => {
            let workspace = &app.session.workspace;
            let entry = &app.package_files[package][*file];
            let several = workspace
                .config
                .tools
                .get(tool)
                .is_some_and(|tool| tool.packages.len() > 1);
            let mut note = String::new();
            if several {
                note.push_str(&format!("  {}", clean(package)));
            }
            if entry.template {
                note.push_str("  template");
            }
            let path = tilde(&workspace.paths.home, &entry.target);
            path_line(&path, &note, &guide, width)
        }
        ToolItem::Binary { name, .. } => {
            Line::from(vec![Span::styled(guide, dim()), Span::raw(clean(name))])
        }
        ToolItem::Requires { name, .. } => {
            let (glyph, style) = match state.row(name) {
                Some(row) => {
                    let status = Status::of(row);
                    (status.glyph(), status_style(status))
                }
                None => ("?", dim()),
            };
            Line::from(vec![
                Span::styled(guide, dim()),
                Span::styled(glyph, style),
                Span::raw(format!(" {}", clean(name))),
            ])
        }
    }
}

// ----- to do ------------------------------------------------------------------

/// One line of the To do tab: a count of what is waiting, or under one
/// that counts files, a file's line as the Dotfiles tab draws it.
fn todo_line(app: &App, rows: &[TodoRow], index: usize, width: usize) -> Line<'static> {
    let row = rows[index];
    let file = match row {
        TodoRow::Change(place) => Some(DotRow::Change(place)),
        TodoRow::EditedFile(place) => Some(DotRow::Edited(place)),
        _ => None,
    };
    if let Some(file) = file {
        let depths: Vec<usize> = rows.iter().map(|row| row.depth()).collect();
        let guide = tree_guide(&depths, index);
        let room = width.saturating_sub(guide.chars().count());
        let mut spans = vec![Span::styled(guide, dim())];
        spans.extend(dot_line(app, &file, "", room).spans);
        return Line::from(spans);
    }
    let arrow = match row.group() {
        Some(group) if app.todo_closed.contains(&group) => " ▸",
        Some(_) => " ▾",
        None => "",
    };
    let (glyph, color, text) = match row {
        TodoRow::Problems(count) => (
            "✗",
            Color::Red,
            format!("{count} config problem(s): nothing is applied"),
        ),
        TodoRow::Tools(count) => (
            "↑",
            Color::Yellow,
            format!("{count} tool change(s) to apply"),
        ),
        TodoRow::Deploy(count) => ("↻", Color::Blue, format!("{count} dotfile(s) to deploy")),
        TodoRow::Edited(count) => (
            "✎",
            Color::Yellow,
            format!("{count} file(s) edited in place"),
        ),
        TodoRow::Incoming(count) => ("↓", Color::Blue, format!("{count} incoming commit(s)")),
        TodoRow::Change(_) | TodoRow::EditedFile(_) => unreachable!("drawn above"),
    };
    Line::from(vec![
        Span::styled(format!("{glyph} "), fg(color)),
        Span::raw(text),
        Span::styled(arrow, dim()),
    ])
}

fn draw_todo(frame: &mut Frame, area: Rect, app: &App) {
    let block = pane_block(app, Tab::Todo.title(), Vec::new());
    let inner = block.inner(area);
    app.hits.add(area, Hit::Tree);
    frame.render_widget(block, area);
    let [list, start] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);

    let rows = app.todo_rows();
    if rows.is_empty() {
        let checking =
            app.tools.plan.is_none() || app.dotfiles.items.is_none() || app.repos.data.is_none();
        let text = if checking {
            Line::styled("Checking tools, dotfiles, and repos...", dim())
        } else {
            Line::styled(
                "Nothing to do: tools, dotfiles, and repos are up to date.",
                fg(Color::Green),
            )
        };
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), list);
    } else {
        let width = list.width as usize;
        let lines = (0..rows.len())
            .map(|index| todo_line(app, &rows, index, width))
            .collect();
        draw_rows(
            frame,
            list,
            app,
            &app.todo,
            lines,
            !app.detail_focus,
            Hit::Todo,
        );
    }

    let mut row = Row::new(app, start);
    row.push(
        vec![
            if app.starts_on_todo() {
                Span::styled("[x]", fg(Color::Green).add_modifier(Modifier::BOLD))
            } else {
                Span::styled("[ ]", dim())
            },
            Span::raw(" Open on this tab  "),
            Span::styled("o", accent()),
        ],
        Some(Hit::StartTab),
    );
    row.render(frame);
}

fn version_text(row: &ToolRow, status: Status) -> String {
    let installed = clean(row.installed.as_deref().unwrap_or("-"));
    let available = clean(row.available.as_deref().unwrap_or("?"));
    match status {
        Status::Upgrade => format!("{installed} → {available}"),
        Status::Install => format!("→ {available}"),
        Status::Failed => "lookup failed".into(),
        Status::Held => format!("{installed}, held"),
        Status::Off => row.available.as_deref().map(clean).unwrap_or_default(),
        Status::Reinstall | Status::Remove | Status::Current => installed,
    }
}

/// One file of a package in a tree: its path inside the package, and a
/// note when it is a template.
fn file_line(entry: &Entry, guide: &str, width: usize) -> Line<'static> {
    let note = if entry.template { "  template" } else { "" };
    path_line(&entry.relative.display().to_string(), note, guide, width)
}

/// A line that names a file by `path`, with a dim `note` after it.
fn path_line(path: &str, note: &str, guide: &str, width: usize) -> Line<'static> {
    let room = width.saturating_sub(guide.chars().count() + note.chars().count());
    Line::from(vec![
        Span::styled(guide.to_string(), dim()),
        Span::raw(fit(&clean(path), room)),
        Span::styled(note.to_string(), dim()),
    ])
}

/// A tool's line. `open` is set for a tool with packages or binaries under
/// it, and draws the arrow after its name.
fn tool_line(
    row: &ToolRow,
    marked: bool,
    open: Option<bool>,
    guide: &str,
    width: usize,
) -> Line<'static> {
    let status = Status::of(row);
    let version = fit(&version_text(row, status), width / 2);
    let arrow = match open {
        Some(true) => " ▾",
        Some(false) => " ▸",
        None => "",
    };
    // The guide, then "[x] ↑ " in 6 columns; keep one space before the version.
    let taken = guide.chars().count() + 6 + arrow.chars().count() + version.chars().count() + 1;
    let name_width = width.saturating_sub(taken);
    let name = fit(&clean(&row.name), name_width);
    let pad = name_width.saturating_sub(name.chars().count());
    Line::from(vec![
        Span::styled(guide.to_string(), dim()),
        if marked {
            Span::styled("[x]", fg(ACCENT).add_modifier(Modifier::BOLD))
        } else {
            Span::styled("[ ]", dim())
        },
        Span::raw(" "),
        Span::styled(status.glyph(), status_style(status)),
        Span::raw(" "),
        Span::styled(
            name,
            if status == Status::Off {
                dim()
            } else {
                Style::default()
            },
        ),
        Span::styled(arrow, fg(ACCENT)),
        Span::raw(" ".repeat(pad + 1)),
        Span::styled(version, status_style(status)),
    ])
}

/// How a preset reads in its box: on here, pulled in by another, or off.
fn preset_marker(app: &App, name: &str, active: &BTreeSet<String>) -> &'static str {
    if app
        .session
        .workspace
        .host
        .presets
        .iter()
        .any(|preset| preset == name)
    {
        "[x]"
    } else if active.contains(name) {
        "[+]"
    } else {
        "[ ]"
    }
}

fn preset_line(
    app: &App,
    item: &PresetItem,
    guide: String,
    active: &BTreeSet<String>,
) -> Line<'static> {
    let child = |name: &str, kind: &'static str| {
        Line::from(vec![
            Span::styled(guide.clone(), dim()),
            Span::raw(clean(name)),
            Span::styled(format!("  {kind}"), dim()),
        ])
    };
    match item {
        PresetItem::Preset { name, open, .. } => {
            let preset = &app.session.workspace.config.presets[name];
            let marker = preset_marker(app, name, active);
            let marker_style = match marker {
                "[x]" => fg(Color::Green).add_modifier(Modifier::BOLD),
                "[+]" => fg(Color::Cyan),
                _ => dim(),
            };
            let mut holds = vec![format!("{} tool(s)", preset.tools.len())];
            if !preset.packages.is_empty() {
                holds.push(format!("{} package(s)", preset.packages.len()));
            }
            if !preset.extends.is_empty() {
                holds.push(format!("extends {}", clean(&preset.extends.join(", "))));
            }
            Line::from(vec![
                Span::styled(if *open { "▾ " } else { "▸ " }, fg(ACCENT)),
                Span::styled(marker, marker_style),
                Span::raw(format!(" {}", clean(name))),
                Span::styled(format!("  {}", holds.join(", ")), dim()),
            ])
        }
        PresetItem::Extends { name, .. } => child(name, "extends this preset"),
        PresetItem::Tool { name, .. } => child(name, "tool"),
        PresetItem::Package { name, .. } => child(name, "package"),
    }
}

fn change_style(change: Change) -> Style {
    match change {
        Change::Unchanged | Change::Skipped => dim(),
        Change::Error => fg(Color::Red).add_modifier(Modifier::BOLD),
        Change::BackedUp | Change::Pruned => fg(Color::Yellow),
        Change::Linked | Change::Rerendered => fg(Color::Blue),
    }
}

/// A Dotfiles line. `guide` is the tree guide of a file under its package.
fn dot_line(app: &App, row: &DotRow, guide: &str, width: usize) -> Line<'static> {
    let state = &app.dotfiles;
    let workspace = &app.session.workspace;
    let home = &workspace.paths.home;
    match row {
        DotRow::Package {
            name,
            files,
            open,
            deployed,
            ..
        } => {
            let note = if *deployed {
                format!("  {files} file(s)")
            } else {
                format!("  {files} file(s), not deployed here")
            };
            Line::from(vec![
                Span::styled(if *open { "▾ " } else { "▸ " }, dim()),
                Span::styled(
                    fit(&clean(name), width.saturating_sub(2 + note.chars().count())),
                    if *deployed { bold() } else { dim() },
                ),
                Span::styled(note, dim()),
            ])
        }
        DotRow::File { package, index } => match app.package_file(package, *index) {
            Some(entry) => file_line(entry, guide, width),
            None => Line::default(),
        },
        DotRow::Problem(index) => Line::from(vec![
            Span::styled("✗ ", fg(Color::Red)),
            Span::styled(
                fit(&clean(&state.problems[*index]), width.saturating_sub(2)),
                fg(Color::Red),
            ),
        ]),
        DotRow::Edited(index) => {
            let edit = &state.edited[*index];
            Line::from(vec![
                Span::styled("✎ ", fg(Color::Yellow)),
                Span::raw(fit(
                    &clean(&tilde(home, &edit.target)),
                    width.saturating_sub(20),
                )),
                Span::styled("  edited in place", fg(Color::Yellow)),
            ])
        }
        DotRow::Change(index) => {
            let item = &state.items.as_ref().expect("rows come from items")[*index];
            let verb = change_verb(item.change);
            Line::from(vec![
                Span::styled("↻ ", change_style(item.change)),
                Span::raw(fit(
                    &clean(&tilde(home, &item.target)),
                    width.saturating_sub(verb.len() + 4),
                )),
                Span::styled(format!("  {verb}"), change_style(item.change)),
            ])
        }
        DotRow::Current(count) => Line::from(vec![
            Span::styled("● ", fg(Color::Green)),
            Span::raw(format!("{count} file(s) deployed and current")),
        ]),
        DotRow::Palette => Line::from(vec![
            Span::styled("◆ ", fg(ACCENT)),
            Span::raw("palette  "),
            Span::styled(
                clean(workspace.palette_name().unwrap_or("(none)")),
                fg(ACCENT),
            ),
            Span::styled(format!("  of {}", workspace.palettes.len()), dim()),
        ]),
        DotRow::Font => Line::from(vec![
            Span::styled("◆ ", fg(ACCENT)),
            Span::raw("font  "),
            Span::styled(
                workspace.font().map_or("(none)", |font| font.name),
                fg(ACCENT),
            ),
        ]),
    }
}

/// A template variable's line: its name, its value (a secret's stays
/// hidden), and where the value comes from.
fn var_line(app: &App, name: &str, width: usize) -> Line<'static> {
    let workspace = &app.session.workspace;
    let definition = &workspace.config.vars[name];
    let (value, source) = var_display(definition, workspace.host.vars.get(name));
    let name = clean(name);
    Line::from(vec![
        Span::styled("$ ", dim()),
        Span::raw(format!("{name} = ")),
        Span::raw(fit(&value, width.saturating_sub(name.chars().count() + 20))),
        Span::styled(
            format!("  {source}"),
            if source == "needs a value" {
                fg(Color::Yellow)
            } else {
                dim()
            },
        ),
    ])
}

/// Draws a list's rows with its cursor, registering a hit per row.
fn draw_rows(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    scroller: &Scroller,
    lines: Vec<Line<'static>>,
    focused: bool,
    hit: fn(usize) -> Hit,
) {
    let range = scroller.window(area.height as usize, lines.len());
    // A list behind a dialog isn't under the pointer.
    let in_dialog = matches!(hit(0), Hit::FontItem(_) | Hit::MenuItem(_));
    let mut shown = Vec::new();
    for (line, index) in range.enumerate() {
        let row = Rect::new(area.x, area.y + line as u16, area.width, 1);
        app.hits.add(row, hit(index));
        let out = lines[index].clone();
        let selected = index == scroller.cursor;
        let hovered = app.modal.is_some() == in_dialog
            && app
                .hover
                .is_some_and(|(column, y)| row.contains(Position::new(column, y)));
        shown.push(if selected {
            highlight(out, focused, row.width as usize)
        } else if hovered {
            out.patch_style(Style::default().add_modifier(Modifier::UNDERLINED))
        } else {
            out
        });
    }
    frame.render_widget(Paragraph::new(shown), area);
}

fn repo_line(app: &App, row: &RepoRow) -> Line<'static> {
    match row {
        RepoRow::Root(index) => {
            let root = &app.session.workspace.roots[*index];
            let name = Span::raw(format!("{:<10}", clean(&root.name)));
            if !root.present {
                return Line::from(vec![
                    Span::styled("○ ", dim()),
                    name,
                    Span::styled(" not cloned", fg(Color::Yellow)),
                ]);
            }
            let incoming = app.repos.incoming(&root.name);
            let outgoing = app.repos.outgoing(&root.name);
            let problem = incoming.is_some_and(|repo| repo.problem.is_some())
                || outgoing.is_some_and(|repo| repo.problem.is_some());
            let mut spans = vec![
                if problem {
                    Span::styled("✗ ", fg(Color::Red))
                } else {
                    Span::styled("● ", fg(Color::Green))
                },
                name,
            ];
            if app.repos.data.is_none() {
                spans.push(Span::styled(" checking...", dim()));
                return Line::from(spans);
            }
            let count = |glyph: &str, count: usize, color: Color| {
                Span::styled(
                    format!(" {glyph}{count}"),
                    if count > 0 { fg(color) } else { dim() },
                )
            };
            spans.push(count(
                "↓",
                incoming.map_or(0, |repo| repo.commits.len()),
                Color::Blue,
            ));
            spans.push(count(
                "↑",
                outgoing.map_or(0, |repo| repo.commits.len()),
                Color::Yellow,
            ));
            spans.push(count(
                "±",
                outgoing.map_or(0, |repo| repo.status.len()),
                Color::Yellow,
            ));
            if problem {
                spans.push(Span::styled("  problem", fg(Color::Red)));
            }
            Line::from(spans)
        }
        RepoRow::Schedule => {
            let text = match &app.repos.schedule {
                None => Span::styled("reading...", dim()),
                Some(status) if !status.installed => Span::styled("off", dim()),
                Some(status) => Span::raw(clean(status.schedule.as_deref().unwrap_or("on"))),
            };
            Line::from(vec![
                Span::styled("◷ ", fg(ACCENT)),
                Span::raw(format!("{:<10}", "schedule")),
                text,
            ])
        }
    }
}

// ----- detail pane ------------------------------------------------------------

struct Detail {
    title: String,
    pill: Option<(String, Color)>,
    lines: Vec<Line<'static>>,
}

impl Detail {
    fn new(title: impl Into<String>) -> Self {
        Self {
            title: clean(&title.into()),
            pill: None,
            lines: Vec::new(),
        }
    }

    fn pill(mut self, text: impl Into<String>, color: Color) -> Self {
        self.pill = Some((clean(&text.into()), color));
        self
    }

    fn blank(&mut self) {
        self.lines.push(Line::raw(""));
    }

    fn heading(&mut self, text: &str) {
        self.lines.push(Line::styled(text.to_string(), accent()));
    }

    fn prose(&mut self, text: &str, width: usize, style: Style) {
        for line in wrap(&clean(text), width) {
            self.lines.push(Line::styled(line, style));
        }
    }

    /// A label and value, the value wrapped under itself when long.
    fn field(&mut self, label: &str, value: impl Into<String>, width: usize, style: Style) {
        const LABEL: usize = 13;
        let value = clean(&value.into());
        let wrapped = wrap(&value, width.saturating_sub(LABEL));
        for (index, part) in wrapped.into_iter().enumerate() {
            let label = if index == 0 { label } else { "" };
            self.lines.push(Line::from(vec![
                Span::styled(format!("{label:<LABEL$}"), dim()),
                Span::styled(part, style),
            ]));
        }
    }

    fn diff(&mut self, text: &str) {
        for line in text.lines() {
            self.lines.push(Line::styled(clean(line), diff_style(line)));
        }
    }
}

/// The fewest rows a file preview is worth showing in: six lines and its
/// border.
const PREVIEW_MIN_HEIGHT: u16 = 8;

/// The shortest detail pane that is split for a preview. It leaves the
/// detail eight rows: its border, four lines, and its buttons.
const PREVIEW_PANE_MIN_HEIGHT: u16 = PREVIEW_MIN_HEIGHT + 8;

/// Draws the right side: what the line under the cursor is and what can be
/// done with it. In a pane tall enough, the detail of a file line or of a
/// tool with an update waiting takes the rows it needs, and a preview of
/// the file or the update's release notes fills the rest.
fn draw_detail(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(4) as usize;
    // Set before the detail and its buttons are read: a template has a
    // button for its preview, and an edited file lists its changes itself
    // when no pane under it does.
    app.preview_room.set(area.height >= PREVIEW_PANE_MIN_HEIGHT);
    let detail = if app.tab == Tab::Todo {
        todo_detail(app, width)
    } else {
        match app.focus {
            Panel::Tools => tools_detail(app, width),
            Panel::Presets => preset_detail(app, width),
            Panel::Dotfiles => dotfiles_detail(app, width),
            Panel::Settings => settings_detail(app, width),
        }
    };
    let mut title = vec![
        Span::raw(" "),
        Span::styled(detail.title.clone(), bold()),
        Span::raw(" "),
    ];
    if let Some((text, color)) = &detail.pill {
        title.push(pill(text, *color));
        title.push(Span::raw(" "));
    }
    let actions = app.detail_actions();
    let button_rows = if actions.is_empty() { 0 } else { 2 };
    let preview = app.lower().filter(|_| app.preview_room.get());
    let (area, preview_area) = match preview {
        Some(_) => {
            // The detail gives up its last lines, the advice under the
            // fields, before the preview goes below its fewest rows.
            let needed = (detail.lines.len() as u16).saturating_add(button_rows + 2);
            let detail_height = needed.min(area.height - PREVIEW_MIN_HEIGHT);
            let [detail_area, preview_area] =
                Layout::vertical([Constraint::Length(detail_height), Constraint::Min(0)])
                    .areas(area);
            (detail_area, preview_area)
        }
        None => (area, Rect::default()),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        // With a preview under it, scrolling belongs to the preview.
        .border_style(if app.detail_focus && preview.is_none() {
            fg(ACCENT)
        } else {
            fg(Color::DarkGray)
        })
        .title(Line::from(title));
    let inner = block.inner(area).inner(Margin::new(1, 0));
    app.hits.add(area, Hit::Detail);
    frame.render_widget(block, area);
    let [body, buttons] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(button_rows)]).areas(inner);
    let height = body.height as usize;
    // One scroll position runs down the whole pane: through the lines the
    // detail has no room for, then through what is under it.
    // A detail with more lines than rows gives its last row to a line
    // that says so.
    let len = detail.lines.len();
    let rows = if len > height {
        height.saturating_sub(1)
    } else {
        height
    };
    let max = len.saturating_sub(rows);
    match preview {
        Some(lower) => draw_preview(frame, preview_area, app, lower, max),
        None => app.detail_max.set(max),
    }
    let scroll = app.detail_scroll.min(max);
    let mut lines: Vec<Line> = detail.lines.into_iter().skip(scroll).take(rows).collect();
    if max > 0 {
        lines.push(Line::styled(
            format!(
                "{}/{len}  J/K, the wheel, or right then arrows scrolls",
                (scroll + rows).min(len)
            ),
            dim(),
        ));
    }
    frame.render_widget(Paragraph::new(lines), body);
    // With a preview under the detail, the one scrollbar is the preview's.
    if preview.is_none() {
        draw_scrollbar(
            frame,
            app,
            Rect::new(area.right().saturating_sub(1), body.y, 1, body.height),
            Scroll::Detail,
            max + height,
            scroll,
        );
    }
    if !actions.is_empty() {
        let row = Rect::new(buttons.x, buttons.y + 1, buttons.width, 1);
        draw_buttons(frame, row, app, &actions);
    }
}

/// Draws what goes under a detail, highlighted by its syntax: a file's
/// text behind line numbers, what a change does to a file, or the release
/// notes of a tool's update.
/// Whatever scrolls the detail pane scrolls this, once it has scrolled
/// through the `above` lines the detail over it had no room for.
fn draw_preview(frame: &mut Frame, area: Rect, app: &App, lower: Lower, above: usize) {
    // The block's border, and a column of space inside it on each side.
    let width = area.width.saturating_sub(4) as usize;
    let mut preview = match lower {
        Lower::File(entry) => app.preview(entry),
        Lower::Notes(row) => app.release_notes(row, width),
        Lower::Change(line) => app.change_preview(line),
    };
    let len = preview.len();
    let mut title = vec![Span::raw(" ")];
    match lower {
        Lower::File(entry) => {
            title.push(Span::styled("Preview", bold()));
            title.push(Span::raw(" "));
            if len > 0 {
                title.push(Span::styled(format!("{} ", clean(&preview.syntax)), dim()));
            }
            if entry.template {
                let shown = if app.preview_rendered {
                    "rendered"
                } else {
                    "source"
                };
                title.push(pill(shown, ACCENT));
                title.push(Span::raw(" "));
            }
        }
        Lower::Change(_) => {
            // A file that isn't there yet is shown whole.
            let new = len > 0 && !preview.changes;
            title.push(Span::styled(
                if new { "New file" } else { "Changes" },
                bold(),
            ));
            title.push(Span::raw(" "));
            if new {
                title.push(Span::styled(format!("{} ", clean(&preview.syntax)), dim()));
            }
        }
        Lower::Notes(row) => {
            title.push(Span::styled("Release notes", bold()));
            title.push(Span::raw(" "));
            if let Some((installed, available)) = row.update_waiting() {
                let versions = format!("{} to {} ", clean(installed), clean(available));
                title.push(Span::styled(versions, dim()));
            }
        }
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if app.detail_focus {
            fg(ACCENT)
        } else {
            fg(Color::DarkGray)
        })
        .title(Line::from(title));
    let inner = block.inner(area).inner(Margin::new(1, 0));
    let height = inner.height as usize;
    let max = len.saturating_sub(height);
    app.detail_max.set(above + max);
    let position = app.detail_scroll.min(above + max);
    let scroll = position.saturating_sub(above);
    // The bottom border says what part of the file is on screen.
    let mut foot = Vec::new();
    if len > 0 {
        foot.extend(preview.note.clone());
        if max > 0 {
            foot.push(format!(
                "{}-{} of {len}  J/K scrolls",
                scroll + 1,
                scroll + height
            ));
        }
    }
    let block = if foot.is_empty() {
        block
    } else {
        block.title_bottom(Line::styled(format!(" {} ", foot.join("  ")), dim()).right_aligned())
    };
    app.hits.add(area, Hit::Detail);
    frame.render_widget(block, area);
    if len == 0 {
        // Nothing to show but why: an empty file, one that isn't text, a
        // template that doesn't render.
        let mut reason = Detail::new("");
        reason.prose(
            preview.note.as_deref().unwrap_or_default(),
            inner.width as usize,
            dim(),
        );
        frame.render_widget(Paragraph::new(reason.lines), inner);
        return;
    }
    // A file's lines are numbered. Notes are wrapped to the pane, so a
    // number would count the pane's lines, not the notes', and the lines
    // of a change say themselves where in the file they are.
    let digits = match lower {
        Lower::File(_) => Some(len.to_string().len()),
        Lower::Change(_) if !preview.changes => Some(len.to_string().len()),
        Lower::Notes(_) | Lower::Change(_) => None,
    };
    let lines: Vec<Line> = preview
        .lines(scroll..scroll + height)
        .iter()
        .enumerate()
        .map(|(row, line)| match digits {
            Some(digits) => {
                let mut spans = vec![Span::styled(
                    format!("{:>digits$} ", scroll + row + 1),
                    dim(),
                )];
                spans.extend(line.spans.iter().cloned());
                Line::from(spans)
            }
            None => line.clone(),
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
    draw_scrollbar(
        frame,
        app,
        Rect::new(area.right().saturating_sub(1), inner.y, 1, inner.height),
        Scroll::Detail,
        above + len,
        position,
    );
}

fn button_spans(button: &Button) -> Vec<Span<'static>> {
    let style = if button.primary {
        Style::default()
            .fg(Color::Black)
            .bg(ACCENT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(Color::DarkGray)
    };
    let key_style = if button.primary {
        style
    } else {
        style.fg(ACCENT).add_modifier(Modifier::BOLD)
    };
    vec![
        Span::styled(format!(" {} ", button.keys), key_style),
        Span::styled(format!("{} ", clean(&button.label)), style),
    ]
}

fn draw_buttons(frame: &mut Frame, area: Rect, app: &App, buttons: &[Button]) {
    let mut row = Row::new(app, area);
    for button in buttons {
        if !row.push(button_spans(button), Some(Hit::Key(button.code))) {
            break;
        }
        row.push(vec![Span::raw(" ")], None);
    }
    row.render(frame);
}

/// What the highlighted To do line stands for, item by item.
fn todo_detail(app: &App, width: usize) -> Detail {
    let home = &app.session.workspace.paths.home;
    let Some(row) = app.current_todo() else {
        let mut detail = Detail::new(Tab::Todo.title());
        detail.prose(
            "This tab lists what is waiting on this host: tool changes to apply, dotfiles to deploy, files edited in place, and commits the repos haven't pulled.",
            width,
            dim(),
        );
        return detail;
    };
    match row {
        TodoRow::Problems(count) => {
            let mut detail =
                Detail::new("Config problems").pill(format!("{count} to fix"), Color::Red);
            for problem in &app.session.workspace.problems {
                let (_, color) = problem_mark(problem.kind);
                detail.prose(&problem.message, width, fg(color));
            }
            detail.blank();
            detail.prose(
                "Nothing is applied until these are fixed. Right shows them in the Settings tab, where e opens a problem's file in your editor.",
                width,
                dim(),
            );
            detail
        }
        TodoRow::Tools(count) => {
            let mut detail =
                Detail::new("Tool changes").pill(format!("{count} to apply"), Color::Yellow);
            if let Some(plan) = &app.tools.plan {
                for line in plan_lines(plan) {
                    detail.lines.push(Line::raw(clean(&line)));
                }
            }
            detail
        }
        TodoRow::Deploy(count) => {
            let mut detail =
                Detail::new("Dotfiles").pill(format!("{count} to deploy"), Color::Blue);
            for item in app.dotfiles.items.iter().flatten() {
                if matches!(item.change, Change::Unchanged | Change::Skipped) {
                    continue;
                }
                detail.lines.push(Line::from(vec![
                    Span::styled(
                        format!("{:<14}", change_verb(item.change)),
                        change_style(item.change),
                    ),
                    Span::raw(clean(&tilde(home, &item.target))),
                ]));
            }
            detail
        }
        TodoRow::Edited(count) => {
            let mut detail =
                Detail::new("Edited files").pill(format!("{count} edited in place"), Color::Yellow);
            detail.prose(
                "These rendered files changed after they were deployed. Deploy leaves them alone until the edits are captured into their templates.",
                width,
                dim(),
            );
            detail.blank();
            for edit in &app.dotfiles.edited {
                detail
                    .lines
                    .push(Line::raw(clean(&tilde(home, &edit.target))));
            }
            detail
        }
        TodoRow::Change(place) => change_detail(app, place, width),
        TodoRow::EditedFile(place) => edited_detail(app, place, width),
        TodoRow::Incoming(count) => {
            let mut detail = Detail::new("Repos").pill(format!("{count} incoming"), Color::Blue);
            for repo in app.repos.data.iter().flat_map(|(incoming, _)| incoming) {
                if repo.commits.is_empty() {
                    continue;
                }
                detail.heading(&clean(&repo.root));
                for commit in &repo.commits {
                    detail.lines.push(Line::raw(clean(commit)));
                }
                detail.blank();
            }
            detail
        }
    }
}

fn tools_detail(app: &App, width: usize) -> Detail {
    let state = &app.tools;
    if state.plan.is_none() {
        let mut detail = Detail::new("Tools");
        match &state.error {
            Some(error) => detail.prose(
                &format!("The version lookup failed: {error}. Press R to try again."),
                width,
                fg(Color::Red),
            ),
            None => detail.prose(
                "Looking up installed and available versions...",
                width,
                dim(),
            ),
        }
        return detail;
    }
    match app.current_item() {
        None => {
            let mut detail = Detail::new("Tools");
            detail.prose("Nothing selected.", width, dim());
            detail
        }
        Some(ToolItem::Header {
            key,
            label,
            count,
            attention,
            active,
            ..
        }) => {
            let mut detail = Detail::new(label);
            match active {
                Some(true) => detail = detail.pill("on here", Color::Green),
                Some(false) => detail = detail.pill("off here", Color::Gray),
                None => {}
            }
            let holds = if key == ToolItem::OTHER_DOTFILES {
                "Packages"
            } else {
                "Tools"
            };
            detail.field(holds, count.to_string(), width, Style::default());
            if attention > 0 {
                detail.field("To apply", attention.to_string(), width, fg(Color::Yellow));
            }
            detail.blank();
            let items = app.tool_items();
            let start = (app.tools.list.cursor + 1).min(items.len());
            let under = || items[start..].iter().take_while(|item| item.depth() > 0);
            let members: Vec<usize> = under()
                .filter_map(|item| match item {
                    ToolItem::Tool(index) => Some(*index),
                    _ => None,
                })
                .collect();
            if key == ToolItem::OTHER_DOTFILES {
                detail.prose(
                    "The packages of files that no tool brings with it. The Dotfiles tab lists every package, and adds files to one.",
                    width,
                    dim(),
                );
                detail.blank();
            }
            if under().next().is_none() {
                detail.prose("Enter or a click opens the group.", width, dim());
            }
            for item in under() {
                if let ToolItem::Package { name, files, .. } = item {
                    detail.lines.push(Line::from(vec![
                        Span::raw(format!("{:<20} ", fit(&clean(name), 20))),
                        Span::styled(format!("{files} file(s)"), dim()),
                    ]));
                }
            }
            for index in members {
                let row = &state.rows()[index];
                let status = Status::of(row);
                detail.lines.push(Line::from(vec![
                    Span::styled(format!("{} ", status.glyph()), status_style(status)),
                    Span::raw(format!("{:<20} ", fit(&clean(&row.name), 20))),
                    Span::styled(status.label(), dim()),
                ]));
            }
            detail
        }
        Some(ToolItem::Package { name, .. }) => package_detail(
            app,
            &name,
            "Each file is linked into your home directory at the same path it has in the package. The Dotfiles tab adds files to it.",
            width,
        ),
        Some(ToolItem::File { package, index, .. }) => match app.package_file(&package, index) {
            Some(entry) => file_detail(app, entry, width),
            None => Detail::new("Tools"),
        },
        // Any other line under a tool describes its tool.
        Some(_) => match app.current_tool() {
            Some(row) => tool_detail(app, row, width),
            None => Detail::new("Tools"),
        },
    }
}

fn tool_detail(app: &App, row: &ToolRow, width: usize) -> Detail {
    let status = Status::of(row);
    let mut detail = Detail::new(row.name.clone()).pill(status.label(), status_color(status));
    if let Some(description) = &row.description {
        detail.prose(description, width, Style::default());
        detail.blank();
    }
    if let Some(error) = &row.error {
        detail.prose(&format!("Error: {error}"), width, fg(Color::Red));
        detail.blank();
    }
    detail.field(
        "Installed",
        match (&row.installed, row.installed_method) {
            (Some(version), Some(method)) => format!("{version} ({method})"),
            (Some(version), None) => version.clone(),
            _ => "no".into(),
        },
        width,
        Style::default(),
    );
    detail.field(
        "Available",
        match (&row.available, row.method) {
            (Some(version), Some(method)) => format!("{version} ({method})"),
            (Some(version), None) => version.clone(),
            _ => "unknown".into(),
        },
        width,
        status_style(status),
    );
    detail.field("Pin", row.pin.clone(), width, Style::default());
    detail.field(
        "Plan",
        format!("{} ({})", action_label(row.action), row.why),
        width,
        Style::default(),
    );
    detail.field(
        "Selected",
        if row.selected {
            format!("yes, by {}", row.reasons.join(", "))
        } else if let Some(by) = &row.replaced_by {
            format!("no, replaced by {by}")
        } else {
            "no".into()
        },
        width,
        Style::default(),
    );
    if let Some(category) = &row.category {
        detail.field("Category", category.clone(), width, Style::default());
    }
    if let Some(tool) = app.session.workspace.config.tools.get(&row.name)
        && !tool.packages.is_empty()
    {
        detail.field(
            "Packages",
            tool.packages.join(", "),
            width,
            Style::default(),
        );
    }
    if row.installed.is_some() {
        detail.field(
            "Checksum",
            if row.verified {
                "verified against a published checksum"
            } else {
                "not verified"
            },
            width,
            Style::default(),
        );
    }
    if !row.kept.is_empty() {
        detail.field("Kept", row.kept.join(", "), width, Style::default());
    }
    for note in &row.notes {
        detail.field("Note", note.clone(), width, dim());
    }
    if app.tools.marked.contains(&row.name) {
        detail.blank();
        detail.prose(
            &format!(
                "Marked, with {} other(s). u, r, and x act on every marked tool.",
                app.tools.marked.len() - 1
            ),
            width,
            fg(ACCENT),
        );
    }
    detail
}

fn preset_detail(app: &App, width: usize) -> Detail {
    let Some(name) = app.current_preset() else {
        let mut detail = Detail::new("Presets");
        detail.prose("This config defines no presets.", width, dim());
        return detail;
    };
    let config = &app.session.workspace.config;
    let preset = &config.presets[&name];
    let active = app.active_presets();
    let mut detail = match preset_marker(app, &name, &active) {
        "[x]" => Detail::new(name.clone()).pill("on here", Color::Green),
        "[+]" => Detail::new(name.clone()).pill("pulled in by another", Color::Cyan),
        _ => Detail::new(name.clone()).pill("off", Color::Gray),
    };
    if let Some(description) = &preset.description {
        detail.prose(description, width, Style::default());
        detail.blank();
    }
    if !preset.extends.is_empty() {
        detail.field(
            "Extends",
            preset.extends.join(", "),
            width,
            Style::default(),
        );
    }
    if !preset.packages.is_empty() {
        detail.field(
            "Packages",
            preset.packages.join(", "),
            width,
            Style::default(),
        );
    }
    if !preset.shells.is_empty() {
        detail.field("Shells", preset.shells.join(", "), width, Style::default());
    }
    detail.blank();
    detail.heading(&format!("Tools ({})", preset.tools.len()));
    for tool in &preset.tools {
        match app.tools.row(tool) {
            Some(row) => {
                let status = Status::of(row);
                detail.lines.push(Line::from(vec![
                    Span::styled(format!("{} ", status.glyph()), status_style(status)),
                    Span::raw(format!("{:<20} ", fit(&clean(tool), 20))),
                    Span::styled(version_text(row, status), dim()),
                ]));
            }
            None => detail
                .lines
                .push(Line::styled(format!("  {}", clean(tool)), dim())),
        }
    }
    detail
}

/// The detail of one package file: where it lives and where it's linked.
fn file_detail(app: &App, entry: &Entry, width: usize) -> Detail {
    let home = &app.session.workspace.paths.home;
    let mut detail = Detail::new(tilde(home, &entry.target));
    if entry.template {
        detail = detail.pill("template", ACCENT);
    }
    detail.field("Package", entry.package.clone(), width, Style::default());
    detail.field(
        "Source",
        entry.source.display().to_string(),
        width,
        Style::default(),
    );
    detail.field(
        "Target",
        entry.target.display().to_string(),
        width,
        Style::default(),
    );
    detail.blank();
    // Only the Dotfiles tab has a key for a deploy.
    let deploy = if app.focus == Panel::Dotfiles {
        "a deploy (d)"
    } else {
        "a deploy, from the Dotfiles tab,"
    };
    let edit = format!(
        "e or Enter opens the source in your editor. The link in your home directory points at it, so a saved edit is live at once; a template needs {deploy} to render again."
    );
    detail.prose(
        if app.editor.is_some() {
            &edit
        } else {
            "Set $VISUAL or $EDITOR to open the source from here."
        },
        width,
        dim(),
    );
    detail
}

/// A package of dotfiles: whether this host deploys it, the tools that
/// bring it, `about` its files, and the files.
fn package_detail(app: &App, name: &str, about: &str, width: usize) -> Detail {
    let workspace = &app.session.workspace;
    let mut detail = Detail::new(format!("Package {name}"));
    detail = if app.session.selection.packages.contains(name) {
        detail.pill("deployed here", Color::Green)
    } else {
        detail.pill("not deployed here", Color::Yellow)
    };
    let definition = &workspace.config.packages[name];
    if let Some(description) = &definition.description {
        detail.prose(description, width, Style::default());
        detail.blank();
    }
    let tools: Vec<&str> = workspace
        .config
        .tools
        .iter()
        .filter(|(_, tool)| tool.packages.iter().any(|package| package == name))
        .map(|(tool, _)| tool.as_str())
        .collect();
    if !tools.is_empty() {
        detail.field("Tools", tools.join(", "), width, Style::default());
    }
    detail.prose(about, width, dim());
    detail.blank();
    for entry in app.package_files.get(name).into_iter().flatten() {
        detail.lines.push(Line::raw(fit(
            &clean(&entry.relative.display().to_string()),
            width,
        )));
    }
    detail
}

/// The detail of a rendered file edited in place. Without room for the
/// pane that shows what capturing changes, the changes are listed here.
fn edited_detail(app: &App, index: usize, width: usize) -> Detail {
    let state = &app.dotfiles;
    let home = &app.session.workspace.paths.home;
    let edit = &state.edited[index];
    let mut detail = Detail::new(tilde(home, &edit.target)).pill("edited in place", Color::Yellow);
    detail.prose(
        "This rendered file changed after it was deployed. Deploy leaves it alone until the edit is captured into its template (c).",
        width,
        dim(),
    );
    detail.blank();
    detail.field(
        "Template",
        tilde(home, &edit.template),
        width,
        Style::default(),
    );
    if !edit.restored_lines.is_empty() {
        detail.blank();
        detail.prose(
            &format!(
                "Check lines {:?} of the template: variables were put back there by matching their values.",
                edit.restored_lines
            ),
            width,
            fg(Color::Yellow),
        );
    }
    if !app.preview_room.get() {
        // No pane under this one shows what capturing changes, so it is
        // listed here, from the same text.
        let mut preview = app.change_preview(ChangeLine::Edited(index));
        detail.blank();
        if let Some(note) = preview.note.clone() {
            detail.prose(&note, width, dim());
        }
        let len = preview.len();
        detail.lines.extend(preview.lines(0..len).iter().cloned());
    }
    detail
}

/// The detail of a target a deploy would change.
fn change_detail(app: &App, index: usize, width: usize) -> Detail {
    let state = &app.dotfiles;
    let home = &app.session.workspace.paths.home;
    let item = &state.items.as_ref().expect("rows come from items")[index];
    let color = match item.change {
        Change::Error => Color::Red,
        Change::BackedUp | Change::Pruned => Color::Yellow,
        _ => Color::Blue,
    };
    let mut detail = Detail::new(tilde(home, &item.target)).pill(change_verb(item.change), color);
    detail.field(
        "Target",
        item.target.display().to_string(),
        width,
        Style::default(),
    );
    if !item.detail.is_empty() {
        detail.field("Detail", item.detail.clone(), width, Style::default());
    }
    detail.blank();
    detail.prose(
        match item.change {
            Change::BackedUp => {
                "A real file is in the way. Deploy moves it aside with a timestamped .bak suffix, then links."
            }
            Change::Pruned => {
                "Nothing in the repos uses this any more. Deploy removes it."
            }
            Change::Rerendered => {
                "The template or a variable changed. Deploy renders it again."
            }
            Change::Error => "Deploy can't handle this target; see the detail above.",
            _ => "Deploy links this file from the repo.",
        },
        width,
        dim(),
    );
    detail
}

fn dotfiles_detail(app: &App, width: usize) -> Detail {
    let state = &app.dotfiles;
    let workspace = &app.session.workspace;
    let home = &workspace.paths.home;
    let Some(row) = app.current_dot() else {
        return Detail::new("Dotfiles");
    };
    match row {
        DotRow::Package { name, .. } => package_detail(
            app,
            &name,
            "Each file is linked into your home directory at the same path it has in the package. n creates a file here, A moves one in from your home directory.",
            width,
        ),
        DotRow::File { package, index } => match app.package_file(&package, index) {
            Some(entry) => file_detail(app, entry, width),
            None => Detail::new("Dotfiles"),
        },
        DotRow::Problem(index) => {
            let mut detail = Detail::new("Problem").pill("error", Color::Red);
            detail.prose(&state.problems[index], width, fg(Color::Red));
            detail
        }
        DotRow::Edited(index) => edited_detail(app, index, width),
        DotRow::Change(index) => change_detail(app, index, width),
        DotRow::Current(count) => {
            let mut detail =
                Detail::new("Deployed files").pill(format!("{count} current"), Color::Green);
            for item in state.unchanged() {
                detail
                    .lines
                    .push(Line::raw(fit(&clean(&tilde(home, &item.target)), width)));
            }
            detail
        }
        DotRow::Palette => {
            let active = workspace.palette_name();
            let mut detail = Detail::new("Palette");
            if let Some(active) = active {
                detail = detail.pill(active.to_string(), ACCENT);
            }
            detail.prose(
                "One setting recolors every themed dotfile. p, or a click on the palette in the tab row, switches to the next one and redeploys.",
                width,
                dim(),
            );
            detail.blank();
            for name in app.palette_names() {
                let on = Some(name.as_str()) == active;
                detail.lines.push(Line::from(vec![
                    Span::styled(if on { "● " } else { "○ " }, fg(ACCENT)),
                    Span::styled(clean(&name), if on { bold() } else { Style::default() }),
                ]));
            }
            detail
        }
        DotRow::Font => {
            let mut detail = Detail::new("Nerd Font");
            if let Some(font) = workspace.font() {
                detail = detail.pill(font.name, ACCENT);
            }
            detail.prose(
                "f picks a font, installs it on this host, and redeploys every dotfile that uses it.",
                width,
                dim(),
            );
            if let Some(font) = workspace.font() {
                detail.blank();
                for (name, family) in [
                    ("font.family", font.family()),
                    ("font.mono", font.mono()),
                    ("font.propo", font.propo()),
                ] {
                    detail.lines.push(Line::from(vec![
                        Span::styled(format!("{name:<13}"), dim()),
                        Span::raw(family),
                    ]));
                }
            }
            detail
        }
    }
}

/// A problem with a config file: the file's name, then what is wrong.
fn problem_line(app: &App, index: usize, width: usize) -> Line<'static> {
    let Some(problem) = app.session.workspace.problems.get(index) else {
        return Line::default();
    };
    let (glyph, color) = problem_mark(problem.kind);
    // The detail gives the whole path; the line has room for the name.
    let path = problem.file.display().to_string();
    let text = match (
        problem.message.strip_prefix(&path),
        problem.file.file_name(),
    ) {
        (Some(rest), Some(name)) => format!("{}{rest}", name.to_string_lossy()),
        _ => problem.message.clone(),
    };
    Line::from(vec![
        Span::styled(format!("{glyph} "), fg(color)),
        Span::raw(fit(&clean(&text), width.saturating_sub(2))),
    ])
}

/// The mark and color of a config problem: one that stops the config
/// loading, or a file a newer dfutil wrote.
fn problem_mark(kind: ProblemKind) -> (&'static str, Color) {
    match kind {
        ProblemKind::Bad => ("✗", Color::Red),
        ProblemKind::Newer => ("↑", Color::Yellow),
    }
}

/// A template variable: what it is for, its value (a secret's stays
/// hidden), and where the value comes from.
/// The detail of the line under the cursor on the Settings tab.
fn settings_detail(app: &App, width: usize) -> Detail {
    match app.current_settings_row() {
        Some(SettingsRow::Section { section, .. }) => section_detail(app, section, width),
        Some(SettingsRow::Problem(index)) => problem_detail(app, index, width),
        Some(SettingsRow::Repo(RepoRow::Root(index))) => root_detail(app, index, width),
        Some(SettingsRow::Repo(RepoRow::Schedule)) => schedule_detail(app, width),
        Some(SettingsRow::Option(setting)) => option_detail(app, setting, width),
        Some(SettingsRow::Variable(name)) => variable_detail(app, &name, width),
        None => Detail::new("Settings"),
    }
}

/// One config problem: what is wrong, the file to fix, and what it stops.
fn problem_detail(app: &App, index: usize, width: usize) -> Detail {
    let workspace = &app.session.workspace;
    let Some(problem) = workspace.problems.get(index) else {
        return Detail::new(Section::Problems.title());
    };
    let (_, color) = problem_mark(problem.kind);
    let (pill, stops) = match problem.kind {
        ProblemKind::Bad => (
            "config not loaded",
            "dfutil reads nothing from the config files until every problem is fixed, so there are no tools or dotfiles to list and nothing is applied. Sync still pulls the repos, and every option on this tab but the palette and the font can still be changed. U pulls them and then updates dfutil alone, since a newer dfutil may read what this one can't.",
        ),
        // The update then reads dfutil's own tool definition and no more.
        ProblemKind::Newer if workspace.is_bad() => (
            "written by a newer dfutil",
            "Nothing is applied until this dfutil is as new as the one that wrote the file. The config doesn't load in this dfutil, so U syncs the repos and updates dfutil from its own tool definition alone. Where that can't be read, or dfutil isn't installed as a tool on this host, install the newer dfutil by hand.",
        ),
        ProblemKind::Newer => (
            "written by a newer dfutil",
            "The file is read, and nothing is applied until this dfutil is as new as the one that wrote it. U syncs the repos and updates dfutil alone.",
        ),
    };
    let mut detail = Detail::new("Problem").pill(pill, color);
    detail.prose(&problem.message, width, fg(color));
    detail.blank();
    detail.field(
        "File",
        tilde(&workspace.paths.home, &problem.file),
        width,
        Style::default(),
    );
    detail.blank();
    detail.prose(stops, width, dim());
    detail.blank();
    detail.prose(
        "e opens the file in your editor and reads the config again when you close it. R reads it again after a fix made somewhere else.",
        width,
        dim(),
    );
    detail
}

fn section_detail(app: &App, section: Section, width: usize) -> Detail {
    let mut detail = Detail::new(section.title());
    let text = match section {
        Section::Problems => {
            "What is wrong with the config files. Nothing is applied while a problem is listed here. e on a problem opens its file in your editor, and R reads the config again."
        }
        Section::Repos => {
            "The dotfiles repo and the other repos this config draws from, with the commits waiting in each, and the schedule that syncs them. s syncs, R checks again."
        }
        Section::Options => {
            "How dfutil behaves on this host. Most are saved to this host's host.toml; pull and cache time are saved to the dotfiles repo's dfutil.toml, so they change for every host. e or Enter on an option changes it."
        }
        Section::Variables => {
            "The values the dotfile templates are rendered with, declared under [vars] in dfutil.toml. e or Enter edits this host's value, n declares a new variable, and x removes one no template names."
        }
    };
    detail.prose(text, width, dim());
    if section == Section::Variables {
        let unset = unset_vars(app);
        if unset > 0 {
            detail.blank();
            detail.prose(
                &format!("{unset} variable(s) need a value on this host."),
                width,
                fg(Color::Yellow),
            );
        }
    }
    detail
}

fn option_detail(app: &App, setting: Setting, width: usize) -> Detail {
    let (value, source) = app.setting_value(setting);
    let mut detail = Detail::new(setting.label()).pill(
        match source {
            "default" => "default".to_string(),
            "every host" => "for every host".to_string(),
            source => format!("from {source}"),
        },
        Color::Gray,
    );
    detail.prose(setting.describe(), width, Style::default());
    detail.blank();
    detail.field("Value", value, width, bold());
    let choices: Vec<String> = app
        .setting_choices(setting)
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    if !choices.is_empty() {
        detail.field("Choices", choices.join(", "), width, dim());
    }
    detail.field(
        "Saved to",
        if setting.shared() {
            format!(
                "[settings] {} in dfutil.toml, for every host",
                setting.key()
            )
        } else {
            format!("{} in host.toml, for this host", setting.key())
        },
        width,
        dim(),
    );
    detail.blank();
    detail.prose("e or Enter changes it.", width, dim());
    detail
}

fn variable_detail(app: &App, name: &str, width: usize) -> Detail {
    let workspace = &app.session.workspace;
    let Some(definition) = workspace.config.vars.get(name) else {
        return Detail::new("Variables");
    };
    let name = name.to_string();
    let (value, source) = var_display(definition, workspace.host.vars.get(&name));
    let mut detail = Detail::new(format!("${name}"));
    detail = if source == "needs a value" {
        detail.pill("needs a value", Color::Yellow)
    } else {
        detail.pill(format!("from {source}"), Color::Gray)
    };
    if let Some(description) = definition.description() {
        detail.prose(description, width, Style::default());
        detail.blank();
    }
    detail.field("Value", value, width, Style::default());
    if definition.is_secret() {
        detail.field(
            "Secret",
            "yes, kept out of the repos",
            width,
            Style::default(),
        );
    } else if let Some(default) = definition.default_value() {
        detail.field("Default", default.to_string(), width, dim());
    }
    detail.blank();
    detail.prose(
        "The value is stored in this host's host.toml. e or Enter edits it; deploy afterwards to re-render. x removes the variable once no template names it.",
        width,
        dim(),
    );
    detail
}

fn root_detail(app: &App, index: usize, width: usize) -> Detail {
    let root = &app.session.workspace.roots[index];
    let incoming = app.repos.incoming(&root.name);
    let outgoing = app.repos.outgoing(&root.name);
    let mut detail = Detail::new(root.name.clone());
    detail = if !root.present {
        detail.pill("not cloned", Color::Yellow)
    } else if app.repos.data.is_none() {
        detail.pill("checking", Color::Gray)
    } else {
        let down = incoming.map_or(0, |repo| repo.commits.len());
        let local = outgoing.map_or(0, |repo| repo.commits.len() + repo.status.len());
        match (down, local) {
            (0, 0) => detail.pill("in sync", Color::Green),
            (0, _) => detail.pill("local changes", Color::Yellow),
            _ => detail.pill(format!("{down} incoming"), Color::Blue),
        }
    };
    detail.field(
        "Path",
        root.path.display().to_string(),
        width,
        Style::default(),
    );
    if let Some(repo) = incoming {
        detail.field(
            "Upstream",
            repo.upstream.clone().unwrap_or_else(|| "(none)".into()),
            width,
            Style::default(),
        );
    }
    if !root.present {
        detail.blank();
        detail.prose("Sync (s) clones it.", width, dim());
        return detail;
    }
    if let Some(repo) = incoming {
        detail.blank();
        detail.heading(&format!("Incoming ({})", repo.commits.len()));
        if let Some(problem) = &repo.problem {
            detail.prose(problem, width, fg(Color::Red));
        }
        for commit in &repo.commits {
            detail.lines.push(Line::raw(fit(&clean(commit), width)));
        }
    }
    if let Some(repo) = outgoing {
        detail.blank();
        detail.heading(&format!(
            "Local ({} changed, {} unpushed)",
            repo.status.len(),
            repo.commits.len()
        ));
        if let Some(problem) = &repo.problem {
            detail.prose(problem, width, fg(Color::Red));
        }
        for line in &repo.status {
            detail
                .lines
                .push(Line::styled(clean(line), fg(Color::Yellow)));
        }
        for commit in &repo.commits {
            detail.lines.push(Line::raw(format!(
                "unpushed {}",
                fit(&clean(commit), width.saturating_sub(9))
            )));
        }
    }
    if let Some(repo) = incoming
        && !repo.diff.is_empty()
    {
        detail.blank();
        detail.heading("Incoming diff");
        detail.diff(&repo.diff);
    }
    if let Some(repo) = outgoing
        && !repo.diff.is_empty()
    {
        detail.blank();
        detail.heading("Local diff, variables restored");
        detail.diff(&repo.diff);
    }
    detail
}

fn schedule_detail(app: &App, width: usize) -> Detail {
    let workspace = &app.session.workspace;
    let selection = &app.session.selection;
    let mut detail = Detail::new("Schedule and host");
    detail = match &app.repos.schedule {
        Some(status) if status.installed => detail.pill("auto-update on", Color::Green),
        Some(_) => detail.pill("auto-update off", Color::Gray),
        None => detail,
    };
    detail.heading("Scheduled update");
    match &app.repos.schedule {
        None => detail.prose("reading...", width, dim()),
        Some(status) if !status.installed => detail.prose(
            "No scheduled update. `dfutil schedule` sets one up.",
            width,
            Style::default(),
        ),
        Some(status) => {
            let or_unknown =
                |value: &Option<String>| value.clone().unwrap_or_else(|| "unknown".into());
            detail.field(
                "Schedule",
                or_unknown(&status.schedule),
                width,
                Style::default(),
            );
            detail.field(
                "Next run",
                or_unknown(&status.next_run),
                width,
                Style::default(),
            );
            detail.field(
                "Last result",
                or_unknown(&status.last_result),
                width,
                Style::default(),
            );
        }
    }
    detail.blank();
    detail.heading("Host");
    detail.field(
        "Host config",
        workspace.host_path.display().to_string(),
        width,
        Style::default(),
    );
    detail.field(
        "Platform",
        format!(
            "{} {}{}",
            workspace.platform.os,
            workspace.platform.arch,
            if workspace.platform.wsl { " (WSL)" } else { "" }
        ),
        width,
        Style::default(),
    );
    detail.field(
        "Scope",
        workspace.paths.scope.to_string(),
        width,
        Style::default(),
    );
    detail.field(
        "Build mode",
        match workspace.build_mode() {
            crate::config::BuildMode::Prebuilt => "prebuilt",
            crate::config::BuildMode::Source => "source",
        },
        width,
        Style::default(),
    );
    detail.field(
        "Shells",
        if selection.shells.is_empty() {
            "(none)".into()
        } else {
            selection
                .shells
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        },
        width,
        Style::default(),
    );
    detail.field(
        "Prefix",
        workspace.paths.prefix.display().to_string(),
        width,
        Style::default(),
    );
    detail.blank();
    detail.heading("Config check");
    let problems = &workspace.problems;
    if problems.is_empty() {
        detail.prose(
            &format!(
                "valid: {} tools, {} presets, {} packages, {} palettes",
                workspace.config.tools.len(),
                workspace.config.presets.len(),
                workspace.config.packages.len(),
                workspace.palettes.len()
            ),
            width,
            fg(Color::Green),
        );
    }
    for problem in problems {
        let (_, color) = problem_mark(problem.kind);
        detail.prose(&format!("problem: {}", problem.message), width, fg(color));
    }
    for note in &workspace.notes {
        detail.prose(&format!("note: {note}"), width, dim());
    }
    detail
}

/// A variable's value as shown on screen (secrets stay hidden) and where it
/// came from.
pub fn var_display(definition: &VarDef, host_value: Option<&String>) -> (String, &'static str) {
    let (value, source) = match host_value {
        Some(value) => (Some(value.as_str()), "host"),
        None => (definition.default_value(), "default"),
    };
    match value {
        None => ("(unset)".into(), "needs a value"),
        Some(_) if definition.is_secret() => (MASKED.into(), source),
        Some(value) => (clean(value), source),
    }
}

fn diff_style(line: &str) -> Style {
    let line = line.trim_start();
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
        bold()
    } else if line.starts_with('+') {
        fg(Color::Green)
    } else if line.starts_with('-') {
        fg(Color::Red)
    } else if line.starts_with("@@") {
        fg(Color::Cyan)
    } else {
        Style::default()
    }
}

// ----- job strip and hints ------------------------------------------------------

fn draw_strip(frame: &mut Frame, area: Rect, app: &App) {
    app.hits.add(area, Hit::Key(KeyCode::Char('L')));
    let width = area.width as usize;
    let line = if let Some(job) = &app.job {
        let elapsed = job.started.elapsed().as_secs();
        let mut spans = vec![
            Span::styled(
                format!(" {} ", SPINNER[app.frame % SPINNER.len()]),
                accent(),
            ),
            Span::styled(clean(&job.label), bold()),
            Span::styled(format!("  {elapsed}s"), dim()),
        ];
        if let Some(last) = &job.last_line {
            let used = width_of(&spans) as usize + 2;
            spans.push(Span::styled(
                format!("  {}", fit(last, width.saturating_sub(used))),
                dim(),
            ));
        }
        Line::from(spans)
    } else if let Some(status) = &app.status {
        let style = match status.tone {
            Tone::Info => Style::default(),
            Tone::Success => fg(Color::Green),
            Tone::Error => fg(Color::Red).add_modifier(Modifier::BOLD),
        };
        Line::styled(
            format!(" {}", fit(&status.text, width.saturating_sub(1))),
            style,
        )
    } else {
        Line::styled(
            format!(" {}", fit(&idle_summary(app), width.saturating_sub(1))),
            dim(),
        )
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// What the strip says with no job running and nothing to report.
fn idle_summary(app: &App) -> String {
    let mut parts = Vec::new();
    match &app.tools.plan {
        Some(plan) => {
            let changes = plan.changes().count();
            parts.push(if changes == 0 {
                "tools up to date".to_string()
            } else {
                format!("{changes} tool change(s) planned, a applies them")
            });
        }
        None => parts.push("looking up tools".into()),
    }
    if !app.dotfiles.edited.is_empty() {
        parts.push(format!(
            "{} dotfile(s) edited in place",
            app.dotfiles.edited.len()
        ));
    }
    if let Some((incoming, _)) = &app.repos.data {
        let down: usize = incoming.iter().map(|repo| repo.commits.len()).sum();
        if down > 0 {
            parts.push(format!("{down} incoming commit(s)"));
        }
    }
    parts.push("L or a click here shows the log".into());
    parts.join(" · ")
}

fn draw_hints(frame: &mut Frame, area: Rect, app: &App) {
    let mut row = Row::new(app, area);
    row.push(vec![Span::raw(" ")], None);
    for hint in app.hints() {
        let spans = vec![
            Span::styled(hint.keys, accent()),
            Span::styled(format!(" {}", hint.label), dim()),
        ];
        if !row.push(spans, Some(Hit::Key(hint.code))) {
            break;
        }
        row.push(vec![Span::raw("  ")], None);
    }
    row.render(frame);
}

// ----- modals ---------------------------------------------------------------

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

/// Draws a dialog frame with a row of buttons at the bottom, and returns the
/// body area.
fn dialog(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    title: &str,
    size: (u16, u16),
    buttons: &[Button],
) -> Rect {
    let rect = centered(area, size.0, size.1);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(ACCENT))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(clean(title), bold()),
            Span::raw(" "),
        ]));
    let inner = block.inner(rect).inner(Margin::new(1, 0));
    frame.render_widget(block, rect);
    app.hits.add(rect, Hit::ModalBody);
    let [body, _, footer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    draw_buttons(frame, footer, app, buttons);
    body
}

/// Renders `lines` into `body` from line `scroll`, clamped, and records how
/// far the dialog can scroll.
fn scrolled(frame: &mut Frame, body: Rect, app: &App, lines: Vec<Line<'static>>, scroll: usize) {
    let height = body.height as usize;
    let max = lines.len().saturating_sub(height);
    app.modal_max.set(max);
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(scroll.min(max))
        .take(height)
        .collect();
    frame.render_widget(Paragraph::new(shown), body);
}

fn button(keys: &'static str, code: KeyCode, label: &str, primary: bool) -> Button {
    Button {
        keys,
        code,
        label: label.into(),
        primary,
    }
}

pub(super) const HELP: &[(&str, &str)] = &[
    ("Tabs", ""),
    ("1-5, Tab, Shift-Tab", "show a tab (or click it)"),
    ("To do", "what is waiting: changes, deploys, edits, commits"),
    ("Tools", "each tool with its config files and binaries"),
    ("Presets, Dotfiles", "sets of tools; every package of files"),
    ("Settings", "the repos, the options, the template variables"),
    ("The tree", ""),
    ("j/k, arrows, wheel", "move the cursor"),
    ("PgUp, PgDn, Home, End", "move a page, or to an end"),
    (
        "right, l",
        "open a line; with nothing to open, focus the detail pane",
    ),
    (
        "left, h",
        "close a line, go to its parent, or leave the detail pane",
    ),
    ("Enter", "open or close a line, or list its actions"),
    ("right click", "list a line's actions"),
    ("/", "filter the tree by name; Esc clears"),
    (":", "search every action"),
    (
        "J/K, Ctrl-d/u",
        "scroll the detail pane, a file's preview, or release notes",
    ),
    ("v", "preview a template as it renders, or as its source"),
    ("Everywhere", ""),
    (
        "a",
        "deploy the dotfiles and apply every planned tool change (asks before a tool changes)",
    ),
    ("U", "sync the repos, deploy, and apply (asks first)"),
    ("L", "open the log (or click the job line)"),
    ("q, Esc", "quit; twice while a job runs"),
    ("Tools", ""),
    ("space", "mark a tool, or open and close a group"),
    ("right, Enter", "on a required tool, go to its line"),
    ("m", "mark or clear every shown tool"),
    ("g", "group by status, preset, or category, or list by name"),
    ("u", "install or update the marked or highlighted tools"),
    ("r, x", "reinstall, uninstall"),
    ("b", "roll back to a version the tool kept"),
    ("e", "edit a config file"),
    ("n, R", "add a tool, look versions up again"),
    ("Presets", ""),
    ("space", "turn the preset on or off for this host"),
    ("n", "create a preset from the marked tools"),
    ("Dotfiles", ""),
    ("d, c", "deploy, capture in-place edits"),
    ("p", "switch to the next palette"),
    ("f", "pick a Nerd Font, install it, and redeploy"),
    ("e", "edit a file in $VISUAL or $EDITOR"),
    ("n, A, P", "new file, adopt a file from home, new package"),
    ("Settings", ""),
    ("space", "open or close a section"),
    ("s, R", "sync the repos now, check them again"),
    (
        "e, Enter",
        "change an option; set a variable's value on this host",
    ),
    ("n, x", "declare a variable; remove one no template names"),
    (
        "e, R on a problem",
        "open its config file to fix it; read the config again",
    ),
    ("To do", ""),
    ("right, l", "open a line, or show it in its own tab"),
    ("left, h", "close a line, or go to the line a file is under"),
    ("d, c, s", "deploy, capture edits, sync"),
    ("o", "open dfutil on this tab, or not"),
    ("Mouse", ""),
    ("click", "select; a tab, key chip, or button runs it"),
    (
        "click a line",
        "open or close a group, a tool, or a section",
    ),
    ("a preset's arrow", "click it to open or close the preset"),
    (
        "double click",
        "the same as Enter, on a preset, a package, or a line that holds no others",
    ),
    (
        "scrollbar",
        "click or drag to move the tree or the detail pane",
    ),
    ("[ ] and [x] boxes", "mark a tool, turn a preset on or off"),
    (
        "wheel",
        "move the cursor, scroll the detail pane or a dialog",
    ),
    ("Dialogs and menus", ""),
    (
        "up/down, Tab",
        "move between a form's fields or a menu's lines",
    ),
    ("left/right", "change a choice; pick Yes or No, then Enter"),
    (
        "Enter, Esc",
        "run the highlighted menu line, close the menu",
    ),
    ("a line's own key", "runs it from its menu"),
];

/// The keys of a menu, shown in its bottom border.
const MENU_HINT: &str = " enter runs, esc closes ";

/// The columns the help dialog gives the keys, before what they do.
const HELP_KEYS: usize = 24;

/// The columns a dialog's border and margin take from its width.
const DIALOG_EDGES: u16 = 4;

/// The help dialog's lines for a body `width` columns wide. What a key
/// does wraps under itself when it doesn't fit beside the key.
pub(super) fn help_lines(width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (keys, what) in HELP {
        if what.is_empty() {
            lines.push(Line::styled(*keys, accent()));
            continue;
        }
        let mut label = format!("  {keys:<22}");
        for part in wrap(what, width.saturating_sub(HELP_KEYS)) {
            let label = std::mem::replace(&mut label, " ".repeat(HELP_KEYS));
            lines.push(Line::from(vec![
                Span::styled(label, bold()),
                Span::raw(part),
            ]));
        }
    }
    lines
}

fn draw_help(frame: &mut Frame, area: Rect, app: &App, scroll: usize) {
    // Wide enough for the longest line, when the terminal is.
    let widest = HELP.iter().map(|(_, what)| what.chars().count()).max();
    let width = ((HELP_KEYS + widest.unwrap_or(0)) as u16 + DIALOG_EDGES).min(area.width);
    let lines = help_lines(width.saturating_sub(DIALOG_EDGES) as usize);
    let height = lines.len() as u16 + 4;
    let close = [button("esc", KeyCode::Esc, "Close", true)];
    let body = dialog(frame, area, app, "Keys and mouse", (width, height), &close);
    scrolled(frame, body, app, lines, scroll);
}

fn draw_log(frame: &mut Frame, area: Rect, app: &App, scroll: Option<usize>) {
    let lines: Vec<Line<'static>> = if app.log.is_empty() {
        vec![Line::styled("Nothing logged yet.", dim())]
    } else {
        app.log
            .iter()
            .map(|line| {
                Line::styled(
                    line.text.clone(),
                    if line.error {
                        fg(Color::Red)
                    } else {
                        Style::default()
                    },
                )
            })
            .collect()
    };
    let size = (area.width.saturating_sub(6), area.height.saturating_sub(4));
    let title = if scroll.is_none() {
        "Log, following new lines"
    } else {
        "Log"
    };
    let close = [button("esc", KeyCode::Esc, "Close", true)];
    let body = dialog(frame, area, app, title, size, &close);
    // Following shows the newest lines.
    scrolled(frame, body, app, lines, scroll.unwrap_or(usize::MAX));
}

fn draw_confirm(frame: &mut Frame, area: Rect, app: &App, confirm: &Confirm) {
    let lines: Vec<Line<'static>> = confirm
        .lines
        .iter()
        .map(|line| Line::styled(clean(line), diff_style(line)))
        .collect();
    let buttons = if confirm.asks() {
        vec![
            button("y", KeyCode::Char('y'), "Confirm", confirm.yes),
            button("n", KeyCode::Char('n'), "Cancel", !confirm.yes),
        ]
    } else {
        vec![button("esc", KeyCode::Esc, "Close", true)]
    };
    let height = lines.len() as u16 + 5;
    let width = area.width.saturating_sub(8).min(90);
    let body = dialog(frame, area, app, &confirm.title, (width, height), &buttons);
    scrolled(frame, body, app, lines, confirm.scroll);
}

fn input_spans(input: &Input, focused: bool, mask: bool) -> Vec<Span<'static>> {
    let chars: Vec<char> = input
        .text()
        .chars()
        .map(|character| if mask { '*' } else { character })
        .collect();
    if !focused {
        return vec![Span::raw(clean(&chars.iter().collect::<String>()))];
    }
    let cursor = input.cursor().min(chars.len());
    let before: String = chars[..cursor].iter().collect();
    let at: String = chars.get(cursor).map_or(" ".into(), |c| c.to_string());
    let after: String = chars.iter().skip(cursor + 1).collect();
    vec![
        Span::raw(clean(&before)),
        Span::styled(
            clean(&at),
            Style::default().add_modifier(Modifier::REVERSED),
        ),
        Span::raw(clean(&after)),
    ]
}

fn draw_fonts(frame: &mut Frame, area: Rect, app: &App, picker: &FontPicker) {
    let buttons = [
        button("enter", KeyCode::Enter, "Use this font", true),
        button("esc", KeyCode::Esc, "Cancel", false),
    ];
    let size = (
        area.width.saturating_sub(8).min(76),
        area.height.saturating_sub(4).min(30),
    );
    let body = dialog(frame, area, app, "Pick a Nerd Font", size, &buttons);
    let [filter, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(body);
    let mut spans = vec![Span::styled("filter ", dim())];
    spans.extend(input_spans(&picker.filter, true, false));
    frame.render_widget(Paragraph::new(Line::from(spans)), filter);

    let active = app.session.workspace.font();
    let lines: Vec<Line<'static>> = picker
        .fonts()
        .into_iter()
        .map(|font| {
            let on = Some(font) == active;
            Line::from(vec![
                Span::styled(if on { "● " } else { "○ " }, fg(ACCENT)),
                Span::raw(format!("{:<26} ", font.name)),
                Span::styled(font.family(), dim()),
            ])
        })
        .collect();
    if lines.is_empty() {
        frame.render_widget(Paragraph::new("No font matches.").style(dim()), list);
        return;
    }
    draw_rows(frame, list, app, &picker.list, lines, true, Hit::FontItem);
}

/// A menu: beside the line or pointer it was opened from, or in the middle
/// of the screen when it is the search over every action.
fn draw_menu(frame: &mut Frame, area: Rect, app: &App, menu: &Menu) {
    let shown = menu.shown();
    let widest = |text: fn(&super::app::MenuItem) -> &str| {
        menu.items
            .iter()
            .map(|item| clean(text(item)).chars().count())
            .max()
            .unwrap_or(0)
    };
    let keys = widest(|item| &item.keys);
    let labels = widest(|item| &item.label);
    let searching = menu.filter.is_some();
    // A search keeps its size as typing narrows it.
    let rows = if searching {
        menu.items.len()
    } else {
        shown.len()
    };
    // Wide enough for the hint in the bottom border, corners included.
    let width = (keys + labels + 6)
        .max(clean(&menu.title).chars().count() + 6)
        .max(MENU_HINT.chars().count() + 2)
        .max(if searching { 44 } else { 0 })
        .min(area.width as usize) as u16;
    // The search leaves some of the screen behind it in view.
    let tallest = if searching {
        (area.height as usize * 2 / 3).max(8)
    } else {
        area.height as usize
    };
    let height = (rows + 2 + usize::from(searching))
        .min(tallest)
        .min(area.height as usize) as u16;
    let rect = match menu.at {
        Some((x, y)) => {
            let x = x.min(area.right().saturating_sub(width));
            // Under the line when there is room, over it when there isn't.
            let y = if y + 1 + height <= area.bottom() {
                y + 1
            } else {
                y.saturating_sub(height).max(area.y)
            };
            Rect::new(x, y, width, height)
        }
        None => centered(area, width, height),
    };
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(ACCENT))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(clean(&menu.title), bold()),
            Span::raw(" "),
        ]))
        .title_bottom(Line::styled(MENU_HINT, dim()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    app.hits.add(rect, Hit::ModalBody);
    let list = match &menu.filter {
        Some(filter) => {
            let [input, list] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
            let mut spans = vec![Span::styled(" : ", accent())];
            spans.extend(input_spans(filter, true, false));
            frame.render_widget(Paragraph::new(Line::from(spans)), input);
            list
        }
        None => inner,
    };
    if shown.is_empty() {
        frame.render_widget(Paragraph::new(" No action matches.").style(dim()), list);
        return;
    }
    let lines = shown
        .iter()
        .map(|index| {
            let item = &menu.items[*index];
            Line::from(vec![
                Span::styled(format!(" {:<keys$}", clean(&item.keys)), accent()),
                Span::raw(format!("  {}", clean(&item.label))),
            ])
        })
        .collect();
    draw_rows(frame, list, app, &menu.list, lines, true, Hit::MenuItem);
}

fn draw_form(frame: &mut Frame, area: Rect, app: &App, form: &Form) {
    let width = area.width.saturating_sub(8).min(86);
    let height = form.fields.len() as u16 + 8;
    let buttons = [
        button("enter", KeyCode::Enter, "Save", true),
        button("esc", KeyCode::Esc, "Cancel", false),
        button("tab", KeyCode::Tab, "Next field", false),
    ];
    let body = dialog(frame, area, app, &form.title, (width, height), &buttons);
    let mut lines: Vec<Line> = Vec::new();
    for (index, field) in form.fields.iter().enumerate() {
        let focused = index == form.focus;
        if (index as u16) < body.height {
            app.hits.add(
                Rect::new(body.x, body.y + index as u16, body.width, 1),
                Hit::FormField(index),
            );
        }
        let mut spans = vec![
            Span::styled(if focused { "› " } else { "  " }, fg(ACCENT)),
            Span::styled(
                format!("{:<22} ", field.label),
                if focused { bold() } else { dim() },
            ),
        ];
        match &field.kind {
            FieldKind::Text => spans.extend(input_spans(&field.input, focused, false)),
            FieldKind::Secret => spans.extend(input_spans(&field.input, focused, true)),
            FieldKind::Choice { options, selected } => {
                spans.push(Span::styled("‹ ", dim()));
                spans.push(Span::styled(options[*selected].clone(), fg(ACCENT)));
                spans.push(Span::styled(" ›", dim()));
            }
            FieldKind::Check(value) => spans.push(if *value {
                Span::styled("[x]", fg(ACCENT).add_modifier(Modifier::BOLD))
            } else {
                Span::styled("[ ]", dim())
            }),
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::raw(""));
    match &form.error {
        Some(error) => lines.push(Line::styled(
            clean(error),
            fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
        None => lines.push(Line::styled(clean(&form.fields[form.focus].hint), dim())),
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
}
