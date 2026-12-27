//! The pictures in the docs, drawn from the app's own code.
//!
//! Every SVG under `docs/img` that carries [`svg::GENERATED_MARK`] is the
//! output of a function here or in [`crate::tui::images`]: the app is run on
//! a demo home and what it draws or prints is written out as text in an SVG.
//! A test compares the files with what the code draws now, so a change to a
//! screen or to a command's output fails the suite until the pictures are
//! drawn again:
//!
//! ```text
//! DFUTIL_WRITE_IMAGES=1 cargo test --locked images
//! ```
//!
//! To add a picture, write a function that returns a [`Picture`], add it to
//! the list its module returns, run the command above, and use the file in a
//! page of the docs.

mod commands;
pub(crate) mod demo;
pub(crate) mod svg;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Set to any value to write the pictures instead of checking them.
const WRITE_VARIABLE: &str = "DFUTIL_WRITE_IMAGES";

/// The command that draws the pictures again.
const WRITE_COMMAND: &str = "DFUTIL_WRITE_IMAGES=1 cargo test --locked images";

/// One picture: the name of its file under `docs/img`, without `.svg`, and
/// the SVG itself.
pub(crate) struct Picture {
    pub name: &'static str,
    pub svg: String,
}

/// Every generated picture in the docs, by file name.
fn pictures() -> BTreeMap<String, String> {
    let mut drawn = BTreeMap::new();
    for picture in crate::tui::images::pictures()
        .into_iter()
        .chain(commands::pictures())
    {
        let file = format!("{}.svg", picture.name);
        assert!(
            drawn.insert(file.clone(), picture.svg).is_none(),
            "two pictures are named {file}"
        );
    }
    drawn
}

fn image_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/img")
}

/// The generated pictures on disk, by file name: every SVG in `directory`
/// that carries the mark. Other files there are someone's own and are left
/// alone.
fn generated_files(directory: &Path) -> BTreeMap<String, String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return BTreeMap::new();
    };
    entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.to_string();
            if !name.ends_with(".svg") {
                return None;
            }
            let text = std::fs::read_to_string(&path).ok()?;
            text.contains(svg::GENERATED_MARK).then_some((name, text))
        })
        .collect()
}

/// What keeps `on_disk` from matching `drawn`, a line for each file.
fn differences(
    drawn: &BTreeMap<String, String>,
    on_disk: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut found = Vec::new();
    for (name, svg) in drawn {
        match on_disk.get(name) {
            None => found.push(format!("{name}: missing")),
            Some(text) if text != svg => found.push(format!("{name}: out of date")),
            Some(_) => {}
        }
    }
    for name in on_disk.keys() {
        if !drawn.contains_key(name) {
            found.push(format!("{name}: no code draws it"));
        }
    }
    found
}

/// Makes `directory` hold exactly `drawn`: writes each picture, and removes
/// the generated files no code draws any more.
fn write(directory: &Path, drawn: &BTreeMap<String, String>) {
    std::fs::create_dir_all(directory).unwrap();
    for name in generated_files(directory).keys() {
        if !drawn.contains_key(name) {
            std::fs::remove_file(directory.join(name)).unwrap();
        }
    }
    for (name, svg) in drawn {
        std::fs::write(directory.join(name), svg).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pictures_in_the_docs_are_what_the_code_draws() {
        let drawn = pictures();
        let directory = image_directory();
        if std::env::var_os(WRITE_VARIABLE).is_some() {
            write(&directory, &drawn);
        }
        let found = differences(&drawn, &generated_files(&directory));
        assert!(
            found.is_empty(),
            "the pictures in docs/img don't match the code:\n  {}\nDraw them again with:\n  {WRITE_COMMAND}",
            found.join("\n  ")
        );
    }

    #[test]
    fn drawing_the_pictures_again_on_another_home_changes_nothing() {
        let first = pictures();
        let second = pictures();
        for (name, svg) in &first {
            assert!(
                second.get(name) == Some(svg),
                "{name} came out differently the second time: it shows something that changes from run to run"
            );
        }
    }

    #[test]
    fn no_picture_shows_a_secret_or_where_it_was_drawn() {
        let manifest = env!("CARGO_MANIFEST_DIR");
        for (name, svg) in pictures() {
            for (hidden, what) in [
                (demo::SECRET, "the secret variable's value"),
                ("/tmp/", "the demo home's own path"),
                (manifest, "the path of this checkout"),
            ] {
                assert!(!svg.contains(hidden), "{name} shows {what}");
            }
        }
    }

    #[test]
    fn writing_keeps_files_that_are_not_generated_and_removes_orphans() {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        let generated = |body: &str| format!("<svg>\n{}\n{body}</svg>\n", svg::GENERATED_MARK);
        std::fs::write(path("orphan.svg"), generated("old")).unwrap();
        std::fs::write(path("stale.svg"), generated("old")).unwrap();
        std::fs::write(path("drawn-by-hand.svg"), "<svg></svg>\n").unwrap();
        std::fs::write(path("notes.txt"), svg::GENERATED_MARK).unwrap();
        let drawn = BTreeMap::from([
            ("stale.svg".to_string(), generated("new")),
            ("added.svg".to_string(), generated("new")),
        ]);

        assert_eq!(
            differences(&drawn, &generated_files(directory.path())),
            [
                "added.svg: missing",
                "stale.svg: out of date",
                "orphan.svg: no code draws it",
            ]
        );
        write(directory.path(), &drawn);
        assert!(differences(&drawn, &generated_files(directory.path())).is_empty());
        assert!(!path("orphan.svg").exists());
        assert!(path("drawn-by-hand.svg").exists() && path("notes.txt").exists());
    }
}
