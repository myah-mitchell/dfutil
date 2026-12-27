# Contributing

This page covers building dfutil, running its checks, and keeping the pictures in the docs in step with the app. It's for anyone changing the code or the docs.

## Build and check

dfutil builds with the stable Rust toolchain, which is what the CI uses. The code needs Rust 1.95 or newer.

```bash
cargo build
```

Run the three checks the CI runs before you open a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

The tests run offline and need `git` on the `PATH`. Tool installs use `kind = "script"` tools and `file://` downloads, and git operations use local repos in temporary directories. No test writes to your own home directory.

## Pictures in the docs

Every picture under `docs/img` is drawn by the test code from the app itself. The code builds a demo home, runs dfutil on it, and writes what the app draws or prints as text in an SVG file. No picture is a screenshot, and none is edited by hand.

A test compares each file with what the code draws. A change to a screen or to a command's output fails `cargo test` until the pictures are drawn again.

![The Tools tab of the terminal UI, one of the generated pictures: a tree of tools grouped by status beside the detail of the tool under the cursor.](docs/img/tools-tab.svg)

### Draw the pictures again

```bash
DFUTIL_WRITE_IMAGES=1 cargo test --locked images
```

The command rewrites every file that changed and removes a generated file that no code draws. Review the changed files in a browser before you commit them. A file in `docs/img` without the generated mark is left alone, unless it has the name of a drawn picture.

### Where the code is

| File | Holds |
| --- | --- |
| `src/images.rs` | The list of pictures and the tests that check them |
| `src/images/demo.rs` | The demo home: a content repo, a `host.toml`, installed tools, and changes left waiting |
| `src/images/svg.rs` | The SVG writer, for one screen or for an animation of several |
| `src/images/commands.rs` | The pictures of command output |
| `src/tui/images.rs` | The pictures of the terminal UI |

### Add a picture

1. Write a function that returns a `Picture`. A picture of command output is a `command(...)` entry in `src/images/commands.rs`. A picture of the terminal UI drives a `Stage` with keys and clicks in `src/tui/images.rs`, and an animation records each step on a `Film`.
2. Add the function to the list that the module's `pictures()` returns.
3. Draw the pictures with the command above. The new file is `docs/img/<name>.svg`, where `<name>` is the name the function gives its picture.
4. Show the picture on a page, with alt text that says what it shows.

Name a picture in kebab-case. Keep the text on the page complete without the picture, since the picture changes whenever the app does.

### What the tests check

| Check | Fails when |
| --- | --- |
| Up to date | A file in `docs/img` differs from what the code draws, is missing, or is drawn by no code |
| Repeatable | A picture comes out differently when drawn a second time on another demo home |
| Nothing private | A picture holds the demo's secret value, the demo home's real path, or the path of your checkout |
| In use | A picture is on no page, or a page shows an image that isn't there or has no alt text |

A picture must not depend on the clock, the host's name, or anything else that changes from run to run. The demo fixes its git author and dates, and shows its home as `/home/demo`.
