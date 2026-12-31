# Terminal UI

`dfutil` with no arguments opens the terminal UI when it runs on a terminal. This page covers getting around it: the layout, the tabs, the tree, actions, the filter, the mouse, and every key. The work done on each tab has its own page: [Tools and presets](tools.md), [Dotfiles](dotfiles.md), and [Settings and variables](settings.md).

![An animation of moving through the Tools tab. Down moves the cursor to the Up to date group and Right opens it. The cursor moves on to starship, Right opens it to its config file, and the detail pane previews the file. The 4 key then shows the Dotfiles tab.](img/navigate.svg)

## Layout

| Part | Holds |
| --- | --- |
| Top line | The program's name and a row of tabs, with the active palette and the help key at its right end when there is room |
| Tree, on the left | The lines of the selected tab |
| Detail pane, on the right | What the line under the cursor is, with buttons for the actions that apply to it |
| Job line | The running action, or the last result. Actions run one at a time |
| Hint bar, at the bottom | The keys that act on the line under the cursor |

In a terminal narrower than 90 columns, the detail pane moves under the tree. A tab row with too little room drops the digits beside the tab names, and the palette switch before the help key.

![The Tools tab in a terminal 72 columns wide. The tree takes the full width at the top, with ripgrep selected, and the detail pane sits under it with the tool's versions and its buttons.](img/narrow-layout.svg)

## Tabs

| Tab | Shows |
| --- | --- |
| To do | What is waiting on this host: tool changes to apply, dotfiles to deploy, files edited in place, and commits the repos haven't pulled |
| Tools | Every tool, with its config files, its linked binaries, and the tools it requires |
| Presets | Each preset and what it holds |
| Dotfiles | Every dotfile package and its files, the changes a deploy would make, the palette, and the font |
| Settings | The content repos and the update schedule, this host's options, and the template variables |

The terminal UI opens on the Tools tab, or on the tab the *start tab* option names. With a config problem it opens on Settings. A number beside a tab's name counts what is waiting there. Press `Tab` or a tab's digit, or click the tab, to show it. Each tab keeps its own cursor, so a tab is as you left it when you come back to it.

## The tree

The lines of a tab form a tree. `Right` opens a line, and `Left` closes it or moves to its parent.

| Tab | A line opens to |
| --- | --- |
| Tools | A group's tools, then what each tool holds |
| Presets | What the preset extends, its tools, and its packages |
| Dotfiles | Each package's files |
| Settings | A section's repos, options, or variables |
| To do | Each file that a line counts |

`Right` on a line that is open, or that has nothing to open, moves to the detail pane. The arrows scroll there, and `Left` or `Esc` returns to the tree.

## Act on a line

`Enter` opens or closes a group, a package, or a section. On a tool, a preset, a file, or a line of the To do tab, it opens a menu of the line's actions.

![The action menu for ripgrep on the Tools tab. It lists Update to 15.1.0, Reinstall, Uninstall, Mark, and Open, each with its key, with the first one highlighted.](img/action-menu.svg)

| Key in the menu | Does |
| --- | --- |
| `Up`, `Down` | Chooses an action |
| `Home`, `End` | Goes to the first or the last action |
| `Enter` | Runs the chosen action |
| `Esc` | Closes the menu |

Each action also has its own key, shown beside it in the menu. That key runs the action with or without the menu open.

With no tools marked, a group's line in the tools tree takes only the keys that need no tool, such as `n` and `g`. With tools marked, `u`, `r`, and `x` act on them from any line.

### Search every action

Press `:` to search every action by name, whatever the cursor is on. Type to narrow the list, then press `Enter` to run the first match.

![The action search with dep typed into it. Two actions match: Dotfiles: Deploy, which is highlighted, and Update everything: sync, deploy, apply.](img/action-search.svg)

### Confirm an action

Actions that install, remove, or overwrite something ask first: applying, updating, installing, reinstalling, uninstalling, rolling back, capturing edits, removing a variable, and changing the scope. Deploying, syncing, and switching the palette or the font start at once.

In the confirmation dialog, `Left` and `Right` choose between the two buttons and `Enter` presses the chosen one, which starts as the one that cancels. `y` confirms and `n` cancels from either button.

## Filter the tree

Press `/` and type to filter the tree by name. `Enter` keeps the filter and `Esc` clears it.

![An animation of filtering the Tools tab. The slash key opens the filter, and typing git leaves lazygit and delta, which is kept because its config file is .gitconfig. Enter keeps the filter and Esc clears it.](img/filter.svg)

The filter covers every tab but To do: tools, presets and what they hold, packages and their files, pending changes, repos, options, and variables. On the To do tab, `/` shows the Tools tab and filters there. A tool is found by the names of its packages and the paths of their files as well as by its own name. While a filter is on, whatever holds a match stays open. Clearing the filter leaves the cursor on the line it found.

## See what is waiting

The To do tab has one line for each kind of work that is waiting, and says so when there is none. Config problems come first, since nothing is applied while one is listed.

![The To do tab. The tree lists two tool changes to apply, two dotfiles to deploy, and one file edited in place. The cursor is on .gitconfig, and the detail pane shows the lines a deploy adds to it in green.](img/todo-tab.svg)

The line for dotfiles to deploy and the line for files edited in place each open to a line for every file they count, and both start open. With the cursor on a file, the detail pane shows what the change does to it. See [See what a change does to a file](dotfiles.md#see-what-a-change-does-to-a-file).

| Key on the To do tab | Does |
| --- | --- |
| `Right` on an open line, or on a line with no files under it | Goes to the tab that lists the line's work, with the cursor on the first thing waiting |
| `Right` on a file's line | Goes to that file on the Dotfiles tab |
| `a` | Deploys the dotfiles, then applies every planned tool change. It asks before it changes a tool, and runs without asking when no tool change is planned |
| `d`, `c`, `s` | Deploys, captures edits, syncs |
| `o` | Chooses whether dfutil opens on this tab |

`o`, or a click on **Open on this tab**, sets `start_tab` in `host.toml`, and the same key or click removes it again. The [configuration reference](config.md#hosttoml) describes the key.

![An animation of applying from the To do tab. The a key opens a dialog that lists the two tool changes, and y confirms it. The job line follows each step, and at the end the tool changes and the dotfiles to deploy are gone from the list.](img/apply.svg)

## Use the mouse

Everything works with the mouse as well as the keyboard.

| Mouse | Does |
| --- | --- |
| Click a tab, a hint in the hint bar, or a button | Shows the tab, or runs the key or the action |
| Click a line | Moves the cursor to it. A group, a tool, or a section also opens or closes |
| Click a preset's arrow | Opens or closes the preset |
| Double click a preset, a package, or a line that holds no others | Does what `Enter` does there |
| Right click a line | Opens the line's action menu |
| Click a mark box | Marks the tool, or turns the preset on or off |
| Click the palette in the top line | Switches to the next palette |
| Click the job line | Opens the log |
| Wheel over the tree | Moves the cursor |
| Wheel over the detail pane | Scrolls it, and the preview, change, or release notes under it |
| Click or drag a scrollbar | Scrolls its pane |

![The Tools tab with the pointer over an action menu. A right click on starship opened its menu, which lists Reinstall, Uninstall, Mark, and Open, and the pointer rests on Reinstall.](img/mouse-menu.svg)

## Keys

Press `?` for the key list. `Esc` closes it.

![The help dialog, titled Keys and mouse. It lists the keys in sections: Tabs, The tree, Everywhere, and Tools, with more below.](img/help.svg)

| Keys | Where | Does |
| --- | --- | --- |
| `1` to `5`, `Tab`, `Shift+Tab` | Anywhere | Shows a tab |
| `j`, `k`, `G`, arrows, `PgUp`, `PgDn`, `Home`, `End` | The tree | Moves the cursor |
| `h`, `l`, `Left`, `Right` | The tree | Closes or opens a line; `Right` on an open line, or one with nothing to open, focuses the detail pane |
| `Enter` | The tree | Opens or closes a line, or opens its menu |
| `/`, `:` | Anywhere | Filters the tree, searches every action |
| `J`, `K`, `Ctrl+d`, `Ctrl+u` | Anywhere | Scrolls the detail pane, a file's preview, a file's change, or an update's release notes, a line or a page |
| `v` | A template's file line | Switches the preview between the template's source and the file it renders to |
| `a`, `U` | Anywhere | Applies every planned change, syncs then applies |
| `L`, `?`, `q` | Anywhere | Opens the log, opens help, quits |
| `Space`, `m`, `g` | Tools | Marks the tool or opens a group, marks every tool shown, changes the grouping |
| `u`, `r`, `x`, `b` | Tools | Installs or updates, reinstalls, uninstalls, rolls back |
| `e` | Tools, on a config file | Opens the file's source in the editor |
| `Enter`, `Right` | Tools, on a required tool | Moves the cursor to that tool |
| `n` | Tools | Adds a tool to `dfutil.toml` |
| `Space`, `n` | Presets | Turns a preset on or off, creates one from the marked tools |
| `d`, `c`, `p`, `f` | Dotfiles | Deploys, captures edits, switches the palette, picks a Nerd Font |
| `e`, `n`, `A`, `P` | Dotfiles | Edits a file, creates a file, adopts a file, creates a package |
| `R` | To do, Tools | Checks again: looks the versions up, past any cached lookup, and reads the config again |
| `R` | Dotfiles | Checks the dotfiles and reads the config again |
| `s`, `R` | Settings | Syncs, checks the repos and reads the config again |
| `Space` | Settings, on a section | Opens or closes the section |
| `e`, `Enter` | Settings, on an option | Changes the option |
| `e`, `x` | Settings, on a variable | Sets the variable's value on this host, removes the variable |
| `n` | Settings | Declares a variable |
| `e`, `R` | Settings, on a problem | Opens the problem's file in the editor, reads the config again |
| `Left`, `Right` | To do | Closes or opens a line that counts files; `Right` on any other line goes to the tab that lists its work |
| `o` | To do | Chooses whether dfutil opens on To do |

`Esc` clears the filter, then the marks, then quits. While a job runs, quitting takes a second `q` or `Esc`.
