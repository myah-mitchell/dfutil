//! Adding dotfiles to the main content repo: declaring a package, creating a
//! file in one, and moving an existing file from `$HOME` into one.
//!
//! Everything is written to the main repo. A function that refuses leaves the
//! disk as it was.

use super::{LINKIGNORE, TEMPLATE_SUFFIX, linkignore};
use crate::config::{PackageDef, SourceRoot, Workspace, is_valid_name};
use anyhow::{Context, Result, bail};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Directory names at the top of a content repo that can't be packages.
const RESERVED_NAMES: [&str; 1] = ["palettes"];

/// Declares `[packages.<name>]` in the main repo's config file and creates the
/// package directory, which may already exist. Returns the directory.
pub fn create_package(
    workspace: &Workspace,
    name: &str,
    description: Option<&str>,
) -> Result<PathBuf> {
    workspace.checked()?;
    if !is_valid_name(name) {
        bail!(
            "`{name}` isn't a valid package name (letters, digits, `.`, `_`, `-`, not starting with `.`)"
        );
    }
    if RESERVED_NAMES.contains(&name) {
        bail!("`{name}` is a reserved directory name, so it can't be a package");
    }
    let config_file = workspace.main_config_file();
    if workspace.config.packages.contains_key(name) {
        bail!("{}: packages.{name} already exists", config_file.display());
    }
    let directory = workspace.main_root().path.join(name);
    if std::fs::symlink_metadata(&directory).is_ok() && !directory.is_dir() {
        bail!("{} exists and isn't a directory", directory.display());
    }
    let package = PackageDef {
        description: description.map(str::to_string),
        ..PackageDef::default()
    };
    crate::config_edit::add_package(&config_file, name, &package)?;
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    Ok(directory)
}

/// Creates an empty file in a declared package, along with any missing parent
/// directories, where a deploy links it at `relative` under `$HOME`. Returns
/// the file's path in the repo.
pub fn create_file(workspace: &Workspace, package: &str, relative: &str) -> Result<PathBuf> {
    workspace.checked()?;
    let definition = declared_package(workspace, package)?;
    // Checked on the text, since `Path::components` hides inner `.` and empty
    // parts.
    if relative
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        bail!("`{relative}` must be a relative file path without `.` or `..`");
    }
    let inside = path_in_package(definition, package, Path::new(relative))?;
    if inside == Path::new(LINKIGNORE) {
        bail!("`{LINKIGNORE}` lists what a package skips and is never deployed");
    }
    let file = workspace.main_root().path.join(package).join(inside);
    if std::fs::symlink_metadata(&file).is_ok() {
        bail!("{} already exists", file.display());
    }
    create_parent(&file)?;
    std::fs::File::create_new(&file).with_context(|| format!("creating {}", file.display()))?;
    Ok(file)
}

/// Moves an existing file from `$HOME` into a package, to the path in the
/// package that a later deploy links back to where the file was. `path` is
/// absolute. Returns where the file is in the repo.
///
/// This neither edits `host.toml` nor deploys. The caller selects the package
/// and runs a deploy, and if that deploy fails the file is still safe in the
/// package.
///
/// Refuses anything but a regular file under `$HOME` and outside every content
/// repo, and any file a deploy of this package wouldn't link back.
pub fn adopt(workspace: &Workspace, path: &Path, package: &str) -> Result<PathBuf> {
    workspace.checked()?;
    let definition = declared_package(workspace, package)?;
    if !definition.when.matches(&workspace.platform) {
        bail!(
            "packages.{package} isn't deployed on this platform, so {} wouldn't be linked back",
            path.display()
        );
    }
    if workspace
        .host
        .exclude_packages
        .iter()
        .any(|excluded| excluded == package)
    {
        bail!(
            "{}: exclude_packages lists `{package}`, so {} wouldn't be linked back",
            workspace.host_path.display(),
            path.display()
        );
    }

    let metadata =
        std::fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if metadata.is_symlink() {
        bail!(
            "{} is a symlink; only regular files can be adopted",
            path.display()
        );
    }
    if !metadata.is_file() {
        bail!(
            "{} isn't a regular file; adopt files one at a time",
            path.display()
        );
    }
    let home = &workspace.paths.home;
    let relative = path
        .strip_prefix(home)
        .ok()
        .filter(|relative| {
            relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        })
        .with_context(|| {
            format!(
                "{} isn't a path under {} without `..`",
                path.display(),
                home.display()
            )
        })?;
    // Resolved, so a parent directory that links into a repo is caught.
    let resolved = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    if let Some(root) = workspace
        .present_root_paths()
        .into_iter()
        .find(|root| resolved.starts_with(root))
    {
        bail!(
            "{} is already in the content repo at {}",
            path.display(),
            root.display()
        );
    }
    let inside = path_in_package(definition, package, relative)?;
    check_deployable(workspace, path, package, inside)?;

    let destination = workspace.main_root().path.join(package).join(inside);
    create_parent(&destination)?;
    move_file(path, &destination)?;
    Ok(destination)
}

/// Where a file deployed at `relative` under `$HOME` sits inside `package`:
/// at the same path, or at what follows the package's `target` directory.
/// Fails for a path the package's `target` doesn't hold.
fn path_in_package<'a>(
    definition: &PackageDef,
    package: &str,
    relative: &'a Path,
) -> Result<&'a Path> {
    let Some(target) = definition.target.as_deref() else {
        return Ok(relative);
    };
    relative
        .strip_prefix(target)
        .ok()
        .filter(|inside| !inside.as_os_str().is_empty())
        .with_context(|| {
            format!(
                "packages.{package} deploys under ~/{target}, so it can't hold ~/{}",
                relative.display()
            )
        })
}

fn declared_package<'a>(workspace: &'a Workspace, package: &str) -> Result<&'a PackageDef> {
    workspace.config.packages.get(package).with_context(|| {
        format!(
            "{}: no package named `{package}`",
            workspace.main_config_file().display()
        )
    })
}

/// Fails when a file at `relative` in `package` wouldn't be what a deploy links
/// at `path`: the deploy skips it, renders it, or takes another file for it.
fn check_deployable(
    workspace: &Workspace,
    path: &Path,
    package: &str,
    relative: &Path,
) -> Result<()> {
    if relative == Path::new(LINKIGNORE) {
        bail!(
            "{}: a package's `{LINKIGNORE}` is never deployed",
            path.display()
        );
    }
    if relative
        .as_os_str()
        .as_encoded_bytes()
        .ends_with(TEMPLATE_SUFFIX.as_bytes())
    {
        bail!(
            "{}: a `{TEMPLATE_SUFFIX}` file in a package is rendered as a template and linked without the suffix",
            path.display()
        );
    }
    if relative
        .parent()
        .is_some_and(|parent| parent.components().any(|part| part.as_os_str() == ".git"))
    {
        bail!(
            "{}: files in a `.git` directory are never deployed",
            path.display()
        );
    }
    let roots: Vec<&SourceRoot> = workspace
        .roots
        .iter()
        .filter(|root| root.present && root.path.join(package).is_dir())
        .collect();
    if linkignore(&roots, package)?.is_match(relative) {
        bail!(
            "{}: packages.{package} skips it in `{LINKIGNORE}`",
            path.display()
        );
    }
    // The main repo's copy would be overwritten, and another source's copy or a
    // template would be deployed in place of this file.
    for root in roots {
        let file = root.path.join(package).join(relative);
        let mut template = file.clone().into_os_string();
        template.push(TEMPLATE_SUFFIX);
        for existing in [file, PathBuf::from(template)] {
            if std::fs::symlink_metadata(&existing).is_ok() {
                bail!(
                    "{}: {} already provides this file",
                    path.display(),
                    existing.display()
                );
            }
        }
    }
    Ok(())
}

fn create_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    Ok(())
}

/// Renames `source` to `destination`, copying when they're on different
/// filesystems.
fn move_file(source: &Path, destination: &Path) -> Result<()> {
    match std::fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::CrossesDevices => {
            copy_then_remove(source, destination)
        }
        Err(error) => Err(error)
            .with_context(|| format!("moving {} to {}", source.display(), destination.display())),
    }
}

/// Copies `source` with its permissions, then removes it. On failure the
/// destination is removed and `source` stays where it is.
fn copy_then_remove(source: &Path, destination: &Path) -> Result<()> {
    let outcome = std::fs::copy(source, destination)
        .with_context(|| format!("copying {} to {}", source.display(), destination.display()))
        .and_then(|_| {
            std::fs::remove_file(source).with_context(|| format!("removing {}", source.display()))
        });
    if outcome.is_err() {
        std::fs::remove_file(destination).ok();
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{SAMPLE, workspace_with};
    use crate::config::{HostConfig, RepoConfig};
    use crate::deploy::{Options, deploy};
    use crate::selection::Selection;
    use crate::state::DeployState;
    use std::collections::BTreeMap;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn setup() -> (tempfile::TempDir, Workspace) {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("dotfiles");
        write(&repo.join("zsh/.zshrc"), "plain\n");
        write(&repo.join("zsh/.linkignore"), "notes/*\n");
        let host = HostConfig {
            packages: vec!["zsh".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), SAMPLE, host).unwrap();
        (home, workspace)
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Every entry under `directory`: a file's contents, a link's target, or
    /// nothing for a directory.
    fn snapshot(directory: &Path) -> BTreeMap<PathBuf, String> {
        let mut entries = BTreeMap::new();
        for entry in std::fs::read_dir(directory).unwrap().flatten() {
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let held = if kind.is_symlink() {
                format!("-> {}", std::fs::read_link(&path).unwrap().display())
            } else if kind.is_dir() {
                entries.extend(snapshot(&path));
                String::new()
            } else {
                std::fs::read_to_string(&path).unwrap()
            };
            entries.insert(path, held);
        }
        entries
    }

    /// Runs `operation`, expecting an error holding `message` and no change
    /// under `home`.
    fn assert_refused(home: &Path, message: &str, operation: impl FnOnce() -> Result<PathBuf>) {
        let before = snapshot(home);
        let error = format!("{:#}", operation().unwrap_err());
        assert!(error.contains(message), "{error}");
        assert_eq!(snapshot(home), before);
    }

    fn add_overlay(workspace: &mut Workspace, path: PathBuf) {
        std::fs::create_dir_all(&path).unwrap();
        workspace.roots.push(SourceRoot {
            name: "private".into(),
            path,
            def: None,
            present: true,
        });
    }

    #[test]
    fn creates_a_package_and_its_directory() {
        let (home, workspace) = setup();
        let directory = create_package(&workspace, "vim", Some("Editor config")).unwrap();
        assert_eq!(directory, home.path().join("dotfiles/vim"));
        assert!(directory.is_dir());
        let config = RepoConfig::load(&workspace.main_config_file()).unwrap();
        assert_eq!(
            config.packages["vim"].description.as_deref(),
            Some("Editor config")
        );

        // A directory already in the repo becomes the package's.
        write(&home.path().join("dotfiles/tmux/.tmux.conf"), "set\n");
        create_package(&workspace, "tmux", None).unwrap();
        assert!(home.path().join("dotfiles/tmux/.tmux.conf").is_file());
    }

    #[test]
    fn create_package_refuses_bad_and_taken_names() {
        let (home, workspace) = setup();
        write(&home.path().join("dotfiles/README"), "read me\n");
        for (name, message) in [
            ("", "isn't a valid package name"),
            (".hidden", "isn't a valid package name"),
            ("a/b", "isn't a valid package name"),
            ("palettes", "reserved"),
            ("zsh", "packages.zsh already exists"),
            ("README", "isn't a directory"),
        ] {
            assert_refused(home.path(), message, || {
                create_package(&workspace, name, None)
            });
        }
    }

    #[test]
    fn creates_an_empty_file_with_its_parents() {
        let (home, workspace) = setup();
        let file = create_file(&workspace, "zsh", ".config/zsh/env.zsh").unwrap();
        assert_eq!(file, home.path().join("dotfiles/zsh/.config/zsh/env.zsh"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), "");
    }

    fn refuses_file(package: &str, relative: &str, message: &str) {
        let (home, workspace) = setup();
        assert_refused(home.path(), message, || {
            create_file(&workspace, package, relative)
        });
    }

    #[test]
    fn create_file_refuses_an_undeclared_package() {
        refuses_file("vim", ".vimrc", "no package named `vim`");
    }

    #[test]
    fn create_file_refuses_an_empty_path() {
        refuses_file("zsh", "", "must be a relative file path");
    }

    #[test]
    fn create_file_refuses_an_absolute_path() {
        refuses_file("zsh", "/etc/passwd", "must be a relative file path");
    }

    #[test]
    fn create_file_refuses_parent_components() {
        refuses_file("zsh", "../../.bashrc", "without `.` or `..`");
    }

    #[test]
    fn create_file_refuses_current_components() {
        refuses_file("zsh", "./.zshenv", "without `.` or `..`");
        refuses_file("zsh", ".config/./env", "without `.` or `..`");
    }

    #[test]
    fn create_file_refuses_a_trailing_slash() {
        refuses_file("zsh", ".config/", "must be a relative file path");
    }

    #[test]
    fn create_file_refuses_linkignore() {
        refuses_file("zsh", ".linkignore", "never deployed");
    }

    #[test]
    fn create_file_refuses_an_existing_file() {
        refuses_file("zsh", ".zshrc", "already exists");
    }

    #[test]
    fn create_file_refuses_a_dangling_link() {
        let (home, workspace) = setup();
        symlink(
            home.path().join("gone"),
            home.path().join("dotfiles/zsh/.zshenv"),
        )
        .unwrap();
        assert_refused(home.path(), "already exists", || {
            create_file(&workspace, "zsh", ".zshenv")
        });
    }

    #[test]
    fn adopted_files_deploy_back_as_links() {
        let (home, workspace) = setup();
        let original = home.path().join(".config/app/settings");
        write(&original, "color = true\n");
        std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o600)).unwrap();

        let destination = adopt(&workspace, &original, "zsh").unwrap();
        assert_eq!(
            destination,
            home.path().join("dotfiles/zsh/.config/app/settings")
        );
        assert!(std::fs::symlink_metadata(&original).is_err());

        let selection = Selection::compute(&workspace).unwrap();
        assert!(selection.packages.contains("zsh"));
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert_eq!(std::fs::read_link(&original).unwrap(), destination);
        assert_eq!(
            std::fs::read_to_string(&original).unwrap(),
            "color = true\n"
        );
        assert_eq!(
            std::fs::metadata(&original).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_package_target_is_left_out_of_the_path_in_the_package() {
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join("dotfiles/zsh/.linkignore"), "notes/*\n");
        let config = SAMPLE.replace("zsh = {}", r#"zsh = { target = ".config/zsh" }"#);
        let host = HostConfig {
            packages: vec!["zsh".into()],
            ..HostConfig::default()
        };
        let workspace = workspace_with(home.path(), &config, host).unwrap();
        let package = home.path().join("dotfiles/zsh");

        // A new file is named by where it deploys, and sits below the
        // target in the package.
        let file = create_file(&workspace, "zsh", ".config/zsh/env.zsh").unwrap();
        assert_eq!(file, package.join("env.zsh"));

        // So is an adopted one, and a deploy links it back.
        let original = home.path().join(".config/zsh/conf.d/aliases.zsh");
        write(&original, "alias l=ls\n");
        let destination = adopt(&workspace, &original, "zsh").unwrap();
        assert_eq!(destination, package.join("conf.d/aliases.zsh"));
        let selection = Selection::compute(&workspace).unwrap();
        let mut state = DeployState::default();
        deploy(&workspace, &selection, &mut state, &Options::default()).unwrap();
        assert_eq!(std::fs::read_link(&original).unwrap(), destination);

        // The package can't hold a path outside its target, the target
        // itself, or what its `.linkignore` skips below the target.
        let outside = home.path().join(".zprofile");
        write(&outside, "mine\n");
        let skipped = home.path().join(".config/zsh/notes/todo");
        write(&skipped, "mine\n");
        let message = "packages.zsh deploys under ~/.config/zsh";
        assert_refused(home.path(), message, || adopt(&workspace, &outside, "zsh"));
        assert_refused(home.path(), "skips it", || {
            adopt(&workspace, &skipped, "zsh")
        });
        for relative in [".zprofile", ".config/zsh", ".config/zshrc"] {
            assert_refused(home.path(), message, || {
                create_file(&workspace, "zsh", relative)
            });
        }
        assert_refused(home.path(), "never deployed", || {
            create_file(&workspace, "zsh", ".config/zsh/.linkignore")
        });
    }

    /// Adopting `relative` under home, holding a file, into `package` fails.
    fn refuses_adoption(relative: &str, package: &str, message: &str) {
        let (home, workspace) = setup();
        let path = home.path().join(relative);
        write(&path, "mine\n");
        assert_refused(home.path(), message, || adopt(&workspace, &path, package));
    }

    #[test]
    fn adopt_refuses_an_undeclared_package() {
        refuses_adoption(".vimrc", "vim", "no package named `vim`");
    }

    #[test]
    fn adopt_refuses_a_package_for_another_platform() {
        refuses_adoption(".vimrc", "wsl-only", "isn't deployed on this platform");
    }

    #[test]
    fn adopt_refuses_an_excluded_package() {
        let (home, mut workspace) = setup();
        workspace.host.exclude_packages.push("zsh".into());
        let path = home.path().join(".zshenv");
        write(&path, "mine\n");
        assert_refused(home.path(), "exclude_packages lists `zsh`", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_missing_file() {
        let (home, workspace) = setup();
        let path = home.path().join(".missing");
        assert_refused(home.path(), ".missing", || adopt(&workspace, &path, "zsh"));
    }

    #[test]
    fn adopt_refuses_a_symlink() {
        let (home, workspace) = setup();
        write(&home.path().join("real"), "mine\n");
        let path = home.path().join(".zshenv");
        symlink(home.path().join("real"), &path).unwrap();
        assert_refused(home.path(), "is a symlink", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_directory() {
        let (home, workspace) = setup();
        let path = home.path().join(".config/app");
        write(&path.join("settings"), "mine\n");
        assert_refused(home.path(), "isn't a regular file", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_file_outside_home() {
        let (home, workspace) = setup();
        let elsewhere = tempfile::tempdir().unwrap();
        let path = elsewhere.path().join("settings");
        write(&path, "mine\n");
        assert_refused(home.path(), "isn't a path under", || {
            adopt(&workspace, &path, "zsh")
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\n");
    }

    #[test]
    fn adopt_refuses_a_path_leaving_home_through_parent_components() {
        let (home, workspace) = setup();
        let elsewhere = tempfile::tempdir().unwrap();
        write(&elsewhere.path().join("settings"), "mine\n");
        let path = home
            .path()
            .join("..")
            .join(elsewhere.path().file_name().unwrap())
            .join("settings");
        assert_refused(home.path(), "isn't a path under", || {
            adopt(&workspace, &path, "zsh")
        });
        assert!(path.is_file());
    }

    #[test]
    fn adopt_refuses_a_file_in_the_main_repo() {
        refuses_adoption("dotfiles/notes.txt", "zsh", "already in the content repo");
    }

    #[test]
    fn adopt_refuses_a_file_in_a_secondary_source() {
        let (home, mut workspace) = setup();
        add_overlay(&mut workspace, home.path().join("private"));
        let path = home.path().join("private/notes.txt");
        write(&path, "mine\n");
        assert_refused(home.path(), "already in the content repo", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_file_reached_through_a_link_into_the_repo() {
        let (home, workspace) = setup();
        write(
            &home.path().join("dotfiles/zsh/.config/app/settings"),
            "x\n",
        );
        symlink(
            home.path().join("dotfiles/zsh/.config"),
            home.path().join(".config"),
        )
        .unwrap();
        let path = home.path().join(".config/app/settings");
        assert_refused(home.path(), "already in the content repo", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_an_existing_destination() {
        refuses_adoption(".zshrc", "zsh", "already provides this file");
    }

    #[test]
    fn adopt_refuses_a_dangling_destination() {
        let (home, workspace) = setup();
        symlink(
            home.path().join("gone"),
            home.path().join("dotfiles/zsh/.zshenv"),
        )
        .unwrap();
        let path = home.path().join(".zshenv");
        write(&path, "mine\n");
        assert_refused(home.path(), "already provides this file", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_target_a_template_provides() {
        let (home, workspace) = setup();
        write(&home.path().join("dotfiles/zsh/.zshenv.tmpl"), "x\n");
        let path = home.path().join(".zshenv");
        write(&path, "mine\n");
        assert_refused(home.path(), ".zshenv.tmpl already provides", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_target_a_secondary_source_provides() {
        let (home, mut workspace) = setup();
        add_overlay(&mut workspace, home.path().join("private"));
        write(&home.path().join("private/zsh/.zshenv"), "theirs\n");
        let path = home.path().join(".zshenv");
        write(&path, "mine\n");
        assert_refused(home.path(), "already provides this file", || {
            adopt(&workspace, &path, "zsh")
        });
    }

    #[test]
    fn adopt_refuses_a_file_named_linkignore() {
        refuses_adoption(".linkignore", "zsh", "never deployed");
    }

    #[test]
    fn adopt_refuses_a_file_named_like_a_template() {
        refuses_adoption("page.tmpl", "zsh", "rendered as a template");
    }

    #[test]
    fn adopt_refuses_a_file_in_a_git_directory() {
        refuses_adoption("project/.git/config", "zsh", "never deployed");
    }

    #[test]
    fn adopt_refuses_a_file_the_package_ignores() {
        refuses_adoption("notes/todo.md", "zsh", "skips it in `.linkignore`");
    }

    #[test]
    fn copying_across_filesystems_keeps_permissions_or_the_original() {
        let home = tempfile::tempdir().unwrap();
        let source = home.path().join("script");
        write(&source, "run\n");
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o750)).unwrap();

        let unreachable = home.path().join("missing/script");
        assert!(copy_then_remove(&source, &unreachable).is_err());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "run\n");

        let destination = home.path().join("moved");
        copy_then_remove(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "run\n");
        assert_eq!(
            std::fs::metadata(&destination)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o750
        );
    }
}
