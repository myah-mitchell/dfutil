# Settings and variables

This page covers the Settings tab of the terminal UI: the content repos, this host's options, the template variables, and what to do when a config file has a problem. [Terminal UI](terminal-ui.md) covers getting around, and the [configuration reference](config.md) describes every key the options and variables are saved to.

![The Settings tab. The tree has three sections: Repos, with the main repo and the update schedule; Options, with nine options and their values; and Variables, with four variables. The cursor is on api_token, whose value shows as asterisks, and the detail pane says it is a secret stored in this host's host.toml.](img/settings-tab.svg)

The tab holds three sections, *Repos*, *Options*, and *Variables*, and each closes and opens like any line that holds others. A fourth, *Problems*, is listed above them while a config file has a problem. See [Fix a config problem](#fix-a-config-problem).

## Sync the repos

*Repos* lists each content repo with the commits waiting in it, and the update schedule.

| Key on the Settings tab | Does |
| --- | --- |
| `s` | Syncs: captures edits, pulls every repo with local changes stashed and reapplied, and deploys |
| `R` | Checks the repos and reads the config again |

`U` on any tab syncs and then applies every planned change, and asks first.

## Change this host's options

*Options* lists the settings below, each with its value and where the value comes from. Press `e` or `Enter` on one to change it: a list of choices opens, or a field for a number.

| Option | Sets | Saved to |
| --- | --- | --- |
| start tab | The tab dfutil opens on | `start_tab` in `host.toml` |
| tools grouping | How the Tools tab groups tools when dfutil opens: by status, preset, category, or name | `tools_group` in `host.toml` |
| old versions kept | How many older versions of each tool stay installed for a rollback | `keep_versions` in `host.toml` |
| palette, font | The active palette and Nerd Font, as `p` and `f` do on the Dotfiles tab | `palette`, `font` in `host.toml` |
| scope, build | Where tools are installed, and whether tools with a crate are built from source | `scope`, `build` in `host.toml` |
| pull, cache time | How a sync pulls, and how many seconds a version lookup stays cached | `pull`, `cache_ttl` under `[settings]` in `dfutil.toml` |

The choices for scope and build include *not set here*, which removes the key from `host.toml`. The value from the repo or a preset then applies, or else the default. Pull and cache time are saved in the main content repo, uncommitted, and apply to every host once you push them. A cache time you set applies from the next time dfutil starts.

> [!WARNING]
> Tools installed under the scope you leave stay where they are, and dfutil stops tracking them. dfutil asks before it changes the scope.

## Add and set template variables

*Variables* lists every variable declared under `[vars]`, with its value on this host and where the value comes from: this host's `host.toml`, or the default in `dfutil.toml`. A secret variable's value shows as `********`.

| Key | Does |
| --- | --- |
| `e` on a variable | Sets the value for this host. It is stored in `host.toml`, and a deploy renders the templates with it |
| `n` | Declares a variable under `[vars]` in the main content repo's `dfutil.toml`, with an optional description and default. For a secret, the value you type is saved to this host's `host.toml` only |
| `x` on a variable | Removes the variable from `dfutil.toml`, and its value from this host's `host.toml`, after asking |

![The New variable form over the Settings tab. It has four fields: name, with work_email typed in, description, a secret check box, and value. A hint under them says which characters a name takes, and the buttons are Save, Cancel, and Next field.](img/new-variable-form.svg)

`x` refuses while a template still names the variable, and lists those templates. It also refuses a variable that a secondary source declares, and names that source's `dfutil.toml` as the file to remove it from.

Another host that set a value for a removed variable keeps the value in its `host.toml`, unused. dfutil notes the file and the variable there until the value is deleted.

## Fix a config problem

dfutil opens even when a config file is wrong. While one is, the Settings tab has a *Problems* section above the others, dfutil opens on it with the cursor on the first problem, and the To do tab has a line that leads to it. Nothing is applied until the section is gone.

![The Settings tab on a config with a mistake. A Problems section leads the tree, and its one line names dfutil.toml and an unknown tool in the dev preset. The detail pane is marked config not loaded and gives the message and the file. The job line, in red, says nothing is applied until this is fixed.](img/config-problems.svg)

1. Select the problem. The detail pane gives the message and the file to fix.
2. Press `e`. The file opens in the editor named by `VISUAL`, or else `EDITOR`.
3. Fix the file and close the editor. dfutil reads the config again, and the problem leaves the list once the file loads.

After a change made outside dfutil, press `R` on any tab but Presets to read the config again. dfutil also reads it after each change it makes, and says so when a problem appears.

### What still works

| Mark on the problem | Means | dfutil then |
| --- | --- | --- |
| `✗` | The config is bad | Lists no tools or dotfiles and applies nothing. `s` still pulls the repos, and the options other than palette and font still change |
| `↑` | A newer dfutil wrote the file | Lists everything and applies nothing but its own update |

With either mark listed, `U` syncs first. If the sync fixes the config, everything is updated as usual. If it doesn't, `U` updates dfutil alone, since a newer dfutil may load what this one can't. Then restart dfutil, so the updated one runs, and press `U` again.

Install the newer dfutil by hand when `U` says it can't update it. [Config problems](config.md#config-problems) lists what the update of dfutil alone needs.
