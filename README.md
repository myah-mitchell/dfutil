# dfutil

dfutil installs command-line tools and deploys dotfiles from a content repo you keep in git. One `dfutil.toml` in that repo lists the tools, their version pins, and presets that group them; each host picks presets in its own `host.toml`. It runs as a full-screen terminal UI, or headless with `--json` output for ansible and scheduled runs.

![The Tools tab of the terminal UI. A tree on the left groups nine tools by status, with ripgrep selected under Needs attention. The detail pane on the right shows its installed and available versions, an Update button, and the release notes of the update.](docs/img/tools-tab.svg)

## What it does

- Installs tools from GitHub release assets, crates.io, npm, `uv tool install`, or a script. A release asset is checked against its checksum when the release publishes one.
- Keeps each tool it downloads or builds in versioned directories, with symlinks into `~/.local/bin`, or `/usr/local/bin` for a system-wide install.
- Updates only the tools whose pinned version or definition changed, or reinstalls all or some of them, and keeps the versions it replaces for `dfutil rollback`: one for each tool, or as many as the host asks for.
- Pins a tool to a major, minor, or exact version, an exact tag, a tag prefix, or the latest release.
- Symlinks dotfile packages into `$HOME`, taking over links that already point into the repo, such as ones another installer made. Files ending `.tmpl` are rendered with template variables, the active color palette, and the chosen font first, and `dfutil capture` maps edits made to a rendered file back into its template.
- Installs the [Nerd Font](docs/config.md#nerd-fonts) each host picks, and gives templates its family name.
- Layers secondary content repos, public or private, over the main one.
- Shows incoming and outgoing changes for every repo, syncs them while stashing and reapplying local edits, and blocks commits that would leak a secret variable's value once `dfutil hook install` has set up its hook.
- Generates shell init scripts for zsh, bash, and nushell.
- Runs `dfutil update` on a systemd user timer, or prints a cron line where there's no systemd user session.

Linux (x86_64 and aarch64, WSL2 included) is supported. Platform handling is kept in one module so macOS can be added later: the config already accepts `macos` platform keys, and the missing pieces include a launchd agent for scheduled updates, font installs, and macOS release binaries.

## Requirements

- `git` on the host.
- `cargo`, `npm`, or `uv` only for tools installed that way. dfutil can install node and uv itself as ordinary tools.
- A Rust toolchain, 1.95 or newer, only to build dfutil from source.

## Install

Each [release](https://github.com/myah-mitchell/dfutil/releases) has a static binary for x86_64 and aarch64 Linux, with a SHA-256 checksum beside it.

| Placeholder | Value |
| --- | --- |
| `<tag>` | The release's tag, such as `v0.1.0` |
| `<target>` | `x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl` |
| `<you>`, `<dotfiles>` | The owner and name of your content repo, in [Quick start](#quick-start) |

```bash
curl -fsSLO https://github.com/myah-mitchell/dfutil/releases/download/<tag>/dfutil-<tag>-<target>.tar.gz
curl -fsSLO https://github.com/myah-mitchell/dfutil/releases/download/<tag>/dfutil-<tag>-<target>.tar.gz.sha256
sha256sum -c dfutil-<tag>-<target>.tar.gz.sha256
tar -xzf dfutil-<tag>-<target>.tar.gz
install -Dm 0755 dfutil ~/.local/bin/dfutil
```

To build from source instead:

```bash
cargo build --release
install -Dm 0755 target/release/dfutil ~/.local/bin/dfutil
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

Run `dfutil` with no arguments on a terminal to open the terminal UI.

## Documentation

| Page | Covers |
| --- | --- |
| [Terminal UI](docs/terminal-ui.md) | The layout, the tabs, the tree, actions, the filter, the mouse, and every key |
| [Tools and presets](docs/tools.md) | Browsing, installing, updating, and rolling back tools, and choosing presets |
| [Dotfiles](docs/dotfiles.md) | Deploying, previewing, editing, and adding dotfiles |
| [Settings and variables](docs/settings.md) | Repos, this host's options, template variables, and fixing a config problem |
| [Commands](docs/commands.md) | Every command, what it prints, and use from ansible |
| [Configuration reference](docs/config.md) | `dfutil.toml`, `host.toml`, pins, presets, packages, templates, palettes, fonts, and sources |
| [Contributing](CONTRIBUTING.md) | Building, testing, and the pictures in these pages, which the test suite draws from the app |
