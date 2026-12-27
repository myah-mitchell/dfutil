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
//! the list its module returns, run the command above, and show the file on
//! a page of the docs. A second test fails while a picture is on no page, or
//! a page shows an image that isn't there.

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

/// The pages of the docs: the README, the contributing guide, and every
/// Markdown file in `docs`.
fn pages() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut pages = vec![root.join("README.md"), root.join("CONTRIBUTING.md")];
    let in_docs = std::fs::read_dir(root.join("docs")).unwrap();
    pages.extend(
        in_docs
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|extension| extension == "md")),
    );
    pages.sort();
    pages
}

/// The images a page shows: the alt text and the target of each
/// `![alt text](target)` on a line of it. An example inside a code block or
/// a code span is not an image.
fn images_in(markdown: &str) -> Vec<(&str, &str)> {
    let mut images = Vec::new();
    let mut in_code_block = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block {
            continue;
        }
        // Backticks cut a line into prose and code spans, turn about.
        for prose in line.split('`').step_by(2) {
            let mut rest = prose;
            while let Some((_, after)) = rest.split_once("![") {
                let Some((alt_text, after)) = after.split_once("](") else {
                    break;
                };
                let Some((target, after)) = after.split_once(')') else {
                    break;
                };
                // An earlier `![` that nothing closed isn't this image's.
                let alt_text = alt_text.rsplit("![").next().unwrap_or(alt_text);
                images.push((alt_text, target));
                rest = after;
            }
        }
    }
    images
}

/// The file an image's target names, without a title, a fragment, or a
/// query after it. An image fetched from somewhere else names none.
fn image_file(target: &str) -> Option<&str> {
    let path = target.split_whitespace().next()?;
    if path.contains("://") {
        return None;
    }
    path.split(['#', '?']).next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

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
    fn every_picture_is_on_a_page_and_every_image_on_a_page_exists() {
        let directory = image_directory().canonicalize().unwrap();
        let mut on_no_page: BTreeSet<String> = generated_files(&directory).into_keys().collect();
        for page in pages() {
            let shown = page.display();
            let text = std::fs::read_to_string(&page)
                .unwrap_or_else(|error| panic!("reading {shown}: {error}"));
            for (alt_text, target) in images_in(&text) {
                assert!(
                    !alt_text.trim().is_empty(),
                    "{shown}: the image {target} has no alt text"
                );
                let Some(path) = image_file(target) else {
                    continue;
                };
                let image = page.parent().unwrap().join(path);
                let Ok(image) = image.canonicalize() else {
                    panic!("{shown} shows {path}, which isn't there");
                };
                if image.parent() == Some(directory.as_path()) {
                    let name = image.file_name().unwrap().to_str().unwrap();
                    on_no_page.remove(name);
                }
            }
        }
        assert!(
            on_no_page.is_empty(),
            "no page of the docs shows these pictures; use each one, or stop drawing it: {on_no_page:?}"
        );
    }

    #[test]
    fn an_image_is_found_with_its_alt_text_and_its_target() {
        let page = "Text with a [link](other.md).\n\n![A tab (the first).](img/tab.svg)\n\n![](img/bare.svg) and ![cut off";
        assert_eq!(
            images_in(page),
            [("A tab (the first).", "img/tab.svg"), ("", "img/bare.svg")]
        );
    }

    #[test]
    fn an_example_in_code_is_not_an_image() {
        let page = "Write `![alt text](img/name.svg)` on the page.\n\n```markdown\n![alt text](img/name.svg)\n```\n\nA stray ![ and then ![Real.](img/real.svg)";
        assert_eq!(images_in(page), [("Real.", "img/real.svg")]);
    }

    #[test]
    fn an_image_target_names_a_file_unless_it_is_fetched() {
        assert_eq!(image_file("img/tab.svg"), Some("img/tab.svg"));
        assert_eq!(image_file("img/tab.svg \"The tab\""), Some("img/tab.svg"));
        assert_eq!(
            image_file("img/tab.svg#gh-dark-mode-only"),
            Some("img/tab.svg")
        );
        assert_eq!(image_file("https://example.com/badge.svg"), None);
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
