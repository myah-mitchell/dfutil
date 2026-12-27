//! The home every picture is drawn from: a content repo, a host set up on
//! it with dfutil's own commands, its tools installed and dotfiles deployed,
//! and a few changes left waiting so the screens have something to show.
//!
//! Nothing here reaches the network. Each tool is a `script` kind whose
//! install writes a launcher, and its versions come from a release listing
//! placed in the cache, where an offline run reads them.

use crate::cli::{self, Captured, Cli};
use clap::Parser;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The home as the pictures show it. A demo home is made with a path of the
/// same length, so swapping one for the other moves nothing on screen.
pub(crate) const SHOWN_HOME: &str = "/home/demo";

/// The value of the demo's secret variable. No picture may show it.
pub(crate) const SECRET: &str = "demo-token-4f7a91c2";

const CONFIG: &str = r##"# Tools and dotfiles for every host.

[settings]
palette = "mocha"
presets = ["base"]
shells = ["zsh"]

[vars]
editor = "nvim"
git_name = { description = "Name for git commits" }
git_email = { description = "Email for git commits" }
api_token = { description = "Token for the work API", secret = true }

[packages.zsh]
description = "zsh startup files"

[packages.git]
description = "git config, with your name and email filled in"

[packages.starship]
description = "Prompt config, colored from the active palette"

[packages.nvim]
description = "Neovim config"
target = ".config/nvim"

[tools.ripgrep]
description = "Fast recursive grep"
category = "search"
kind = "script"
repo = "BurntSushi/ripgrep"
install = "sh scripts/install.sh rg"
version = "\"$DFUTIL_TOOL_DIR/rg\" --version"
bins = ["rg=rg"]

[tools.fd]
description = "Simple, fast find"
category = "search"
kind = "script"
repo = "sharkdp/fd"
install = "sh scripts/install.sh fd"
version = "\"$DFUTIL_TOOL_DIR/fd\" --version"
bins = ["fd=fd"]

[tools.bat]
description = "cat with syntax highlighting"
category = "files"
kind = "script"
repo = "sharkdp/bat"
install = "sh scripts/install.sh bat"
version = "\"$DFUTIL_TOOL_DIR/bat\" --version"
bins = ["bat=bat"]

[tools.starship]
description = "Shell prompt"
category = "shell"
kind = "script"
repo = "starship/starship"
install = "sh scripts/install.sh starship"
version = "\"$DFUTIL_TOOL_DIR/starship\" --version"
bins = ["starship=starship"]
packages = ["starship"]

[tools.zoxide]
description = "Smarter cd"
category = "shell"
kind = "script"
repo = "ajeetdsouza/zoxide"
install = "sh scripts/install.sh zoxide"
version = "\"$DFUTIL_TOOL_DIR/zoxide\" --version"
bins = ["zoxide=zoxide"]

[tools.neovim]
description = "Text editor"
category = "editor"
kind = "script"
repo = "neovim/neovim"
install = "sh scripts/install.sh nvim"
version = "\"$DFUTIL_TOOL_DIR/nvim\" --version"
bins = ["nvim=nvim"]
packages = ["nvim"]

[tools.delta]
description = "Syntax-highlighting pager for git"
category = "git"
kind = "script"
repo = "dandavison/delta"
install = "sh scripts/install.sh delta"
version = "\"$DFUTIL_TOOL_DIR/delta\" --version"
bins = ["delta=delta"]
requires = ["bat"]
packages = ["git"]

[tools.lazygit]
description = "Terminal UI for git"
category = "git"
kind = "script"
repo = "jesseduffield/lazygit"
install = "sh scripts/install.sh lazygit"
version = "\"$DFUTIL_TOOL_DIR/lazygit\" --version"
bins = ["lazygit=lazygit"]

[tools.jq]
description = "Command-line JSON processor"
category = "data"
kind = "script"
repo = "jqlang/jq"
install = "sh scripts/install.sh jq"
version = "\"$DFUTIL_TOOL_DIR/jq\" --version"
bins = ["jq=jq"]

[presets.base]
description = "Shell essentials for every host"
tools = ["ripgrep", "fd", "bat", "starship", "zoxide"]
packages = ["zsh"]

[presets.dev]
description = "Editor and git tools"
extends = ["base"]
tools = ["neovim", "delta"]

[presets.data]
description = "Tools for picking data apart"
tools = ["jq"]
"##;

/// Stands in for a download: writes a launcher for each name it is given,
/// which prints the version it was installed as.
const INSTALL_SCRIPT: &str = r#"#!/bin/sh
set -eu
mkdir -p "$DFUTIL_TOOL_DIR"
for name in "$@"; do
    printf '#!/bin/sh\necho "%s %s"\n' "$name" "$DFUTIL_VERSION" > "$DFUTIL_TOOL_DIR/$name"
    chmod +x "$DFUTIL_TOOL_DIR/$name"
done
"#;

const ZSHRC: &str = r#"# Startup file for interactive shells.
export EDITOR=nvim
export PATH="$HOME/.local/bin:$PATH"

HISTSIZE=50000
SAVEHIST=50000
setopt share_history hist_ignore_dups

source "$HOME/.config/zsh/aliases.zsh"
source "$HOME/.local/share/dfutil/init/init.zsh"
"#;

const ALIASES: &str = r#"alias ll='ls -lah'
alias g='git'
alias v='nvim'
alias cat='bat --paging=never'
"#;

const FUNCTIONS: &str = r#"# Makes a directory and changes into it.
mkcd() {
    mkdir -p "$1" && cd "$1"
}
"#;

const GITCONFIG: &str = r#"[user]
	name = {{ git_name }}
	email = {{ git_email }}
[core]
	editor = {{ editor }}
	pager = delta
[init]
	defaultBranch = main
[pull]
	rebase = true
"#;

/// The same template once the repo's owner has added to it, so a deploy
/// has something to render again.
const GITCONFIG_CHANGED: &str = r#"[user]
	name = {{ git_name }}
	email = {{ git_email }}
[core]
	editor = {{ editor }}
	pager = delta
[init]
	defaultBranch = main
[pull]
	rebase = true
[delta]
	navigate = true
	line-numbers = true
"#;

const STARSHIP: &str = r##"# Prompt for {{ palette_name }}.
add_newline = false
format = "$directory$git_branch$character"

[directory]
style = "bold {{ palette.accent }}"
truncation_length = 3

[git_branch]
style = "{{ palette.muted }}"

[character]
success_symbol = "[>](bold {{ palette.green }})"
error_symbol = "[>](bold {{ palette.red }})"
"##;

const NVIM_INIT: &str = r#"-- Entry point: options first, then keys.
require("options")

vim.g.mapleader = " "
vim.keymap.set("n", "<leader>w", "<cmd>write<cr>", { desc = "Save the file" })
vim.keymap.set("n", "<leader>q", "<cmd>quit<cr>", { desc = "Close the window" })
"#;

const NVIM_OPTIONS: &str = r#"local options = vim.opt

options.number = true
options.relativenumber = true
options.expandtab = true
options.shiftwidth = 4
options.termguicolors = true
"#;

const MOCHA: &str = r##"base = "#1e1e2e"
text = "#cdd6f4"
muted = "#a6adc8"
accent = "#cba6f7"
green = "#a6e3a1"
red = "#f38ba8"
"##;

const LATTE: &str = r##"base = "#eff1f5"
text = "#4c4f69"
muted = "#6c6f85"
accent = "#8839ef"
green = "#40a02b"
red = "#d20f39"
"##;

/// One release of a tool, as the release listing in the cache holds it.
struct Release {
    tag: &'static str,
    day: &'static str,
    notes: &'static str,
}

const fn release(tag: &'static str, day: &'static str) -> Release {
    Release {
        tag,
        day,
        notes: "",
    }
}

/// What each tool's repo has released when the host is set up, newest
/// first.
const RELEASES: &[(&str, &[Release])] = &[
    ("BurntSushi/ripgrep", &[release("14.1.1", "2026-03-14")]),
    ("sharkdp/fd", &[release("v10.2.0", "2026-02-20")]),
    ("sharkdp/bat", &[release("v0.25.0", "2026-01-08")]),
    ("starship/starship", &[release("v1.23.0", "2026-04-27")]),
    ("ajeetdsouza/zoxide", &[release("v0.9.8", "2026-05-27")]),
    ("neovim/neovim", &[release("v0.11.2", "2026-05-30")]),
    ("dandavison/delta", &[release("0.18.2", "2026-02-11")]),
    ("jesseduffield/lazygit", &[release("v0.52.0", "2026-06-02")]),
    ("jqlang/jq", &[release("jq-1.8.1", "2026-07-01")]),
];

/// What ripgrep's repo has released since, for an update to be waiting
/// with notes to read.
const RIPGREP_SINCE: &[Release] = &[
    Release {
        tag: "15.1.0",
        day: "2026-10-22",
        notes: "## Added\r\n\r\n- `--hyperlink-format` takes the name of a terminal as well as a pattern.\r\n- Searching a directory prints a hint when every file in it was ignored.\r\n\r\n## Fixed\r\n\r\n- A match on the last line of a file without a trailing newline is no longer cut short.",
    },
    Release {
        tag: "15.0.0",
        day: "2026-10-15",
        notes: "## Changed\r\n\r\n- Gitignore rules in a parent directory apply from the root of the search.\r\n\r\n## Performance\r\n\r\n- Counting lines is faster on aarch64.",
    },
    release("14.1.1", "2026-03-14"),
];

/// A demo home, ready for the pictures. It is removed when dropped.
pub(crate) struct Demo {
    home: tempfile::TempDir,
}

impl Demo {
    /// Builds a demo home in a new directory.
    pub(crate) fn build() -> Self {
        // Directly under /tmp with a five-character name: as long as
        // SHOWN_HOME, whatever $TMPDIR says.
        let home = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(5)
            .tempdir_in("/tmp")
            .expect("a demo home needs a writable /tmp");
        let demo = Self { home };
        assert_eq!(
            demo.home().as_os_str().len(),
            SHOWN_HOME.len(),
            "the demo home and the home shown must be the same length"
        );
        demo.write_repo();
        demo.git(&["init", "--quiet"]);
        demo.git(&["add", "."]);
        demo.git(&["commit", "--quiet", "-m", "Set up the dotfiles"]);
        // Somewhere to push to and pull from, so the repo has an upstream.
        let origin = demo.home().join(".local/share/origin/dotfiles.git");
        std::fs::create_dir_all(&origin).unwrap();
        let origin = origin.display().to_string();
        demo.git(&["init", "--quiet", "--bare", &origin]);
        demo.git(&["remote", "add", "origin", &origin]);
        demo.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
        for (repo, releases) in RELEASES {
            demo.write_releases(repo, releases);
        }
        demo.run(&["init", "--repo", "~/.dotfiles", "--preset", "dev"]);
        demo.run(&["var", "set", "git_name", "Demo User"]);
        demo.run(&["var", "set", "git_email", "demo@example.com"]);
        demo.run(&["var", "set", "api_token", SECRET]);
        demo.run(&["apply"]);
        demo.leave_changes_waiting();
        demo
    }

    pub(crate) fn home(&self) -> &Path {
        self.home.path()
    }

    /// Hands the directory over, for a fixture that keeps it.
    pub(crate) fn into_home(self) -> tempfile::TempDir {
        self.home
    }

    pub(crate) fn host_config(&self) -> PathBuf {
        self.home().join(".config/dfutil/host.toml")
    }

    fn repo(&self) -> PathBuf {
        self.home().join(".dotfiles")
    }

    /// Runs `dfutil` with `arguments` on this home, offline, and returns
    /// what it printed. Panics when the command fails.
    pub(crate) fn run(&self, arguments: &[&str]) -> Captured {
        let (code, printed) = self.try_run(arguments);
        match code {
            Ok(0) => printed,
            other => panic!(
                "dfutil {arguments:?}: {other:?}\n{}{}",
                printed.out, printed.err
            ),
        }
    }

    /// Runs `dfutil` with `arguments` on this home, offline, whatever
    /// comes of it.
    pub(crate) fn try_run(&self, arguments: &[&str]) -> (anyhow::Result<i32>, Captured) {
        let mut command = vec![
            "dfutil".to_string(),
            "--offline".to_string(),
            "--yes".to_string(),
            "--home".to_string(),
            self.home().display().to_string(),
            "--host-config".to_string(),
            self.host_config().display().to_string(),
        ];
        command.extend(arguments.iter().map(|argument| argument.to_string()));
        cli::run_captured(Cli::parse_from(command))
    }

    /// Runs git in the content repo, apart from the config of whoever runs
    /// the tests and with a fixed author and date, so the commit is the
    /// same commit every time.
    fn git(&self, arguments: &[&str]) {
        let mut command = Command::new("git");
        crate::gitops::apart_from_the_developer(&mut command);
        let output = command
            .arg("-C")
            .arg(self.repo())
            .args(["-c", "init.defaultBranch=main"])
            .args(arguments)
            .env("GIT_AUTHOR_NAME", "Demo User")
            .env("GIT_AUTHOR_EMAIL", "demo@example.com")
            .env("GIT_AUTHOR_DATE", "2026-11-02T09:00:00Z")
            .env("GIT_COMMITTER_NAME", "Demo User")
            .env("GIT_COMMITTER_EMAIL", "demo@example.com")
            .env("GIT_COMMITTER_DATE", "2026-11-02T09:00:00Z")
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Writes `text` to `relative` in the content repo.
    pub(crate) fn write(&self, relative: &str, text: &str) {
        let path = self.repo().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn write_repo(&self) {
        for (relative, text) in [
            ("dfutil.toml", CONFIG),
            ("scripts/install.sh", INSTALL_SCRIPT),
            ("zsh/.zshrc", ZSHRC),
            ("zsh/.config/zsh/aliases.zsh", ALIASES),
            ("git/.gitconfig.tmpl", GITCONFIG),
            ("starship/.config/starship.toml.tmpl", STARSHIP),
            ("nvim/init.lua", NVIM_INIT),
            ("nvim/lua/options.lua", NVIM_OPTIONS),
            ("palettes/mocha.toml", MOCHA),
            ("palettes/latte.toml", LATTE),
        ] {
            self.write(relative, text);
        }
    }

    /// Puts the release listing of `repo` in the cache, in the form GitHub
    /// answers with.
    fn write_releases(&self, repo: &str, releases: &[Release]) {
        let listing: Vec<_> = releases
            .iter()
            .map(|release| {
                serde_json::json!({
                    "tag_name": release.tag,
                    "prerelease": false,
                    "draft": false,
                    "published_at": format!("{}T12:00:00Z", release.day),
                    "body": release.notes,
                    "assets": [],
                })
            })
            .collect();
        let path = self
            .home()
            .join(".cache/dfutil/github")
            .join(format!("{}.json", repo.replace('/', "__")));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_string(&listing).unwrap()).unwrap();
    }

    /// Puts two mistakes in the repo's config: a key dfutil doesn't know,
    /// which it notes, and a preset naming a tool that isn't defined,
    /// which stops anything being applied.
    pub(crate) fn break_config(&self) {
        let broken = CONFIG
            .replace("palette = \"mocha\"", "pallete = \"mocha\"")
            .replace(
                r#"tools = ["neovim", "delta"]"#,
                r#"tools = ["neovim", "delta", "lazygitt"]"#,
            );
        assert_ne!(broken, CONFIG);
        self.write("dfutil.toml", &broken);
    }

    /// Leaves one of each kind of change for the screens to show: a tool
    /// with an update, a tool to install, a file to link, a template to
    /// render again, and a deployed file edited in place.
    fn leave_changes_waiting(&self) {
        self.write_releases("BurntSushi/ripgrep", RIPGREP_SINCE);
        self.write(
            "dfutil.toml",
            &CONFIG.replace(
                r#"tools = ["neovim", "delta"]"#,
                r#"tools = ["neovim", "delta", "lazygit"]"#,
            ),
        );
        self.write("zsh/.config/zsh/functions.zsh", FUNCTIONS);
        self.write("git/.gitconfig.tmpl", GITCONFIG_CHANGED);
        let rendered = self.home().join(".config/starship.toml");
        let text = std::fs::read_to_string(&rendered).unwrap();
        std::fs::write(
            &rendered,
            text.replace("truncation_length = 3", "truncation_length = 5"),
        )
        .unwrap();
    }
}
