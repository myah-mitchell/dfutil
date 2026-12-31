# Tools and presets

This page covers the Tools and Presets tabs of the terminal UI: browsing the tools, installing and updating them, rolling one back, and choosing the presets this host uses. [Terminal UI](terminal-ui.md) covers getting around, and [Commands](commands.md) covers the same work from the command line.

## Browse the tools

The Tools tab lists every tool in the config. Tools are grouped by status, by preset, or by `category`, or listed by name with no groups. Press `g`, or click the group switch at the top of the tree, to change the grouping.

![The Tools tab grouped by status. Needs attention holds lazygit, which will be installed, and ripgrep, which has an update from 14.1.1 to 15.1.0. The detail pane shows ripgrep's versions, pin, plan, and category, an Update button, and the update's release notes.](img/tools-tab.svg)

Grouped by status, the tree has up to four groups, and a group with no tools is left out. *Needs attention*, *Held back*, and *Other dotfiles* start open, and *Up to date* does when nothing needs attention.

| Group | Holds tools that |
| --- | --- |
| *Needs attention* | Have a change planned, or are selected and their version lookup failed |
| *Held back* | Stay on an older version after a rollback |
| *Up to date* | Are installed at the version their pin selects |
| *Not selected* | No preset or host choice selects |

A mark leads each tool's line and says where the tool stands. The line ends with the installed version, and with the version a planned change moves to. A tool that isn't selected shows the available version instead.

| Mark | The tool |
| --- | --- |
| `✗` | Has a version lookup that failed |
| `+` | Will be installed |
| `↑` | Has an update available |
| `↻` | Will be reinstalled |
| `−` | Will be removed |
| `‖` | Is held back after a rollback |
| `●` | Is up to date |
| `○` | Is not selected |

### What a tool holds

A tool opens to as many as three groups. A group with nothing to list is left out.

| Group | Lists |
| --- | --- |
| *Config files* | The files of every package named in the tool's `packages` key, each at the path it has under your home directory |
| *Binaries* | The binaries the tool links |
| *Requires* | The tools named in the tool's `requires` key, each with its status |

![The Tools tab with starship opened to its Config files and Binaries groups. The cursor is on ~/.config/starship.toml, a template, and the detail pane shows the file's package, source, and target above a preview of its text with line numbers.](img/tool-files.svg)

When a tool names more than one package, each file line says which package the file is from. `Enter` or `Right` on a line under *Requires* moves the cursor to that tool. With the cursor on a config file, the detail pane previews it and `e` opens it in the editor. See [Preview a file](dotfiles.md#preview-a-file). The [configuration reference](config.md#tools) describes both keys.

A grouped tree ends with an *Other dotfiles* group, which holds every package that no tool names. Each package there opens to its files. Listed by name, those packages sit among the tools in one alphabetical list.

## Install, update, and remove tools

`a` deploys the dotfiles and then applies every planned tool change. It works on every tab and asks before it changes a tool. With no tool change planned it runs without asking, as `dfutil apply` does: the dotfiles are deployed and each tool's `post_apply` command runs. See [See what is waiting](terminal-ui.md#see-what-is-waiting).

The keys below act on the Tools tab. `u`, `r`, and `x` act on the marked tools, or on the tool under the cursor when none is marked.

| Key | Does |
| --- | --- |
| `Space` | Marks the tool, or clears its mark |
| `m` | Marks every tool shown, or clears those marks |
| `u` | Installs or updates |
| `r` | Reinstalls. It works on selected tools only |
| `x` | Uninstalls |
| `R` | Looks the versions up again, past any cached lookup, and reads the config again |

Each of the three that change a tool asks first. `u` on a tool that isn't selected adds it to this host alone, in `host.toml`. `x` drops a tool from this host's list, or excludes it when a preset selects it. A tool that another one [replaces](config.md#replace-one-tool-with-another) can't be installed until the other is removed. `Esc` clears the marks.

### Read an update's release notes

With the cursor on a tool that has an update waiting, either to apply or held back after a rollback, the detail pane gives its lower part to the update's release notes. They cover each release above the installed version, up to the available one, newest first. Each release has a heading with its tag and the day it was published, and its notes are wrapped to the pane and highlighted as Markdown.

The notes come from the GitHub releases of the tool's `repo`, read along with the version lookup. Prereleases between the two versions are left out, unless the tool's pin follows a tag prefix. Only a repo's newest 100 releases are read. The pane says why when there are no notes: the tool has no `repo`, it takes its versions from git tags, or the lookup failed.

The notes scroll with `J` and `K`, with the wheel, or with the arrows once `Right` has moved to the detail pane. A detail pane shorter than 16 rows shows the detail alone.

### Roll a tool back

Press `b` on a tool to switch it back to the version it had before its last install. When the tool kept more than one version, `b` lists them to pick from. A script tool keeps no versions and can't be rolled back.

Updates then skip the version rolled back from until a newer one is out, or until you reinstall the tool. The tool sits in the *Held back* group meanwhile. The *old versions kept* option sets how many versions each tool keeps. See [Change this host's options](settings.md#change-this-hosts-options).

### Add a tool

Press `n` on the Tools tab to add a tool to the main content repo's `dfutil.toml`. A form asks for the tool's name, its kind, where it comes from, and its pin, and a check box installs it once it is added. The change is left uncommitted for you to review and push.

The form covers the keys most tools need. The [configuration reference](config.md#tools) describes every key a tool takes.

## Choose presets

A preset is a named set of tools and dotfile packages, and it can extend other presets. The Presets tab lists each one, and a preset opens to what it extends, its tools, and its packages.

![The Presets tab. The tree lists base, data, and dev, with dev turned on and opened to what it holds: the base preset and three tools. The detail pane shows dev's description, what it extends, and its tools with their versions.](img/presets-tab.svg)

| Mark box | The preset is |
| --- | --- |
| `[x]` | On for this host |
| `[+]` | Pulled in by another preset that is on |
| `[ ]` | Off |

| Key on the Presets tab | Does |
| --- | --- |
| `Space` | Turns the preset on or off for this host, in `host.toml` |
| `n` | Creates a preset from the tools marked on the Tools tab, in the main content repo's `dfutil.toml` |

Turning a preset on or off changes the plan, and nothing is installed or removed until you apply it. The [configuration reference](config.md#presets) describes presets in full.
