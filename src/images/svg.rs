//! A terminal screen as a grid of cells, and the SVG it comes out as.
//!
//! Every character is placed on its own column, so the picture lines up
//! whatever monospace font the reader has. Box-drawing characters are drawn
//! as lines, which meet from cell to cell where a font's glyphs would leave
//! gaps. Nothing in the SVG needs a script, so it shows in an `<img>`.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use std::fmt::Write as _;

/// The second line of every SVG drawn here. The test that keeps `docs/img`
/// current takes a file for its own by this line.
pub(crate) const GENERATED_MARK: &str = "<!-- Drawn by src/images.rs: change the code, then run `DFUTIL_WRITE_IMAGES=1 cargo test images`. -->";

const CELL_WIDTH: usize = 9;
const CELL_HEIGHT: usize = 18;
const MARGIN_X: usize = 14;
const MARGIN_Y: usize = 12;
/// How far under the top of its cell a row's text sits.
const BASELINE: usize = 13;

pub(crate) type Rgb = (u8, u8, u8);

/// The colors of the terminal the images are drawn in: Catppuccin Mocha.
/// The UI asks for the terminal's sixteen named colors, so a picture needs
/// one fixed set of them.
const TERMINAL_BACKGROUND: Rgb = (0x1e, 0x1e, 0x2e);
const TERMINAL_FOREGROUND: Rgb = (0xcd, 0xd6, 0xf4);
const ANSI_COLORS: [Rgb; 16] = [
    (0x45, 0x47, 0x5a),
    (0xf3, 0x8b, 0xa8),
    (0xa6, 0xe3, 0xa1),
    (0xf9, 0xe2, 0xaf),
    (0x89, 0xb4, 0xfa),
    (0xf5, 0xc2, 0xe7),
    (0x94, 0xe2, 0xd5),
    (0xba, 0xc2, 0xde),
    (0x58, 0x5b, 0x70),
    (0xf3, 0x8b, 0xa8),
    (0xa6, 0xe3, 0xa1),
    (0xf9, 0xe2, 0xaf),
    (0x89, 0xb4, 0xfa),
    (0xf5, 0xc2, 0xe7),
    (0x94, 0xe2, 0xd5),
    (0xa6, 0xad, 0xc8),
];

/// How much of the text color survives `dim`, in percent.
const DIM_PERCENT: u32 = 60;

/// The color of an xterm 256-color index.
fn xterm_color(index: u8) -> Rgb {
    match index {
        0..=15 => ANSI_COLORS[usize::from(index)],
        16..=231 => {
            let cube = index - 16;
            let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
            (level(cube / 36), level(cube / 6 % 6), level(cube % 6))
        }
        232..=255 => {
            let gray = 8 + 10 * (index - 232);
            (gray, gray, gray)
        }
    }
}

/// The color a cell asks for, or `None` for the terminal's own.
fn rgb_of(color: Color) -> Option<Rgb> {
    let index = match color {
        Color::Reset => return None,
        Color::Rgb(red, green, blue) => return Some((red, green, blue)),
        Color::Indexed(index) => index,
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
    };
    Some(xterm_color(index))
}

/// `foreground` faded toward `background`.
fn mix(foreground: Rgb, background: Rgb) -> Rgb {
    let blend = |front: u8, back: u8| {
        ((u32::from(front) * DIM_PERCENT + u32::from(back) * (100 - DIM_PERCENT)) / 100) as u8
    };
    (
        blend(foreground.0, background.0),
        blend(foreground.1, background.1),
        blend(foreground.2, background.2),
    )
}

/// How a cell is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Look {
    pub foreground: Rgb,
    /// `None` leaves the terminal's own background showing.
    pub background: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

impl Look {
    /// Plain text in the terminal's own colors.
    pub(crate) const PLAIN: Look = Look {
        foreground: TERMINAL_FOREGROUND,
        background: None,
        bold: false,
        italic: false,
        underline: false,
        strike: false,
    };

    /// Plain text in one of the terminal's sixteen colors.
    pub(crate) fn ansi(index: u8) -> Look {
        Look {
            foreground: ANSI_COLORS[usize::from(index % 16)],
            ..Look::PLAIN
        }
    }

    pub(crate) fn bold(self) -> Look {
        Look { bold: true, ..self }
    }

    /// The same colors the other way round: the text in the terminal's
    /// background color, on a block of the text's own.
    pub(crate) fn reversed(self) -> Look {
        Look {
            foreground: self.background.unwrap_or(TERMINAL_BACKGROUND),
            background: Some(self.foreground),
            ..self
        }
    }

    /// The look a terminal gives a cell of this color and these attributes.
    fn of(foreground: Color, background: Color, modifier: Modifier) -> Look {
        let mut foreground = rgb_of(foreground).unwrap_or(TERMINAL_FOREGROUND);
        let mut background = rgb_of(background);
        if modifier.contains(Modifier::REVERSED) {
            let shown = background.unwrap_or(TERMINAL_BACKGROUND);
            background = Some(foreground);
            foreground = shown;
        }
        if modifier.contains(Modifier::DIM) {
            foreground = mix(foreground, background.unwrap_or(TERMINAL_BACKGROUND));
        }
        Look {
            foreground,
            background,
            bold: modifier.contains(Modifier::BOLD),
            italic: modifier.contains(Modifier::ITALIC),
            underline: modifier.contains(Modifier::UNDERLINED),
            strike: modifier.contains(Modifier::CROSSED_OUT),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Cell {
    character: char,
    look: Look,
    /// The mouse pointer's tip is on this cell.
    pointer: bool,
}

const BLANK: Cell = Cell {
    character: ' ',
    look: Look::PLAIN,
    pointer: false,
};

/// A terminal screen of fixed size.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Screen {
    rows: Vec<Vec<Cell>>,
}

impl Screen {
    pub(crate) fn blank(rows: usize, columns: usize) -> Self {
        Screen {
            rows: vec![vec![BLANK; columns]; rows],
        }
    }

    /// What a terminal shows for `buffer`, the frame the UI drew.
    pub(crate) fn of_buffer(buffer: &Buffer) -> Self {
        let area = buffer.area;
        let rows = (area.top()..area.bottom())
            .map(|row| {
                (area.left()..area.right())
                    .map(|column| {
                        let cell = &buffer[(column, row)];
                        let hidden = cell.modifier.contains(Modifier::HIDDEN);
                        let character = cell.symbol().chars().next().unwrap_or(' ');
                        Cell {
                            character: if hidden || character.is_control() {
                                ' '
                            } else {
                                character
                            },
                            look: Look::of(cell.fg, cell.bg, cell.modifier),
                            pointer: false,
                        }
                    })
                    .collect()
            })
            .collect();
        Screen { rows }
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn columns(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }

    /// Writes `text` from a spot of the grid, as far as it fits.
    pub(crate) fn print(&mut self, row: usize, column: usize, text: &str, look: Look) {
        let Some(cells) = self.rows.get_mut(row) else {
            return;
        };
        for (cell, character) in cells.iter_mut().skip(column).zip(text.chars()) {
            cell.character = character;
            cell.look = look;
        }
    }

    /// Puts the mouse pointer's tip on a cell.
    pub(crate) fn point_at(&mut self, row: usize, column: usize) {
        if let Some(cell) = self
            .rows
            .get_mut(row)
            .and_then(|cells| cells.get_mut(column))
        {
            cell.pointer = true;
        }
    }

    /// This screen with one more row under it.
    pub(crate) fn with_row_below(mut self) -> Self {
        self.rows.push(vec![BLANK; self.columns()]);
        self
    }

    /// The text of the screen, a line for each row.
    pub(crate) fn text(&self) -> String {
        self.rows
            .iter()
            .map(|cells| {
                let line: String = cells.iter().map(|cell| cell.character).collect();
                format!("{}\n", line.trim_end())
            })
            .collect()
    }

    /// Writes `to` over every place a row spells `from`. The two are the
    /// same length, so nothing beside them moves.
    pub(crate) fn replace(&mut self, from: &str, to: &str) {
        let from: Vec<char> = from.chars().collect();
        let to: Vec<char> = to.chars().collect();
        assert_eq!(from.len(), to.len(), "a replacement keeps the length");
        for cells in &mut self.rows {
            let mut column = 0;
            while column + from.len() <= cells.len() {
                let spelled = cells[column..]
                    .iter()
                    .zip(&from)
                    .all(|(cell, character)| cell.character == *character);
                if spelled {
                    for (cell, character) in cells[column..].iter_mut().zip(&to) {
                        cell.character = *character;
                    }
                    column += from.len();
                } else {
                    column += 1;
                }
            }
        }
    }

    /// The screen as an SVG, titled `title` for the viewers that read one.
    pub(crate) fn to_svg(&self, title: &str) -> String {
        let mut svg = svg_start(self.rows(), self.columns(), title);
        let _ = writeln!(svg, "<g shape-rendering=\"crispEdges\">");
        for (row, cells) in self.rows.iter().enumerate() {
            write_backgrounds(&mut svg, row, cells);
        }
        let _ = writeln!(svg, "</g>");
        let _ = writeln!(svg, "{TEXT_GROUP}");
        for (row, cells) in self.rows.iter().enumerate() {
            write_lines(&mut svg, row, cells);
            write_text(&mut svg, row, cells);
        }
        for (row, cells) in self.rows.iter().enumerate() {
            write_pointers(&mut svg, row, cells);
        }
        svg_end(svg)
    }
}

/// The opening of an SVG for a grid of `rows` by `columns`: the terminal's
/// background, and the margin the grid is drawn inside.
fn svg_start(rows: usize, columns: usize, title: &str) -> String {
    let width = columns * CELL_WIDTH + 2 * MARGIN_X;
    let height = rows * CELL_HEIGHT + 2 * MARGIN_Y;
    let mut svg = String::new();
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\">"
    );
    let _ = writeln!(svg, "{GENERATED_MARK}");
    let _ = writeln!(svg, "<title>{}</title>", escape(title));
    let _ = writeln!(
        svg,
        "<rect width=\"{width}\" height=\"{height}\" rx=\"8\" fill=\"{}\"/>",
        hex(TERMINAL_BACKGROUND)
    );
    let _ = writeln!(svg, "<g transform=\"translate({MARGIN_X} {MARGIN_Y})\">");
    svg
}

/// The text group's opening tag, which sets the font for every row in it.
const TEXT_GROUP: &str = concat!(
    "<g font-family=\"ui-monospace, SFMono-Regular, Menlo, Consolas, 'DejaVu Sans Mono', monospace\"",
    " font-size=\"15\" xml:space=\"preserve\">"
);

/// `svg` closed: the text group, the margin's group and the SVG itself.
fn svg_end(mut svg: String) -> String {
    let _ = writeln!(svg, "</g>");
    let _ = writeln!(svg, "</g>");
    let _ = writeln!(svg, "</svg>");
    svg
}

/// One rectangle for each stretch of a row with the same background.
fn write_backgrounds(svg: &mut String, row: usize, cells: &[Cell]) {
    let mut column = 0;
    while column < cells.len() {
        let Some(background) = cells[column].look.background else {
            column += 1;
            continue;
        };
        let start = column;
        while column < cells.len() && cells[column].look.background == Some(background) {
            column += 1;
        }
        let _ = writeln!(
            svg,
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{CELL_HEIGHT}\" fill=\"{}\"/>",
            start * CELL_WIDTH,
            row * CELL_HEIGHT,
            (column - start) * CELL_WIDTH,
            hex(background)
        );
    }
}

/// The lines of a box-drawing character: which of its cell's four edges a
/// line runs to from the middle, how thick, and whether a corner is round.
#[derive(Clone, Copy)]
struct BoxLines {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    heavy: bool,
    round: bool,
}

fn box_lines(character: char) -> Option<BoxLines> {
    let (arms, heavy, round) = match character {
        '─' => ("lr", false, false),
        '│' => ("ud", false, false),
        '┃' => ("ud", true, false),
        '┌' => ("dr", false, false),
        '┐' => ("dl", false, false),
        '└' => ("ur", false, false),
        '┘' => ("ul", false, false),
        '╭' => ("dr", false, true),
        '╮' => ("dl", false, true),
        '╰' => ("ur", false, true),
        '╯' => ("ul", false, true),
        '├' => ("udr", false, false),
        '┤' => ("udl", false, false),
        '┬' => ("dlr", false, false),
        '┴' => ("ulr", false, false),
        '┼' => ("udlr", false, false),
        _ => return None,
    };
    Some(BoxLines {
        up: arms.contains('u'),
        down: arms.contains('d'),
        left: arms.contains('l'),
        right: arms.contains('r'),
        heavy,
        round,
    })
}

/// The path of one box-drawing character in the cell at `left`, `top`. The
/// middle sits on half pixels, so a line one pixel wide stays sharp.
fn box_path(lines: BoxLines, left: usize, top: usize) -> String {
    let (right, bottom) = (left + CELL_WIDTH, top + CELL_HEIGHT);
    let middle_x = format!("{}.5", left + CELL_WIDTH / 2);
    let middle_y = format!("{}.5", top + CELL_HEIGHT / 2);
    if lines.round {
        // A corner has two arms: one up or down, one left or right.
        const RADIUS: usize = 4;
        let (edge_y, near_y) = if lines.up {
            (top, top + CELL_HEIGHT / 2 - RADIUS)
        } else {
            (bottom, top + CELL_HEIGHT / 2 + 1 + RADIUS)
        };
        let (edge_x, near_x) = if lines.left {
            (left, left + CELL_WIDTH / 2 - RADIUS)
        } else {
            (right, left + CELL_WIDTH / 2 + 1 + RADIUS)
        };
        return format!(
            "M{middle_x} {edge_y}V{near_y}Q{middle_x} {middle_y} {near_x} {middle_y}H{edge_x}"
        );
    }
    let mut path = String::new();
    match (lines.up, lines.down) {
        (true, true) => {
            let _ = write!(path, "M{middle_x} {top}V{bottom}");
        }
        (true, false) => {
            let _ = write!(path, "M{middle_x} {top}V{middle_y}");
        }
        (false, true) => {
            let _ = write!(path, "M{middle_x} {middle_y}V{bottom}");
        }
        (false, false) => {}
    }
    match (lines.left, lines.right) {
        (true, true) => {
            let _ = write!(path, "M{left} {middle_y}H{right}");
        }
        (true, false) => {
            let _ = write!(path, "M{left} {middle_y}H{middle_x}");
        }
        (false, true) => {
            let _ = write!(path, "M{middle_x} {middle_y}H{right}");
        }
        (false, false) => {}
    }
    path
}

/// The box-drawing characters of a row as lines: one path for each color
/// and thickness, in the order they first appear.
fn write_lines(svg: &mut String, row: usize, cells: &[Cell]) {
    let mut paths: Vec<((Rgb, bool), String)> = Vec::new();
    for (column, cell) in cells.iter().enumerate() {
        let Some(lines) = box_lines(cell.character) else {
            continue;
        };
        let key = (cell.look.foreground, lines.heavy);
        let path = box_path(lines, column * CELL_WIDTH, row * CELL_HEIGHT);
        match paths.iter_mut().find(|(known, _)| *known == key) {
            Some((_, whole)) => whole.push_str(&path),
            None => paths.push((key, path)),
        }
    }
    for ((color, heavy), path) in paths {
        let width = if heavy { 3 } else { 1 };
        let _ = writeln!(
            svg,
            "<path d=\"{path}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{width}\"/>",
            hex(color)
        );
    }
}

/// The text of a row: one `tspan` for each stretch in the same style, with an
/// x for every character so each lands on its own column.
fn write_text(svg: &mut String, row: usize, cells: &[Cell]) {
    let mut runs: Vec<(Look, Vec<(usize, char)>)> = Vec::new();
    for (column, cell) in cells.iter().enumerate() {
        let Look {
            underline, strike, ..
        } = cell.look;
        let invisible =
            box_lines(cell.character).is_some() || (cell.character == ' ' && !underline && !strike);
        if invisible {
            continue;
        }
        // The background is drawn on its own, so it does not split a run.
        let look = Look {
            background: None,
            ..cell.look
        };
        match runs.last_mut() {
            Some((last, characters)) if *last == look => characters.push((column, cell.character)),
            _ => runs.push((look, vec![(column, cell.character)])),
        }
    }
    if runs.is_empty() {
        return;
    }
    let _ = write!(svg, "<text y=\"{}\">", row * CELL_HEIGHT + BASELINE);
    for (look, characters) in runs {
        let positions: Vec<String> = characters
            .iter()
            .map(|(column, _)| (column * CELL_WIDTH).to_string())
            .collect();
        let _ = write!(
            svg,
            "<tspan x=\"{}\" fill=\"{}\"",
            positions.join(" "),
            hex(look.foreground)
        );
        if look.bold {
            let _ = write!(svg, " font-weight=\"bold\"");
        }
        if look.italic {
            let _ = write!(svg, " font-style=\"italic\"");
        }
        let decoration = match (look.underline, look.strike) {
            (true, true) => Some("underline line-through"),
            (true, false) => Some("underline"),
            (false, true) => Some("line-through"),
            (false, false) => None,
        };
        if let Some(decoration) = decoration {
            let _ = write!(svg, " text-decoration=\"{decoration}\"");
        }
        let text: String = characters.iter().map(|(_, character)| character).collect();
        let _ = write!(svg, ">{}</tspan>", escape(&text));
    }
    let _ = writeln!(svg, "</text>");
}

/// A mouse pointer for each cell of a row that has one: an arrow whose tip
/// is on the middle of the cell.
fn write_pointers(svg: &mut String, row: usize, cells: &[Cell]) {
    for (column, cell) in cells.iter().enumerate() {
        if !cell.pointer {
            continue;
        }
        let tip_x = column * CELL_WIDTH + CELL_WIDTH / 2;
        let tip_y = row * CELL_HEIGHT + CELL_HEIGHT / 2;
        let point = |x: usize, y: usize| format!("{} {}", tip_x + x, tip_y + y);
        let _ = writeln!(
            svg,
            "<path d=\"M{}L{}L{}L{}L{}L{}L{}Z\" fill=\"{}\" stroke=\"{}\"/>",
            point(0, 0),
            point(0, 15),
            point(4, 11),
            point(7, 17),
            point(9, 16),
            point(6, 10),
            point(11, 10),
            hex(TERMINAL_FOREGROUND),
            hex(TERMINAL_BACKGROUND)
        );
    }
}

fn hex((red, green, blue): Rgb) -> String {
    format!("#{red:02x}{green:02x}{blue:02x}")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// One screen of an animation, and how long it stays up.
pub(crate) struct Frame {
    pub screen: Screen,
    pub milliseconds: u32,
}

/// Screens shown one after another on a loop, and the SVG they come out as.
///
/// The SVG plays with CSS alone, which a browser runs even in an `<img>`,
/// where scripts do not. Each row is written once for every different way it
/// looks across the frames, and shown only during the frames that look that
/// way, so the rows a scene leaves alone cost nothing per frame. A reader who
/// has asked for less motion sees the frame `still` and nothing moves.
pub(crate) struct Animation {
    frames: Vec<Frame>,
    still: usize,
}

/// One way a row looks, and the frames it looks that way in.
struct RowLook<'a> {
    row: usize,
    cells: &'a [Cell],
    frames: Vec<usize>,
}

impl Animation {
    /// `frames` on a loop, standing still on the frame `still` for readers
    /// who prefer less motion. Every frame is the same size.
    pub(crate) fn new(frames: Vec<Frame>, still: usize) -> Self {
        assert!(still < frames.len(), "the still frame is one of the frames");
        assert!(
            frames.iter().all(|frame| frame.milliseconds > 0),
            "every frame shows for some time"
        );
        let size = |frame: &Frame| (frame.screen.rows(), frame.screen.columns());
        assert!(
            frames.iter().all(|frame| size(frame) == size(&frames[0])),
            "every frame is the same size"
        );
        Animation { frames, still }
    }

    fn milliseconds(&self) -> u32 {
        self.frames.iter().map(|frame| frame.milliseconds).sum()
    }

    /// Every way each row looks, row by row, in the order they first appear.
    fn row_looks(&self) -> Vec<RowLook<'_>> {
        let mut looks: Vec<RowLook> = Vec::new();
        for row in 0..self.frames[0].screen.rows() {
            let first = looks.len();
            for (index, frame) in self.frames.iter().enumerate() {
                let cells = frame.screen.rows[row].as_slice();
                match looks[first..].iter_mut().find(|look| look.cells == cells) {
                    Some(look) => look.frames.push(index),
                    None => looks.push(RowLook {
                        row,
                        cells,
                        frames: vec![index],
                    }),
                }
            }
        }
        // A blank row draws nothing, so it needs no frames of its own. A
        // space draws something only with a background or a line through it.
        looks.retain(|look| {
            look.cells.iter().any(|cell| {
                cell.character != ' '
                    || cell.pointer
                    || cell.look.background.is_some()
                    || cell.look.underline
                    || cell.look.strike
            })
        });
        looks
    }

    /// The CSS keyframes that show something only during `frames`: visible
    /// from the start of each run of them to the start of the next frame.
    fn keyframes(&self, name: &str, frames: &[usize]) -> String {
        let total = u64::from(self.milliseconds());
        let mut css = format!("@keyframes {name}{{");
        let mut start = 0u64;
        let mut was_visible = None;
        for (index, frame) in self.frames.iter().enumerate() {
            let visible = frames.contains(&index);
            if was_visible != Some(visible) {
                // Thousandths of a percent, worked out in integers so the
                // output is the same everywhere.
                let at = start * 100_000 / total;
                let state = if visible { "visible" } else { "hidden" };
                let _ = write!(css, "{}.{:03}%{{visibility:{state}}}", at / 1000, at % 1000);
                was_visible = Some(visible);
            }
            start += u64::from(frame.milliseconds);
        }
        css.push('}');
        css
    }

    /// The animation as an SVG, titled `title` for the viewers that read one.
    pub(crate) fn to_svg(&self, title: &str) -> String {
        let first = &self.frames[0].screen;
        let mut svg = svg_start(first.rows(), first.columns(), title);
        let looks = self.row_looks();

        // One class per set of frames, shared by every row shown in them.
        let mut classes: Vec<&[usize]> = Vec::new();
        let mut indices = Vec::new();
        for look in &looks {
            let frames = look.frames.as_slice();
            let index = match classes.iter().position(|known| *known == frames) {
                Some(index) => index,
                None => {
                    classes.push(frames);
                    classes.len() - 1
                }
            };
            indices.push(index);
        }

        let total = self.milliseconds();
        let _ = writeln!(svg, "<style>");
        for (class, frames) in classes.iter().enumerate() {
            let _ = writeln!(svg, "{}", self.keyframes(&format!("f{class}"), frames));
            let hidden = if frames.contains(&self.still) {
                ""
            } else {
                "visibility:hidden;"
            };
            let _ = writeln!(
                svg,
                ".f{class}{{{hidden}animation:f{class} {total}ms step-end infinite}}"
            );
        }
        let _ = writeln!(
            svg,
            "@media (prefers-reduced-motion:reduce){{g[class]{{animation:none}}}}"
        );
        let _ = writeln!(svg, "</style>");

        // Each pass writes what it draws of a row inside that row's class.
        let pass = |svg: &mut String, draw: &dyn Fn(&mut String, usize, &[Cell])| {
            for (look, class) in looks.iter().zip(&indices) {
                let mut drawn = String::new();
                draw(&mut drawn, look.row, look.cells);
                if !drawn.is_empty() {
                    let _ = write!(svg, "<g class=\"f{class}\">\n{drawn}</g>\n");
                }
            }
        };
        let _ = writeln!(svg, "<g shape-rendering=\"crispEdges\">");
        pass(&mut svg, &write_backgrounds);
        let _ = writeln!(svg, "</g>");
        let _ = writeln!(svg, "{TEXT_GROUP}");
        pass(&mut svg, &|svg, row, cells| {
            write_lines(svg, row, cells);
            write_text(svg, row, cells);
        });
        pass(&mut svg, &write_pointers);
        svg_end(svg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    /// A one-row screen showing `text` as the UI would draw it in `style`.
    fn drawn(text: &str, style: Style) -> Screen {
        let mut buffer = Buffer::empty(Rect::new(0, 0, text.chars().count() as u16, 1));
        buffer.set_string(0, 0, text, style);
        Screen::of_buffer(&buffer)
    }

    fn showing(text: &str) -> Screen {
        drawn(text, Style::new())
    }

    #[test]
    fn a_named_color_comes_from_the_fixed_palette() {
        let svg = drawn("a", Style::new().fg(Color::Red).bg(Color::Indexed(232))).to_svg("t");
        assert!(svg.contains("fill=\"#f38ba8\">a</tspan>"), "{svg}");
        assert!(
            svg.contains("<rect x=\"0\" y=\"0\" width=\"9\" height=\"18\" fill=\"#080808\"/>"),
            "{svg}"
        );
        // Text with no color of its own takes the terminal's.
        assert!(
            showing("a")
                .to_svg("t")
                .contains("fill=\"#cdd6f4\">a</tspan>")
        );
    }

    #[test]
    fn reversed_swaps_the_colors_and_dim_fades_the_text() {
        let reversed = Style::new()
            .fg(Color::Blue)
            .add_modifier(Modifier::REVERSED);
        let svg = drawn("a", reversed).to_svg("t");
        assert!(svg.contains("fill=\"#1e1e2e\">a</tspan>"), "{svg}");
        assert!(svg.contains("height=\"18\" fill=\"#89b4fa\"/>"), "{svg}");

        let dim = Style::new().add_modifier(Modifier::DIM);
        let svg = drawn("a", dim).to_svg("t");
        assert!(svg.contains("fill=\"#878ca4\">a</tspan>"), "{svg}");
    }

    #[test]
    fn bold_italic_and_lines_through_text_are_drawn() {
        let style = Style::new()
            .add_modifier(Modifier::BOLD | Modifier::ITALIC)
            .add_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT);
        let svg = drawn("a b", style).to_svg("t");
        // The space between is underlined too, so it is part of the run.
        assert!(
            svg.contains(
                "<tspan x=\"0 9 18\" fill=\"#cdd6f4\" font-weight=\"bold\" font-style=\"italic\" text-decoration=\"underline line-through\">a b</tspan>"
            ),
            "{svg}"
        );
    }

    #[test]
    fn a_background_is_one_rectangle_across_changes_of_text_color() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        buffer.set_string(0, 0, "ab", Style::new().fg(Color::Red).bg(Color::Blue));
        buffer.set_string(2, 0, "cd", Style::new().fg(Color::Green).bg(Color::Blue));
        let svg = Screen::of_buffer(&buffer).to_svg("t");
        assert_eq!(svg.matches("<rect x=").count(), 1, "{svg}");
        assert!(svg.contains("<rect x=\"0\" y=\"0\" width=\"36\""), "{svg}");
        assert_eq!(svg.matches("<tspan").count(), 2, "{svg}");
    }

    #[test]
    fn each_character_is_placed_on_its_own_column() {
        let svg = showing("a  bc").to_svg("t");
        assert!(svg.contains("<text y=\"13\"><tspan x=\"0 27 36\""), "{svg}");
        assert!(svg.contains(">abc</tspan>"), "{svg}");
    }

    #[test]
    fn markup_in_the_text_and_the_title_is_escaped() {
        let svg = showing("<a&b>").to_svg("x < y");
        assert!(svg.contains(">&lt;a&amp;b&gt;</tspan>"), "{svg}");
        assert!(svg.contains("<title>x &lt; y</title>"), "{svg}");
    }

    #[test]
    fn box_characters_are_drawn_as_lines_that_meet() {
        let svg = showing("╭─┃x").to_svg("t");
        // The corner turns from the bottom edge to the right edge, where the
        // line beside it starts. The thick bar is a path of its own.
        assert!(
            svg.contains(
                "<path d=\"M4.5 18V14Q4.5 9.5 9 9.5H9M9 9.5H18\" fill=\"none\" stroke=\"#cdd6f4\" stroke-width=\"1\"/>"
            ),
            "{svg}"
        );
        assert!(
            svg.contains(
                "<path d=\"M22.5 0V18\" fill=\"none\" stroke=\"#cdd6f4\" stroke-width=\"3\"/>"
            ),
            "{svg}"
        );
        // Only the letter is left as text.
        assert!(
            svg.contains("<tspan x=\"27\" fill=\"#cdd6f4\">x</tspan>"),
            "{svg}"
        );
    }

    #[test]
    fn the_pointer_is_drawn_over_the_text() {
        let mut screen = showing("ab");
        screen.point_at(0, 1);
        let svg = screen.to_svg("t");
        let pointer = svg.find("<path d=\"M13 9L13 24").expect("a pointer");
        assert!(svg.find("</text>").unwrap() < pointer, "{svg}");
    }

    #[test]
    fn a_replacement_keeps_every_other_cell_in_place() {
        let mut screen = showing("at /tmp/abc/x and /tmp/abc");
        screen.replace("/tmp/abc", "/home/me");
        assert_eq!(screen.text(), "at /home/me/x and /home/me\n");
    }

    #[test]
    fn a_row_that_stays_the_same_is_written_once() {
        let mut first = Screen::blank(2, 3);
        first.print(0, 0, "top", Look::PLAIN);
        first.print(1, 0, "one", Look::PLAIN);
        let mut second = first.clone();
        second.print(1, 0, "two", Look::PLAIN);
        let frames = vec![
            Frame {
                screen: first,
                milliseconds: 100,
            },
            Frame {
                screen: second,
                milliseconds: 300,
            },
        ];
        let svg = Animation::new(frames, 1).to_svg("t");
        assert_eq!(svg.matches(">top</tspan>").count(), 1, "{svg}");
        // The row that changes shows each look only during its frame, and
        // the still frame is the one showing before any animation runs.
        assert!(
            svg.contains("@keyframes f1{0.000%{visibility:visible}25.000%{visibility:hidden}}"),
            "{svg}"
        );
        assert!(
            svg.contains("@keyframes f2{0.000%{visibility:hidden}25.000%{visibility:visible}}"),
            "{svg}"
        );
        assert!(svg.contains(".f1{visibility:hidden;animation:f1 400ms step-end infinite}"));
        assert!(svg.contains(".f2{animation:f2 400ms step-end infinite}"));
        assert!(svg.contains("@media (prefers-reduced-motion:reduce){g[class]{animation:none}}"));
    }

    #[test]
    fn every_svg_carries_the_generated_mark_on_its_second_line() {
        let still = showing("a").to_svg("t");
        let frames = vec![Frame {
            screen: showing("a"),
            milliseconds: 1,
        }];
        let moving = Animation::new(frames, 0).to_svg("t");
        for svg in [still, moving] {
            assert_eq!(svg.lines().nth(1), Some(GENERATED_MARK), "{svg}");
        }
    }
}
