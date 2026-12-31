//! Configuration files: the content repo's `dfutil.toml`, palettes, and the
//! machine-local `host.toml`, plus loading them into one validated
//! [`Workspace`].

use crate::paths::{Paths, Scope};
use crate::platform::{Platform, When};
use crate::version::Pin;
use crate::version::Version;
use anyhow::{Context, Result, anyhow, bail};
use serde::de::{DeserializeOwned, Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// File name of the content repo config.
pub const REPO_CONFIG_FILE: &str = "dfutil.toml";

/// The key, in `host.toml` and every `dfutil.toml`, that names the dfutil
/// that last wrote the file.
pub const VERSION_KEY: &str = "dfutil_version";

/// The version of the running dfutil.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The tool definition that installs dfutil itself. It stays installable
/// while a config file is from a newer dfutil, since updating is the fix.
pub const SELF_TOOL: &str = env!("CARGO_PKG_NAME");

/// The version a `dfutil_version` names. The whole text has to be one, in
/// the form dfutil writes: numbers joined by dots, then at most a `-` or
/// `+` part. A version picked out of other text, or out of a date, would be
/// a guess, and one guessed too high would stop every apply.
pub fn written_by(text: &str) -> Option<Version> {
    let number = text.strip_prefix(['v', 'V']).unwrap_or(text);
    let (numbers, rest) = match number.find(['-', '+']) {
        Some(at) => number.split_at(at),
        None => (number, ""),
    };
    let parts: Vec<&str> = numbers.split('.').collect();
    let dotted = parts.len() > 1
        && parts.iter().all(|part| {
            !part.is_empty() && part.chars().all(|character| character.is_ascii_digit())
        });
    let plain = rest.len() != 1
        && rest
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ".-+".contains(character));
    (dotted && plain).then(|| Version::parse(number)).flatten()
}

/// The `dfutil_version` of a config file that is valid TOML, whether or not
/// the rest of it loads.
fn stamp_in(text: &str) -> Option<String> {
    let table: toml::Table = text.parse().ok()?;
    Some(table.get(VERSION_KEY)?.as_str()?.to_string())
}

/// Reads a config file. Returns its contents and the dotted path of every
/// key in it that dfutil doesn't know.
fn read<T: DeserializeOwned>(path: &Path) -> Result<(T, Vec<String>)> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse(path, &text)
}

fn parse<T: DeserializeOwned>(path: &Path, text: &str) -> Result<(T, Vec<String>)> {
    let mut unknown = Vec::new();
    let value = toml::Deserializer::parse(text)
        .and_then(|deserializer| {
            serde_ignored::deserialize(deserializer, |key| unknown.push(key.to_string()))
        })
        .map_err(|error| parse_error(path, text, error.message(), error.span()))?;
    Ok((value, unknown))
}

/// A parse error as the file, the line, the column, and what is wrong. The
/// line itself is left out, and so is the value it holds: either may be a
/// secret.
pub fn parse_error(
    path: &Path,
    text: &str,
    message: &str,
    span: Option<std::ops::Range<usize>>,
) -> anyhow::Error {
    let place = span
        .and_then(|span| text.get(..span.start))
        .map(|before| {
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
            format!("line {line}, column {column}: ")
        })
        .unwrap_or_default();
    let message = message.lines().collect::<Vec<_>>().join(", ");
    anyhow!("{}: {place}{}", path.display(), without_value(&message))
}

/// A message about a value of the wrong kind, with the value taken out:
/// "invalid type: string \"x\", expected a map" names what was expected and
/// not what was found.
fn without_value(message: &str) -> String {
    const QUOTING: [&str; 3] = ["invalid type", "invalid value", "unknown variant"];
    let quoting = QUOTING.iter().find(|kind| message.starts_with(**kind));
    match (quoting, message.rfind(", expected ")) {
        (Some(kind), Some(expected)) => format!("{kind}{}", &message[expected..]),
        _ => message.to_string(),
    }
}

/// Whether tools with a crate are built from source or downloaded prebuilt.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BuildMode {
    #[default]
    Prebuilt,
    Source,
}

/// The tab the terminal UI opens on.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StartTab {
    /// The tree of tools, the default.
    #[default]
    Tools,
    /// The list of what is waiting to be applied.
    Todo,
    Presets,
    Dotfiles,
    Settings,
}

/// How the terminal UI's Tools tab groups its tools when it opens.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ToolsGroup {
    /// By what each tool needs, the default.
    #[default]
    Status,
    Preset,
    Category,
    /// One list by name, with no groups.
    Name,
}

/// Where a tool with a `repo` finds its versions.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VersionSource {
    /// GitHub Releases, the default.
    #[default]
    Releases,
    /// Git tags, for repos that tag versions without publishing releases.
    /// Only script tools can use them, since a tag carries no assets.
    Tags,
}

impl VersionSource {
    fn is_releases(&self) -> bool {
        *self == VersionSource::Releases
    }
}

/// How a tool is installed.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    /// A GitHub release asset (archive, single binary, or file such as a `.wasm`).
    Github,
    /// Built with `cargo install`.
    Cargo,
    /// A global npm package.
    Npm,
    /// A Python tool installed with `uv tool install`.
    Uv,
    /// Arbitrary install and version commands.
    Script,
}

/// How `dfutil sync` integrates upstream commits.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PullMode {
    /// Rebase local commits on top of upstream.
    #[default]
    Rebase,
    /// Only fast-forward; fail when local commits diverge.
    FfOnly,
}

/// The `[settings]` table of `dfutil.toml`: defaults a host can override.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Settings {
    /// Default palette name (a file in `palettes/`).
    pub palette: Option<String>,
    /// Default Nerd Font (a name from [`crate::fonts`]).
    pub font: Option<String>,
    pub scope: Option<Scope>,
    pub build: Option<BuildMode>,
    /// Presets `dfutil init` selects when none are given.
    #[serde(default)]
    pub presets: Vec<String>,
    /// Shells to generate init scripts for (`zsh`, `bash`, `nushell`).
    #[serde(default)]
    pub shells: Vec<String>,
    #[serde(default)]
    pub pull: PullMode,
    /// How long cached release listings stay fresh, in seconds.
    pub cache_ttl: Option<u64>,
    /// Tools every source build needs, such as a Rust toolchain. They're
    /// selected, and installed before the builds, only when a selected tool
    /// builds from source.
    #[serde(default)]
    pub build_requires: Vec<String>,
}

/// A template variable as written in `[vars]`: either a plain default value
/// or a table with more detail.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(untagged)]
pub enum VarDef {
    Value(String),
    Detailed(VarDetail),
}

/// Read by hand instead of as an untagged enum: that would buffer the table,
/// and the keys in it that dfutil doesn't know would go unreported.
impl<'de> Deserialize<'de> for VarDef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Either;
        impl<'de> Visitor<'de> for Either {
            type Value = VarDef;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string or a table")
            }

            fn visit_str<E>(self, value: &str) -> Result<VarDef, E> {
                Ok(VarDef::Value(value.to_string()))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<VarDef, A::Error> {
                let table = serde::de::value::MapAccessDeserializer::new(map);
                let mut unknown = false;
                let mut detail: VarDetail = serde_ignored::deserialize(table, |_| unknown = true)?;
                // A key dfutil can't read may be a misspelled `secret`, so
                // the value is kept hidden until the key is fixed.
                detail.secret |= unknown;
                Ok(VarDef::Detailed(detail))
            }
        }
        deserializer.deserialize_any(Either)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct VarDetail {
    /// Default value; a host must supply one when this is absent.
    pub value: Option<String>,
    /// Shown by `dfutil init` when asking for a value.
    pub description: Option<String>,
    /// Secret values are never printed and are blocked from commits by the
    /// pre-commit hook.
    #[serde(default)]
    pub secret: bool,
}

impl VarDef {
    pub fn default_value(&self) -> Option<&str> {
        match self {
            VarDef::Value(value) => Some(value),
            VarDef::Detailed(detail) => detail.value.as_deref(),
        }
    }

    pub fn is_secret(&self) -> bool {
        matches!(self, VarDef::Detailed(detail) if detail.secret)
    }

    pub fn description(&self) -> Option<&str> {
        match self {
            VarDef::Value(_) => None,
            VarDef::Detailed(detail) => detail.description.as_deref(),
        }
    }
}

/// A secondary content repo layered over the main one.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct SourceDef {
    /// Clone URL. Private repos use the user's own git credentials (SSH agent
    /// or credential helper).
    pub url: String,
    pub branch: Option<String>,
    /// Local checkout to use instead of `~/.local/share/dfutil/sources/<name>`.
    pub path: Option<String>,
}

/// A dotfiles package: a directory in a source repo mirrored into `$HOME`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PackageDef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Directory under `$HOME` the package's files deploy into, such as
    /// `.claude`. Without one, the package mirrors `$HOME` itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "When::is_empty")]
    pub when: When,
}

/// One installable tool.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct ToolDef {
    /// Defaults to `github` when `repo` is set, otherwise must be given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Free-form group name the terminal UI can sort tools by (`search`, `git`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// GitHub `owner/name`, for release downloads and version lookups.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Version pin; see [`Pin`]. Empty means the newest stable release.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// Where versions of `repo` come from: `releases` or `tags`.
    #[serde(default, skip_serializing_if = "VersionSource::is_releases")]
    pub versions: VersionSource,
    /// crates.io crate name, enabling source builds.
    #[serde(rename = "crate", skip_serializing_if = "Option::is_none")]
    pub crate_name: Option<String>,
    /// npm or PyPI package name (defaults to the tool name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Release asset glob per platform key (`linux-x86_64`, `linux`, `any`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
    /// Binaries to link into the bin directory: `name`, or `name=path/in/archive`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<String>,
    /// Other files to link, as prefix-relative destination = path in the archive.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, String>,
    /// Set only on the built-in font tool: how the font files to keep start.
    /// The install directory is linked as the font directory.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub font_files: Option<String>,
    /// Shell init generators: shell name = command whose stdout is the script.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub init: BTreeMap<String, String>,
    /// Script kind: install command (run with `sh -c`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    /// Script kind: command printing the installed version.
    #[serde(rename = "version", skip_serializing_if = "Option::is_none")]
    pub version_command: Option<String>,
    /// Script kind: command removing the tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninstall: Option<String>,
    /// Command run after a successful install of any kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_install: Option<String>,
    /// Command run at the end of every apply and update while the tool is
    /// selected and installed, whether or not anything changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_apply: Option<String>,
    /// Other tools this one needs installed first (an npm package needs `node`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Tools this one stands in for: they aren't installed on a host that
    /// selects this one, and it meets any `requires` that names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
    /// Dotfile packages deployed along with this tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    #[serde(default, skip_serializing_if = "When::is_empty")]
    pub when: When,
}

impl ToolDef {
    pub fn kind(&self) -> Option<ToolKind> {
        self.kind
            .or_else(|| self.repo.as_ref().map(|_| ToolKind::Github))
            .or_else(|| self.crate_name.as_ref().map(|_| ToolKind::Cargo))
    }

    pub fn pin(&self) -> Result<Pin> {
        Pin::parse(self.pin.as_deref().unwrap_or(""))
    }

    /// The asset glob for this platform, trying the most specific key first.
    pub fn asset_for(&self, platform: &Platform) -> Option<&str> {
        platform
            .asset_keys()
            .iter()
            .find_map(|key| self.assets.get(key))
            .map(String::as_str)
    }

    /// A short hash of the recipe, so a change to how a tool is installed
    /// triggers a reinstall even when the version didn't change.
    pub fn fingerprint(&self) -> String {
        // The description, category, pin, packages, replaces, and post_apply
        // don't change how a version is installed; a pin change is caught by
        // comparing resolved versions instead.
        let recipe = ToolDef {
            description: None,
            category: None,
            pin: None,
            post_apply: None,
            packages: Vec::new(),
            replaces: Vec::new(),
            ..self.clone()
        };
        let serialized = serde_json::to_vec(&recipe).unwrap_or_default();
        crate::util::sha256_hex(&serialized)[..16].to_string()
    }

    /// Parsed `bins` entries as (link name, optional path inside the install).
    pub fn bin_specs(&self, tool_name: &str) -> Vec<(String, Option<String>)> {
        if self.bins.is_empty() {
            return vec![(tool_name.to_string(), None)];
        }
        self.bins
            .iter()
            .map(|entry| match entry.split_once('=') {
                Some((name, path)) => (name.trim().to_string(), Some(path.trim().to_string())),
                None => (entry.trim().to_string(), None),
            })
            .collect()
    }
}

/// A named group of tools and packages.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PresetDef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Other presets included in this one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Extra shells to generate init scripts for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shells: Vec<String>,
    /// Build mode this preset asks for (a `cargo` preset sets `source`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildMode>,
}

/// Contents of a `dfutil.toml`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RepoConfig {
    /// The dfutil that last wrote this file. An older dfutil reads the file
    /// but applies nothing from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dfutil_version: Option<String>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub vars: BTreeMap<String, VarDef>,
    #[serde(default)]
    pub sources: BTreeMap<String, SourceDef>,
    #[serde(default)]
    pub packages: BTreeMap<String, PackageDef>,
    #[serde(default)]
    pub tools: BTreeMap<String, ToolDef>,
    #[serde(default)]
    pub presets: BTreeMap<String, PresetDef>,
}

impl RepoConfig {
    pub fn load(path: &Path) -> Result<Self> {
        read(path).map(|(config, _)| config)
    }
}

/// Contents of the machine-local `host.toml`: this host's choices.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HostConfig {
    /// The dfutil that last wrote this file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dfutil_version: Option<String>,
    /// Path to the main content repo checkout.
    pub repo: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<String>,
    /// Tools added on top of the presets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Tools removed from what the presets select.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_packages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// The tab the terminal UI opens on; Tools when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_tab: Option<StartTab>,
    /// How the terminal UI's Tools tab is grouped when it opens; by status
    /// when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_group: Option<ToolsGroup>,
    /// How many older versions of each tool stay installed for
    /// `dfutil rollback`; one when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_versions: Option<u32>,
    /// Values for template variables, overriding repo defaults.
    #[serde(
        default,
        deserialize_with = "string_values",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub vars: BTreeMap<String, String>,
    /// Extra secondary sources for this host only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, SourceDef>,
}

/// Reads `[vars]` of `host.toml`. A value that isn't a string is named by its
/// key alone, since it may be a secret.
fn string_values<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    BTreeMap::<String, toml::Value>::deserialize(deserializer)?
        .into_iter()
        .map(|(name, value)| match value {
            toml::Value::String(text) => Ok((name, text)),
            _ => Err(D::Error::custom(format!(
                "vars.{name}: the value must be a string"
            ))),
        })
        .collect()
}

impl HostConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let text = Self::text(path)?;
        parse(path, &text).map(|(host, _)| host)
    }

    fn text(path: &Path) -> Result<String> {
        std::fs::read_to_string(path).with_context(|| {
            format!(
                "reading {} (run `dfutil init` first on a new host)",
                path.display()
            )
        })
    }

    pub fn repo_path(&self, home: &Path) -> PathBuf {
        crate::util::home_path(&self.repo, home)
    }
}

/// A palette file: flat or nested string values, exposed to templates as
/// `palette.<dotted.key>`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Palette {
    pub name: String,
    pub values: BTreeMap<String, String>,
}

impl Palette {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let table: toml::Table = toml::from_str(&text)
            .map_err(|error| parse_error(path, &text, error.message(), error.span()))?;
        let mut values = BTreeMap::new();
        flatten("", &toml::Value::Table(table), &mut values)
            .with_context(|| format!("in {}", path.display()))?;
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        Ok(Self { name, values })
    }
}

fn flatten(prefix: &str, value: &toml::Value, out: &mut BTreeMap<String, String>) -> Result<()> {
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table {
                let joined = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&joined, child, out)?;
            }
        }
        toml::Value::String(text) => {
            out.insert(prefix.to_string(), text.clone());
        }
        toml::Value::Integer(number) => {
            out.insert(prefix.to_string(), number.to_string());
        }
        toml::Value::Float(number) => {
            out.insert(prefix.to_string(), number.to_string());
        }
        toml::Value::Boolean(flag) => {
            out.insert(prefix.to_string(), flag.to_string());
        }
        _ => bail!("palette key `{prefix}` must be a string, number, or boolean"),
    }
    Ok(())
}

/// One content repo on disk: the main repo or a secondary source.
#[derive(Clone, Debug, Serialize)]
pub struct SourceRoot {
    /// `main` for the main repo, otherwise the source's name.
    pub name: String,
    pub path: PathBuf,
    /// The source definition (absent for the main repo).
    pub def: Option<SourceDef>,
    /// False when a secondary source hasn't been cloned yet.
    pub present: bool,
}

/// What a [`Problem`] stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProblemKind {
    /// The config is wrong: a file that doesn't parse, a wrong value, a name
    /// that leads nowhere. Nothing from the repo configs is used.
    Bad,
    /// A file is from a newer dfutil. Everything is read, and nothing is
    /// applied except dfutil's own update.
    Newer,
}

/// Why this host's config can't be applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub kind: ProblemKind,
    /// The file to fix.
    pub file: PathBuf,
    /// What is wrong, naming the file.
    pub message: String,
}

/// Everything loaded and merged for one host: paths, platform, the merged
/// repo config, the host config, and palettes.
#[derive(Clone, Debug)]
pub struct Workspace {
    pub paths: Paths,
    pub platform: Platform,
    pub host_path: PathBuf,
    pub host: HostConfig,
    /// Main repo config with secondary sources layered on top.
    pub config: RepoConfig,
    /// Main repo first, then secondary sources in name order.
    pub roots: Vec<SourceRoot>,
    pub palettes: BTreeMap<String, Palette>,
    /// Which file defined each tool, for error messages and edits.
    pub tool_origins: BTreeMap<String, PathBuf>,
    /// Which file defined each preset.
    pub preset_origins: BTreeMap<String, PathBuf>,
    /// Things worth a look that stop nothing (an uncloned source, an overlay
    /// replacing a definition, a key dfutil doesn't know).
    pub notes: Vec<String>,
    /// What stops this config from being applied. While one is
    /// [`ProblemKind::Bad`], `config` holds only its `settings` and
    /// `palettes` is empty.
    pub problems: Vec<Problem>,
    /// What a file that didn't load holds that couldn't be read key by key
    /// either. dfutil's own update goes by those keys, so it isn't tried
    /// while there is one.
    pub gaps: Vec<String>,
}

/// What loading gathers besides the config itself.
#[derive(Default)]
struct Findings {
    notes: Vec<String>,
    problems: Vec<Problem>,
    /// Set when the main repo config can't say how its repo is pulled.
    pull_unknown: bool,
    /// See [`Workspace::gaps`].
    gaps: Vec<String>,
}

impl Findings {
    fn bad(&mut self, file: &Path, message: impl std::fmt::Display) {
        self.problems.push(Problem {
            kind: ProblemKind::Bad,
            file: file.to_path_buf(),
            message: message.to_string(),
        });
    }

    /// Notes the keys of `file` that dfutil doesn't know, and checks the
    /// version the file was written by against this one.
    fn file(&mut self, file: &Path, unknown: Vec<String>, stamp: Option<&str>) {
        for key in unknown {
            // A variable's unknown key leaves the variable secret.
            let in_variable = key
                .strip_prefix("vars.")
                .is_some_and(|rest| rest.contains('.'));
            self.notes.push(format!(
                "{}: {key}: not a key this dfutil knows, so it's ignored{}",
                file.display(),
                if in_variable {
                    ", and the variable is kept secret until the key is fixed"
                } else {
                    ""
                }
            ));
        }
        let Some(stamp) = stamp else {
            return;
        };
        if written_by(stamp).is_none() {
            self.bad(
                file,
                format!(
                    "{}: {VERSION_KEY}: `{stamp}` isn't a version",
                    file.display()
                ),
            );
        }
        self.newer(file, stamp);
    }

    /// Records that `file` was written by a newer dfutil, when `stamp` says
    /// so.
    fn newer(&mut self, file: &Path, stamp: &str) {
        if written_by(stamp) <= written_by(VERSION) {
            return;
        }
        self.problems.push(Problem {
            kind: ProblemKind::Newer,
            file: file.to_path_buf(),
            message: format!(
                "{}: written by dfutil {stamp}, and this is dfutil {VERSION}; update dfutil to apply changes",
                file.display()
            ),
        });
    }

    /// Records a config file that didn't load, given its text when that
    /// could be read. One a newer dfutil wrote says so first, when that much
    /// of it can be read: what this dfutil can't read in it is then likely
    /// something newer, not a mistake.
    fn unread(&mut self, file: &Path, text: Option<&str>, error: impl std::fmt::Display) {
        if let Some(stamp) = text.and_then(stamp_in) {
            self.newer(file, &stamp);
        }
        self.bad(file, error);
    }
}

/// A config file that didn't load, read key by key: the mistake is often
/// somewhere else in the file, and the repos can still be listed and pulled
/// by what the rest of it says.
struct Salvage<'a> {
    file: &'a Path,
    table: toml::Table,
    gaps: &'a mut Vec<String>,
}

impl<'a> Salvage<'a> {
    /// `text` is `None` for a file that couldn't be read at all.
    fn of(file: &'a Path, text: Option<&str>, gaps: &'a mut Vec<String>) -> Self {
        let table = text.and_then(|text| text.parse::<toml::Table>().ok());
        match (text, &table) {
            (None, _) => gaps.push(format!("{}: can't be read", file.display())),
            (Some(_), None) => gaps.push(format!("{}: isn't valid TOML", file.display())),
            (Some(_), Some(_)) => {}
        }
        Self {
            file,
            table: table.unwrap_or_default(),
            gaps,
        }
    }

    /// The value of `key`, or `None` when the file has none. One that is
    /// there and can't be read is a gap, and counts as absent.
    fn key<T: serde::de::DeserializeOwned>(&mut self, key: &str) -> Option<T> {
        let read = self.table.get(key)?.clone().try_into().ok();
        if read.is_none() {
            let file = self.file.display();
            self.gaps.push(format!("{file}: {key}: can't be read"));
        }
        read
    }
}

impl Workspace {
    /// Loads the host config at `host_path` and everything it points at.
    /// `home` and `scope` default to the environment and the host's choice.
    ///
    /// Only a `host.toml` that can't be read fails. Anything else wrong is
    /// recorded in [`Workspace::problems`], so the caller can show it and
    /// refuse to apply.
    pub fn load(host_path: &Path, home_override: Option<&Path>) -> Result<Self> {
        let text = HostConfig::text(host_path)?;
        let mut findings = Findings::default();
        let host = match parse::<HostConfig>(host_path, &text) {
            Ok((host, unknown)) => {
                findings.file(host_path, unknown, host.dfutil_version.as_deref());
                // With no repo there is no config, and an empty one would
                // look like a host that selects nothing.
                if host.repo.trim().is_empty() {
                    findings.bad(
                        host_path,
                        format!("{}: repo: names no dotfiles repo", host_path.display()),
                    );
                }
                host
            }
            Err(error) => {
                findings.unread(host_path, Some(&text), error);
                let mut salvage = Salvage::of(host_path, Some(&text), &mut findings.gaps);
                HostConfig {
                    repo: salvage.key("repo").unwrap_or_default(),
                    exclude_tools: salvage.key("exclude_tools").unwrap_or_default(),
                    scope: salvage.key("scope"),
                    keep_versions: salvage.key("keep_versions"),
                    sources: salvage.key("sources").unwrap_or_default(),
                    ..HostConfig::default()
                }
            }
        };
        let probe = match home_override {
            Some(home) => Paths::for_home(home, Scope::User),
            None => Paths::from_env(Scope::User),
        };
        let main_file = host.repo_path(&probe.home).join(REPO_CONFIG_FILE);
        // With no repo to name, the problem with host.toml is the only one.
        let main_config = if host.repo.is_empty() {
            RepoConfig::default()
        } else {
            match read::<RepoConfig>(&main_file) {
                Ok((config, unknown)) => {
                    findings.file(&main_file, unknown, config.dfutil_version.as_deref());
                    config
                }
                Err(error) => {
                    let text = std::fs::read_to_string(&main_file).ok();
                    findings.unread(&main_file, text.as_deref(), format!("{error:#}"));
                    // Its options and its sources are still read when they
                    // alone are right.
                    let known = findings.gaps.len();
                    let mut salvage = Salvage::of(&main_file, text.as_deref(), &mut findings.gaps);
                    let settings = salvage.key("settings");
                    let pull_unknown = salvage.gaps.len() > known;
                    let sources = salvage.key("sources");
                    findings.pull_unknown = pull_unknown;
                    RepoConfig {
                        settings: settings.unwrap_or_default(),
                        sources: sources.unwrap_or_default(),
                        ..RepoConfig::default()
                    }
                }
            }
        };
        let scope = host
            .scope
            .or(main_config.settings.scope)
            .unwrap_or_default();
        let paths = match home_override {
            Some(home) => Paths::for_home(home, scope),
            None => Paths::from_env(scope),
        };
        Ok(Self::assemble(
            paths,
            Platform::detect(),
            host_path.to_path_buf(),
            host,
            main_config,
            findings,
        ))
    }

    /// Builds a workspace from already-parsed parts. Separate from [`load`]
    /// so tests can supply a platform.
    fn assemble(
        paths: Paths,
        platform: Platform,
        host_path: PathBuf,
        host: HostConfig,
        main_config: RepoConfig,
        mut findings: Findings,
    ) -> Self {
        // A host.toml that doesn't say where the repo is gets a place under
        // the file itself, where nothing can exist or be created.
        let main_known = !host.repo.is_empty();
        let main_path = if main_known {
            host.repo_path(&paths.home)
        } else {
            host_path.join("repo")
        };
        let main_file = main_path.join(REPO_CONFIG_FILE);
        let mut notes = std::mem::take(&mut findings.notes);
        let mut tool_origins = BTreeMap::new();
        let mut preset_origins = BTreeMap::new();
        for name in main_config.tools.keys() {
            tool_origins.insert(name.clone(), main_file.clone());
        }
        for name in main_config.presets.keys() {
            preset_origins.insert(name.clone(), main_file.clone());
        }

        let mut roots = vec![SourceRoot {
            name: "main".into(),
            path: main_path.clone(),
            def: None,
            present: main_known,
        }];
        let mut source_defs = main_config.sources.clone();
        source_defs.extend(host.sources.clone());
        for (name, def) in &source_defs {
            let defined_in = if host.sources.contains_key(name) {
                &host_path
            } else {
                &main_file
            };
            if name == "main" {
                findings.bad(
                    defined_in,
                    format!(
                        "{}: sources.main: `main` is reserved for the main repo",
                        defined_in.display()
                    ),
                );
                continue;
            }
            if !is_valid_name(name) {
                findings.bad(
                    defined_in,
                    format!(
                        "{}: sources.{name}: source names use letters, digits, `.`, `_`, and `-`, and don't start with `.`",
                        defined_in.display()
                    ),
                );
                continue;
            }
            let path = match &def.path {
                Some(path) => crate::util::home_path(path, &paths.home),
                None => paths.sources_dir.join(name),
            };
            let present = path.join(".git").exists() || path.join(REPO_CONFIG_FILE).exists();
            if !present {
                notes.push(format!(
                    "source `{name}` isn't cloned at {} yet; run `dfutil sync` to fetch it",
                    path.display()
                ));
            }
            roots.push(SourceRoot {
                name: name.clone(),
                path,
                def: Some(def.clone()),
                present,
            });
        }

        let mut config = main_config;
        for root in roots.iter().skip(1).filter(|root| root.present) {
            let file = root.path.join(REPO_CONFIG_FILE);
            if !file.exists() {
                continue;
            }
            let overlay = match read::<RepoConfig>(&file) {
                Ok((overlay, unknown)) => {
                    findings.file(&file, unknown, overlay.dfutil_version.as_deref());
                    overlay
                }
                Err(error) => {
                    let text = std::fs::read_to_string(&file).ok();
                    findings.unread(&file, text.as_deref(), format!("{error:#}"));
                    continue;
                }
            };
            merge_overlay(
                &mut config,
                overlay,
                &file,
                &root.name,
                &mut tool_origins,
                &mut preset_origins,
                &mut notes,
            );
        }

        let mut palettes = BTreeMap::new();
        for root in roots.iter().filter(|root| root.present) {
            let directory = root.path.join("palettes");
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "toml")
                })
                .collect();
            files.sort();
            for file in files {
                match Palette::load(&file) {
                    Ok(palette) => {
                        palettes.insert(palette.name.clone(), palette);
                    }
                    Err(error) => findings.bad(&file, format!("{error:#}")),
                }
            }
        }

        let font = host.font.as_deref().or(config.settings.font.as_deref());
        if let Some(font) = font.and_then(crate::fonts::find) {
            match tool_origins.get(crate::fonts::TOOL) {
                Some(origin) => findings.bad(
                    origin,
                    format!(
                        "{}: tools.{}: this name is built in when `font` is set; rename the tool",
                        origin.display(),
                        crate::fonts::TOOL
                    ),
                ),
                None => {
                    config.tools.insert(crate::fonts::TOOL.into(), font.tool());
                }
            }
        }

        let mut workspace = Self {
            paths,
            platform,
            host_path,
            host,
            config,
            roots,
            palettes,
            tool_origins,
            preset_origins,
            notes,
            problems: Vec::new(),
            gaps: std::mem::take(&mut findings.gaps),
        };
        // The checks below read a config that loaded whole; one that didn't
        // would only add problems that aren't there.
        if findings
            .problems
            .iter()
            .all(|problem| problem.kind != ProblemKind::Bad)
        {
            for message in workspace.validate() {
                let file = workspace.file_named_by(&message);
                findings.bad(&file, message);
            }
        }
        workspace.problems = findings.problems;
        if workspace.is_bad() {
            // The options of the files that loaded stay: they say how the
            // repos are pulled, and the Settings tab shows and changes them.
            let mut settings = std::mem::take(&mut workspace.config.settings);
            // A main repo config that can't be read can't say how its repo
            // is pulled, so the pull is the kind that rewrites no commit.
            if findings.pull_unknown {
                settings.pull = PullMode::FfOnly;
            }
            workspace.config = RepoConfig {
                settings,
                ..RepoConfig::default()
            };
            workspace.palettes.clear();
            workspace.tool_origins.clear();
            workspace.preset_origins.clear();
        } else {
            for name in workspace.host.vars.keys() {
                if !workspace.config.vars.contains_key(name) {
                    workspace.notes.push(format!(
                        "{}: vars.{name}: no dfutil.toml declares this variable, so its value isn't used",
                        workspace.host_path.display()
                    ));
                }
            }
        }
        workspace
    }

    /// True while the config is wrong. Only the options of the repo configs
    /// that loaded are kept then.
    pub fn is_bad(&self) -> bool {
        self.problems
            .iter()
            .any(|problem| problem.kind == ProblemKind::Bad)
    }

    /// Fails with the first problem unless the config can be applied.
    pub fn checked(&self) -> Result<()> {
        let Some(first) = self.problems.first() else {
            return Ok(());
        };
        let more = match self.problems.len() - 1 {
            0 => String::new(),
            1 => " (and 1 more problem)".to_string(),
            count => format!(" (and {count} more problems)"),
        };
        bail!(
            "nothing is applied until this is fixed: {}{more}",
            first.message
        )
    }

    /// Fails with the first thing wrong with the config, for an edit that
    /// has to be checked against the rest of it. A file from a newer dfutil
    /// stops no edit.
    pub fn checked_for_edit(&self) -> Result<()> {
        match self
            .problems
            .iter()
            .find(|problem| problem.kind == ProblemKind::Bad)
        {
            Some(problem) => bail!("the config doesn't load: {}", problem.message),
            None => Ok(()),
        }
    }

    /// This workspace holding dfutil's own tool definition and nothing else
    /// of the config, for the one update a config that doesn't load still
    /// gets: a newer dfutil may read what this one can't. The definition is
    /// read on its own from the config files, the last repo that has one
    /// winning as it does in a config that loads, and it passes the checks
    /// every tool definition passes, apart from the ones that need the rest
    /// of the config: the tools it requires or replaces and the packages it
    /// names.
    ///
    /// Fails unless it is certain which definition that is and where it
    /// installs: with a [gap](Workspace::gaps), with a source that isn't
    /// cloned or a repo config that can't be read as TOML (either may hold
    /// the definition that wins), and on a host that leaves dfutil out.
    pub fn for_own_update(&self) -> Result<Workspace> {
        if let Some(gap) = self.gaps.first() {
            bail!("{gap}");
        }
        if self.host.exclude_tools.iter().any(|name| name == SELF_TOOL) {
            bail!(
                "{}: exclude_tools: leaves {SELF_TOOL} out on this host",
                self.host_path.display()
            );
        }
        let mut found = None;
        for root in &self.roots {
            // A main repo that isn't there defines nothing.
            if !root.present && root.def.is_some() {
                bail!(
                    "source `{}` isn't cloned, and it may define tools.{SELF_TOOL}",
                    root.name
                );
            }
            let file = root.path.join(REPO_CONFIG_FILE);
            if !file.exists() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&file) else {
                bail!("{}: can't be read", file.display());
            };
            let Ok(table) = text.parse::<toml::Table>() else {
                bail!("{}: isn't valid TOML", file.display());
            };
            if let Some(definition) = table.get("tools").and_then(|tools| tools.get(SELF_TOOL)) {
                found = Some((file, definition.clone()));
            }
        }
        let Some((file, definition)) = found else {
            bail!("no config file defines tools.{SELF_TOOL}");
        };
        let mut tool: ToolDef = definition.try_into().map_err(|error: toml::de::Error| {
            let message = without_value(error.message());
            anyhow!("{}: tools.{SELF_TOOL}: {message}", file.display())
        })?;
        tool.packages.clear();
        if !tool.when.matches(&self.platform) {
            bail!(
                "{}: tools.{SELF_TOOL}: isn't for this platform",
                file.display()
            );
        }
        let mut alone = self.clone();
        alone.tool_origins = BTreeMap::from([(SELF_TOOL.to_string(), file)]);
        // The tools it requires stay in the definition, where they are part
        // of the fingerprint the install is recorded with. They aren't
        // checked or installed: no other tool is known here.
        let checked = ToolDef {
            requires: Vec::new(),
            replaces: Vec::new(),
            ..tool.clone()
        };
        if let Some(problem) = alone.tool_problems(SELF_TOOL, &checked).into_iter().next() {
            bail!(problem);
        }
        alone.config.tools = BTreeMap::from([(SELF_TOOL.to_string(), tool)]);
        Ok(alone)
    }

    /// The config file a validation message starts with, or the main repo's.
    fn file_named_by(&self, message: &str) -> PathBuf {
        std::iter::once(self.host_path.clone())
            .chain(
                self.roots
                    .iter()
                    .skip(1)
                    .map(|root| root.path.join(REPO_CONFIG_FILE)),
            )
            .find(|file| message.starts_with(&file.display().to_string()))
            .unwrap_or_else(|| self.main_config_file())
    }

    /// The repo config file whose text `declares` finds its mark in: the
    /// last source's that does, as a later source's entry is the one in
    /// use, or the main repo's.
    fn file_declaring(&self, declares: impl Fn(&toml::Table) -> bool) -> String {
        self.roots
            .iter()
            .rev()
            .filter(|root| root.present)
            .map(|root| root.path.join(REPO_CONFIG_FILE))
            .find(|file| {
                std::fs::read_to_string(file)
                    .ok()
                    .and_then(|text| text.parse::<toml::Table>().ok())
                    .is_some_and(|table| declares(&table))
            })
            .unwrap_or_else(|| self.main_config_file())
            .display()
            .to_string()
    }

    /// The repo config file whose `[settings]` holds `value` under `key`,
    /// alone or in a list.
    fn file_setting(&self, key: &str, value: &str) -> String {
        self.file_declaring(|table| {
            let setting = table.get("settings").and_then(|settings| settings.get(key));
            setting.is_some_and(|setting| match setting.as_array() {
                Some(items) => items.iter().any(|item| item.as_str() == Some(value)),
                None => setting.as_str() == Some(value),
            })
        })
    }

    /// Where a choice a host can make for itself is written: `key` at the
    /// top of `host.toml`, or under `[settings]` in a repo config.
    fn file_choosing(&self, by_host: bool, key: &str, value: &str) -> String {
        if by_host {
            format!("{}: {key}", self.host_path.display())
        } else {
            format!("{}: settings.{key}", self.file_setting(key, value))
        }
    }

    /// Canonical paths of every content repo checkout on disk.
    pub fn present_root_paths(&self) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|root| root.present)
            .filter_map(|root| root.path.canonicalize().ok())
            .collect()
    }

    pub fn main_root(&self) -> &SourceRoot {
        &self.roots[0]
    }

    /// The config files, the main repo's and each cloned source's, that
    /// declare the variable `name`. A file that can't be read is counted,
    /// since it may.
    pub fn files_declaring_var(&self, name: &str) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|root| root.present)
            .map(|root| root.path.join(REPO_CONFIG_FILE))
            .filter(|file| file.exists())
            .filter(|file| {
                RepoConfig::load(file).map_or(true, |config| config.vars.contains_key(name))
            })
            .collect()
    }

    pub fn main_config_file(&self) -> PathBuf {
        self.main_root().path.join(REPO_CONFIG_FILE)
    }

    pub fn build_mode(&self) -> BuildMode {
        crate::selection::effective_build_mode(self)
    }

    /// How many older versions of a tool an install leaves in place.
    pub fn keep_versions(&self) -> usize {
        self.host.keep_versions.unwrap_or(1) as usize
    }

    pub fn palette_name(&self) -> Option<&str> {
        self.host
            .palette
            .as_deref()
            .or(self.config.settings.palette.as_deref())
    }

    /// The `font` setting as written.
    pub fn font_name(&self) -> Option<&str> {
        self.host
            .font
            .as_deref()
            .or(self.config.settings.font.as_deref())
    }

    /// The font this host uses.
    pub fn font(&self) -> Option<&'static crate::fonts::Font> {
        self.font_name().and_then(crate::fonts::find)
    }

    pub fn origin_of_tool(&self, name: &str) -> String {
        self.tool_origins
            .get(name)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| REPO_CONFIG_FILE.to_string())
    }

    /// What is wrong with one tool definition, one message per problem.
    fn tool_problems(&self, name: &str, tool: &ToolDef) -> Vec<String> {
        let mut problems = Vec::new();
        let config = &self.config;
        let origin = self.origin_of_tool(name);
        if let Err(error) = tool.pin() {
            problems.push(format!("{origin}: tools.{name}.pin: {error}"));
        }
        match tool.kind() {
            None => problems.push(format!(
                "{origin}: tools.{name}: set `kind`, or `repo` for a GitHub release tool"
            )),
            Some(ToolKind::Github) => {
                if tool.repo.is_none() {
                    problems.push(format!("{origin}: tools.{name}: github tools need `repo`"));
                }
                if tool.assets.is_empty() {
                    problems.push(format!(
                        "{origin}: tools.{name}: github tools need an `assets` table"
                    ));
                }
            }
            Some(ToolKind::Cargo) => {
                if tool.crate_name.is_none() {
                    problems.push(format!("{origin}: tools.{name}: cargo tools need `crate`"));
                }
            }
            Some(ToolKind::Script) => {
                if tool.install.is_none() {
                    problems.push(format!(
                        "{origin}: tools.{name}: script tools need `install`"
                    ));
                }
            }
            Some(ToolKind::Npm | ToolKind::Uv) => {}
        }
        if tool.versions == VersionSource::Tags
            && (tool.repo.is_none() || tool.kind() != Some(ToolKind::Script))
        {
            problems.push(format!(
                "{origin}: tools.{name}.versions: `tags` needs `kind = \"script\"` and a `repo`"
            ));
        }
        if let Some(repo) = &tool.repo
            && !is_valid_repo_slug(repo)
        {
            problems.push(format!(
                "{origin}: tools.{name}.repo: `{repo}` isn't an owner/name slug"
            ));
        }
        for required in &tool.requires {
            if !config.tools.contains_key(required) {
                problems.push(format!(
                    "{origin}: tools.{name}.requires: unknown tool `{required}`"
                ));
            }
        }
        for replaced in &tool.replaces {
            let Some(other) = config.tools.get(replaced) else {
                problems.push(format!(
                    "{origin}: tools.{name}.replaces: unknown tool `{replaced}`"
                ));
                continue;
            };
            if tool.requires.contains(replaced) || other.requires.iter().any(|tool| tool == name) {
                problems.push(format!(
                    "{origin}: tools.{name}.replaces: `{replaced}` can't be both replaced and required"
                ));
            }
        }
        for package in &tool.packages {
            if !config.packages.contains_key(package) {
                problems.push(format!(
                    "{origin}: tools.{name}.packages: unknown package `{package}`"
                ));
            }
        }
        for shell in tool.init.keys() {
            if !crate::install::init::SHELLS.contains(&shell.as_str()) {
                problems.push(format!(
                    "{origin}: tools.{name}.init.{shell}: unknown shell (use zsh, bash, or nushell)"
                ));
            }
        }
        if !is_valid_name(name) {
            problems.push(format!(
                "{origin}: tools.{name}: names may only use letters, digits, `.`, `_`, and `-`"
            ));
        }
        // Link names and paths come from a repo that may be shared; keep
        // every link inside the prefix and every source inside the install.
        for (link_name, path) in tool.bin_specs(name) {
            if !is_valid_name(&link_name) {
                problems.push(format!(
                    "{origin}: tools.{name}.bins: `{link_name}` isn't a plain file name"
                ));
            }
            if let Some(path) = path
                && !is_contained_relative(&path)
            {
                problems.push(format!(
                    "{origin}: tools.{name}.bins: `{path}` must be a relative path without `..`"
                ));
            }
        }
        for (destination, path) in &tool.links {
            for (key, value) in [("destination", destination), ("path", path)] {
                if !is_contained_relative(value) {
                    problems.push(format!(
                            "{origin}: tools.{name}.links: {key} `{value}` must be a relative path without `..`"
                        ));
                }
            }
        }
        problems
    }

    /// Checks references between presets, tools, packages, pins, palettes,
    /// and the host selection. Returns one message per problem.
    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let host_file = self.host_path.display().to_string();
        let config = &self.config;

        for (name, tool) in &config.tools {
            problems.extend(self.tool_problems(name, tool));
        }

        if let Some(cycle) = crate::selection::find_replaces_cycle(&config.tools) {
            let origin = self.origin_of_tool(&cycle[0]);
            problems.push(format!(
                "{origin}: tools: `replaces` cycle: {}",
                cycle.join(" -> ")
            ));
        }

        for name in &config.settings.build_requires {
            if !config.tools.contains_key(name) {
                problems.push(format!(
                    "{}: settings.build_requires: unknown tool `{name}`",
                    self.main_config_file().display()
                ));
            }
        }

        for (name, preset) in &config.presets {
            let origin = self
                .preset_origins
                .get(name)
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            for parent in &preset.extends {
                if !config.presets.contains_key(parent) {
                    problems.push(format!(
                        "{origin}: presets.{name}.extends: unknown preset `{parent}`"
                    ));
                }
            }
            for tool in &preset.tools {
                if !config.tools.contains_key(tool) {
                    problems.push(format!(
                        "{origin}: presets.{name}.tools: unknown tool `{tool}`{}",
                        unknown_tool_hint(tool)
                    ));
                }
            }
            for package in &preset.packages {
                if !config.packages.contains_key(package) {
                    problems.push(format!(
                        "{origin}: presets.{name}.packages: unknown package `{package}`"
                    ));
                }
            }
            for shell in &preset.shells {
                if !crate::install::init::SHELLS.contains(&shell.as_str()) {
                    problems.push(format!("{origin}: presets.{name}.shells: unknown shell `{shell}` (use zsh, bash, or nushell)"));
                }
            }
        }
        for shell in &config.settings.shells {
            if !crate::install::init::SHELLS.contains(&shell.as_str()) {
                problems.push(format!(
                    "{}: settings.shells: unknown shell `{shell}` (use zsh, bash, or nushell)",
                    self.file_setting("shells", shell)
                ));
            }
        }
        if let Some(cycle) = crate::selection::find_preset_cycle(&config.presets) {
            let origin = cycle
                .first()
                .and_then(|name| self.preset_origins.get(name))
                .map_or_else(|| self.main_config_file(), PathBuf::clone);
            problems.push(format!(
                "{}: presets: `extends` cycle: {}",
                origin.display(),
                cycle.join(" -> ")
            ));
        }

        for preset in &self.host.presets {
            if !config.presets.contains_key(preset) {
                problems.push(format!("{host_file}: presets: unknown preset `{preset}`"));
            }
        }
        for preset in &config.settings.presets {
            if !config.presets.contains_key(preset) {
                problems.push(format!(
                    "{}: settings.presets: unknown preset `{preset}`",
                    self.main_config_file().display()
                ));
            }
        }
        for tool in self.host.tools.iter().chain(&self.host.exclude_tools) {
            if !config.tools.contains_key(tool) {
                problems.push(format!(
                    "{host_file}: tools: unknown tool `{tool}`{}",
                    unknown_tool_hint(tool)
                ));
            }
        }
        for package in self.host.packages.iter().chain(&self.host.exclude_packages) {
            if !config.packages.contains_key(package) {
                problems.push(format!(
                    "{host_file}: packages: unknown package `{package}`"
                ));
            }
        }
        for (name, package) in &config.packages {
            let origin = || {
                let declares = |table: &toml::Table| {
                    table
                        .get("packages")
                        .is_some_and(|packages| packages.get(name).is_some())
                };
                self.file_declaring(declares)
            };
            if !is_valid_name(name) {
                problems.push(format!(
                    "{}: packages.{name}: names may only use letters, digits, `.`, `_`, and `-`",
                    origin()
                ));
            }
            if let Some(target) = &package.target
                && !is_valid_package_target(target)
            {
                problems.push(format!(
                    "{}: packages.{name}.target: `{target}` must be a path under $HOME, without a leading `/` or `~`, or a `..` part",
                    origin()
                ));
            }
        }
        if let Some(palette) = self.palette_name()
            && !self.palettes.is_empty()
            && !self.palettes.contains_key(palette)
        {
            problems.push(format!(
                "{}: palette `{palette}` has no palettes/{palette}.toml (available: {})",
                self.file_choosing(self.host.palette.is_some(), "palette", palette),
                self.palettes.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }

        if let Some(font) = self.font_name()
            && self.font().is_none()
        {
            problems.push(format!(
                "{}: {}",
                self.file_choosing(self.host.font.is_some(), "font", font),
                crate::fonts::unknown(font)
            ));
        }

        problems
    }
}

/// The built-in font tool only exists once a font is set.
fn unknown_tool_hint(name: &str) -> &'static str {
    if name == crate::fonts::TOOL {
        "; set `font` to define it"
    } else {
        ""
    }
}

/// Applies a secondary source's config over the merged config. Whole entries
/// are replaced by name; a replaced definition is noted.
fn merge_overlay(
    config: &mut RepoConfig,
    overlay: RepoConfig,
    file: &Path,
    source: &str,
    tool_origins: &mut BTreeMap<String, PathBuf>,
    preset_origins: &mut BTreeMap<String, PathBuf>,
    notes: &mut Vec<String>,
) {
    for (name, tool) in overlay.tools {
        if config.tools.contains_key(&name) {
            notes.push(format!("source `{source}` overrides tool `{name}`"));
        }
        tool_origins.insert(name.clone(), file.to_path_buf());
        config.tools.insert(name, tool);
    }
    for (name, preset) in overlay.presets {
        if config.presets.contains_key(&name) {
            notes.push(format!("source `{source}` overrides preset `{name}`"));
        }
        preset_origins.insert(name.clone(), file.to_path_buf());
        config.presets.insert(name, preset);
    }
    config.vars.extend(overlay.vars);
    config.packages.extend(overlay.packages);
    let settings = overlay.settings;
    if settings.palette.is_some() {
        config.settings.palette = settings.palette;
    }
    if settings.font.is_some() {
        config.settings.font = settings.font;
    }
    for shell in settings.shells {
        if !config.settings.shells.contains(&shell) {
            config.settings.shells.push(shell);
        }
    }
    if !overlay.sources.is_empty() {
        notes.push(format!(
            "source `{source}` declares its own [sources]; nested sources are ignored"
        ));
    }
}

/// A non-empty relative path with no `..`, `.`, or root components.
pub fn is_contained_relative(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

/// Tool, preset, and package names end up in paths and file names, so they
/// stay to a safe character set.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

/// A package `target` is joined onto `$HOME`, so it has to stay inside it.
fn is_valid_package_target(target: &str) -> bool {
    use std::path::Component;
    let mut parts = Path::new(target).components().peekable();
    parts.peek().is_some()
        && !target.starts_with('~')
        && parts.all(|part| matches!(part, Component::Normal(_)))
}

fn is_valid_repo_slug(repo: &str) -> bool {
    match repo.split_once('/') {
        Some((owner, name)) => is_valid_name(owner) && is_valid_name(name),
        None => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn linux() -> Platform {
        Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
            wsl: false,
        }
    }

    pub const SAMPLE: &str = r#"
[settings]
palette = "dark"
presets = ["base"]

[vars]
editor = "nvim"
email = { description = "Git email" }
token = { value = "", secret = true }

[packages]
zsh = {}
wsl-only = { when = { wsl = true } }

[tools.ripgrep]
repo = "BurntSushi/ripgrep"
pin = "14"
crate = "ripgrep"
bins = ["rg"]
assets.linux-x86_64 = "ripgrep-*-x86_64-unknown-linux-musl.tar.gz"

[tools.node]
repo = "nodejs/node"
assets.linux = "node-*-linux-x64.tar.xz"
bins = ["node=bin/node", "npm=bin/npm"]

[tools.ccstatusline]
kind = "npm"
pin = "2.0.0"
requires = ["node"]

[presets.base]
tools = ["ripgrep"]
packages = ["zsh"]

[presets.claude]
extends = ["base"]
tools = ["ccstatusline"]
"#;

    pub fn workspace_with(home: &Path, repo_toml: &str, host: HostConfig) -> Result<Workspace> {
        let repo = home.join("dotfiles");
        std::fs::create_dir_all(repo.join("palettes")).unwrap();
        std::fs::write(repo.join(REPO_CONFIG_FILE), repo_toml).unwrap();
        std::fs::write(
            repo.join("palettes/dark.toml"),
            "base = \"#000000\"\n[theme]\nbat = \"Dark\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("palettes/light.toml"),
            "base = \"#ffffff\"\n[theme]\nbat = \"Light\"\n",
        )
        .unwrap();
        let host = HostConfig {
            repo: repo.display().to_string(),
            ..host
        };
        let config = RepoConfig::load(&repo.join(REPO_CONFIG_FILE))?;
        let workspace = Workspace::assemble(
            Paths::for_home(home, Scope::User),
            linux(),
            home.join(".config/dfutil/host.toml"),
            host,
            config,
            Findings::default(),
        );
        if !workspace.problems.is_empty() {
            let messages: Vec<&str> = workspace
                .problems
                .iter()
                .map(|problem| problem.message.as_str())
                .collect();
            bail!("configuration problems:\n  {}", messages.join("\n  "));
        }
        Ok(workspace)
    }

    #[test]
    fn source_names_cant_leave_the_sources_dir() {
        let home = tempfile::tempdir().unwrap();
        let Err(error) = workspace_with(
            home.path(),
            "[sources.\"../../.ssh\"]\nurl = \"https://example.com/x.git\"\n",
            HostConfig::default(),
        ) else {
            panic!("an escaping source name is refused");
        };
        assert!(error.to_string().contains("source names"), "{error}");
    }

    #[test]
    fn palette_values_and_var_defaults_cant_hold_newlines() {
        let home = tempfile::tempdir().unwrap();
        let workspace = workspace_with(
            home.path(),
            "[vars]\ngreeting = \"hi\\n[core]\"\n",
            HostConfig::default(),
        )
        .unwrap();
        let error = crate::deploy::template::workspace_vars(&workspace).unwrap_err();
        assert!(error.to_string().contains("newlines"), "{error}");

        let mut workspace = workspace_with(
            home.path(),
            "[settings]\npalette = \"dark\"\n",
            HostConfig::default(),
        )
        .unwrap();
        crate::deploy::template::workspace_vars(&workspace).unwrap();
        workspace
            .palettes
            .get_mut("dark")
            .unwrap()
            .values
            .insert("base".into(), "#000\n[core]".into());
        let error = crate::deploy::template::workspace_vars(&workspace).unwrap_err();
        assert!(error.to_string().contains("newlines"), "{error}");
    }

    #[test]
    fn rejects_links_and_bins_that_escape() {
        let home = tempfile::tempdir().unwrap();
        let broken = SAMPLE
            .replace("bins = [\"rg\"]", "bins = [\"rg=../../etc/rg\", \"../x\"]")
            .replace(
                "[tools.ccstatusline]",
                "[tools.plugin]\nkind = \"script\"\ninstall = \"true\"\nlinks.\"../.bashrc\" = \"x\"\nlinks.\"share/ok\" = \"/etc/passwd\"\n\n[tools.ccstatusline]",
            );
        let error = workspace_with(home.path(), &broken, HostConfig::default())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("tools.ripgrep.bins: `../../etc/rg`"),
            "{error}"
        );
        assert!(
            error.contains("tools.ripgrep.bins: `../x` isn't a plain file name"),
            "{error}"
        );
        assert!(error.contains("links: destination `../.bashrc`"), "{error}");
        assert!(error.contains("links: path `/etc/passwd`"), "{error}");
        assert!(is_contained_relative("share/zellij/plugins/a.wasm"));
        assert!(!is_contained_relative("./a") && !is_contained_relative(""));
    }

    #[test]
    fn loads_a_valid_config() {
        let home = tempfile::tempdir().unwrap();
        let host = HostConfig {
            presets: vec!["claude".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        assert_eq!(workspace.config.tools.len(), 3);
        assert_eq!(workspace.palettes["dark"].values["theme.bat"], "Dark");
        assert!(workspace.config.vars["token"].is_secret());
    }

    #[test]
    fn reports_unknown_references_with_file_and_key() {
        let home = tempfile::tempdir().unwrap();
        let broken = SAMPLE.replace("tools = [\"ccstatusline\"]", "tools = [\"nope\"]");
        let host = HostConfig {
            presets: vec!["missing".into()],
            ..HostConfig::default()
        };
        let error = workspace_with(home.path(), &broken, host)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("dfutil.toml: presets.claude.tools: unknown tool `nope`"),
            "{error}"
        );
        assert!(
            error.contains("host.toml: presets: unknown preset `missing`"),
            "{error}"
        );
    }

    #[test]
    fn reports_bad_pins_and_missing_assets() {
        let home = tempfile::tempdir().unwrap();
        let broken = SAMPLE
            .replace("pin = \"14\"", "pin = \"1.*.3\"")
            .replace("assets.linux-x86_64", "assets.linux-aarch64");
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        let error = workspace_with(home.path(), &broken, host)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("tools.ripgrep.pin: `*` is only allowed at the end"),
            "{error}"
        );
        // A tool with no asset for this platform is left out of the
        // selection (see selection.rs), not rejected here.
        let only_asset = SAMPLE.replace("assets.linux-x86_64", "assets.linux-aarch64");
        let host = HostConfig {
            presets: vec!["base".into()],
            ..HostConfig::default()
        };
        assert!(workspace_with(home.path(), &only_asset, host).is_ok());
    }

    #[test]
    fn tool_packages_must_name_known_packages() {
        let home = tempfile::tempdir().unwrap();
        let repo = SAMPLE.replace(
            "pin = \"14\"",
            "pin = \"14\"\npackages = [\"zsh\", \"nope\"]",
        );
        let error = workspace_with(home.path(), &repo, HostConfig::default())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("dfutil.toml: tools.ripgrep.packages: unknown package `nope`"),
            "{error}"
        );
        assert!(!error.contains("unknown package `zsh`"), "{error}");
    }

    #[test]
    fn build_requires_must_name_known_tools() {
        let home = tempfile::tempdir().unwrap();
        let repo = SAMPLE.replacen(
            "presets = [\"base\"]\n",
            "presets = [\"base\"]\nbuild_requires = [\"rustup\"]\n",
            1,
        );
        let error = workspace_with(home.path(), &repo, HostConfig::default())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("settings.build_requires: unknown tool `rustup`"),
            "{error}"
        );
    }

    #[test]
    fn tag_versions_need_a_script_tool_with_a_repo() {
        let home = tempfile::tempdir().unwrap();
        let on_github = SAMPLE.replace("pin = \"14\"", "pin = \"14\"\nversions = \"tags\"");
        let error = workspace_with(home.path(), &on_github, HostConfig::default())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("tools.ripgrep.versions: `tags` needs `kind = \"script\"` and a `repo`"),
            "{error}"
        );
        let script = format!(
            "{SAMPLE}\n[tools.plugin]\nkind = \"script\"\nrepo = \"owner/plugin\"\nversions = \"tags\"\ninstall = \"true\"\n"
        );
        assert!(workspace_with(home.path(), &script, HostConfig::default()).is_ok());
    }

    /// Writes a repo config and a host config under `home` and loads them
    /// the way dfutil does at start. `host` goes after the `repo` line.
    fn loaded(home: &Path, repo_toml: &str, host: &str) -> Workspace {
        let repo = home.join("dotfiles");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join(REPO_CONFIG_FILE), repo_toml).unwrap();
        let host_path = home.join("host.toml");
        std::fs::write(&host_path, format!("repo = \"{}\"\n{host}", repo.display())).unwrap();
        Workspace::load(&host_path, Some(home)).unwrap()
    }

    #[test]
    fn a_file_that_doesnt_load_is_still_read_key_by_key() {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(REPO_CONFIG_FILE), "").unwrap();
        let source = format!(
            "[sources.work]\nurl = \"https://example.com/work.git\"\npath = \"{}\"\n",
            work.display()
        );
        // The mistake is a value somewhere else in each file.
        let repo =
            format!("[settings]\nscope = \"system\"\n{source}[tools.later]\nkind = \"brew\"\n");
        let host = "keep_versions = 5\nexclude_tools = [\"hello\"]\nstart_tab = \"nowhere\"\n";
        let workspace = loaded(home.path(), &repo, host);
        assert!(workspace.is_bad());
        assert_eq!(workspace.problems.len(), 2, "{:?}", workspace.problems);
        assert_eq!(workspace.gaps, Vec::<String>::new());
        assert_eq!(workspace.paths.scope, Scope::System);
        assert_eq!(workspace.keep_versions(), 5);
        assert_eq!(workspace.host.exclude_tools, ["hello"]);
        let roots: Vec<&str> = workspace
            .roots
            .iter()
            .map(|root| root.name.as_str())
            .collect();
        assert_eq!(roots, ["main", "work"]);

        // A key that can't be read on its own is a gap, and so is a file
        // that isn't TOML: the one update a bad config gets isn't tried.
        let workspace = loaded(home.path(), &repo, "scope = \"everywhere\"\n");
        assert_eq!(workspace.gaps.len(), 1, "{:?}", workspace.gaps);
        assert!(workspace.gaps[0].ends_with("host.toml: scope: can't be read"));
        assert!(workspace.for_own_update().is_err());
        let workspace = loaded(home.path(), "[tools.later\n", "");
        assert_eq!(workspace.gaps.len(), 1, "{:?}", workspace.gaps);
        assert!(workspace.gaps[0].ends_with("dfutil.toml: isn't valid TOML"));
        std::fs::remove_file(home.path().join("dotfiles").join(REPO_CONFIG_FILE)).unwrap();
        let workspace = Workspace::load(&home.path().join("host.toml"), Some(home.path())).unwrap();
        assert_eq!(workspace.gaps.len(), 1, "{:?}", workspace.gaps);
        assert!(workspace.gaps[0].ends_with("dfutil.toml: can't be read"));
        // A file that loads leaves none.
        assert!(loaded(home.path(), "", "").gaps.is_empty());
    }

    fn messages(workspace: &Workspace) -> Vec<&str> {
        workspace
            .problems
            .iter()
            .map(|problem| problem.message.as_str())
            .collect()
    }

    #[test]
    fn keys_dfutil_doesnt_know_are_noted_and_stop_nothing() {
        let home = tempfile::tempdir().unwrap();
        let repo = format!(
            "{}\n[mystery]\nvalue = 1\n\n[vars.api_key]\nsecret = true\nbogus = 1\n",
            SAMPLE.replace("pin = \"14\"", "pinn = \"14\"").replace(
                "zsh = {}",
                "zsh = { when = { os = \"linux\", planet = \"mars\" } }"
            )
        );
        let workspace = loaded(home.path(), &repo, "colour = \"teal\"\n");
        assert_eq!(workspace.problems, []);
        assert!(workspace.config.tools.contains_key("ripgrep"));
        assert!(workspace.config.vars["api_key"].is_secret());
        let notes = workspace.notes.join("\n");
        for key in [
            "dfutil.toml: tools.ripgrep.pinn:",
            "dfutil.toml: mystery:",
            "dfutil.toml: vars.api_key.bogus:",
            "dfutil.toml: packages.zsh.when.planet:",
            "host.toml: colour:",
        ] {
            assert!(notes.contains(key), "{key} is noted in:\n{notes}");
        }
        assert_eq!(workspace.notes.len(), 5, "{notes}");
    }

    #[test]
    fn a_config_that_is_bad_loads_nothing_and_says_why() {
        let home = tempfile::tempdir().unwrap();
        let main_file = home.path().join("dotfiles").join(REPO_CONFIG_FILE);
        let host_file = home.path().join("host.toml");

        // Not TOML.
        let workspace = loaded(home.path(), &format!("{SAMPLE}\n[presets.base\n"), "");
        assert!(workspace.is_bad());
        assert_eq!(workspace.problems.len(), 1, "{:?}", workspace.problems);
        assert_eq!(workspace.problems[0].file, main_file);
        let message = &workspace.problems[0].message;
        assert!(
            message.starts_with(&format!("{}: line ", main_file.display())),
            "{message}"
        );
        assert!(workspace.config.tools.is_empty() && workspace.config.presets.is_empty());
        assert!(workspace.main_root().present);
        assert!(workspace.checked().is_err());

        // A wrong value, and a name that leads nowhere: both are listed, and
        // nothing from the file is used.
        let workspace = loaded(
            home.path(),
            &format!("{SAMPLE}\n[presets.extra]\ntools = [\"nope\"]\npackages = [\"gone\"]\n"),
            "",
        );
        let found = messages(&workspace);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("unknown tool `nope`") && found[1].contains("unknown package"));
        assert!(workspace.config.tools.is_empty());
        let error = workspace.checked().unwrap_err().to_string();
        assert!(
            error.contains("unknown tool `nope`") && error.contains("(and 1 more problem)"),
            "{error}"
        );

        // A bad palette file.
        std::fs::create_dir_all(home.path().join("dotfiles/palettes")).unwrap();
        let palette = home.path().join("dotfiles/palettes/dark.toml");
        std::fs::write(&palette, "base = [1]\n").unwrap();
        let workspace = loaded(home.path(), SAMPLE, "");
        assert_eq!(workspace.problems[0].file, palette);
        assert!(workspace.is_bad() && workspace.palettes.is_empty());
        std::fs::remove_file(&palette).unwrap();

        // A wrong value in host.toml still says where the repo is.
        let workspace = loaded(home.path(), SAMPLE, "keep_versions = \"2\"\n");
        assert_eq!(workspace.problems.len(), 1, "{:?}", workspace.problems);
        assert_eq!(workspace.problems[0].file, host_file);
        assert!(workspace.main_root().present);
        assert_eq!(workspace.main_root().path, home.path().join("dotfiles"));
        assert!(workspace.config.tools.is_empty());

        // A host.toml that isn't TOML names no repo, and is the one problem.
        let workspace = loaded(home.path(), SAMPLE, "presets = [\n");
        assert_eq!(workspace.problems.len(), 1, "{:?}", workspace.problems);
        assert!(!workspace.main_root().present);
        assert!(!workspace.main_root().path.exists());

        // Fixed, it all loads again.
        let workspace = loaded(home.path(), SAMPLE, "");
        assert_eq!(workspace.problems, []);
        assert!(workspace.checked().is_ok());

        // No host.toml at all is still an error, with what to run.
        std::fs::remove_file(&host_file).unwrap();
        let error = Workspace::load(&host_file, Some(home.path())).unwrap_err();
        assert!(format!("{error:#}").contains("dfutil init"), "{error:#}");
    }

    #[test]
    fn a_parse_error_gives_the_place_and_never_the_line() {
        let home = tempfile::tempdir().unwrap();
        let workspace = loaded(home.path(), SAMPLE, "[vars]\ntoken = \"s3cretvalue\n");
        let message = &workspace.problems[0].message;
        assert!(message.contains("host.toml: line 3, column "), "{message}");
        assert!(!message.contains("s3cret"), "{message}");

        let workspace = loaded(home.path(), SAMPLE, "[vars]\ntoken = 31337\n");
        let message = &workspace.problems[0].message;
        assert!(
            message.contains("vars.token: the value must be a string"),
            "{message}"
        );
        assert!(!message.contains("31337"), "{message}");

        // A value of the wrong kind is named by its kind alone.
        for host in ["vars = \"hunter2\"\n", "[sources]\ntoken = \"hunter2\"\n"] {
            let workspace = loaded(home.path(), SAMPLE, host);
            let message = &workspace.problems[0].message;
            assert!(message.contains("invalid type, expected"), "{message}");
            assert!(!message.contains("hunter2"), "{message}");
        }
        let repo = SAMPLE.replace(
            "token = { value = \"\", secret = true }",
            "token = { value = 87654321, secret = true }",
        );
        let workspace = loaded(home.path(), &repo, "");
        let message = &workspace.problems[0].message;
        assert!(message.contains("dfutil.toml: line "), "{message}");
        assert!(!message.contains("87654321"), "{message}");
    }

    #[test]
    fn a_newer_file_this_dfutil_cant_read_says_so_first() {
        let home = tempfile::tempdir().unwrap();
        let kinds = |workspace: &Workspace| -> Vec<ProblemKind> {
            let problems = workspace.problems.iter();
            problems.map(|problem| problem.kind).collect()
        };
        let repo = format!(
            "{VERSION_KEY} = \"999.0.0\"\n{}",
            SAMPLE.replace("kind = \"npm\"", "kind = \"brew\"")
        );
        let workspace = loaded(home.path(), &repo, "");
        assert_eq!(kinds(&workspace), [ProblemKind::Newer, ProblemKind::Bad]);
        let found = messages(&workspace);
        assert!(found[0].contains("written by dfutil 999.0.0"), "{found:?}");
        assert!(workspace.config.tools.is_empty());

        // The same for a host.toml this dfutil can't read.
        let host = format!("{VERSION_KEY} = \"999.0.0\"\nscope = \"elsewhere\"\n");
        let workspace = loaded(home.path(), SAMPLE, &host);
        assert_eq!(kinds(&workspace), [ProblemKind::Newer, ProblemKind::Bad]);

        // Text with a version somewhere in it is not a version, and neither
        // is a date or a bare number.
        for text in ["soon 5", "5soon", "2026-12-26", "7", "1.x", "1.0-"] {
            let repo = format!("{VERSION_KEY} = \"{text}\"\n{SAMPLE}");
            let workspace = loaded(home.path(), &repo, "");
            assert_eq!(kinds(&workspace), [ProblemKind::Bad], "{text}");
            let found = messages(&workspace);
            assert!(found[0].contains("isn't a version"), "{found:?}");
        }
        for text in ["0.0.1", "v0.0.1", "0.0", "0.0.1-rc.1", "0.0.1+build"] {
            let repo = format!("{VERSION_KEY} = \"{text}\"\n{SAMPLE}");
            assert!(loaded(home.path(), &repo, "").problems.is_empty(), "{text}");
        }
    }

    #[test]
    fn a_problem_names_the_file_that_holds_it() {
        let home = tempfile::tempdir().unwrap();
        let main_file = home.path().join("dotfiles").join(REPO_CONFIG_FILE);
        let host_file = home.path().join("host.toml");
        let placed = |workspace: &Workspace, file: &Path, text: &str| {
            let problem = workspace.problems.iter().find(|problem| {
                problem.file == file
                    && problem.message.starts_with(&file.display().to_string())
                    && problem.message.contains(text)
            });
            assert!(problem.is_some(), "{text}: {:?}", workspace.problems);
        };

        // A font this host picks for itself.
        let workspace = loaded(home.path(), SAMPLE, "font = \"No Such Font\"\n");
        placed(&workspace, &host_file, ": font: ");

        // The repo's own default presets.
        let repo = SAMPLE.replace("presets = [\"base\"]", "presets = [\"nope\"]");
        let workspace = loaded(home.path(), &repo, "");
        placed(
            &workspace,
            &main_file,
            "settings.presets: unknown preset `nope`",
        );

        // What a source repo sets and declares.
        let source = home.path().join("work");
        std::fs::create_dir_all(&source).unwrap();
        let source_file = source.join(REPO_CONFIG_FILE);
        std::fs::write(
            &source_file,
            "[settings]\nshells = [\"fish\"]\nfont = \"No Such Font\"\n\n[packages]\n\"bad name\" = {}\n",
        )
        .unwrap();
        let host = format!(
            "[sources.work]\nurl = \"https://example.com/work.git\"\npath = \"{}\"\n",
            source.display()
        );
        let workspace = loaded(home.path(), SAMPLE, &host);
        placed(
            &workspace,
            &source_file,
            "settings.shells: unknown shell `fish`",
        );
        placed(&workspace, &source_file, "settings.font: ");
        placed(&workspace, &source_file, "packages.bad name: ");

        // Only the main repo's default presets apply, so a source that
        // names the same one isn't where the mistake is.
        std::fs::write(&source_file, "[settings]\npresets = [\"nope\"]\n").unwrap();
        let repo = SAMPLE.replace("presets = [\"base\"]", "presets = [\"nope\"]");
        let workspace = loaded(home.path(), &repo, &host);
        placed(
            &workspace,
            &main_file,
            "settings.presets: unknown preset `nope`",
        );
    }

    #[test]
    fn a_bad_config_keeps_the_options_of_the_files_that_loaded() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            loaded(home.path(), SAMPLE, "").config.settings.pull,
            PullMode::Rebase
        );

        // host.toml is wrong: the repo's options still say how it is pulled.
        let repo = SAMPLE.replace(
            "[settings]\n",
            "[settings]\npull = \"ff-only\"\ncache_ttl = 77\n",
        );
        let workspace = loaded(home.path(), &repo, "keep_versions = \"x\"\n");
        assert!(workspace.is_bad() && workspace.config.tools.is_empty());
        assert_eq!(workspace.config.settings.pull, PullMode::FfOnly);
        assert_eq!(workspace.config.settings.cache_ttl, Some(77));

        // The repo's config can't be read, so its pull rewrites no commit.
        let workspace = loaded(home.path(), &format!("{SAMPLE}\n[presets.base\n"), "");
        assert!(workspace.is_bad());
        assert_eq!(workspace.config.settings.pull, PullMode::FfOnly);

        // It is TOML and its options are right, so they are still its own.
        let repo = SAMPLE
            .replace("[settings]\n", "[settings]\ncache_ttl = 77\n")
            .replace("kind = \"npm\"", "kind = \"brew\"");
        let workspace = loaded(home.path(), &repo, "");
        assert!(workspace.is_bad() && workspace.config.tools.is_empty());
        assert_eq!(workspace.config.settings.pull, PullMode::Rebase);
        assert_eq!(workspace.config.settings.cache_ttl, Some(77));

        // Its options are what is wrong.
        let repo = SAMPLE.replace("[settings]\n", "[settings]\npull = \"sideways\"\n");
        let workspace = loaded(home.path(), &repo, "");
        assert!(workspace.is_bad());
        assert_eq!(workspace.config.settings.pull, PullMode::FfOnly);
    }

    #[test]
    fn a_variable_with_a_key_dfutil_doesnt_know_is_kept_secret() {
        let home = tempfile::tempdir().unwrap();
        let repo = SAMPLE.replace(
            "token = { value = \"\", secret = true }",
            "token = { value = \"\", secrets = true }",
        );
        let workspace = loaded(home.path(), &repo, "");
        assert_eq!(workspace.problems, []);
        assert!(workspace.config.vars["token"].is_secret());
        assert_eq!(workspace.notes.len(), 1, "{:?}", workspace.notes);
        let note = &workspace.notes[0];
        assert!(note.contains("dfutil.toml: vars.token.secrets:"), "{note}");
        assert!(
            note.contains("kept secret until the key is fixed"),
            "{note}"
        );
    }

    #[test]
    fn a_host_that_names_no_repo_is_a_problem_and_not_an_empty_config() {
        let home = tempfile::tempdir().unwrap();
        let host_path = home.path().join("host.toml");
        std::fs::write(&host_path, "repo = \"\"\npresets = [\"base\"]\n").unwrap();
        let workspace = Workspace::load(&host_path, Some(home.path())).unwrap();
        assert!(workspace.is_bad());
        assert_eq!(workspace.problems.len(), 1, "{:?}", workspace.problems);
        let message = &workspace.problems[0].message;
        assert!(
            message.contains("host.toml: repo: names no dotfiles repo"),
            "{message}"
        );
        assert!(workspace.checked().is_err());
    }

    #[test]
    fn a_file_from_a_newer_dfutil_is_read_but_not_applied() {
        let home = tempfile::tempdir().unwrap();
        let stamped = |version: &str| format!("{VERSION_KEY} = \"{version}\"\n{SAMPLE}");
        let main_file = home.path().join("dotfiles").join(REPO_CONFIG_FILE);

        let workspace = loaded(home.path(), &stamped("999.0.0"), "");
        assert_eq!(workspace.problems.len(), 1, "{:?}", workspace.problems);
        assert_eq!(workspace.problems[0].kind, ProblemKind::Newer);
        assert_eq!(workspace.problems[0].file, main_file);
        let message = &workspace.problems[0].message;
        assert!(
            message.contains("dfutil 999.0.0") && message.contains(VERSION),
            "{message}"
        );
        assert!(!workspace.is_bad());
        assert!(workspace.config.tools.contains_key("ripgrep"));
        assert!(workspace.checked().is_err());

        // The same version, an older one, and no key at all are fine.
        for repo in [stamped(VERSION), stamped("0.0.1"), SAMPLE.to_string()] {
            let workspace = loaded(home.path(), &repo, &format!("{VERSION_KEY} = \"0.0.1\"\n"));
            assert_eq!(workspace.problems, []);
            assert_eq!(workspace.notes, Vec::<String>::new());
        }

        let workspace = loaded(
            home.path(),
            SAMPLE,
            &format!("{VERSION_KEY} = \"999.0.0\"\n"),
        );
        assert_eq!(workspace.problems[0].kind, ProblemKind::Newer);
        assert_eq!(workspace.problems[0].file, home.path().join("host.toml"));

        let workspace = loaded(home.path(), &stamped("soon"), "");
        assert!(workspace.is_bad());
        assert!(
            workspace.problems[0]
                .message
                .contains("`soon` isn't a version"),
            "{:?}",
            workspace.problems
        );
    }

    #[test]
    fn a_host_value_for_a_variable_nothing_declares_is_noted_and_unused() {
        let home = tempfile::tempdir().unwrap();
        let workspace = loaded(
            home.path(),
            "[vars]\neditor = \"vi\"\n",
            "[vars]\neditor = \"nvim\"\nghost = \"boo\"\n",
        );
        assert_eq!(workspace.problems, []);
        assert_eq!(workspace.notes.len(), 1, "{:?}", workspace.notes);
        assert!(
            workspace.notes[0].contains("host.toml: vars.ghost:")
                && !workspace.notes[0].contains("boo"),
            "{:?}",
            workspace.notes
        );
        let vars = crate::deploy::template::workspace_vars(&workspace).unwrap();
        assert_eq!(vars["editor"], "nvim");
        assert!(!vars.contains_key("ghost"));
    }

    #[test]
    fn detects_preset_cycles() {
        let home = tempfile::tempdir().unwrap();
        let cyclic =
            format!("{SAMPLE}\n[presets.a]\nextends = [\"b\"]\n[presets.b]\nextends = [\"a\"]\n");
        let error = workspace_with(home.path(), &cyclic, HostConfig::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains("cycle"), "{error}");
    }

    #[test]
    fn fingerprint_changes_with_the_recipe() {
        let config: RepoConfig = toml::from_str(SAMPLE).unwrap();
        let mut tool = config.tools["ripgrep"].clone();
        let before = tool.fingerprint();
        tool.bins.push("rga".into());
        assert_ne!(before, tool.fingerprint());
        // Linking a dotfile package doesn't change the install.
        let before = tool.fingerprint();
        tool.packages.push("zsh".into());
        assert_eq!(before, tool.fingerprint());
    }

    #[test]
    fn a_font_defines_its_tool_and_the_host_choice_wins() {
        let home = tempfile::tempdir().unwrap();
        let repo = "[settings]\nfont = \"Hack\"\n[presets.base]\ntools = [\"nerd-font\"]\n";
        let workspace = workspace_with(home.path(), repo, HostConfig::default()).unwrap();
        assert_eq!(workspace.font().unwrap().name, "Hack");
        assert_eq!(
            workspace.config.tools["nerd-font"].assets["any"],
            "Hack.tar.xz"
        );

        let host = HostConfig {
            font: Some("MesloLGS".into()),
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), repo, host).unwrap();
        let tool = &workspace.config.tools["nerd-font"];
        assert_eq!(tool.assets["any"], "Meslo.tar.xz");
        assert_eq!(tool.font_files.as_deref(), Some("MesloLGSNerdFont"));
    }

    #[test]
    fn start_tab_names_a_tab() {
        let host = |text: &str| toml::from_str::<HostConfig>(&format!("repo = \"~/d\"\n{text}"));
        assert_eq!(host("").unwrap().start_tab, None);
        assert_eq!(
            host("start_tab = \"todo\"\n").unwrap().start_tab,
            Some(StartTab::Todo)
        );
        assert_eq!(
            host("start_tab = \"tools\"\n").unwrap().start_tab,
            Some(StartTab::Tools)
        );
        assert_eq!(
            host("start_tab = \"settings\"\n").unwrap().start_tab,
            Some(StartTab::Settings)
        );
        assert!(host("start_tab = \"everything\"\n").is_err());
    }

    #[test]
    fn the_tools_group_and_the_versions_to_keep_are_host_keys() {
        let host = |text: &str| toml::from_str::<HostConfig>(&format!("repo = \"~/d\"\n{text}"));
        let unset = host("").unwrap();
        assert_eq!((unset.tools_group, unset.keep_versions), (None, None));
        assert_eq!(
            host("tools_group = \"name\"\n").unwrap().tools_group,
            Some(ToolsGroup::Name)
        );
        assert!(host("tools_group = \"size\"\n").is_err());
        assert_eq!(host("keep_versions = 3\n").unwrap().keep_versions, Some(3));
        assert_eq!(host("keep_versions = 0\n").unwrap().keep_versions, Some(0));
        assert!(host("keep_versions = -1\n").is_err());
        assert!(host("keep_versions = \"2\"\n").is_err());
    }

    #[test]
    fn font_mistakes_are_explained() {
        let home = tempfile::tempdir().unwrap();
        let problem = |repo: &str| {
            workspace_with(home.path(), repo, HostConfig::default())
                .unwrap_err()
                .to_string()
        };
        let unknown = problem("[settings]\nfont = \"Meslo LG\"\n");
        assert!(unknown.contains("similar: Meslo"), "{unknown}");
        let unset = problem("[presets.base]\ntools = [\"nerd-font\"]\n");
        assert!(unset.contains("set `font` to define it"), "{unset}");
        let taken = problem(
            "[settings]\nfont = \"Hack\"\n[tools.nerd-font]\nkind = \"script\"\ninstall = \"true\"\n",
        );
        assert!(taken.contains("built in"), "{taken}");
        // Internal to the built-in tool, so a config can't set it.
        let workspace = loaded(
            home.path(),
            "[tools.x]\nkind = \"script\"\ninstall = \"true\"\nfont_files = \"X\"\n",
            "",
        );
        assert_eq!(workspace.config.tools["x"].font_files, None);
        assert!(workspace.notes[0].contains("tools.x.font_files"));
    }

    #[test]
    fn replaces_must_name_another_tool_without_a_cycle() {
        let home = tempfile::tempdir().unwrap();
        for (tables, expected) in [
            (
                "[tools.new]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"nope\"]",
                "tools.new.replaces: unknown tool `nope`",
            ),
            (
                "[tools.new]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"new\"]",
                "`replaces` cycle: new -> new",
            ),
            (
                "[tools.new]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"old\"]\n[tools.old]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"new\"]",
                "`replaces` cycle: new -> old -> new",
            ),
            (
                "[tools.new]\nkind = \"script\"\ninstall = \"true\"\nreplaces = [\"node\"]\nrequires = [\"node\"]",
                "`node` can't be both replaced and required",
            ),
        ] {
            let error = workspace_with(
                home.path(),
                &format!("{SAMPLE}\n{tables}\n"),
                HostConfig::default(),
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn adding_replaces_does_not_reinstall_a_tool() {
        let tool = ToolDef::default();
        let replacing = ToolDef {
            replaces: vec!["old".into()],
            ..ToolDef::default()
        };
        assert_eq!(tool.fingerprint(), replacing.fingerprint());
    }
}
