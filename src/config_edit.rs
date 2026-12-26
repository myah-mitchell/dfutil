//! Edits to `dfutil.toml` and `host.toml` that keep the user's comments and
//! formatting, through `toml_edit`.

use crate::config::{
    HostConfig, PackageDef, PresetDef, ToolDef, VERSION, VERSION_KEY, VarDef, is_valid_name,
};
use anyhow::{Context, Result, bail};
use std::path::Path;
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value, value};

fn load(path: &Path) -> Result<DocumentMut> {
    // A file that isn't there is not made: a repo path that is wrong would
    // get an empty config of its own, and that one would load.
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut document: DocumentMut = text.parse().map_err(|error: toml_edit::TomlError| {
        crate::config::parse_error(path, &text, error.message(), error.span())
    })?;
    // In a file of comments alone they follow whatever is added, so the
    // stamp goes in under them here, which keeps them at the top.
    if document.is_empty() && !document.trailing().as_str().unwrap_or_default().is_empty() {
        let mut comments = document.trailing().as_str().unwrap_or_default().to_string();
        // The last comment may end the file with no newline of its own.
        if !comments.ends_with('\n') {
            comments.push('\n');
        }
        document.set_trailing("");
        document.insert(VERSION_KEY, value(VERSION));
        if let Some(mut key) = document.key_mut(VERSION_KEY) {
            key.leaf_decor_mut().set_prefix(comments);
        }
    }
    Ok(document)
}

/// Writes the file, marked as written by this dfutil.
fn save(path: &Path, document: &DocumentMut) -> Result<()> {
    let mut document = document.clone();
    stamp(&mut document);
    crate::util::write_atomic(path, document.to_string().as_bytes())
}

/// Sets the file's `dfutil_version` to this dfutil's, unless the file already
/// names this version or a newer one: an edit never lowers it. A value that
/// isn't a version is left for the config load to report.
fn stamp(document: &mut DocumentMut) {
    let written_by = document.get(VERSION_KEY);
    let current = crate::config::written_by(VERSION);
    if written_by.is_some_and(|item| {
        item.as_str().is_none_or(|text| {
            crate::config::written_by(text).is_none_or(|version| Some(version) >= current)
        })
    }) {
        return;
    }
    let mut stamped = Value::from(VERSION);
    // A file with no keys above its first section gets the key on its own
    // line at the top, with a blank line under it.
    if written_by.is_none()
        && document
            .iter()
            .all(|(_, item)| item.is_table() || item.is_array_of_tables())
    {
        stamped.decor_mut().set_suffix("\n");
    }
    put(document.as_table_mut(), VERSION_KEY, stamped);
}

/// Converts a serializable value into a `toml_edit` table.
fn to_table<T: serde::Serialize>(value: &T) -> Result<Table> {
    let text = toml::to_string(value)?;
    let document: DocumentMut = text.parse()?;
    Ok(document.as_table().clone())
}

/// The table named `name` at the top of a config file, written either as a
/// `[name]` section or inline, and added when the file has none.
fn section<'a>(
    document: &'a mut DocumentMut,
    path: &Path,
    name: &str,
) -> Result<&'a mut dyn TableLike> {
    let item = document.entry(name).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    item.as_table_like_mut()
        .with_context(|| format!("{}: `{name}` must be a table", path.display()))
}

/// Sets `key` in a table. A value already there keeps the comments around
/// it: the lines above it and the one at the end of its line.
fn put(table: &mut dyn TableLike, key: &str, mut new_value: Value) {
    match table.get_mut(key) {
        Some(Item::Value(existing)) => {
            *new_value.decor_mut() = existing.decor().clone();
            *existing = new_value;
        }
        _ => {
            table.insert(key, Item::Value(new_value));
        }
    }
}

/// Adds `[tools.<name>]` to a repo config file. Fails if it already exists.
pub fn add_tool(path: &Path, name: &str, tool: &ToolDef) -> Result<()> {
    if !is_valid_name(name) {
        bail!("`{name}` isn't a valid tool name (letters, digits, `.`, `_`, `-`)");
    }
    let mut document = load(path)?;
    let tools = section(&mut document, path, "tools")?;
    if tools.contains_key(name) {
        bail!("{}: tools.{name} already exists", path.display());
    }
    tools.insert(name, Item::Table(to_table(tool)?));
    save(path, &document)
}

/// Adds `[presets.<name>]` to a repo config file. Fails if it already exists.
pub fn add_preset(path: &Path, name: &str, preset: &PresetDef) -> Result<()> {
    if !is_valid_name(name) {
        bail!("`{name}` isn't a valid preset name (letters, digits, `.`, `_`, `-`)");
    }
    let mut document = load(path)?;
    let presets = section(&mut document, path, "presets")?;
    if presets.contains_key(name) {
        bail!("{}: presets.{name} already exists", path.display());
    }
    presets.insert(name, Item::Table(to_table(preset)?));
    save(path, &document)
}

/// Adds `[packages.<name>]` to a repo config file. Fails if it already exists.
pub fn add_package(path: &Path, name: &str, package: &PackageDef) -> Result<()> {
    if !is_valid_name(name) {
        bail!("`{name}` isn't a valid package name (letters, digits, `.`, `_`, `-`)");
    }
    let mut document = load(path)?;
    let packages = section(&mut document, path, "packages")?;
    if packages.contains_key(name) {
        bail!("{}: packages.{name} already exists", path.display());
    }
    packages.insert(name, Item::Table(to_table(package)?));
    save(path, &document)
}

/// Writes a new `host.toml`. Fails if one exists.
pub fn create_host(path: &Path, host: &HostConfig) -> Result<()> {
    if path.exists() {
        bail!(
            "{} already exists; edit it, or remove it to start over",
            path.display()
        );
    }
    let mut text =
        String::from("# This host's dfutil choices. See docs/config.md in the dfutil repo.\n");
    text.push_str(&toml::to_string(&HostConfig {
        dfutil_version: Some(VERSION.to_string()),
        ..host.clone()
    })?);
    crate::util::write_atomic(path, text.as_bytes())?;
    // May hold secret variable values.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Adds or removes a string in a top-level array of `host.toml`. Returns
/// whether anything changed.
pub fn host_list(path: &Path, key: &str, item: &str, present: bool) -> Result<bool> {
    let mut document = load(path)?;
    let entry = document.entry(key).or_insert_with(|| value(Array::new()));
    let array = entry
        .as_array_mut()
        .with_context(|| format!("{}: `{key}` must be an array", path.display()))?;
    let position = array
        .iter()
        .position(|existing| existing.as_str() == Some(item));
    let changed = match (present, position) {
        (true, None) => {
            array.push(item);
            true
        }
        (false, Some(index)) => {
            array.remove(index);
            true
        }
        _ => false,
    };
    if changed {
        save(path, &document)?;
    }
    Ok(changed)
}

/// Sets (or with `None`, removes) a top-level string in `host.toml`.
pub fn host_set(path: &Path, key: &str, new_value: Option<&str>) -> Result<()> {
    let mut document = load(path)?;
    match new_value {
        Some(text) => put(document.as_table_mut(), key, text.into()),
        None => {
            document.remove(key);
        }
    }
    save(path, &document)
}

/// Sets (or with `None`, removes) a top-level whole number in `host.toml`.
pub fn host_number(path: &Path, key: &str, new_value: Option<u64>) -> Result<()> {
    let mut document = load(path)?;
    match new_value {
        Some(number) => {
            let number = i64::try_from(number).context("the number is too large")?;
            put(document.as_table_mut(), key, number.into());
        }
        None => {
            document.remove(key);
        }
    }
    save(path, &document)
}

/// Sets a key of `[settings]` in a repo config file.
pub fn setting(path: &Path, key: &str, new_value: impl Into<Value>) -> Result<()> {
    let mut document = load(path)?;
    put(
        section(&mut document, path, "settings")?,
        key,
        new_value.into(),
    );
    save(path, &document)
}

/// The built-in variable names and prefixes `[vars]` can't use.
fn is_builtin_var(name: &str) -> bool {
    crate::deploy::template::BUILTINS.contains(&name)
        || name.starts_with("palette.")
        || name.starts_with("font.")
}

/// Adds a variable to `[vars]` of a repo config file. Fails if it already
/// exists there.
pub fn add_var(path: &Path, name: &str, definition: &VarDef) -> Result<()> {
    let plain = |character: char| character.is_ascii_alphanumeric() || character == '_';
    if name.is_empty() || !name.chars().all(plain) {
        bail!("`{name}` isn't a valid variable name (letters, digits, and `_`)");
    }
    if is_builtin_var(name) {
        bail!("`{name}` is a built-in variable name; pick another");
    }
    let mut document = load(path)?;
    let vars = section(&mut document, path, "vars")?;
    if vars.contains_key(name) {
        bail!("{}: vars.{name} already exists", path.display());
    }
    let item = match definition {
        VarDef::Value(text) => value(text.as_str()),
        VarDef::Detailed(detail) => {
            let mut table = InlineTable::new();
            if let Some(default) = &detail.value {
                table.insert("value", default.as_str().into());
            }
            if let Some(description) = &detail.description {
                table.insert("description", description.as_str().into());
            }
            if detail.secret {
                table.insert("secret", true.into());
            }
            value(table)
        }
    };
    vars.insert(name, item);
    save(path, &document)
}

/// Removes a variable from `[vars]` of a repo config file or of
/// `host.toml`. Returns whether it was there.
pub fn remove_var(path: &Path, name: &str) -> Result<bool> {
    let mut document = load(path)?;
    let Some(vars) = document.get_mut("vars").and_then(Item::as_table_like_mut) else {
        return Ok(false);
    };
    let removed = vars.remove(name).is_some();
    if removed {
        save(path, &document)?;
    }
    Ok(removed)
}

/// Sets a template variable's value in `host.toml`'s `[vars]`.
pub fn host_var(path: &Path, name: &str, new_value: &str) -> Result<()> {
    if new_value.contains('\n') {
        bail!("variable values can't contain newlines");
    }
    let mut document = load(path)?;
    put(
        section(&mut document, path, "vars")?,
        name,
        new_value.into(),
    );
    save(path, &document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_keep_comments_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dfutil.toml");
        std::fs::write(
            &path,
            "# my tools\n[tools.rg]\nrepo = \"BurntSushi/ripgrep\" # fast grep\n",
        )
        .unwrap();
        let tool = ToolDef {
            repo: Some("sharkdp/fd".into()),
            pin: Some("10".into()),
            bins: vec!["fd".into()],
            assets: [(
                "linux-x86_64".to_string(),
                "fd-*-x86_64-unknown-linux-musl.tar.gz".to_string(),
            )]
            .into(),
            ..ToolDef::default()
        };
        add_tool(&path, "fd", &tool).unwrap();
        assert!(add_tool(&path, "fd", &tool).is_err());
        add_preset(
            &path,
            "search",
            &PresetDef {
                tools: vec!["rg".into(), "fd".into()],
                ..PresetDef::default()
            },
        )
        .unwrap();
        let package = PackageDef {
            description: Some("search settings".into()),
            ..PackageDef::default()
        };
        add_package(&path, "rg-config", &package).unwrap();
        assert!(add_package(&path, "rg-config", &package).is_err());
        add_package(&path, "bare", &PackageDef::default()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my tools") && text.contains("# fast grep"));
        let parsed: crate::config::RepoConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.tools["fd"], tool);
        assert_eq!(parsed.presets["search"].tools, ["rg", "fd"]);
        assert_eq!(parsed.packages["rg-config"], package);
        assert_eq!(parsed.packages["bare"], PackageDef::default());
    }

    #[test]
    fn variables_and_settings_are_edited_in_place() {
        use crate::config::{PullMode, RepoConfig, VarDetail};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dfutil.toml");
        std::fs::write(&path, "# shared\n[vars]\neditor = \"nvim\" # the editor\n").unwrap();
        add_var(&path, "shell", &VarDef::Value("zsh".into())).unwrap();
        let token = VarDef::Detailed(VarDetail {
            value: None,
            description: Some("API token".into()),
            secret: true,
        });
        add_var(&path, "api_token", &token).unwrap();
        assert!(add_var(&path, "shell", &VarDef::Value("fish".into())).is_err());
        for name in ["", "two words", "a.b", "home", "palette.base", "font.name"] {
            assert!(
                add_var(&path, name, &VarDef::Value(String::new())).is_err(),
                "{name:?} is refused"
            );
        }
        setting(&path, "pull", "ff-only").unwrap();
        setting(&path, "cache_ttl", 60).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# shared") && text.contains("# the editor"));
        let config = RepoConfig::load(&path).unwrap();
        assert_eq!(config.vars["shell"], VarDef::Value("zsh".into()));
        assert_eq!(config.vars["api_token"], token);
        assert_eq!(config.settings.pull, PullMode::FfOnly);
        assert_eq!(config.settings.cache_ttl, Some(60));
        assert!(remove_var(&path, "shell").unwrap());
        assert!(!remove_var(&path, "shell").unwrap());
        let config = RepoConfig::load(&path).unwrap();
        assert_eq!(
            config.vars.keys().collect::<Vec<_>>(),
            ["api_token", "editor"]
        );
    }

    #[test]
    fn a_changed_value_keeps_the_comments_around_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dfutil.toml");
        let text = "[settings]\n# how a sync pulls\npull = \"rebase\" # keeps local commits\n";
        std::fs::write(&path, text).unwrap();
        setting(&path, "pull", "ff-only").unwrap();
        let stamp = format!("{VERSION_KEY} = \"{VERSION}\"\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{stamp}\n{}", text.replace("rebase", "ff-only"))
        );

        let path = dir.path().join("host.toml");
        let text = "# one per tool\nkeep_versions = 1 # for now\npalette = \"mocha\" # dark\n\n\
                    [vars]\n# work address\nemail = \"me@example.com\" # mine\n";
        std::fs::write(&path, text).unwrap();
        host_number(&path, "keep_versions", Some(3)).unwrap();
        host_set(&path, "palette", Some("latte")).unwrap();
        host_var(&path, "email", "you@example.com").unwrap();
        let expected = text
            .replace("= 1", "= 3")
            .replace("mocha\" # dark\n", &format!("latte\" # dark\n{stamp}"))
            .replace("me@", "you@");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn a_saved_file_names_the_dfutil_that_wrote_it_and_is_never_lowered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.toml");
        let version_of = |path: &Path| {
            let document = load(path).unwrap();
            document[VERSION_KEY].as_str().map(str::to_string)
        };

        // A new host file carries it.
        create_host(
            &path,
            &HostConfig {
                repo: "~/dotfiles".into(),
                ..HostConfig::default()
            },
        )
        .unwrap();
        assert_eq!(version_of(&path).as_deref(), Some(VERSION));
        assert_eq!(
            HostConfig::load(&path).unwrap().dfutil_version.as_deref(),
            Some(VERSION)
        );

        // An older one is raised, with its comment kept.
        std::fs::write(
            &path,
            format!("{VERSION_KEY} = \"0.0.1\" # written by\nrepo = \"~/d\"\n"),
        )
        .unwrap();
        host_set(&path, "palette", Some("mocha")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!(
                "{VERSION_KEY} = \"{VERSION}\" # written by\nrepo = \"~/d\"\npalette = \"mocha\"\n"
            )
        );

        // A newer one stays, and so does one that isn't a version.
        for kept in ["999.0.0", "soon", "soon 5"] {
            std::fs::write(
                &path,
                format!("{VERSION_KEY} = \"{kept}\"\nrepo = \"~/d\"\n"),
            )
            .unwrap();
            host_set(&path, "palette", Some("mocha")).unwrap();
            assert_eq!(version_of(&path).as_deref(), Some(kept));
        }

        // A file that starts with a comment and a section gets the key first.
        let path = dir.path().join("dfutil.toml");
        std::fs::write(&path, "# my tools\n\n[settings]\npull = \"rebase\"\n").unwrap();
        add_var(&path, "shell", &VarDef::Value("zsh".into())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!(
                "{VERSION_KEY} = \"{VERSION}\"\n\n# my tools\n\n[settings]\npull = \"rebase\"\n\n[vars]\nshell = \"zsh\"\n"
            )
        );

        // A file of comments alone keeps them at the top.
        std::fs::write(&path, "# nothing yet\n").unwrap();
        setting(&path, "pull", "ff-only").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!(
                "# nothing yet\n{VERSION_KEY} = \"{VERSION}\"\n\n[settings]\npull = \"ff-only\"\n"
            )
        );
    }

    #[test]
    fn a_comment_with_no_newline_stays_a_comment_above_the_stamp() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("dfutil.toml");
        std::fs::write(&path, "# nothing yet").unwrap();
        setting(&path, "pull", "ff-only").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!(
                "# nothing yet\ndfutil_version = \"{VERSION}\"\n\n[settings]\npull = \"ff-only\"\n"
            )
        );
    }

    #[test]
    fn a_file_that_isnt_there_is_not_made_by_an_edit() {
        let dir = tempfile::tempdir().unwrap();
        // A repo path that is wrong: the edit would otherwise make the
        // directory and an empty config in it, and that config would load.
        let path = dir.path().join("dotfile/dfutil.toml");
        let error = setting(&path, "pull", "ff-only").unwrap_err();
        assert!(format!("{error:#}").contains("reading"), "{error:#}");
        let variable = VarDef::Value("zsh".into());
        assert!(add_var(&path, "shell", &variable).is_err());
        assert!(add_tool(&path, "tool", &ToolDef::default()).is_err());
        assert!(!path.parent().unwrap().exists());
    }

    #[test]
    fn sections_written_inline_are_edited_too() {
        use crate::config::{PullMode, RepoConfig};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dfutil.toml");
        std::fs::write(
            &path,
            "settings = { pull = \"rebase\" }\nvars = { editor = \"nvim\" }\n",
        )
        .unwrap();
        setting(&path, "pull", "ff-only").unwrap();
        setting(&path, "cache_ttl", 60).unwrap();
        add_var(&path, "shell", &VarDef::Value("zsh".into())).unwrap();
        let config = RepoConfig::load(&path).unwrap();
        assert_eq!(config.settings.pull, PullMode::FfOnly);
        assert_eq!(config.settings.cache_ttl, Some(60));
        assert_eq!(config.vars.keys().collect::<Vec<_>>(), ["editor", "shell"]);

        // Something that isn't a table at all is an error, not a crash.
        std::fs::write(&path, "vars = \"none\"\n").unwrap();
        let error = add_var(&path, "shell", &VarDef::Value("zsh".into())).unwrap_err();
        assert!(
            error.to_string().contains("`vars` must be a table"),
            "{error}"
        );
    }

    #[test]
    fn added_script_tools_keep_tag_versions_and_post_apply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dfutil.toml");
        std::fs::write(&path, "").unwrap();
        let tool = ToolDef {
            kind: Some(crate::config::ToolKind::Script),
            repo: Some("zsh-users/zsh-autosuggestions".into()),
            versions: crate::config::VersionSource::Tags,
            pin: Some("v0.7.1".into()),
            install: Some("true".into()),
            post_apply: Some("echo upkeep".into()),
            ..ToolDef::default()
        };
        add_tool(&path, "plugin", &tool).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("versions = \"tags\""), "{text}");
        let parsed: crate::config::RepoConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.tools["plugin"], tool);
    }

    #[test]
    fn host_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.toml");
        create_host(
            &path,
            &HostConfig {
                repo: "~/dotfiles".into(),
                presets: vec!["base".into()],
                ..HostConfig::default()
            },
        )
        .unwrap();
        assert!(host_list(&path, "tools", "jq", true).unwrap());
        assert!(!host_list(&path, "tools", "jq", true).unwrap());
        assert!(host_list(&path, "presets", "base", false).unwrap());
        host_set(&path, "palette", Some("light")).unwrap();
        host_var(&path, "email", "me@example.com").unwrap();
        host_number(&path, "keep_versions", Some(3)).unwrap();
        let host: HostConfig = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(host.tools, ["jq"]);
        assert!(host.presets.is_empty());
        assert_eq!(host.palette.as_deref(), Some("light"));
        assert_eq!(host.keep_versions, Some(3));
        assert_eq!(host.vars["email"], "me@example.com");
        host_number(&path, "keep_versions", None).unwrap();
        assert!(remove_var(&path, "email").unwrap());
        assert!(!remove_var(&path, "email").unwrap());
        let host = HostConfig::load(&path).unwrap();
        assert_eq!(host.keep_versions, None);
        assert!(host.vars.is_empty());
        assert!(create_host(&path, &host).is_err());
    }
}
