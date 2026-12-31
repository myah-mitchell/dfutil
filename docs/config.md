# Configuration reference

This page describes the files dfutil reads: `dfutil.toml` in a content repo, palette files, dotfile packages, and the machine-local `host.toml`. It's for whoever maintains a content repo. The [`example/`](../example) directory is a working repo that uses most of what's described here.

## Contents

- [Files and precedence](#files-and-precedence)
- [Config problems](#config-problems)
- [host.toml](#hosttoml)
- [settings](#settings)
- [tools](#tools)
- [Version pins](#version-pins)
- [presets](#presets)
- [packages](#packages)
- [Templates and variables](#templates-and-variables)
- [Palettes](#palettes)
- [Nerd Fonts](#nerd-fonts)
- [Secondary sources](#secondary-sources)
- [Sync and scheduled updates](#sync-and-scheduled-updates)
- [Where dfutil keeps things](#where-dfutil-keeps-things)

## Files and precedence

A content repo is a git repo with a `dfutil.toml` at its root, a `palettes/` directory, and one directory per dotfile package. Each host has a `host.toml`, by default at `~/.config/dfutil/host.toml`, that points at the repo and records this host's choices.

Where both set something, the host wins: the palette, font, scope, build mode, and variable values in `host.toml` override the repo's `[settings]` and `[vars]` defaults. A [secondary source](#secondary-sources) layers its own `dfutil.toml` over the main one.

dfutil reads every file even when one of them is wrong, and reports what it finds. See [Config problems](#config-problems). Run `dfutil config validate` after editing.

### Version stamp

`dfutil.toml` and `host.toml` each carry a top-level `dfutil_version` key that names the dfutil release that last edited the file:

```toml
dfutil_version = "0.1.0"
```

dfutil writes the key whenever it creates or edits either file, and never lowers it. The rest of the file stays as it is, comments included. A file without the key loads as usual, so you never have to add it by hand. A value that isn't a version, such as `"latest"`, is a bad config.

A host whose dfutil is older than a file's stamp applies nothing until its dfutil is as new as the file, except dfutil's own update. See [Config problems](#config-problems).

## Config problems

dfutil starts whatever state the config files are in, with one exception: it stops when it can't read `host.toml` at all. What it finds in the files falls into three groups.

| Finding | Examples | Effect |
| --- | --- | --- |
| Note | A key or section dfutil doesn't know. A `[vars]` value in `host.toml` for a variable that no `dfutil.toml` declares | Listed and ignored. Nothing is blocked |
| Newer file | A `dfutil_version` later than the dfutil running | Nothing is applied except dfutil's own update |
| Bad config | A file that doesn't parse, a value of the wrong type, an empty `repo`, a preset naming a tool that doesn't exist, a bad pin | No tool, preset, package, or variable from any `dfutil.toml` is used, and nothing is applied except dfutil's own update |

Each message names the file that holds the mistake and the key. A parse error gives the line and column and never repeats the line's text or the value, since either may hold a secret.

A `[vars]` entry with a key dfutil doesn't know is treated as secret until the key is fixed, so a misspelled `secret` never puts a value on screen.

A bad config is all or nothing: one wrong file means dfutil uses no repo's tools, presets, packages, or variables, so it never acts on half a config. `dfutil status` then lists no tools, and the terminal UI lists the problems first. See [Fix a config problem](settings.md#fix-a-config-problem).

The `[settings]` of the files that did load still apply, so a sync pulls the way the repo asks. When the mistake is elsewhere in the main repo's file, its `[settings]` also applies and the sources it names are still pulled. When the file isn't valid TOML, or the mistake is in `[settings]` itself, a sync pulls with `--ff-only`.

A file from a newer dfutil often uses a key or value this dfutil can't load, and the config is then bad as well as newer. On any bad config, `dfutil update` reads the `[tools.dfutil]` table on its own and installs dfutil's update from it. No other tool changes and no dotfile is deployed.

Run `dfutil update` again once dfutil is updated: the newer dfutil may load what the older one can't. When there is no update to install, the config itself has to be fixed.

Every command prints the problems on standard error before it runs. `dfutil config validate` and `dfutil status` print the notes as well. With `--json`, the commands that report on the config, install, or sync list the problems under `problems`. The two that print the notes list them under `notes`.

| Command | A file from a newer dfutil | A bad config |
| --- | --- | --- |
| `status`, `plan`, `config validate`, and the other commands that only read | Runs | Runs, then exits with status `2` |
| `sync` | Pulls the repos, and deploys only when no problem remains | Pulls the repos, and deploys only when the pull fixed the config |
| `update` | Pulls the repos, then installs dfutil's own update and nothing else | Pulls the repos. Applies when the pull fixed the config, and otherwise installs dfutil's own update and nothing else |
| `apply`, `install`, `reinstall`, `uninstall`, `rollback`, `deploy`, `capture`, `palette set`, `font set` | Refuses, except `apply --only dfutil` and `install dfutil` | Refuses |
| The pre-commit hook | Checks the commit | Refuses the commit |

dfutil's own update needs dfutil to be a tool on this host. Past a file from a newer dfutil, the host has to select a tool named `dfutil`. On a bad config, all of these have to hold:

- The tool is installed already, and `exclude_tools` in `host.toml` doesn't list it.
- Every source is cloned and every `dfutil.toml` is valid TOML. The last repo that has a `[tools.dfutil]` table supplies it, as in a config that loads.
- That table passes the checks every tool definition passes, apart from the tools in its `requires`, which aren't installed, and those in its `replaces`.
- The keys the update goes by can each be read on their own. In `host.toml` they say where the repo and the sources are, which scope to install into, and how many versions to keep. In the main `dfutil.toml` they are the options and the sources.

The update installs dfutil the way it is installed, prebuilt or built from source. Its shell init scripts are generated for every shell its definition has an `init` line for.

Otherwise `dfutil update` reports the problem and installs nothing. When a newer dfutil wrote the file, install that dfutil by hand.

Commands that edit one config file, such as `dfutil var set` and the options on the terminal UI's Settings tab, keep working on a file that still parses. `dfutil tool add`, `dfutil preset create`, and `dfutil preset select` check names against the whole config, so they refuse while it is bad. An edit never creates a `dfutil.toml` that isn't there.

## host.toml

`dfutil init` writes this file with mode `0600`, since it can hold secret variable values. The commands that change a host's choices, such as `dfutil install` and `dfutil var set`, edit it in place and keep its comments, and so does the terminal UI.

```toml
dfutil_version = "0.1.0"    # written by dfutil
repo = "~/.dotfiles"
presets = ["base", "claude"]
tools = ["jq"]              # added on top of the presets
exclude_tools = ["zoxide"]  # removed from what the presets select
packages = []
exclude_packages = []
scope = "user"              # or "system"
build = "prebuilt"          # or "source"
palette = "latte"
font = "FiraCode"
start_tab = "todo"          # or "tools", "presets", "dotfiles", "settings"
tools_group = "status"      # or "preset", "category", "name"
keep_versions = 1           # older versions of each tool to keep

[vars]
git_email = "you@example.com"

[sources.work]
url = "git@git.example.com:<you>/<work-dotfiles>.git"
```

| Key | Meaning |
| --- | --- |
| `dfutil_version` | The dfutil release that last edited the file. dfutil writes it. See [Version stamp](#version-stamp) |
| `repo` | Path to the main content repo checkout. `~` is expanded, and a relative path is relative to your home directory |
| `presets` | Presets selected on this host |
| `tools`, `exclude_tools` | Tools added to or removed from the preset selection |
| `packages`, `exclude_packages` | The same for dotfile packages |
| `scope` | `user` installs under `~/.local`; `system` installs under `/usr/local` and needs write access there |
| `build` | `source` builds tools that have a `crate` with `cargo install`; `prebuilt` downloads release assets |
| `palette` | Active palette name |
| `font` | [Nerd Font](#nerd-fonts) this host uses |
| `start_tab` | Tab the terminal UI opens on: `tools` (the default), `todo`, `presets`, `dotfiles`, or `settings`. Pressing `o` on the To do tab sets it to `todo` or removes it |
| `tools_group` | How the Tools tab groups tools when the terminal UI opens: `status` (the default), `preset`, `category`, or `name` |
| `keep_versions` | How many older versions of each tool stay installed for `dfutil rollback`. The default is `1`, and `0` keeps none. A tool drops the versions over this number the next time it is installed or upgraded |
| `vars` | Template variable values for this host |
| `sources` | Secondary sources for this host only, in the same form as the repo's `[sources]` |

## settings

```toml
[settings]
palette = "mocha"
font = "JetBrainsMono"
presets = ["base"]  # what `dfutil init` selects when given none
shells = ["zsh"]    # shells to generate init scripts for
pull = "rebase"     # or "ff-only"
cache_ttl = 3600    # seconds a version lookup stays cached
scope = "user"
build = "prebuilt"
build_requires = ["rustup"]  # tools every source build needs
```

Shell names are `zsh`, `bash`, and `nushell`. Presets can add more shells.

`pull` and `cache_ttl` have no host override. The Settings tab of the terminal UI edits both in place and keeps the file's comments.

`build_requires` names tools that source builds need, such as a Rust toolchain. They're selected, with the reason *needed for source builds*, only when a selected tool builds from source: a `kind = "cargo"` tool, or a tool with a `crate` under `build = "source"`. They install before those builds, and a failed one skips them. A host that excludes one, say to use a system toolchain, doesn't get it. A prebuilt host never gets them.

## tools

Each `[tools.<name>]` table defines one tool. Names use letters, digits, `.`, `_`, and `-`.

```toml
[tools.ripgrep]
description = "Fast recursive grep"
category = "search"
repo = "BurntSushi/ripgrep"
crate = "ripgrep"
pin = "15"
bins = ["rg"]
assets.linux-x86_64 = "ripgrep-*-x86_64-unknown-linux-musl.tar.gz"
assets.linux-aarch64 = "ripgrep-*-aarch64-unknown-linux-gnu.tar.gz"
```

| Key | Meaning |
| --- | --- |
| `description` | One line shown in the terminal UI's detail pane |
| `category` | A free-form group name, such as `search` or `git`. The terminal UI can group tools by it; tools without one are grouped as *Uncategorized* |
| `kind` | `github`, `cargo`, `npm`, `uv`, or `script`. Defaults to `github` when `repo` is set |
| `repo` | GitHub `owner/name`, for release downloads and version lookups |
| `crate` | crates.io crate. With `build = "source"`, the tool is built with `cargo install --locked` |
| `package` | npm or PyPI package name, when it differs from the tool name |
| `pin` | See [Version pins](#version-pins) |
| `versions` | Where a script tool with a `repo` finds versions: `releases` (the default) or `tags`, for repos that tag versions without publishing releases |
| `assets.<key>` | Release asset glob for a platform. Keys are `<os>-<arch>` (`linux-x86_64`, `linux-aarch64`), then `<os>` (`linux`), then `any`, tried in that order |
| `bins` | Binaries to link into the bin directory: `name` finds a file of that name in the release; `name=path/in/archive` names it exactly. Defaults to one binary named after the tool |
| `links` | Other files to link, as `"<path under the prefix>" = "<path in the release>"`. A tool with `links` and no `bins` links no binary |
| `init.<shell>` | A command whose output is the tool's shell init script, such as `"starship init zsh"` |
| `requires` | Tools that must be installed first, selected on every host that selects this tool. An npm tool requires `node` |
| `replaces` | Tools this one stands in for. See [Replace one tool with another](#replace-one-tool-with-another) |
| `packages` | Dotfile [packages](#packages) deployed along with the tool, on every host that selects it |
| `post_install` | A command run with `sh -c` after every install |
| `post_apply` | A command run with `sh -c` at the end of every `dfutil apply` or `update` that includes the tool, after dotfiles are deployed, whether or not it changed. Use it for upkeep, such as pruning old versions a self-updating tool leaves behind. A failure is reported against the tool and fails the run; changing it doesn't reinstall the tool |
| `when` | Restricts the tool to a platform: `os`, `arch`, and `wsl = true` or `false` |
| `install`, `version`, `uninstall` | Commands for `kind = "script"` |

### Release downloads

dfutil picks the asset matching the platform's glob, downloads it, and checks it against a published checksum when the release has one. A mismatch fails the install. An archive is unpacked, and anything else is installed as a single file.

| Kind of file | Names |
| --- | --- |
| Checksum beside the asset | `<asset>.sha256`, `<asset>.sha256sum`, or `<asset>.sha256.txt` |
| Checksum list | Such as `checksums.txt`, `SHA256SUMS`, or `SHA-256.txt` |
| Archive | `.tar.gz`, `.tgz`, `.tar.xz`, `.txz`, `.tar`, `.zip`, and a single-file `.gz` |

GitHub limits unauthenticated API calls to 60 an hour. dfutil uses `GITHUB_TOKEN`, `GH_TOKEN`, or `gh auth token`, in that order. The token is only sent to `api.github.com`, so release assets in private repos can't be downloaded.

### Script tools

A script tool runs `install` with `sh -c` from the repo root, then runs `version` and takes the first version-looking string from its output. The commands get these environment variables, and so do any tool's `post_install` and `post_apply` commands:

| Variable | Value |
| --- | --- |
| `DFUTIL_TOOL` | The tool name |
| `DFUTIL_VERSION` | The resolved version, when there is one. `post_apply` gets the installed version, which for a script tool with a `version` command is what that command printed rather than the tag |
| `DFUTIL_PREFIX`, `DFUTIL_BIN_DIR` | The install prefix and its bin directory |
| `DFUTIL_TOOL_DIR` | A directory the script may install into |
| `DFUTIL_REPO` | The main content repo |
| `DFUTIL_SCOPE`, `DFUTIL_OS`, `DFUTIL_ARCH`, `DFUTIL_WSL` | The scope and platform; `DFUTIL_WSL` is `1` under WSL |
| `HOME` | The home dfutil deploys into, which differs from your own only under `DFUTIL_HOME` |
| `PATH` | Your `PATH` with the bin directory first |

A tool's `init` commands and a script tool's `uninstall` command run with the same `HOME` and `PATH`.

Only `bins` entries in `name=path` form are linked for a script tool, with the path relative to `DFUTIL_TOOL_DIR`. A script that puts its own launcher on `PATH`, like Claude Code's installer, needs no `bins`.

A script tool with a `repo` resolves its `pin` against the repo's GitHub releases and passes the result as `DFUTIL_VERSION`, so a new upstream release shows up in `dfutil plan`. With `versions = "tags"` it resolves against the repo's git tags instead, for projects that tag versions but publish no releases. Tags that parse as a semver prerelease (`0.8.0-alpha1`) count as prereleases. A pin that matches no tag is an error. dfutil reads at most the first 1000 tags. A prefix pin picks the highest version among matching tags, since tags carry no date.

```toml
[tools.zsh-autosuggestions]
kind = "script"
repo = "zsh-users/zsh-autosuggestions"
versions = "tags"
pin = "v0.7.1"
install = "sh scripts/install-zsh-plugin.sh zsh-autosuggestions zsh-users/zsh-autosuggestions \"$DFUTIL_VERSION\""
```

The installed version is recorded as the tool reports it, without a leading `v`. `dfutil status` and the terminal UI put the `v` back when the release tags carry one, so the installed and the available version read alike. A tag that names another build after a `+`, such as `v1.30.2+k3s2` over an installed `1.30.2+k3s1`, counts as an upgrade.

### Platforms without a release asset

A selected `github` tool with no asset glob for this platform is skipped, not installed, and every command prints a note naming it and the asset keys it tried. Under `build = "source"` a tool with a `crate` is built instead. A `when` table keeps a tool out of the selection on other platforms silently, so use one when the tool doesn't belong there at all.

### Files dfutil won't overwrite

A link is only created or replaced when the path is empty, a link into dfutil's tools directory, or a link into a content repo checkout, such as one left by linking the same dotfiles by hand or with another installer. A real file or any other link in the way fails that tool's install, so a system binary is never replaced.

### Replace one tool with another

Two builds of one program often link the same binary, so a host can hold only one of them. `replaces` makes the choice a matter of selecting the second tool:

```toml
[tools.zellij-terminal]
repo = "zellij-org/zellij"
assets.linux-x86_64 = "zellij-x86_64-unknown-linux-gnu.tar.gz"
bins = ["zellij"]
replaces = ["zellij"]
```

On a host that selects both, `zellij` is left out, and removed if it was installed. It comes back when `zellij-terminal` is no longer selected.

- A tool that requires `zellij` accepts `zellij-terminal` in its place.
- Where the replacement drops out, on a platform it has no asset for, `zellij` stays selected.
- When no version of the incoming tool can be found, the installed one is kept and the run reports the failed lookup. A download that fails later in the run isn't covered: the old tool is gone by then, and the next `dfutil apply` tries the install again.
- `dfutil install zellij` is refused while `zellij-terminal` replaces it.

A tool can't replace itself, or a tool it requires.

## Version pins

| Pin | Installs |
| --- | --- |
| empty, `latest`, `any`, or `*` | The newest stable release |
| `15` | The newest `15.x.y` |
| `15.1` | The newest `15.1.y` |
| `15.1.0` or `v15.1.0` | That version |
| `tag:nightly`, or a tag like `fork-v0.46.2` | That exact tag |
| `fork-ea-v0.46.7-*` | The newest release whose tag starts with the prefix, prereleases included |

`latest` and version pins skip prereleases; only a tag prefix pin picks them up. `dfutil apply` upgrades a tool when its pin resolves to a different version than the installed one, and reinstalls it when its definition changed (a new asset glob, say) or the build mode switched.

Between two builds of one version, such as `v1.30.2+k3s1` and `v1.30.2+k3s2`, a pin takes the release published last. Git tags carry no date, so among tags it takes the higher build.

## presets

```toml
[presets.claude]
description = "Claude Code and its status line"
extends = ["base"]
tools = ["claude", "ccstatusline"]
packages = ["claude"]
shells = []
build = "source"  # optional: a preset can ask for source builds
```

A host's selection is built up in this order:

1. The host's presets, expanded through `extends`.
2. Plus the `tools` and `packages` in `host.toml`, minus its excludes.
3. Plus anything a selected tool `requires`.
4. Plus `settings.build_requires` when something builds from source, unless the host excludes them.
5. Minus each tool that another selected tool [replaces](#replace-one-tool-with-another), and whatever only that tool needed.
6. Plus each selected tool's `packages`, except those the host lists in `exclude_packages`.

Tools whose `when` doesn't match the platform, and release tools with no asset for it, drop out, and so does any tool that requires one of them. A tool that drops out doesn't bring its `packages`. `dfutil status` shows why each tool is selected.

## packages

A package is a directory in the repo whose contents mirror `$HOME`. `zsh/.zshrc` deploys to `~/.zshrc`. `zellij/.config/zellij/config.kdl` deploys to `~/.config/zellij/config.kdl`. Declare each one:

```toml
[packages.zellij]
description = "Zellij config and layouts"
when = { wsl = false }
```

A package with a `target` deploys into that directory of `$HOME` instead, so its files don't need to sit under the same path in the repo. With this entry, `claude/settings.json` deploys to `~/.claude/settings.json`:

```toml
[packages.claude]
description = "Claude Code settings and skills"
target = ".claude"
```

The `target` is a path under `$HOME`. It has no leading `/` or `~` and no `..` part. Globs in `.linkignore` stay relative to the package directory.

Every file is symlinked, one file at a time. A `.linkignore` in the package lists globs to skip, one per line, with `#` comments. If a real file is already at a target path, it's moved to `<target>.bak.<timestamp>` first. A link into a content repo checkout is replaced without a backup, since it points at the same dotfiles. Links dfutil made earlier whose source file is gone are removed on the next deploy.

The terminal UI's Dotfiles tab creates packages and files and moves existing files into a package. See [Add and edit dotfiles](dotfiles.md#add-and-edit-dotfiles).

## Templates and variables

A file whose name ends `.tmpl` is rendered and the `.tmpl` suffix dropped: `git/.gitconfig.tmpl` deploys to `~/.gitconfig`. The rendered copy lives under `~/.local/share/dfutil/rendered/`, and the link in `$HOME` points there. A deploy removes every file in that directory that no template renders to, such as the copy of a template that moved or was deleted. `dfutil deploy --dry-run` lists them first. A package can't deploy a file to that directory or over one of its parents.

```text
[user]
	email = {{ git_email }}
```

`{{ name }}` inserts a value; `{{{{` writes a literal `{{`. An unknown name fails the deploy with the file and line. These names are available:

| Name | Value |
| --- | --- |
| `home`, `user`, `hostname` | This host |
| `os`, `arch`, `wsl` | The platform; `wsl` is `true` or `false` |
| `prefix`, `bin_dir` | Where tools are installed |
| `repo` | The main content repo |
| `palette_name`, `palette.<key>` | The active palette and its values |
| `font.name`, `font.family`, `font.mono`, `font.propo` | The active [Nerd Font](#nerd-fonts), when one is set |
| anything in `[vars]` | Declared variables |

Declare variables in the repo, with or without defaults; hosts set values with `dfutil var set`:

```toml
[vars]
editor = "nvim"
git_email = { description = "Email for git commits" }
api_token = { description = "Token for the API", secret = true }
```

A variable can't reuse a built-in name, or start with `palette.` or `font.`. A host value for a name that no `[vars]` declares is left out of the templates, and dfutil notes the file and the name.

The Settings tab of the terminal UI declares and removes variables as well. See [Add and set template variables](settings.md#add-and-set-template-variables).

### Editing rendered files

Editors write through the symlink into the rendered copy. `dfutil deploy` won't overwrite a rendered file that was edited this way; `dfutil capture` copies the edit back into the template instead.

Unchanged lines keep their template text, and in changed lines any text equal to a variable's value is turned back into `{{ name }}`. Capture prints the lines where that happened, so a coincidental match can be checked. It refuses when the template or variables changed since the last render, since the edit can't be mapped safely then. `dfutil sync` and `dfutil update` capture first.

Capture writes to the template that renders to the edited copy. When that template moved, the edit goes into the template that deploys at the same path. While a package can't be read, such as one with a bad `.linkignore` pattern, capture reports each edit and writes nothing. When a plain file has taken the template's place, the edit can't be captured: deploy skips the file and keeps the copy. Put the edit in the plain file yourself, then run `dfutil deploy --force`.

### Secret variables

A `secret = true` variable's value is never printed. `dfutil var list` and `dfutil config show` print `(secret)` in its place. `dfutil config show` also prints `(hidden)` for a `host.toml` value that no config declares, which is every value while the config is bad. `dfutil hook install` adds a pre-commit hook to every content repo that blocks a commit whose staged changes contain a secret value of four or more characters.

## Palettes

Each file in `palettes/` is one palette, named after the file. Values may be nested; `[theme] bat = "x"` is `palette.theme.bat`.

```toml
# palettes/mocha.toml
base = "#1e1e2e"
text = "#cdd6f4"
accent = "#cba6f7"
```

`dfutil palette set latte` switches the host and re-renders every template.

## Nerd Fonts

`font` names the [Nerd Font](https://www.nerdfonts.com/font-downloads) to use, in the repo's `[settings]` or a host's `host.toml`. `dfutil font list` shows every name with the family it installs, and `dfutil font set FiraCode` installs a font on this host and re-renders every template. In the terminal UI, press `f` on the Dotfiles tab.

Setting `font` defines a tool called `nerd-font`, so a preset can install it on the hosts that want it:

```toml
[settings]
font = "JetBrainsMono"

[presets.desktop]
tools = ["nerd-font"]
```

A host with no display can leave that preset out, or list `nerd-font` in `exclude_tools`. `dfutil font set` adds the tool to `host.toml` when no preset selects it. A repo that sets `font` can't define its own tool named `nerd-font`.

The font's name often differs from the family a program needs: `CascadiaCode` installs `CaskaydiaCove Nerd Font`. Templates take the family from these variables, so they follow the font a host picks:

| Name | Value for `CascadiaCode` |
| --- | --- |
| `font.name` | `CascadiaCode` |
| `font.family` | `CaskaydiaCove Nerd Font` |
| `font.mono` | `CaskaydiaCove Nerd Font Mono`, with icons one cell wide |
| `font.propo` | `CaskaydiaCove Nerd Font Propo`, with proportional icons |

A font without a Mono or Propo variant gives its plain family for that name. A template that uses `font.*` fails to render on a host with no font set, so set a default in the repo.

Only the chosen family is installed, linked at `~/.local/share/fonts/nerd-font`. Switching fonts deletes the old one, so `dfutil rollback nerd-font` only moves between versions of the same font. If the new font can't be installed, the host keeps the one it had.

On WSL the variables work but nothing is installed, because the terminal draws with Windows fonts. Install the font on Windows instead.

## Secondary sources

A source is another content repo layered over the main one, declared in the repo's `dfutil.toml` or a host's `host.toml`:

```toml
[sources.work]
url = "git@git.example.com:<you>/<work-dotfiles>.git"
branch = "main"
path = "~/work-dotfiles"  # optional; defaults to ~/.local/share/dfutil/sources/work
```

dfutil clones missing sources on `sync` and `update`, using your own git credentials, so a private repo works over SSH or a credential helper. A source's `dfutil.toml` may add tools, presets, packages, variables, and palettes, and set `palette` and `font`. A tool or preset with the same name replaces the main repo's definition whole, and `dfutil config validate` notes it. A package directory present in both repos merges file by file, with the source winning.

Source names use letters, digits, `.`, `_`, and `-`, and can't start with a dot.

> [!WARNING]
> A source is trusted as fully as the main repo. Its tools can run shell commands, and its dotfiles land in your home, so `dfutil update` on a schedule runs whatever the source's latest commit says. Only add repos you control.

## Sync and scheduled updates

`dfutil sync` captures template edits, then for each repo stashes local changes, untracked files included, pulls, and reapplies the stash. The pull is a `--rebase`, or a `--ff-only` under `pull = "ff-only"`. If the pull or the reapply conflicts, the repo is put back exactly as it was and the run reports it, so a scheduled run never leaves conflict markers in live dotfiles.

`dfutil schedule enable` installs a systemd user timer that runs `dfutil update --yes` daily (or weekly). Without a systemd user session it prints an equivalent crontab line to add by hand.

## Where dfutil keeps things

| Path | Holds |
| --- | --- |
| `~/.config/dfutil/host.toml` | This host's choices |
| `~/.local/share/dfutil/tools/<tool>/<version>/` | Installed tools: the version in use and the older ones kept for a rollback |
| `~/.local/bin/` | Links to tool binaries |
| `~/.local/share/dfutil/rendered/` | Rendered templates |
| `~/.local/share/dfutil/init/` | Shell init scripts; source `init.zsh`, `init.bash`, or `init.nu` |
| `~/.local/share/dfutil/sources/` | Secondary source checkouts |
| `~/.local/state/dfutil/` | Install and deploy records, and the run lock |
| `~/.cache/dfutil/` | Cached version lookups and downloads |

With `scope = "system"`, three of these move, and dotfiles, init scripts, and the rest stay per user.

| Path under `scope = "system"` | Holds |
| --- | --- |
| `/usr/local/lib/dfutil/tools/` | Installed tools |
| `/usr/local/bin/` | Links to tool binaries |
| `/var/lib/dfutil/tools.json` | The install record |

The XDG base directory variables move the per-user paths as usual.
