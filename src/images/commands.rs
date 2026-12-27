//! The pictures of the command line in the docs: a command typed at a
//! prompt and what it prints, as a terminal would show them. The commands
//! run through the same code `dfutil` runs, on a demo home.

use super::Picture;
use super::demo::{Demo, SHOWN_HOME};
use super::svg::{Look, Screen};

/// The narrowest a picture of a command is, in columns.
const MINIMUM_COLUMNS: usize = 64;

/// The widest: a longer line carries over to the next row.
const MAXIMUM_COLUMNS: usize = 100;

/// Every picture of the command line.
pub(super) fn pictures() -> Vec<Picture> {
    vec![
        command(
            "command-status",
            "The output of dfutil status: each tool with its installed and available versions and why it is selected",
            &Demo::build(),
            &["status"],
        ),
        command(
            "command-plan",
            "The output of dfutil plan: the tool changes an apply would make",
            &Demo::build(),
            &["plan"],
        ),
        command(
            "command-apply",
            "The output of dfutil apply: each tool installed or upgraded, then the dotfiles deployed",
            &Demo::build(),
            &["apply"],
        ),
        command(
            "command-deploy-dry-run",
            "The output of dfutil deploy --dry-run: what a deploy would link and render",
            &Demo::build(),
            &["deploy", "--dry-run"],
        ),
        command(
            "command-var-list",
            "The output of dfutil var list: each template variable, with the secret one's value hidden",
            &Demo::build(),
            &["var", "list"],
        ),
        config_validate(),
    ]
}

fn config_validate() -> Picture {
    let demo = Demo::build();
    demo.break_config();
    command(
        "command-config-validate",
        "The output of dfutil config validate on a config with a mistake: the problem and a note, each naming its file and key",
        &demo,
        &["config", "validate"],
    )
}

/// Runs `dfutil` with `arguments` on `demo` and draws the command line and
/// everything it printed, to either stream, in the order it was printed.
fn command(name: &'static str, title: &str, demo: &Demo, arguments: &[&str]) -> Picture {
    let (_, printed) = demo.try_run(arguments);
    let home = demo.home().display().to_string();
    let output = printed.shown.replace(&home, SHOWN_HOME);
    let typed = format!("dfutil {}", arguments.join(" "));
    let lines: Vec<String> = output.lines().flat_map(carried_over).collect();
    let columns = lines
        .iter()
        .map(|line| line.chars().count())
        .chain([typed.chars().count() + 2])
        .max()
        .unwrap_or(0)
        .max(MINIMUM_COLUMNS);
    let mut screen = Screen::blank(lines.len() + 1, columns);
    screen.print(0, 0, "$", Look::ansi(2).bold());
    screen.print(0, 2, &typed, Look::PLAIN.bold());
    for (index, line) in lines.iter().enumerate() {
        screen.print(index + 1, 0, line, Look::PLAIN);
    }
    Picture {
        name,
        svg: screen.to_svg(title),
    }
}

/// A line of output as the rows it takes at `MAXIMUM_COLUMNS`. A terminal
/// breaks a long line wherever the row ends; the break here is at the last
/// space that fits, so no word is cut in two.
fn carried_over(line: &str) -> Vec<String> {
    let mut rows = Vec::new();
    let mut rest: Vec<char> = line.chars().collect();
    while rest.len() > MAXIMUM_COLUMNS {
        let cut = rest[..=MAXIMUM_COLUMNS]
            .iter()
            .rposition(|character| *character == ' ')
            .filter(|position| *position > 0)
            .unwrap_or(MAXIMUM_COLUMNS);
        rows.push(rest[..cut].iter().collect());
        let skip = usize::from(rest[cut] == ' ');
        rest.drain(..cut + skip);
    }
    rows.push(rest.into_iter().collect());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_line_carries_over_at_a_space_and_loses_nothing() {
        let line = format!("{} {} end", "a".repeat(60), "b".repeat(60));
        let rows = carried_over(&line);
        assert_eq!(rows, ["a".repeat(60), format!("{} end", "b".repeat(60))]);

        let unbroken = "c".repeat(MAXIMUM_COLUMNS + 5);
        assert_eq!(
            carried_over(&unbroken),
            ["c".repeat(MAXIMUM_COLUMNS), "c".repeat(5)]
        );
        assert_eq!(carried_over("short"), ["short"]);
        assert_eq!(carried_over(""), [""]);
    }
}
