//! Small helpers shared across modules: atomic writes, hashing, running
//! external commands with readable errors, and making outside text safe to
//! print.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Strips control characters from text that came from outside (log output,
/// diffs, config descriptions, release tags), so it can't move the cursor or
/// inject escape sequences into the terminal. Tabs become four spaces. It
/// is for one line: a line break is a control character too.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\t' => out.push_str("    "),
            character if character.is_control() => out.push('?'),
            character => out.push(character),
        }
    }
    out
}

/// `clean` for text of more than one line, as a command prints it: line
/// breaks and tabs stay as they are, and every other control character
/// becomes a `?`. A carriage return that ends a line stays too, so a diff
/// of a file with Windows line ends prints as it is; anywhere else it
/// would let the rest of the line overwrite the start.
pub fn clean_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        let ends_a_line = character == '\r' && characters.peek() == Some(&'\n');
        match character {
            '\n' | '\t' => out.push(character),
            character if character.is_control() && !ends_a_line => out.push('?'),
            character => out.push(character),
        }
    }
    out
}

/// Writes `contents` to `path` through a temporary file in the same directory,
/// so readers never see a half-written file. Creates parent directories.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    write_atomic_with_mode(path, contents, None)
}

/// Like `write_atomic`, but gives the file `mode` instead of the replaced
/// file's permissions. The mode is set on the temporary file before it's
/// renamed into place, so the contents are never visible with wider access.
pub fn write_atomic_with_mode(path: &Path, contents: &[u8], mode: Option<u32>) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("creating a temporary file in {}", parent.display()))?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temporary.path(), std::fs::Permissions::from_mode(mode))?;
    } else if let Ok(metadata) = std::fs::metadata(path) {
        // Keep the original permissions (an executable script stays executable).
        std::fs::set_permissions(temporary.path(), metadata.permissions())?;
    }
    temporary
        .persist(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Hex-encoded SHA-256 of a byte slice.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Hex-encoded SHA-256 of a file, streamed so large downloads aren't loaded into memory.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Runs a command, returning its output, and turns a non-zero exit into an
/// error that includes the command line and its stderr.
pub fn run_checked(command: &mut Command) -> Result<Output> {
    let description = describe(command);
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running `{description}`"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        bail!("`{description}` failed ({}): {detail}", output.status);
    }
    Ok(output)
}

/// Runs a command and returns trimmed stdout as a string.
pub fn run_stdout(command: &mut Command) -> Result<String> {
    let output = run_checked(command)?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string())
}

/// Human-readable rendering of a command line for error messages.
pub fn describe(command: &Command) -> String {
    let mut parts = vec![command.get_program().to_string_lossy().to_string()];
    parts.extend(
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string()),
    );
    parts.join(" ")
}

/// Finds an executable on `PATH`, plus any extra directories given first.
pub fn find_executable(name: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    extra_dirs
        .iter()
        .cloned()
        .chain(std::env::split_paths(&path_var))
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// True when `path` is a regular file with an execute bit set.
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Compact UTC timestamp (`20261103T041500Z`) for backup suffixes and stash messages.
pub fn timestamp() -> String {
    let seconds = unix_now();
    let days = seconds / 86_400;
    let remainder = seconds % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60
    )
}

/// Converts days since 1970-01-01 to a (year, month, day) civil date
/// (Howard Hinnant's algorithm), avoiding a date-time dependency.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Expands a leading `~/` against `home`.
pub fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// Resolves a path stored in a config file: `~/` expands against `home`, and
/// any other relative path is taken as relative to `home`. Never returns a
/// relative path, so links made from the result don't depend on the working
/// directory.
pub fn home_path(path: &str, home: &Path) -> PathBuf {
    home.join(expand_tilde(path, home))
}

/// The root that `link`'s target lies inside, if any. `target` is what the
/// link holds (`read_link`); a relative one resolves against the link's
/// directory. The target needn't exist: it's resolved lexically, and through
/// the filesystem too when it does exist, so a link through a symlinked
/// directory still matches. `roots` should be canonical paths.
pub fn link_points_into<'a>(
    link: &Path,
    target: &Path,
    roots: &'a [PathBuf],
) -> Option<&'a PathBuf> {
    let absolute = match link.parent() {
        Some(parent) if target.is_relative() => parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf())
            .join(target),
        _ => target.to_path_buf(),
    };
    let lexical = normalize_lexically(&absolute);
    let resolved = canonicalize_existing_prefix(&lexical);
    roots.iter().find(|root| {
        lexical.starts_with(root) || resolved.as_ref().is_some_and(|path| path.starts_with(root))
    })
}

/// Drops `.` and folds `..` into its parent without touching the filesystem.
/// Canonicalizes the longest existing ancestor of `path` and appends the rest,
/// so a dangling path reached through a symlinked directory still resolves.
fn canonicalize_existing_prefix(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            return Some(
                rest.iter()
                    .rev()
                    .fold(canonical, |joined, part| joined.join(part)),
            );
        }
        rest.push(existing.file_name()?);
        existing = existing.parent()?;
    }
}

fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn dangling_links_through_a_symlinked_repo_path_point_into_it() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("data/dotfiles");
        std::fs::create_dir_all(&real).unwrap();
        let alias = dir.path().join("dotfiles");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let roots = vec![real.canonicalize().unwrap()];
        let link = dir.path().join("bat");
        let target = alias.join("bin/.local/bin/bat");
        assert_eq!(link_points_into(&link, &target, &roots), Some(&roots[0]));
        let outside = dir.path().join("elsewhere/bat");
        assert_eq!(link_points_into(&link, &outside, &roots), None);
    }

    #[test]
    fn civil_dates_match_known_values() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_760), (2026, 11, 3));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn atomic_write_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.sh");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
}
