# dfutil

dfutil installs command-line tools and deploys dotfiles from a content repo you keep in git. One `dfutil.toml` in that repo lists the tools, their version pins, and presets that group them; each host picks presets in its own `host.toml`. It runs as a full-screen terminal UI, or headless with `--json` output for ansible and scheduled runs.

## What it does

- Installs tools from GitHub release assets (with checksum verification when the release publishes one), crates.io through `cargo install`, npm, `uv tool install`, or a script, into versioned directories with symlinks into `~/.local/bin` (or `/usr/local/bin` for a system-wide install).
- Updates only the tools whose pinned version moved, or reinstalls all or some of them, and keeps the previous version for `dfutil rollback`.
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
| `rollback <tool>` | Switches back to the version before the last install. Updates then skip the version rolled back from until a newer one is out, or until you reinstall the tool |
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
| `config validate`, `config show` | Checks the configuration, or prints this host's merged choices |

`apply`, `reinstall`, and `uninstall` ask for confirmation on a terminal and refuse without `--yes` when there's none.

## Terminal UI

`dfutil` with no arguments opens a panel view. Four panels stack down the left side (Tools, Presets, Dotfiles, and Repos), and a detail pane beside them describes whatever is selected, with buttons for the actions that apply to it. In a terminal narrower than 90 columns, the detail pane moves under the panels. A job strip above the hint bar shows the running action or the last result, and actions run one at a time.

Everything works with the mouse as well as the keyboard: click a panel, a line, a mark box, a hint chip, or a button, and click the palette in the top bar to switch it. A double click on a line does what `Enter` does there. Scroll the wheel over a list or the detail pane, or click or drag its scrollbar. Press `?` for the full key list.

The arrow keys move through the whole screen. `Down` on a panel's last line moves to the panel below, and `Up` on its first line to the panel above. `Right` opens the line under the cursor; on a line with nothing to open, it moves to the detail pane, where the arrows scroll and `Left` or `Esc` returns to the list. In a confirmation dialog, `Left` and `Right` choose between the two buttons and `Enter` presses the chosen one, which starts as the one that cancels.

The Tools, Presets, and Dotfiles panels are trees. `Right` or `Enter` opens a line, and `Left` closes it or moves to its parent.

| Panel | A line opens to |
| --- | --- |
| Tools | A group's tools, then each tool's dotfile packages, their files, and the tool's linked binaries |
| Presets | What the preset extends, its tools, and its packages |
| Dotfiles | Each package's files |

The Tools panel groups tools by status, by preset, or by `category`. Press `g`, or click the group switch, to change the grouping. Groups that need attention start open. A tool lists the packages named in its `packages` key (see the [configuration reference](docs/config.md#tools)).

| Keys | Where | Does |
| --- | --- | --- |
| `1` to `4`, `Tab` | Anywhere | Focuses a panel |
| `j`, `k`, `G`, arrows | Lists | Moves down, up, to the bottom |
| `h`, `l`, `Left`, `Right` | Lists | Closes or opens a line; `Right` on a line with nothing to open focuses the detail pane |
| `J`, `K`, `Ctrl+d`, `Ctrl+u` | Anywhere | Scrolls the detail pane a line or a page |
| `a`, `U` | Anywhere | Applies every planned change, syncs then applies |
| `L`, `?`, `q` | Anywhere | Opens the log, opens help, quits |
| `Space`, `m`, `/`, `g` | Tools | Marks the tool or opens a group, marks every tool shown, filters, changes the grouping |
| `u`, `r`, `x`, `b` | Tools | Installs or updates, reinstalls, uninstalls, rolls back |
| `n` | Tools | Adds a tool to `dfutil.toml` |
| `Space`, `n` | Presets | Turns a preset on or off, creates one from the marked tools |
| `d`, `c`, `p`, `f` | Dotfiles | Deploys, captures edits, switches the palette, picks a Nerd Font |
| `e`, `n`, `A`, `P` | Dotfiles | Edits a file or a variable, creates a file, adopts a file, creates a package |
| `s`, `R` | Repos | Syncs, checks again |

### Add and edit dotfiles

The Dotfiles panel lists every package in `dfutil.toml` and whether this host deploys it. Everything it creates goes in the main content repo, uncommitted, for you to review and push.

| Key | Does |
| --- | --- |
| `e` or `Enter` on a file | Opens the file's source in the editor named by `VISUAL`, or else `EDITOR`. A linked file is live as soon as you save; a template needs a deploy (`d`) to render again |
| `P` | Declares a package in `dfutil.toml`, creates its directory, and optionally adds it to this host's `host.toml` |
| `n` | Creates an empty file in a package, at the path it should have under your home directory, and opens it in the editor |
| `A` | Adopts a file: moves it from your home directory into a package, adds the package to this host if needed, and deploys so the original path becomes a link |

Adopting refuses anything but a regular file under your home directory, a file already in a content repo, and a path the package already provides. Files under a tool in the Tools panel open in the editor the same way.

> [!WARNING]
> An adopted file is committed and pushed with the rest of the repo. Don't adopt files that hold keys, tokens, or passwords.

`Esc` clears the filter, then the marks, then quits.

## Use from ansible

Every command takes `--json`. The output always has a `changed` key, and commands that install or sync also have `failed`. The exit code is non-zero on failure.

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
