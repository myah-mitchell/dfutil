# Commands

This page lists every dfutil command, shows what the common ones print, and covers running dfutil from ansible. The [terminal UI](terminal-ui.md) does the same work on a screen. Run `dfutil <command> --help` for a command's options.

## Options for every command

| Option | Does |
| --- | --- |
| `--json` | Prints machine-readable JSON. See [Use from ansible](#use-from-ansible) |
| `--yes`, `-y` | Skips the confirmation. Required where there is no terminal to ask on |
| `--offline` | Uses cached version lookups only and never touches the network |
| `--refresh` | Looks versions up again instead of using cached lookups. See [Look versions up again](#look-versions-up-again) |
| `--host-config <path>` | Reads that host config in place of `~/.config/dfutil/host.toml`. The `DFUTIL_HOST_CONFIG` variable does the same |

Three commands ask for confirmation on a terminal: `apply`, `reinstall`, and `uninstall`. With no terminal to ask on, they refuse unless `--yes` is given. `apply` asks only when it would change tools, and deploys dotfile changes alone without asking.

With no command, `dfutil` opens the terminal UI on a terminal, and exits with an error anywhere else. `dfutil tui` opens it too.

## Set up a host

| Command | Does |
| --- | --- |
| `init --repo <path-or-url>` | Writes `~/.config/dfutil/host.toml`, cloning the repo first when given a URL, into `~/.dotfiles` unless `--clone-to` names another path |
| `init --preset <names>` | Selects those presets, separated by commas, in place of the repo's defaults |
| `init --scope <user-or-system>` | Installs tools for this user or system-wide |

On a terminal, `init` asks for the presets when `--preset` doesn't name them, and for variables without a default. It asks nothing under `--yes` or `--json`.

## See where things stand

| Command | Does |
| --- | --- |
| `status [--all]` | Lists the selected tools, and installed ones that aren't selected, with installed and available versions. `--all` also looks up the tools that are neither |
| `plan` | Shows the changes `apply` would make: installs, upgrades, removals, and dotfile changes |
| `diff incoming [--no-fetch]` | Shows the commits and changes waiting upstream in each repo. `--no-fetch` compares against what was last fetched |
| `diff outgoing` | Shows local changes not yet pushed, edits to rendered templates included |

![The output of dfutil status: a table with the columns TOOL, SELECTED, INSTALLED, AVAILABLE, PIN, and STATUS. Six tools are ok, lazygit is not installed, and ripgrep has an upgrade from 14.1.1 to 15.1.0.](img/command-status.svg)

![The output of dfutil plan: lazygit to install and ripgrep to upgrade, then the dotfile changes. One rendered file is skipped because it was edited in place, one file would be linked, and one would be rendered again.](img/command-plan.svg)

## Install and update tools

| Command | Does |
| --- | --- |
| `apply` | Makes the planned changes: deploys the dotfiles, then installs, upgrades, and removes tools |
| `install <tools>`, `uninstall <tools>` | Makes a one-off change on this host and saves it to `host.toml` |
| `reinstall [tools]` | Reinstalls the named tools, or every selected tool |
| `rollback <tool> [version]` | Switches back to the version before the last install, or to the kept version you name |
| `update` | Runs `sync`, then installs whatever changed. This is what the schedule runs |

`plan` and `apply` take two options that narrow them. `--reinstall [names]` reinstalls those tools even when nothing changed, or every selected tool when given no names. `--only <names>` touches those tools alone and skips the dotfiles.

After a rollback, updates skip the version rolled back from until a newer one is out, or until you reinstall the tool. A script tool keeps no versions and can't be rolled back.

![The output of dfutil apply: a line as each install script runs and finishes, an ok line for lazygit installed and for ripgrep upgraded, then the dotfiles. One file is skipped because it was edited in place, one is linked, and one is rendered again.](img/command-apply.svg)

### Look versions up again

A version lookup stays cached for an hour, or for the [`cache_ttl`](config.md#settings) the repo sets, so a release published since then isn't seen yet. `--refresh` looks past the cache:

```bash
dfutil update --refresh
```

It works with every command that looks versions up, such as `status`, `plan`, `apply`, and `install`. A lookup that fails is then reported as an error, where dfutil otherwise falls back to the cached one. Each refresh makes one API call or more per tool, so without a [GitHub token](config.md#release-downloads) a second one within the hour can reach GitHub's limit.

## Deploy dotfiles

| Command | Does |
| --- | --- |
| `deploy` | Links dotfiles into your home directory and renders templates |
| `deploy --dry-run` | Lists what a deploy would change and changes nothing |
| `deploy --force` | Overwrites rendered files edited in place, discarding the edits |
| `capture [--dry-run]` | Copies edits made to rendered files back into their templates |
| `palette list`, `palette set <name>` | Lists the palettes, or switches to one and renders the templates again |
| `font list`, `font set <name>` | Lists the Nerd Fonts, or installs one on this host and renders the templates again |
| `var list`, `var set <name> <value>` | Lists the template variables, or sets one's value for this host |

![The output of dfutil deploy --dry-run: one rendered file skipped because it was edited in place, with a note to run dfutil capture or deploy with --force, one file that would be linked, and one that would be rendered again.](img/command-deploy-dry-run.svg)

`var list` prints `(secret)` in place of a secret variable's value.

![The output of dfutil var list: four variables. api_token shows as (secret), and editor, git_email, and git_name show their values.](img/command-var-list.svg)

## Keep the repos in step

| Command | Does |
| --- | --- |
| `sync` | Captures edits, pulls every repo with local changes stashed and reapplied, and deploys |
| `hook install` | Installs the pre-commit hook that blocks a commit holding a secret variable's value, in each content repo. It refuses a repo whose pre-commit hook dfutil didn't write |
| `hook pre-commit [--repo <path>]` | Runs the check itself. The installed hook calls it |
| `schedule enable [--frequency <daily-or-weekly>]` | Runs `dfutil update` on a schedule, daily unless you ask for weekly. `--interval` is an alias for `--frequency` |
| `schedule disable`, `schedule status` | Turns the schedule off, or says whether it is on |

## Edit the config

All but `preset list` edit `dfutil.toml` or `host.toml` in place and keep the file's comments.

| Command | Does |
| --- | --- |
| `tool add <name>` | Adds a tool definition to `dfutil.toml`, installed the way `--repo`, `--crate`, or `--kind` says. `--install` also adds the tool to this host |
| `preset list` | Lists the presets and what they select |
| `preset create <name>` | Creates a preset in `dfutil.toml` from `--tools`, `--packages`, and `--extends`. `--select` also selects it on this host |
| `preset select <name>`, `preset deselect <name>` | Turns a preset on or off for this host |

## Check the config

| Command | Does |
| --- | --- |
| `config validate` | Loads every config file and lists its problems and notes |
| `config show` | Prints this host's choices and what they select, with secret variable values hidden |

![The output of dfutil config validate on a config with a mistake: a problem line naming dfutil.toml and an unknown tool in the dev preset, a line saying the configuration is not valid, and a note about a settings key that dfutil doesn't know and ignores.](img/command-config-validate.svg)

Every command but `init`, `tui`, and `hook pre-commit` prints the config's problems on standard error before it runs. [Config problems](config.md#config-problems) lists what each command does while one stands.

## Use from ansible

Every command accepts `--json`. The JSON has a `changed` key, and commands that install or sync also have `failed`. Progress lines go to standard error when `--json` is set, so standard output stays parseable.

Two cases print no JSON. `config show` prints TOML either way, and a command that stops with an error prints only a message on standard error.

```yaml
- name: Apply dfutil
  ansible.builtin.command: dfutil --json --yes apply
  register: dfutil_apply
  changed_when: (dfutil_apply.stdout | from_json).changed
```

| Exit status | Means |
| --- | --- |
| `0` | The command ran and nothing failed |
| `1` | The command ran and something in it failed, or you declined the confirmation |
| `2` | The command stopped with an error, or the config is bad |

A bad config gives `2` even to a command that only reads. See [Config problems](config.md#config-problems).
