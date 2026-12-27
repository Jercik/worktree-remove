use anyhow::{Context, Result, bail, ensure};
use std::env;
use std::ffi::{OsStr, OsString};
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

impl Worktree {
    pub(crate) fn reference(&self) -> String {
        match (&self.branch, self.detached, &self.head) {
            (Some(branch), _, _) => format!("branch {}", branch.to_string_lossy()),
            (None, true, Some(head)) => format!(
                "detached HEAD @ {}",
                head.chars().take(7).collect::<String>()
            ),
            (None, true, None) => "detached HEAD".into(),
            (None, false, _) => "no branch".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Git {
    launcher: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Repo {
    pub git: Git,
    pub main: PathBuf,
    common: PathBuf,
    pub worktrees: Vec<Worktree>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Changes {
    Clean,
    Dirty,
    Unknown(String),
}

fn configured_executable() -> OsString {
    let Some(value) = env::var_os("WORKTREE_REMOVE_GIT_PATH") else {
        return "git".into();
    };
    match value.to_str().map(str::trim) {
        Some("") => "git".into(),
        Some(path) => path.into(),
        None => value,
    }
}

impl Git {
    pub(crate) fn locate() -> Result<Self> {
        let name = configured_executable();
        Self::from_executable(&name).with_context(|| {
            if name == "git" {
                "Git is required. Install Git or set WORKTREE_REMOVE_GIT_PATH to a git executable."
                    .to_owned()
            } else {
                format!(
                    "Git is required. Check WORKTREE_REMOVE_GIT_PATH ('{}') or unset it to use git from PATH.",
                    name.display()
                )
            }
        })
    }

    fn from_executable(name: &OsStr) -> Result<Self> {
        let path = which::which(name)?;
        let parent = path.parent().context("The executable has no directory")?;
        let filename = path.file_name().context("The executable has no name")?;
        let launcher = dunce::canonicalize(parent)
            .with_context(|| format!("Could not resolve Git directory '{}'", parent.display()))?
            .join(filename);
        run(Command::new(&launcher).arg("--version"))
            .with_context(|| format!("Could not run '{}' --version", launcher.display()))?;
        Ok(Self { launcher })
    }

    pub(crate) fn executable_paths(&self) -> Result<[PathBuf; 2]> {
        let resolved = dunce::canonicalize(&self.launcher).with_context(|| {
            format!(
                "Could not resolve Git executable '{}'",
                self.launcher.display()
            )
        })?;
        Ok([self.launcher.clone(), resolved])
    }

    fn at(&self, directory: &Path) -> Command {
        let mut command = Command::new(&self.launcher);
        command.arg("-C").arg(directory);
        command
    }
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
    use std::os::unix::ffi::OsStrExt;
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
        if let [letter] = drive.as_bytes()
            && letter.is_ascii_alphabetic()
        {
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

// Before Git 2.36 a newline in a path was indistinguishable from a porcelain field boundary.
fn ensure_legacy_paths_representable(common: &Path) -> Result<()> {
    ensure!(
        !common.as_os_str().as_encoded_bytes().contains(&b'\n'),
        "The common Git directory {common:?} contains a newline; listing worktrees requires Git 2.36 or later"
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
        let recorded = without_line_ending(&bytes);
        if recorded.contains(&b'\n') {
            bail!(
                "The worktree path {:?} in {gitdir:?} contains a newline; listing worktrees requires Git 2.36 or later",
                os_string_from_git(recorded)?
            );
        }
    }
    Ok(())
}

impl Git {
    fn rev_parse_path(&self, directory: &Path, option: &str) -> Result<PathBuf> {
        let output = run(self.at(directory).args(["rev-parse", option]))?;
        let value = without_line_ending(&output);
        ensure!(
            !value.is_empty(),
            "git rev-parse {option} returned an empty path"
        );
        Ok(directory.join(path_from_git(value)?))
    }

    fn main_worktree(&self, directory: &Path, common: &Path, reported: &Path) -> Result<PathBuf> {
        let admin = self.rev_parse_path(directory, "--git-dir")?;
        let probe = if same_file::is_same_file(admin, common)?
            && run(self
                .at(directory)
                .args(["rev-parse", "--is-inside-work-tree"]))?
                == b"true\n"
        {
            directory
        } else {
            reported
        };
        let main = if run(self.at(probe).args(["rev-parse", "--is-bare-repository"]))? == b"true\n"
        {
            reported.to_owned()
        } else {
            self.rev_parse_path(probe, "--show-toplevel").context(
            "Cannot identify the main worktree; for a separate Git directory, run from its main checkout",
        )?
        };
        ensure!(
            same_file::is_same_file(self.rev_parse_path(&main, "--git-dir")?, common)?,
            "Git's main worktree '{}' does not identify this repository",
            main.display()
        );
        Ok(main)
    }

    pub(crate) fn repo_at(&self, directory: &Path) -> Result<Repo> {
        let common = canonical_common(&self.rev_parse_path(directory, "--git-common-dir")?)?;

        let output = self
            .at(directory)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output()
            .context("Could not run git worktree list")?;
        let entries = if output.status.success() {
            parse_list(&output.stdout, 0)?
        } else {
            let legacy = run(self.at(directory).args(["worktree", "list", "--porcelain"]))?;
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
        Ok(Repo {
            git: self.clone(),
            main: self.main_worktree(directory, &common, &main)?,
            common,
            worktrees: entries.collect(),
        })
    }
    pub(crate) fn changes(&self, path: &Path) -> Changes {
        let status = run(self.at(path).env("GIT_OPTIONAL_LOCKS", "0").args([
            "status",
            "--porcelain",
            "--untracked-files=normal",
        ]));
        match status {
            Ok(output) if output.is_empty() => Changes::Clean,
            Ok(_) => Changes::Dirty,
            Err(error) => Changes::Unknown(format!("{error:#}")),
        }
    }
}

fn canonical_common(path: &Path) -> Result<PathBuf> {
    dunce::canonicalize(path)
        .with_context(|| format!("Cannot resolve Git common directory '{}'", path.display()))
}

impl Repo {
    pub(crate) fn common(&self) -> &Path {
        &self.common
    }

    #[cfg(test)]
    pub(crate) fn fixture(main: PathBuf, common: &Path) -> Result<Self> {
        Ok(Self {
            git: Git::locate()?,
            main,
            common: canonical_common(common)?,
            worktrees: Vec::new(),
        })
    }

    pub(crate) fn has_linked_worktree(&self, path: &Path) -> Result<bool> {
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
        if worktrees.file_name().is_none_or(|name| name != "worktrees")
            || gitdir.file_name().is_none()
        {
            return Ok(false);
        }
        let Some(owner) = worktrees.parent() else {
            return Ok(false);
        };
        match dunce::canonicalize(owner) {
            Ok(owner) => Ok(owner == self.common),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn unregister(&self, path: &Path, force: bool) -> Result<()> {
        let mut command = self.git.at(&self.main);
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
        if !path.try_exists()?
            && !self
                .git
                .repo_at(&self.main)?
                .worktrees
                .iter()
                .any(|entry| entry.path == path)
        {
            return Ok(());
        }
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolved_head_without_a_detached_marker_is_not_a_detached_checkout() {
        let entries = parse_list(
            b"worktree /project/topic\0HEAD 0000000000000000000000000000000000000000\0\0",
            0,
        )
        .unwrap();
        assert_eq!(entries[0].reference(), "no branch");
    }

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
    fn legacy_listing_names_a_common_directory_containing_a_newline() {
        let error = ensure_legacy_paths_representable(Path::new("main\nmetadata")).unwrap_err();
        assert_eq!(
            error.to_string(),
            r#"The common Git directory "main\nmetadata" contains a newline; listing worktrees requires Git 2.36 or later"#
        );
    }

    #[test]
    fn legacy_listing_names_the_entry_and_escapes_its_recorded_multiline_path() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let admin = temp.path().join("worktrees").join("special-registration");
        fs::create_dir_all(&admin)?;
        fs::write(admin.join("gitdir"), b"/feature\nname/.git\n")?;

        let message = ensure_legacy_paths_representable(temp.path())
            .unwrap_err()
            .to_string();
        assert!(message.contains(r#""/feature\nname/.git""#));
        assert!(message.contains("special-registration"));
        Ok(())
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

    fn initial_commit(git: &Git, root: &Path) -> Result<()> {
        run(git.at(root).args([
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
        let git = Git::locate()?;
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let actual = root.join("actual");
        let metadata = root.join("metadata");
        let linked = root.join("linked");
        run(git
            .at(&root)
            .args(["init", "--quiet", "--separate-git-dir"])
            .arg(metadata)
            .arg(&actual))?;
        initial_commit(&git, &actual)?;
        run(git
            .at(&actual)
            .args(["worktree", "add", "--detach"])
            .arg(&linked))?;

        assert!(same_file::is_same_file(git.repo_at(&actual)?.main, actual)?);
        assert!(
            git.repo_at(&linked)
                .unwrap_err()
                .to_string()
                .contains("run from its main checkout")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn lists_worktree_on_non_utf8_branch() -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let git = Git::locate()?;
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        run(git.at(&root).args(["init", "--quiet"]))?;
        initial_commit(&git, &root)?;
        let linked = root.join("linked");
        run(git
            .at(&root)
            .args(["worktree", "add", "--detach"])
            .arg(&linked))?;
        run(git
            .at(&linked)
            .args(["symbolic-ref", "HEAD"])
            .arg(OsStr::from_bytes(b"refs/heads/topic-\xff")))?;

        assert_eq!(
            git.repo_at(&root)?.worktrees[0].branch.as_deref(),
            Some(OsStr::from_bytes(b"topic-\xff"))
        );
        Ok(())
    }

    #[test]
    fn unforced_git_removal_keeps_untracked_files_even_if_status_hides_them() -> Result<()> {
        let git = Git::locate()?;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        run(git.at(root).args(["init", "--quiet"]))?;
        initial_commit(&git, root)?;
        let linked = root.join("linked");
        run(git
            .at(root)
            .args(["worktree", "add", "--detach"])
            .arg(&linked))?;
        run(git
            .at(root)
            .args(["config", "status.showUntrackedFiles", "no"]))?;
        let draft = linked.join("draft");
        fs::write(&draft, "notes")?;

        assert_eq!(git.changes(&linked), Changes::Dirty);
        assert!(git.repo_at(root)?.unregister(&linked, false).is_err());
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
