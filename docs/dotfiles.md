# Dotfiles

This page covers the Dotfiles tab of the terminal UI: seeing what a deploy would change, deploying, previewing and editing files, and adding files and packages. [Terminal UI](terminal-ui.md) covers getting around, and the [configuration reference](config.md#packages) covers how packages and templates work.

![The Dotfiles tab. The tree lists a file edited in place, two files a deploy would change, a count of files deployed and current, the four packages, the palette, and the font. The zsh package is open with the cursor on .zshrc, and the detail pane shows the file's package, source, and target above a highlighted preview of its text.](img/dotfiles-tab.svg)

## What the tab lists

| Line | Is |
| --- | --- |
| A path marked *edited in place* | A rendered file that changed after it was deployed |
| A path marked *will link*, *will re-render*, or *will remove* | A file the next deploy changes |
| A path marked *real file in the way* | A file of your own at a target. The next deploy moves it to `<target>.bak.<timestamp>` and links the target |
| A path marked *skipped* or *error* | A file the next deploy leaves alone or fails on. The detail pane says why |
| *N file(s) deployed and current* | A count of the files a deploy would leave as they are |
| A package | Every package in `dfutil.toml`. It opens to its files, and the detail pane says whether this host deploys it |
| *palette*, *font* | The active palette and Nerd Font |

## Deploy and capture

| Key on the Dotfiles tab | Does |
| --- | --- |
| `d` | Deploys: links every file of the packages this host selects, and renders the templates |
| `c` | Captures the edits made to rendered files back into their templates, after asking |
| `p` | Switches to the next palette and renders the templates again |
| `f` | Lists the Nerd Fonts to pick from, installs the one you pick, and renders the templates again |

A deploy leaves a file edited in place alone until its edit is captured. The [configuration reference](config.md#editing-rendered-files) describes what a capture can map back and when it refuses.

## Preview a file

With the cursor on a package file, on the Dotfiles tab or the Tools tab, the detail pane gives its lower part to a preview of the file: its text with line numbers, highlighted by syntax in your terminal's own colors. Whatever scrolls the detail pane scrolls the preview. When the detail has more lines than its part of the pane, scrolling goes through the rest of the detail first.

A template shows its source. Press `v`, or click **Show rendered**, to see the file it renders to on this host, and press it again to go back. Secret variables show as `********` in the rendered file.

![An animation of previewing a template. On the Dotfiles tab the cursor moves to .gitconfig in the git package, and the preview shows the template's source with its variables in double braces. The v key switches the preview to the rendered file, with the name, email, and editor filled in.](img/template-preview.svg)

The preview has these limits:

- It shows the first 5000 lines or 512 KiB of a file.
- A line longer than 400 columns is cut and ends in `…`.
- A file that isn't text, or that links to somewhere outside its repo, gets a note in place of its text.
- A detail pane shorter than 16 rows has no room for a preview and shows the detail alone.

## See what a change does to a file

With the cursor on a file that a deploy would change, or on a file edited in place, the detail pane gives its lower part to what the change does to the file. Both the To do tab and the Dotfiles tab have these lines. The picture under [See what is waiting](terminal-ui.md#see-what-is-waiting) shows one.

The pane lists only the lines that change, each with three unchanged lines around it. A removed line starts with `-` and is red, and an added line starts with `+` and is green. A file that isn't there yet is shown whole, with line numbers. The pane scrolls the way a file's preview does, and has the same limits.

| Change | The pane compares |
| --- | --- |
| A deploy links or renders the file | What is at the target today with the file the deploy puts there, a template as it renders on this host |
| A deploy removes the file | The file at the target with nothing, so every line is removed |
| A file edited in place | The template with the template as capturing the edit leaves it |

### Lines that are counted and not shown

A secret variable's value shows as `********`. Lines are counted and not shown when another value of a secret, which dfutil has no way to recognize, may be among them:

- Removed lines of a rendered file that a secret went into, or whose deploy record doesn't say whether one did until the next deploy records it.
- Removed lines of a file of your own that stands where a template that uses a secret deploys, or where a rendered file with a secret was linked.
- Added lines that take the place of a template line naming a secret, in a file edited in place. The edit may be the secret's next value.

### Changes with no lines to show

The pane shows a note in place of the lines when it has none to show, for example:

- A link at the target leads outside the repos and the rendered files.
- The text stays the same and only the link changes.
- The file at the target isn't dfutil's and the deploy leaves it alone.
- An edit made in place can't be captured. The note says why.
- A file isn't text, or can't be read.

A target that the deploy fails on has no pane. In a detail pane shorter than 16 rows, the detail of a file edited in place lists the changes itself.

## Add and edit dotfiles

The keys below act on the Dotfiles tab. Everything they create goes in the main content repo, uncommitted, for you to review and push.

| Key | Does |
| --- | --- |
| `e` on a file | Opens the file's source in the editor named by `VISUAL`, or else `EDITOR`. A linked file is live as soon as you save; a template needs a deploy (`d`) to render again |
| `P` | Declares a package in `dfutil.toml`, creates its directory, and optionally adds it to this host's `host.toml` |
| `n` | Creates an empty file in a package, at the path it should have under your home directory, and opens it in the editor |
| `A` | Adopts a file: moves it from your home directory into a package, adds the package to this host if needed, and deploys so the original path becomes a link |

Adopting refuses anything but a regular file under your home directory, a file already in a content repo, and a path the package already provides. It also refuses a file that a deploy of the package wouldn't link back, such as one its `.linkignore` skips. A package with a `target` holds only files under that directory, so `n` and `A` refuse a path outside it. A config file on the Tools tab opens in the editor the same way.

Press `:` on any tab to search for the three that create something and run one from there. The forms for a new file and for adopting one offer every package, starting on the one the cursor is in or, on a tool's line, on the tool's first package. When the search runs one from the Tools tab, the tools tree opens to where the new package or file is listed.

> [!WARNING]
> An adopted file is committed and pushed with the rest of the repo. Don't adopt files that hold keys, tokens, or passwords.
