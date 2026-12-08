use anyhow::{Context, Result, bail, ensure};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Worktree {
    pub path: PathBuf,
    pub branch: Option<OsString>,
    pub head: Option<String>,
    pub detached: bool,
    pub lock: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Repo {
    pub main: PathBuf,
    pub common: PathBuf,
    pub worktrees: Vec<Worktree>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Changes {
    Clean,
    Dirty,
    Unknown(String),
}

fn executable() -> OsString {
    let Some(value) = env::var_os("WORKTREE_REMOVE_GIT_PATH") else {
        return "git".into();
    };
    match value.to_str().map(str::trim) {
        Some("") => "git".into(),
        Some(path) => path.into(),
        None => value,
    }
}

pub(crate) fn ensure_available() -> Result<()> {
    let git = executable();
    if Command::new(&git)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return Ok(());
    }
    if git == "git" {
        bail!("Git is required. Install Git or set WORKTREE_REMOVE_GIT_PATH to a git executable.");
    }
    bail!(
        "Git is required. Check WORKTREE_REMOVE_GIT_PATH ('{}') or install Git.",
        git.display()
    );
}

fn git_at(path: &Path) -> Command {
    let mut command = Command::new(executable());
    command.arg("-C").arg(path);
    command
}

fn run(command: &mut Command) -> Result<Vec<u8>> {
    let output = command.output().context("Could not run Git")?;
    if !output.status.success() {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        let diagnostic = diagnostic.trim();
        ensure!(!diagnostic.is_empty(), "Git failed ({})", output.status);
        bail!("{diagnostic}");
    }
    Ok(output.stdout)
}

#[cfg(unix)]
fn os_string_from_git(bytes: &[u8]) -> Result<OsString> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    Ok(OsStr::from_bytes(bytes).to_owned())
}

#[cfg(not(unix))]
fn os_string_from_git(bytes: &[u8]) -> Result<OsString> {
    Ok(std::str::from_utf8(bytes)
        .context("Git returned an invalid UTF-8 name")?
        .into())
}

fn path_from_git(bytes: &[u8]) -> Result<PathBuf> {
    Ok(normalize_git_path(Path::new(&os_string_from_git(bytes)?)))
}

pub(crate) fn normalize_git_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str()
        && let Some(suffix) = text
            .strip_prefix("/cygdrive/")
            .or_else(|| text.strip_prefix('/'))
    {
        let (drive, rest) = suffix.split_once('/').unwrap_or((suffix, ""));
        if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
            return PathBuf::from(format!(
                "{}:\\{}",
                drive.to_ascii_uppercase(),
                rest.replace('/', "\\")
            ));
        }
    }
    path.to_owned()
}

fn parse_list(output: &[u8], separator: u8) -> Result<Vec<Worktree>> {
    let mut entries = Vec::new();
    for field in output.split(|byte| *byte == separator) {
        if let Some(value) = field.strip_prefix(b"worktree ") {
            ensure!(!value.is_empty(), "Git returned an empty worktree path");
            entries.push(Worktree {
                path: path_from_git(value)?,
                branch: None,
                head: None,
                detached: false,
                lock: None,
            });
            continue;
        }
        let Some(entry) = entries.last_mut() else {
            continue;
        };
        if let Some(value) = field.strip_prefix(b"HEAD ") {
            entry.head = Some(std::str::from_utf8(value)?.to_owned());
        } else if let Some(value) = field.strip_prefix(b"branch ") {
            let branch = value.strip_prefix(b"refs/heads/").unwrap_or(value);
            entry.branch = Some(os_string_from_git(branch)?);
        } else if let Some(reason) = field.strip_prefix(b"locked ") {
            entry.lock = Some(String::from_utf8_lossy(reason).into_owned());
        } else if field.trim_ascii() == b"locked" {
            entry.lock = Some(String::new());
        } else if field.trim_ascii() == b"detached" {
            entry.detached = true;
            entry.branch = None;
        }
    }
    Ok(entries)
}

fn without_line_ending(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

// Older Git writes pathnames unquoted and separates fields with newlines.
// Check the recorded paths before interpreting those separators as boundaries.
fn ensure_legacy_paths_representable(common: &Path) -> Result<()> {
    let reason =
        "This version of Git cannot list a worktree path containing a newline; upgrade Git";
    ensure!(
        !common
            .canonicalize()?
            .as_os_str()
            .as_encoded_bytes()
            .contains(&b'\n'),
        reason
    );
    let entries = match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let gitdir = entry?.path().join("gitdir");
        let bytes =
            fs::read(&gitdir).with_context(|| format!("Cannot read '{}'", gitdir.display()))?;
        ensure!(!without_line_ending(&bytes).contains(&b'\n'), reason);
    }
    Ok(())
}

fn rev_parse_path(directory: &Path, option: &str) -> Result<PathBuf> {
    let output = run(git_at(directory).args(["rev-parse", option]))?;
    let value = without_line_ending(&output);
    ensure!(
        !value.is_empty(),
        "git rev-parse {option} returned an empty path"
    );
    Ok(directory.join(path_from_git(value)?))
}

fn main_worktree(directory: &Path, common: &Path, reported: &Path) -> Result<PathBuf> {
    let admin = rev_parse_path(directory, "--git-dir")?;
    let probe = if same_file::is_same_file(admin, common)?
        && run(git_at(directory).args(["rev-parse", "--is-inside-work-tree"]))? == b"true\n"
    {
        directory
    } else {
        reported
    };
    let main = if run(git_at(probe).args(["rev-parse", "--is-bare-repository"]))? == b"true\n" {
        reported.to_owned()
    } else {
        rev_parse_path(probe, "--show-toplevel").context(
            "Cannot identify the main worktree; for a separate Git directory, run from its main checkout",
        )?
    };
    ensure!(
        same_file::is_same_file(rev_parse_path(&main, "--git-dir")?, common)?,
        "Git's main worktree '{}' does not identify this repository",
        main.display()
    );
    Ok(main)
}

impl Repo {
    pub(crate) fn discover() -> Result<Self> {
        Self::at(&env::current_dir()?)
    }

    fn at(directory: &Path) -> Result<Self> {
        let common = rev_parse_path(directory, "--git-common-dir")?;

        let output = git_at(directory)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output()
            .context("Could not run git worktree list")?;
        let entries = if output.status.success() {
            parse_list(&output.stdout, 0)?
        } else {
            let legacy = run(git_at(directory).args(["worktree", "list", "--porcelain"]))?;
            ensure_legacy_paths_representable(&common)?;
            parse_list(&legacy, b'\n')?
        };

        ensure!(
            entries.iter().all(|entry| entry.path.is_absolute()),
            "Git returned a relative worktree path"
        );
        let mut entries = entries.into_iter();
        let main = entries
            .next()
            .context("Unable to determine main worktree from git worktree list")?
            .path;
        Ok(Self {
            main: main_worktree(directory, &common, &main)?,
            common,
            worktrees: entries.collect(),
        })
    }
}

pub(crate) fn changes(path: &Path) -> Changes {
    match run(git_at(path).env("GIT_OPTIONAL_LOCKS", "0").args([
        "status",
        "--porcelain",
        "--untracked-files=normal",
    ])) {
        Ok(output) if output.is_empty() => Changes::Clean,
        Ok(_) => Changes::Dirty,
        Err(error) => Changes::Unknown(format!("{error:#}")),
    }
}

pub(crate) fn linked_to(path: &Path, common: &Path) -> Result<bool> {
    let gitfile = path.join(".git");
    let bytes = match fs::read(&gitfile) {
        Ok(bytes) => bytes,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {
            return Ok(false);
        }
        #[cfg(windows)]
        Err(error) if error.kind() == ErrorKind::PermissionDenied && gitfile.is_dir() => {
            return Ok(false);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot read '{}'", gitfile.display()));
        }
    };
    let Some(gitdir) = without_line_ending(&bytes).strip_prefix(b"gitdir: ") else {
        return Ok(false);
    };
    if gitdir.is_empty() {
        return Ok(false);
    }
    let gitdir = path.join(path_from_git(gitdir)?);
    let Some(worktrees) = gitdir.parent() else {
        return Ok(false);
    };
    if worktrees.file_name().is_none_or(|name| name != "worktrees") || gitdir.file_name().is_none()
    {
        return Ok(false);
    }
    let Some(owner) = worktrees.parent() else {
        return Ok(false);
    };
    match fs::canonicalize(owner) {
        Ok(owner) => Ok(owner == fs::canonicalize(common)?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn unregister(main: &Path, path: &Path, force: bool) -> Result<()> {
    let mut command = git_at(main);
    command.args([
        "-c",
        "status.showUntrackedFiles=normal",
        "worktree",
        "remove",
    ]);
    if force {
        command.arg("--force");
    }
    let Err(error) = run(command.arg("--").arg(path)) else {
        return Ok(());
    };
    let message = error.to_string();
    if message.contains("use --force to delete it") {
        bail!("worktree has local modifications; re-run with --force");
    }
    if !path.try_exists()?
        && !Repo::at(main)?
            .worktrees
            .iter()
            .any(|entry| entry.path == path)
    {
        return Ok(());
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nul_format_preserves_path_and_lock_whitespace() {
        let entries = parse_list(
            b"worktree /project linked\n \0HEAD abcdef\0detached\0locked  first\nsecond \0\0",
            0,
        )
        .unwrap();
        assert_eq!(
            entries,
            [Worktree {
                path: "/project linked\n ".into(),
                branch: None,
                head: Some("abcdef".into()),
                detached: true,
                lock: Some(" first\nsecond ".into()),
            }]
        );
    }

    #[test]
    fn legacy_format_preserves_local_branch_prefixes_and_locks_without_reasons() {
        let entries = parse_list(b"worktree /project\nbare\n\nworktree /feature \nbranch refs/heads/origin/topic\nlocked\n\n", b'\n').unwrap();
        assert_eq!(
            entries,
            [
                Worktree {
                    path: "/project".into(),
                    branch: None,
                    head: None,
                    detached: false,
                    lock: None
                },
                Worktree {
                    path: "/feature ".into(),
                    branch: Some("origin/topic".into()),
                    head: None,
                    detached: false,
                    lock: Some(String::new())
                }
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_worktree_paths_remain_distinct() {
        use std::os::unix::ffi::OsStrExt;
        let entries =
            parse_list(b"worktree /project-\xff\0\0worktree /project-\xfe\0\0", 0).unwrap();
        assert_eq!(entries[0].path.as_os_str().as_bytes(), b"/project-\xff");
        assert_eq!(entries[1].path.as_os_str().as_bytes(), b"/project-\xfe");
    }

    fn initial_commit(root: &Path) -> Result<()> {
        run(git_at(root).args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "--quiet",
            "-m",
            "initial",
        ]))?;
        Ok(())
    }

    #[test]
    fn separate_git_directory_uses_actual_checkout_and_rejects_an_undiscoverable_main() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let actual = root.join("actual");
        let metadata = root.join("metadata");
        let linked = root.join("linked");
        run(git_at(&root)
            .args(["init", "--quiet", "--separate-git-dir"])
            .arg(metadata)
            .arg(&actual))?;
        initial_commit(&actual)?;
        run(git_at(&actual)
            .args(["worktree", "add", "--detach"])
            .arg(&linked))?;

        assert!(same_file::is_same_file(Repo::at(&actual)?.main, actual)?);
        assert!(
            Repo::at(&linked)
                .unwrap_err()
                .to_string()
                .contains("run from its main checkout")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn lists_worktree_on_non_utf8_branch() -> Result<()> {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        run(git_at(&root).args(["init", "--quiet"]))?;
        initial_commit(&root)?;
        let linked = root.join("linked");
        run(git_at(&root)
            .args(["worktree", "add", "--detach"])
            .arg(&linked))?;
        run(git_at(&linked)
            .args(["symbolic-ref", "HEAD"])
            .arg(OsStr::from_bytes(b"refs/heads/topic-\xff")))?;

        assert_eq!(
            Repo::at(&root)?.worktrees[0].branch.as_deref(),
            Some(OsStr::from_bytes(b"topic-\xff"))
        );
        Ok(())
    }

    #[test]
    fn unforced_git_removal_keeps_untracked_files_even_if_status_hides_them() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        run(git_at(root).args(["init", "--quiet"]))?;
        initial_commit(root)?;
        let linked = root.join("linked");
        run(git_at(root)
            .args(["worktree", "add", "--detach"])
            .arg(&linked))?;
        run(git_at(root).args(["config", "status.showUntrackedFiles", "no"]))?;
        let draft = linked.join("draft");
        fs::write(&draft, "notes")?;

        assert_eq!(changes(&linked), Changes::Dirty);
        assert!(unregister(root, &linked, false).is_err());
        assert_eq!(fs::read_to_string(draft)?, "notes");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn converts_msys_and_cygwin_drive_paths() {
        assert_eq!(normalize_git_path(Path::new("/c")), Path::new(r"C:\"));
        assert_eq!(
            normalize_git_path(Path::new("/cygdrive/d/project/path")),
            Path::new(r"D:\project\path")
        );
    }
}
