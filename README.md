# dfutil

dfutil installs command-line tools and deploys dotfiles from a content repo you keep in git. One `dfutil.toml` in that repo lists the tools, their version pins, and presets that group them; each host picks presets in its own `host.toml`. It runs as a full-screen terminal UI, or headless with `--json` output for ansible and scheduled runs.

## What it does

- Installs tools from GitHub release assets (with checksum verification when the release publishes one), crates.io through `cargo install`, npm, `uv tool install`, or a script, into versioned directories with symlinks into `~/.local/bin` (or `/usr/local/bin` for a system-wide install).
- Updates only the tools whose pinned version moved, or reinstalls all or some of them, and keeps the versions it replaces for `dfutil rollback`: one for each tool, or as many as the host asks for.
- Pins a tool to a major, minor, or exact version, an exact tag, a tag prefix, or the latest release.
- Symlinks dotfile packages into `$HOME`, taking over links that already point into the repo, such as ones another installer made. Files ending `.tmpl` are rendered with template variables, the active color palette, and the chosen font first, and `dfutil capture` maps edits made to a rendered file back into its template.
- Installs the [Nerd Font](docs/config.md#nerd-fonts) each host picks, and gives templates its family name.
- Layers secondary content repos, public or private, over the main one.
- Shows incoming and outgoing changes for every repo, syncs them while stashing and reapplying local edits, and blocks commits that would leak a secret variable's value.
- Generates shell init scripts for zsh, bash, and nushell.
- Runs `dfutil update` on a systemd user timer, or prints a cron line where there's no systemd user session.

Linux (x86_64 and aarch64, WSL2 included) is supported. Platform handling is kept in one module so macOS can be added later: the config already accepts `macos` platform keys, and the missing piece is a launchd agent for scheduled updates.

## Requirements

- A Rust toolchain to build. dfutil is developed and tested with Rust 1.99.
- `git` on the target host.
- `cargo`, `npm`, or `uv` only for tools installed that way. dfutil can install node and uv itself as ordinary tools.

## Build

```bash
cargo build --release
install -m 0755 target/release/dfutil ~/.local/bin/dfutil
```

## Quick start

The `example/` directory is a complete content repo. To try it in a scratch home without touching your own:

```bash
cp -r example /tmp/dfutil-demo-repo
git -C /tmp/dfutil-demo-repo init -q
git -C /tmp/dfutil-demo-repo add .
git -C /tmp/dfutil-demo-repo commit -qm init
export DFUTIL_HOME=/tmp/dfutil-demo-home
dfutil init --repo /tmp/dfutil-demo-repo
dfutil var set git_name "Your Name"
dfutil var set git_email you@example.com
dfutil status
dfutil apply
```

`DFUTIL_HOME` points every path dfutil uses (install prefix, state, config) at that directory. Leave it unset on a real host.

On a real host, point `init` at your content repo, either a checkout or a URL to clone:

```bash
dfutil init --repo git@github.com:<you>/<dotfiles>.git --preset base,claude
dfutil apply
```

Running `dfutil` with no arguments on a terminal opens the UI.

## Commands

| Command | Does |
| --- | --- |
| `init --repo <path-or-url>` | Writes `~/.config/dfutil/host.toml`, cloning the repo first when given a URL, into `~/.dotfiles` unless `--clone-to` names another path. On a terminal it asks for presets and for variables without a default |
| `status [--all]` | Lists tools with installed and available versions |
| `plan`, `apply` | Shows or makes the changes: installs, upgrades, removals, dotfile links. `--reinstall [names]` and `--only <names>` narrow it |
| `install`, `uninstall <tools>` | One-off changes on this host, saved to `host.toml` |
| `reinstall [tools]` | Reinstalls the named tools, or every selected tool |
| `rollback <tool> [version]` | Switches back to the version before the last install, or to the kept version you name. Updates then skip the version rolled back from until a newer one is out, or until you reinstall the tool |
| `deploy [--dry-run] [--force]` | Links and renders dotfiles |
| `capture [--dry-run]` | Copies edits made to rendered files back into their templates |
| `diff incoming`, `diff outgoing` | Shows upstream changes, or local changes not yet pushed |
| `sync` | Captures edits, pulls every repo with local changes stashed and reapplied, and redeploys |
| `update` | `sync`, then installs whatever changed. This is what the schedule runs |
| `tool add`, `preset create`, `preset select` | Edits `dfutil.toml` or `host.toml`, keeping comments |
| `palette list`, `palette set <name>` | Switches the color palette and re-renders templates |
| `font list`, `font set <name>` | Installs a Nerd Font and re-renders templates |
| `var list`, `var set <name> <value>` | Template variables for this host |
| `hook install` | Installs the pre-commit hook that blocks secret values |
| `schedule enable [--frequency daily\|weekly]`, `disable`, `status` | Scheduled updates. `--interval` is an alias for `--frequency` |
| `config validate`, `config show` | Lists the configuration's problems and notes, or prints this host's choices and what they select, with secret variable values hidden |

`apply`, `reinstall`, and `uninstall` ask for confirmation on a terminal and refuse without `--yes` when there's none.

## Terminal UI

`dfutil` with no arguments opens the terminal UI. The top line holds the program's name and a row of tabs, with the active palette and the help key at its right end when there is room. The left side holds a tree of the lines the selected tab shows, and a detail pane beside it describes the line under the cursor, with buttons for the actions that apply to it. In a terminal narrower than 90 columns, the detail pane moves under the tree. A job strip above the hint bar shows the running action or the last result, and actions run one at a time.

| Tab | Shows |
| --- | --- |
| To do | What is waiting on this host: tool changes to apply, dotfiles to deploy, files edited in place, and commits the repos haven't pulled |
| Tools | Every tool, with its config files, its linked binaries, and the tools it requires |
| Presets | Each preset and what it holds |
| Dotfiles | Every dotfile package and its files, the changes a deploy would make, the palette, and the font |
| Settings | The content repos and the update schedule, this host's options, and the template variables |

The UI opens on the Tools tab, or on the tab the *start tab* option names. A number beside a tab's name counts what is waiting there. Press `Tab` or a tab's digit, or click the tab, to show it. Each tab keeps its own cursor, so a tab is as you left it when you come back to it.

The lines of a tab form a tree. `Right` opens a line, and `Left` closes it or moves to its parent.

| Tab | A line opens to |
| --- | --- |
| Tools | A group's tools, then what each tool holds |
| Presets | What the preset extends, its tools, and its packages |
| Dotfiles | Each package's files |
| To do | Each file that a line counts |

### Browse the tools

Tools are grouped by status, by preset, or by `category`, or listed by name with no groups. Press `g`, or click the group switch, to change the grouping. Groups that need attention start open.

A tool opens to as many as three groups. A group with nothing to list is left out.

| Group | Lists |
| --- | --- |
| *Config files* | The files of every package named in the tool's `packages` key, each at the path it has under your home directory |
| *Binaries* | The binaries the tool links |
| *Requires* | The tools named in the tool's `requires` key, each with its status |

When a tool names more than one package, each file line says which package the file is from. `Enter` or `Right` on a line under *Requires* moves the cursor to that tool. The [configuration reference](docs/config.md#tools) describes both keys.

A grouped tree ends with an *Other dotfiles* group, which holds every package that no tool names. Each package there opens to its files. Listed by name, those packages sit among the tools in one alphabetical list.

### Act on a line

`Enter` opens or closes a line that can be opened. On any other line it opens a menu of the line's actions: `Up` and `Down` choose one, `Home` and `End` go to the first and the last, and `Enter` runs it. `Esc` closes the menu. A right click opens the same menu for the line under the pointer. Each action also has its own key, shown beside it in the menu, which runs the action with or without the menu open.

Press `:` to search every action by name, whatever the cursor is on. Type to narrow the list, then press `Enter` to run the first match.

Press `/` to filter the tree by name. The filter covers every tab: tools, presets and what they hold, packages and their files, pending changes, repos, options, and variables. `Enter` keeps the filter and `Esc` clears it. A tool is found by the names of its packages and the paths of their files as well as by its own name. While a filter is on, whatever holds a match stays open, and clearing the filter leaves the cursor on the line it found.

### Preview a file

With the cursor on a package file, on the Dotfiles tab or the Tools tab, the detail pane gives its lower part to a preview of the file: its text with line numbers, highlighted by syntax in your terminal's own colors. Whatever scrolls the detail pane scrolls the preview. When the detail has more lines than its part of the pane, scrolling goes through the rest of the detail first.

A template shows its source. Press `v`, or click **Show rendered**, to see the file it renders to on this host, and press it again to go back. Secret variables show as `********` in the rendered file.

The preview shows the first 5000 lines or 512 KiB of a file, and a note in place of a file that isn't text or that links to somewhere outside its repo. A line longer than 400 columns is cut and ends in `…`. A detail pane shorter than 16 rows has no room for a preview and shows the detail alone.

### Read an update's release notes

With the cursor on a tool that has an update waiting, either to apply or held back after a rollback, the detail pane gives its lower part to the update's release notes. They cover each release above the installed version, up to the available one, newest first. Each release has a heading with its tag and the day it was published, and its notes are wrapped to the pane and highlighted as Markdown. The notes scroll the way a file's preview does.

The notes come from the GitHub releases of the tool's `repo`, read along with the version lookup. Prereleases between the two versions are left out, unless the tool's pin follows a tag prefix. Only a repo's newest 100 releases are read. The pane says why when there are no notes: the tool has no `repo`, it takes its versions from git tags, or the lookup failed.

A detail pane shorter than 16 rows shows the detail alone.

### See what a change does to a file

With the cursor on a file that a deploy would change, or on a file edited in place, the detail pane gives its lower part to what the change does to the file. Both the To do tab and the Dotfiles tab have these lines. The pane lists only the lines that change, each with three unchanged lines around it: a removed line starts with `-` and is red, and an added line starts with `+` and is green. A file that isn't there yet is shown whole, with line numbers. The pane scrolls the way a file's preview does, and has the same limits.

| Change | The pane compares |
| --- | --- |
| A deploy links or renders the file | What is at the target today with the file the deploy puts there, a template as it renders on this host |
| A deploy removes the file | The file at the target with nothing, so every line is removed |
| A file edited in place | The template with the template as capturing the edit leaves it |

A secret variable's value shows as `********`. Lines are counted and not shown when another value of a secret, which dfutil has no way to recognize, may be among them:

- Removed lines of a rendered file that a secret went into, or whose deploy record doesn't say whether one did until the next deploy records it.
- Removed lines of a file of your own that stands where a template that uses a secret deploys, or where a rendered file with a secret was linked.
- Added lines that take the place of a template line naming a secret, in a file edited in place. The edit may be the secret's next value.

The pane shows a note in place of the lines when a link at the target leads outside the repos and the rendered files, when the text stays the same and only the link changes, or when the file at the target isn't dfutil's and the deploy leaves it alone. A target that the deploy fails on has no pane. In a detail pane shorter than 16 rows, the detail of a file edited in place lists the changes itself.

### See what is waiting

The To do tab has one line for each kind of work that is waiting, and says so when there is none. Config problems come first, since nothing is applied while one is listed. The line for dotfiles to deploy and the line for files edited in place each open to a line for every file they count, and both start open. `Left` closes such a line and `Right` opens it again.

`Right` on an open line, or on a line with no files under it, goes to the tab that lists the line's work, with the cursor on the first thing waiting. On a file's line it goes to that file on the Dotfiles tab. `d`, `c`, and `s` deploy, capture edits, and sync without leaving the tab.

To open dfutil on the To do tab from then on, press `o` there or click **Open on this tab**. That sets `start_tab` in `host.toml`, and the same key or click removes it again. See the [configuration reference](docs/config.md#hosttoml).

### Keys and mouse

Everything works with the mouse as well as the keyboard: click a tab, a line, a mark box, a hint chip, or a button, and click the palette at the end of the tab row to switch it. A click on a line that holds others opens or closes it, and a double click on a line that holds none does what `Enter` does there. The wheel moves the cursor over the tree and scrolls the detail pane and what is under it (a file's preview, a file's change, or an update's release notes), and both scrollbars take a click or a drag. Press `?` for the full key list.

`Right` on a line with nothing to open moves to the detail pane, where the arrows scroll and `Left` or `Esc` returns to the tree. In a confirmation dialog, `Left` and `Right` choose between the two buttons and `Enter` presses the chosen one, which starts as the one that cancels.

| Keys | Where | Does |
| --- | --- | --- |
| `1` to `5`, `Tab`, `Shift+Tab` | Anywhere | Shows a tab |
| `j`, `k`, `G`, arrows, `PgUp`, `PgDn`, `Home`, `End` | The tree | Moves the cursor |
| `h`, `l`, `Left`, `Right` | The tree | Closes or opens a line; `Right` on a line with nothing to open focuses the detail pane |
| `Enter` | The tree | Opens or closes a line, or opens its menu |
| `/`, `:` | Anywhere | Filters the tree, searches every action |
| `J`, `K`, `Ctrl+d`, `Ctrl+u` | Anywhere | Scrolls the detail pane, a file's preview, a file's change, or an update's release notes, a line or a page |
| `v` | A template's file line | Switches the preview between the template's source and the file it renders to |
| `a`, `U` | Anywhere | Applies every planned change, syncs then applies |
| `L`, `?`, `q` | Anywhere | Opens the log, opens help, quits |
| `Space`, `m`, `g` | Tools | Marks the tool or opens a group, marks every tool shown, changes the grouping |
| `u`, `r`, `x`, `b` | Tools | Installs or updates, reinstalls, uninstalls, rolls back. When the tool kept more than one version, `b` lists them to pick from |
| `e` | Tools, on a config file | Opens the file's source in the editor |
| `Enter`, `Right` | Tools, on a required tool | Moves the cursor to that tool |
| `n` | Tools | Adds a tool to `dfutil.toml` |
| `Space`, `n` | Presets | Turns a preset on or off, creates one from the marked tools |
| `d`, `c`, `p`, `f` | Dotfiles | Deploys, captures edits, switches the palette, picks a Nerd Font |
| `e`, `n`, `A`, `P` | Dotfiles | Edits a file, creates a file, adopts a file, creates a package |
| `s`, `R` | Settings | Syncs, checks the repos and reads the config again |
| `e`, `Enter` | Settings, on an option | Changes the option |
| `e`, `x` | Settings, on a variable | Sets the variable's value on this host, removes the variable |
| `n` | Settings | Declares a variable |
| `e`, `R` | Settings, on a problem | Opens the problem's file in the editor, reads the config again |
| `Left`, `Right` | To do | Closes or opens a line that counts files; `Right` on any other line goes to the tab that lists its work |
| `o` | To do | Chooses whether dfutil opens on To do |

On a group's line in the tools tree, only the keys that need no tool act (new tool or change the grouping, say), so a key meant for a tool never lands on one the cursor isn't on. `Esc` clears the filter, then the marks, then quits.

### Add and edit dotfiles

The Dotfiles tab lists every package in `dfutil.toml` and whether this host deploys it. The keys below act on that tab. Everything they create goes in the main content repo, uncommitted, for you to review and push.

| Key | Does |
| --- | --- |
| `e` on a file | Opens the file's source in the editor named by `VISUAL`, or else `EDITOR`. A linked file is live as soon as you save; a template needs a deploy (`d`) to render again |
| `P` | Declares a package in `dfutil.toml`, creates its directory, and optionally adds it to this host's `host.toml` |
| `n` | Creates an empty file in a package, at the path it should have under your home directory, and opens it in the editor |
| `A` | Adopts a file: moves it from your home directory into a package, adds the package to this host if needed, and deploys so the original path becomes a link |

Adopting refuses anything but a regular file under your home directory, a file already in a content repo, and a path the package already provides. A package with a `target` holds only files under that directory, so `n` and `A` refuse a path outside it. A config file on the Tools tab opens in the editor the same way.

The `:` search runs the other three from any tab. Their forms offer every package, starting on the one the cursor is in or, on a tool's line, on the tool's first package. When the search runs one from the Tools tab, the tools tree opens to where the new package or file is listed.

> [!WARNING]
> An adopted file is committed and pushed with the rest of the repo. Don't adopt files that hold keys, tokens, or passwords.

### Change settings

The Settings tab holds three sections, *Repos*, *Options*, and *Variables*, and each closes and opens like any line that holds others. A fourth, *Problems*, is listed above them while a config file has a problem. See [Fix a config problem](#fix-a-config-problem). *Repos* lists the content repos with the commits waiting in each, and the update schedule.

*Options* lists the settings below, each with its value and where the value comes from. Press `e` or `Enter` on one to change it: a list of choices opens, or a field for a number.

| Option | Sets | Saved to |
| --- | --- | --- |
| start tab | The tab dfutil opens on | `start_tab` in `host.toml` |
| tools grouping | How the Tools tab groups tools when dfutil opens: by status, preset, category, or name | `tools_group` in `host.toml` |
| old versions kept | How many older versions of each tool stay installed for a rollback | `keep_versions` in `host.toml` |
| palette, font | The active palette and Nerd Font, as `p` and `f` do on the Dotfiles tab | `palette`, `font` in `host.toml` |
| scope, build | Where tools are installed, and whether tools with a crate are built from source | `scope`, `build` in `host.toml` |
| pull, cache time | How a sync pulls, and how many seconds a version lookup stays cached | `pull`, `cache_ttl` under `[settings]` in `dfutil.toml` |

The choices for scope and build include *not set here*, which removes the key from `host.toml` so the repo's value applies. Pull and cache time are saved in the main content repo, uncommitted, and apply to every host once you push them. A new cache time applies from the next time dfutil starts.

> [!WARNING]
> Tools installed under the scope you leave stay where they are, and dfutil stops tracking them. dfutil asks before it changes the scope.

### Add and set template variables

The *Variables* section of the Settings tab lists every variable declared under `[vars]`, with its value on this host and where the value comes from: this host's `host.toml`, or the default in `dfutil.toml`. A secret variable's value shows as `********`.

| Key | Does |
| --- | --- |
| `e` on a variable | Sets the value for this host. It is stored in `host.toml`, and a deploy renders the templates with it |
| `n` | Declares a variable under `[vars]` in the main content repo's `dfutil.toml`, with an optional description and default. For a secret, the value you type is saved to this host's `host.toml` only |
| `x` on a variable | Removes the variable from `dfutil.toml`, and its value from this host's `host.toml` |

`x` refuses while a template still names the variable, and lists those templates. It also refuses a variable that a secondary source declares, and names that source's `dfutil.toml` as the file to remove it from.

Another host that set a value for a removed variable keeps the value in its `host.toml`, unused. dfutil notes the file and the variable there until the value is deleted.

### Fix a config problem

dfutil opens even when a config file is wrong. While one is, the Settings tab has a *Problems* section above the others, dfutil opens on it with the cursor on the first problem, and the To do tab has a line that leads to it. Nothing is applied until the section is gone.

1. Select the problem. The detail pane gives the message and the file to fix.
2. Press `e`. The file opens in the editor named by `VISUAL`, or else `EDITOR`.
3. Fix the file and close the editor. dfutil reads the config again, and the problem leaves the list once the file loads.

After a change made outside dfutil, press `R` on any tab but Presets to read the config again. dfutil also reads it after each change it makes, and says so when a problem appears.

A problem marked `✗` means the config is bad: dfutil lists no tools or dotfiles and applies nothing, though `s` still syncs and the options still change. A problem marked `↑` means a newer dfutil wrote the file: everything is listed. See [Config problems](docs/config.md#config-problems).

With either mark listed, `U` syncs first. If the sync fixes the config, everything is updated as usual. If it doesn't, `U` updates dfutil alone, since a newer dfutil may load what this one can't. Then restart dfutil, so the updated one runs, and press `U` again.

Install the newer dfutil by hand when `U` says it can't update it. [Config problems](docs/config.md#config-problems) lists what the update of dfutil alone needs.

## Use from ansible

Every command takes `--json`. The output always has a `changed` key, and commands that install or sync also have `failed`. The exit code is non-zero on failure, and `2` when a command that only reads ran on a bad config. See [Config problems](docs/config.md#config-problems).

```yaml
- name: Apply dfutil
  ansible.builtin.command: dfutil --json --yes apply
  register: dfutil_apply
  changed_when: (dfutil_apply.stdout | from_json).changed
```

Progress lines go to stderr when `--json` is set, so stdout stays parseable.

## Configuration

[docs/config.md](docs/config.md) covers `dfutil.toml`, `host.toml`, tool definitions, pins, presets, packages, templates, palettes, Nerd Fonts, secondary sources, and where dfutil keeps its state.

## Development

```bash
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests run offline: tool installs use `kind = "script"` tools and `file://` downloads, and git operations use local repos in temporary directories.
