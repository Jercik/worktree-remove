use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use crate::git::{self, Changes, Repo, Worktree};
use anyhow::{Context, Result, bail};
use same_file::Handle;

pub(crate) struct Target {
    pub path: PathBuf,
    pub registered: bool,
    pub changes: Changes,
    pub name: String,
    pub status: &'static str,
    pub display: String,
    pub reference: Option<String>,
    entry: Option<Handle>,
}

fn open_entry(path: &Path) -> io::Result<Handle> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use nix::libc;
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_vendor = "apple")]
        let flags = libc::O_SYMLINK | libc::O_EVTONLY;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let flags = libc::O_NOFOLLOW | libc::O_PATH;
        #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
        let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        options.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    Handle::from_file(options.open(path)?)
}

fn entry_identity(path: &Path) -> Result<Option<Handle>> {
    match open_entry(path) {
        Ok(handle) => Ok(Some(handle)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("Cannot identify '{}'", path.display())),
    }
}

impl Target {
    pub(crate) fn verify_entry(&self) -> Result<bool> {
        match entry_identity(&self.path)? {
            None => Ok(false),
            Some(current) if self.entry.as_ref() == Some(&current) => Ok(true),
            Some(_) => bail!(
                "Directory entry '{}' changed since selection; refusing removal.",
                self.path.display()
            ),
        }
    }
}

fn normalized(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in dunce::simplified(path).components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => (),
            _ => result.push(component),
        }
    }
    result
}

fn name_key(name: &OsStr) -> OsString {
    #[cfg(windows)]
    {
        name.to_str()
            .map(|s| OsString::from(s.to_lowercase()))
            .unwrap_or_else(|| name.to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    name.to_owned()
}

fn path_key(path: &Path) -> PathBuf {
    name_key(normalized(path).as_os_str()).into()
}

pub(crate) fn within(path: &Path, base: &Path) -> bool {
    path.is_absolute() && base.is_absolute() && path_key(path).starts_with(path_key(base))
}

fn is_path(input: &OsStr) -> bool {
    let bytes = input.as_encoded_bytes();
    bytes.starts_with(b".")
        || bytes.starts_with(b"~/")
        || bytes.starts_with(b"~\\")
        || matches!(bytes, [b'/' | b'\\', ..] | [b'A'..=b'Z' | b'a'..=b'z', b':', b'/' | b'\\', ..])
}

fn input_path(input: &OsStr, cwd: &Path) -> Result<PathBuf> {
    let home_relative = strip_prefix(input, "~/").or_else(|| strip_prefix(input, "~\\"));
    let path = if let Some(relative) = home_relative {
        let home =
            std::env::home_dir().context("Cannot expand '~': home directory unavailable.")?;
        let mut expanded = home.into_os_string();
        expanded.push(std::path::MAIN_SEPARATOR_STR);
        expanded.push(relative);
        PathBuf::from(expanded)
    } else {
        git::normalize_git_path(Path::new(input))
    };
    Ok(cwd.join(path))
}

fn by_path<'a>(repo: &'a Repo, path: &Path) -> Option<&'a Worktree> {
    let key = path_key(path);
    repo.worktrees
        .iter()
        .find(|tree| path_key(&tree.path) == key)
}

fn strip_prefix<'a>(input: &'a OsStr, prefix: &str) -> Option<&'a OsStr> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        input
            .as_bytes()
            .strip_prefix(prefix.as_bytes())
            .map(OsStr::from_bytes)
    }
    #[cfg(not(unix))]
    {
        input.to_str()?.strip_prefix(prefix).map(OsStr::new)
    }
}

pub(crate) fn containing_worktree<'a>(repo: &'a Repo, path: &Path) -> Option<&'a Worktree> {
    repo.worktrees
        .iter()
        .filter(|tree| within(path, &tree.path))
        .max_by_key(|tree| tree.path.components().count())
}

fn resolve_parent(path: &Path) -> Result<PathBuf> {
    let Some(name) = path.file_name() else {
        return Ok(dunce::canonicalize(path)?);
    };
    let mut parent = path.parent().context("Target has no parent")?;
    let mut tail = PathBuf::from(name);
    loop {
        match dunce::canonicalize(parent) {
            Ok(physical) => return Ok(physical.join(tail)),
            Err(error) if error.kind() == ErrorKind::NotFound && parent.file_name().is_some() => {
                let ancestor = parent.parent().context("Missing ancestor has no parent")?;
                tail = parent.strip_prefix(ancestor)?.join(tail);
                parent = ancestor;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot resolve '{}'", parent.display()));
            }
        }
    }
}

fn select_path(repo: &Repo, cwd: &Path, input: &OsStr) -> Result<PathBuf> {
    let raw: PathBuf = input_path(input, cwd)?.components().collect();
    let raw = match raw
        .ancestors()
        .find(|ancestor| ancestor.components().next_back() == Some(Component::ParentDir))
    {
        Some(prefix) => dunce::canonicalize(prefix)
            .with_context(|| format!("Cannot resolve '{}'", prefix.display()))?
            .join(raw.strip_prefix(prefix)?),
        None => raw,
    };
    if let Some(tree) = by_path(repo, &raw) {
        return Ok(tree.path.clone());
    }
    let direct = entry_path(&raw)?;
    if let Some(tree) = by_path(repo, &direct) {
        return Ok(tree.path.clone());
    }
    if Path::new(input) == Path::new(".")
        && let Some(tree) = containing_worktree(repo, cwd)
    {
        let advice = below_root_advice(repo, tree, cwd)?;
        bail!("'.' is below the root of a linked worktree. {advice}");
    }
    if !directory_exists(&direct)? {
        bail!("No worktree or directory found at '{}'.", direct.display());
    }
    Ok(direct)
}

fn select_name(repo: &Repo, cwd: &Path, input: &OsStr) -> Result<PathBuf> {
    let label = input.to_string_lossy();
    let direct = input_path(input, cwd)?;
    let branch = [
        "refs/heads/",
        "refs/remotes/origin/",
        "remotes/origin/",
        "origin/",
    ]
    .into_iter()
    .find_map(|prefix| strip_prefix(input, prefix))
    .unwrap_or(input);
    if branch
        .as_encoded_bytes()
        .split(|b| matches!(b, b'/' | b'\\'))
        .any(|part| part == b"..")
    {
        bail!(
            "Input '{label}' contains '..' path segments. Pass a full path or use --interactive."
        );
    }
    for name in [input, branch] {
        if let Some(tree) = repo
            .worktrees
            .iter()
            .find(|tree| tree.branch.as_deref() == Some(name))
        {
            return Ok(tree.path.clone());
        }
    }

    let mut candidates = Vec::new();
    if let Some(parent) = repo.main.parent() {
        if !branch.is_empty() {
            let mut expected = repo.main.file_name().unwrap_or_default().to_owned();
            expected.push("-");
            expected.push(branch);
            candidates.push(parent.join(expected));
        }
        if !input
            .as_encoded_bytes()
            .iter()
            .any(|b| matches!(b, b'/' | b'\\'))
        {
            candidates.push(parent.join(input));
        }
    }
    if let Some(tree) = std::iter::once(&direct)
        .chain(&candidates)
        .find_map(|p| by_path(repo, p))
    {
        return Ok(tree.path.clone());
    }
    let basename = name_key(input);
    let mut matches = repo.worktrees.iter().filter(|tree| {
        tree.path
            .file_name()
            .is_some_and(|name| name_key(name) == basename)
    });
    if let Some(tree) = matches.next() {
        if matches.next().is_some() {
            bail!(
                "Multiple worktrees match '{label}'. Re-run with --interactive or pass a full path."
            );
        }
        return Ok(tree.path.clone());
    }
    let path = existing_candidate(&candidates, input)?;
    if by_path(repo, &path).is_none()
        && path_key(&path) != path_key(&repo.main)
        && !repo.has_linked_worktree(&path)?
    {
        bail!(
            "'{}' matches '{label}' but is not a worktree of this repository. Pass its path to remove it anyway.",
            path.display()
        );
    }
    Ok(path)
}

fn directory_exists(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(false)
        }
        Err(error) => Err(error).with_context(|| format!("Cannot inspect '{}'", path.display())),
    }
}

// Git records physical paths, but trashing a symlink must move the link itself.
fn physical_entry_path(path: &Path) -> Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => resolve_parent(path),
        Ok(_) => Ok(dunce::canonicalize(path)?),
        Err(error) if error.kind() == ErrorKind::NotFound => resolve_parent(path),
        Err(error) => Err(error.into()),
    }
}

fn entry_path(path: &Path) -> Result<PathBuf> {
    physical_entry_path(path).with_context(|| format!("Cannot resolve '{}'", path.display()))
}

fn existing_candidate(paths: &[PathBuf], input: &OsStr) -> Result<PathBuf> {
    let mut found: Option<&Path> = None;
    for path in paths {
        if directory_exists(path)? {
            if let Some(first) = found {
                bail!(
                    "Multiple directories exist for '{}': '{}' and '{}'. Pass the full path of the one to remove.",
                    input.to_string_lossy(),
                    first.display(),
                    path.display()
                );
            }
            found = Some(path);
        }
    }
    match found {
        Some(path) => entry_path(path),
        None => bail!(
            "No worktree or directory found for '{}'.",
            input.to_string_lossy()
        ),
    }
}

fn is_bare_checkout(
    repo: &Repo,
    path: &Path,
    tree: Option<&Worktree>,
    present: bool,
) -> Result<bool> {
    if tree.is_none() || path_key(&repo.main) != path_key(repo.common()) {
        return Ok(false);
    }
    let key = path_key(path);
    let first = key
        .strip_prefix(path_key(repo.common()))?
        .components()
        .next();
    if let Some(name) = first.and_then(|c| c.as_os_str().to_str())
        && matches!(
            name,
            "branches"
                | "hooks"
                | "info"
                | "logs"
                | "lost-found"
                | "modules"
                | "objects"
                | "rebase-apply"
                | "rebase-merge"
                | "refs"
                | "reftable"
                | "rr-cache"
                | "sequencer"
                | "svn"
                | "worktrees"
        )
    {
        return Ok(false);
    }
    if present {
        repo.has_linked_worktree(path)
    } else {
        Ok(true)
    }
}

// An error means the path could not be inspected; `Some` says why removing it is refused.
fn refusal(
    repo: &Repo,
    path: &Path,
    tree: Option<&Worktree>,
    present: bool,
) -> Result<Option<String>> {
    if path.parent().is_none() {
        return Ok(Some(
            "Refusing to remove a filesystem root directory.".to_owned(),
        ));
    }
    if path_key(path) == path_key(&repo.main) {
        return Ok(Some("Refusing to remove the main worktree.".to_owned()));
    }
    if within(&repo.main, path) {
        return Ok(Some(
            "Refusing to remove a directory containing the main worktree.".to_owned(),
        ));
    }
    if tree.is_none() && within(path, &repo.main) {
        return Ok(Some(
            "Refusing to remove an unregistered directory inside the main worktree.".to_owned(),
        ));
    }
    if within(repo.common(), path)
        || (within(path, repo.common()) && !is_bare_checkout(repo, path, tree, present)?)
    {
        return Ok(Some(
            "Refusing to remove the repository's Git metadata or a directory containing it."
                .to_owned(),
        ));
    }
    if let Some(locked) = repo
        .worktrees
        .iter()
        .find(|w| w.lock.is_some() && within(&w.path, path))
    {
        let suffix = locked
            .lock
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| format!(" (reason: {r})"))
            .unwrap_or_default();
        return Ok(Some(format!(
            "Refusing to remove locked worktree '{}'{}. Unlock it with 'git worktree unlock' first.",
            locked.path.display(),
            suffix
        )));
    }
    Ok(None)
}

fn check_safe(repo: &Repo, path: &Path, tree: Option<&Worktree>, present: bool) -> Result<()> {
    match refusal(repo, path, tree, present)? {
        Some(refusal) => bail!(refusal),
        None => Ok(()),
    }
}

fn below_root_advice(repo: &Repo, tree: &Worktree, directory: &Path) -> Result<String> {
    let worktree_refusal = refusal(repo, &tree.path, Some(tree), true)?;
    let directory_refusal = refusal(repo, directory, None, true)?;
    let worktree = tree.path.display();
    let directory = directory.display();
    Ok(match (worktree_refusal, directory_refusal) {
        (None, None) => format!(
            "Pass '{worktree}' to remove that worktree, or '{directory}' to move just this directory to trash."
        ),
        (None, Some(_)) => format!("Pass '{worktree}' to remove that worktree."),
        (Some(refusal), None) => {
            format!("{refusal} Pass '{directory}' to move just this directory to trash.")
        }
        (Some(refusal), Some(_)) => refusal,
    })
}

pub(crate) fn verify_registrations(repo: &Repo, cwd: &Path, targets: &[Target]) -> Result<()> {
    check_registrations(repo, &repo.git.repo_at(cwd)?, targets)
}

fn check_registrations(before: &Repo, after: &Repo, targets: &[Target]) -> Result<()> {
    if path_key(&before.main) != path_key(&after.main)
        || path_key(before.common()) != path_key(after.common())
    {
        bail!("Repository changed since selection; refusing removal.");
    }
    for target in targets {
        let registered = by_path(after, &target.path);
        check_safe(after, &target.path, registered, target.verify_entry()?)?;
        if registered != by_path(before, &target.path) {
            bail!(
                "Git registration for '{}' changed since selection; refusing removal.",
                target.path.display()
            );
        }
    }
    Ok(())
}

pub(crate) fn resolve(repo: &Repo, cwd: &Path, inputs: &[OsString]) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    for arg in inputs {
        let input = if is_path(arg) {
            arg.as_os_str()
        } else {
            arg.to_str().map(|s| OsStr::new(s.trim())).unwrap_or(arg)
        };
        if input.is_empty() {
            continue;
        }
        let explicit = is_path(input);
        let path = if explicit {
            select_path(repo, cwd, input)?
        } else {
            select_name(repo, cwd, input)?
        };
        let tree = by_path(repo, &path);
        if !seen.insert(path_key(&path)) {
            continue;
        }
        let entry = entry_identity(&path)?;
        let existed = entry.is_some();
        check_safe(repo, &path, tree, existed)?;
        if existed && !directory_exists(&path)? {
            bail!("Target '{}' is no longer a directory.", path.display());
        }
        if tree.is_some() && existed {
            let physical = entry_path(&path)?;
            if path_key(&physical) != path_key(&path) {
                bail!(
                    "Registered worktree '{}' now resolves to '{}'; refusing removal.",
                    path.display(),
                    physical.display()
                );
            }
        }
        let changes = if tree.is_some() && existed {
            repo.git.changes(&path)
        } else {
            Changes::Clean
        };
        let status = match (tree, explicit) {
            (Some(_), _) => "registered worktree",
            (None, true) => "unregistered directory",
            (None, false) => "orphaned directory",
        };
        let reference = tree.map(Worktree::reference);
        let display = if explicit {
            None
        } else {
            pathdiff::diff_paths(&path, cwd).filter(|relative| !relative.as_os_str().is_empty())
        }
        .unwrap_or_else(|| path.clone())
        .display()
        .to_string();
        let name = path
            .file_name()
            .context("Target directory has no name")?
            .to_string_lossy()
            .into_owned();
        targets.push(Target {
            path,
            registered: tree.is_some(),
            changes,
            name,
            status,
            display,
            reference,
            entry,
        });
    }
    for target in &targets {
        if let Some(ancestor) = target
            .path
            .ancestors()
            .skip(1)
            .find(|p| seen.contains(&path_key(p)))
        {
            bail!(
                "Overlapping targets '{}' and '{}'; specify only the directory you intend to remove.",
                ancestor.display(),
                target.path.display()
            );
        }
    }
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn repo(root: &Path) -> Repo {
        let common = root.join("metadata/git");
        fs::create_dir_all(&common).unwrap();
        fs::create_dir_all(root.join("app")).unwrap();
        Repo::fixture(root.join("app"), &common).unwrap()
    }

    fn worktree(path: PathBuf, branch: Option<&str>) -> Worktree {
        Worktree {
            path,
            branch: branch.map(OsString::from),
            head: Some("feadbeef12345678".to_owned()),
            detached: branch.is_none(),
            lock: None,
        }
    }

    fn resolve_one(repo: &Repo, input: &str) -> Result<Target> {
        resolve(repo, &repo.main, &[input.into()])?
            .pop()
            .context("missing target")
    }

    #[test]
    fn exact_branch_wins_over_remote_shorthand_and_only_one_prefix_is_removed() {
        let root = tempdir().unwrap();
        let mut repo = repo(root.path());
        repo.worktrees = vec![
            worktree(root.path().join("first"), Some("topic")),
            worktree(root.path().join("second"), Some("origin/topic")),
        ];
        assert_eq!(resolve_one(&repo, "origin/topic").unwrap().name, "second");
        assert_eq!(
            resolve_one(&repo, "refs/heads/origin/topic").unwrap().name,
            "second"
        );
        assert_eq!(
            resolve_one(&repo, "remotes/origin/topic").unwrap().name,
            "first"
        );
    }

    #[test]
    fn ambiguous_basename_requires_an_explicit_path() {
        let root = tempdir().unwrap();
        let mut repo = repo(root.path());
        repo.worktrees = vec![
            worktree(root.path().join("one/review"), None),
            worktree(root.path().join("two/review"), None),
        ];
        assert_eq!(
            resolve_one(&repo, "review").err().unwrap().to_string(),
            "Multiple worktrees match 'review'. Re-run with --interactive or pass a full path."
        );
    }

    #[test]
    fn matched_detached_worktree_reports_abbreviated_head() {
        let root = tempdir().unwrap();
        let mut repo = repo(root.path());
        repo.worktrees
            .push(worktree(root.path().join("app-topic"), None));
        let target = resolve_one(&repo, "topic").unwrap();
        assert_eq!(target.name, "app-topic");
        assert_eq!(target.reference.as_deref(), Some("detached HEAD @ feadbee"));
    }

    #[test]
    fn branch_like_input_cannot_escape_through_a_parent_segment() {
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        assert_eq!(
            resolve_one(&repo, r"topic\..\other")
                .err()
                .unwrap()
                .to_string(),
            r"Input 'topic\..\other' contains '..' path segments. Pass a full path or use --interactive."
        );
    }

    #[test]
    fn protects_separate_git_directory_and_its_ancestors_and_descendants() {
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        fs::create_dir_all(repo.common().join("objects")).unwrap();
        assert_eq!(
            resolve_one(&repo, "../metadata/git")
                .err()
                .unwrap()
                .to_string(),
            "Refusing to remove the repository's Git metadata or a directory containing it."
        );
        assert_eq!(
            resolve_one(&repo, "../metadata").err().unwrap().to_string(),
            "Refusing to remove the repository's Git metadata or a directory containing it."
        );
        assert_eq!(
            resolve_one(&repo, "../metadata/git/objects")
                .err()
                .unwrap()
                .to_string(),
            "Refusing to remove the repository's Git metadata or a directory containing it."
        );
    }

    #[test]
    fn protects_locked_worktree_when_target_is_its_parent() {
        let root = tempdir().unwrap();
        let root = dunce::canonicalize(root.path()).unwrap();
        let mut repo = repo(&root);
        fs::create_dir(root.join("features")).unwrap();
        let mut tree = worktree(root.join("features/locked"), None);
        tree.lock = Some("offline".to_owned());
        repo.worktrees.push(tree);
        let message = resolve_one(&repo, "../features").err().unwrap().to_string();
        assert!(message.contains("Refusing to remove locked worktree"));
        assert!(message.contains("(reason: offline)"));
    }

    #[cfg(unix)]
    #[test]
    fn explicit_path_keeps_trailing_spaces() {
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        fs::create_dir(root.path().join("topic")).unwrap();
        fs::create_dir(root.path().join("topic ")).unwrap();
        let target = resolve_one(&repo, "../topic ").unwrap();
        assert_eq!(target.name, "topic ");
    }

    #[test]
    fn refuses_a_worktree_locked_since_confirmation_was_requested() {
        let root = tempdir().unwrap();
        let mut original = repo(root.path());
        original
            .worktrees
            .push(worktree(root.path().join("feature"), Some("topic")));
        let target = resolve_one(&original, "topic").unwrap();
        let mut refreshed = repo(root.path());
        let mut locked = original.worktrees[0].clone();
        locked.lock = Some("new lock".into());
        refreshed.worktrees.push(locked);
        let reason = check_registrations(&original, &refreshed, &[target])
            .unwrap_err()
            .to_string();
        assert!(reason.contains("Refusing to remove locked worktree"));
        assert!(reason.contains("(reason: new lock)"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_registered_path_redirected_to_an_unrelated_directory() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let mut repo = repo(&root);
        let path = root.join("pool/topic");
        repo.worktrees.push(worktree(path.clone(), Some("feature")));
        fs::create_dir_all(root.join("other/topic"))?;
        std::os::unix::fs::symlink(root.join("other"), root.join("pool"))?;

        for input in [path.into_os_string(), "../pool/topic".into()] {
            let error = resolve(&repo, &repo.main, &[input])
                .err()
                .context("redirected registration was accepted")?;
            assert!(error.to_string().contains("now resolves to"), "{error:#}");
        }
        Ok(())
    }

    #[test]
    fn refuses_overlapping_batch_targets() {
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        fs::create_dir_all(root.path().join("feature/subtree")).unwrap();
        let result = resolve(
            &repo,
            &repo.main,
            &["../feature/subtree".into(), "../feature".into()],
        );
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("Overlapping targets")
        );
    }

    #[test]
    fn verifies_original_directory_but_not_its_replacement() {
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        let dir = root.path().join("feature");
        fs::create_dir(&dir).unwrap();
        let target = resolve_one(&repo, "../feature").unwrap();
        assert!(target.verify_entry().unwrap());
        fs::rename(&dir, root.path().join("moved")).unwrap();
        assert!(!target.verify_entry().unwrap());
        fs::create_dir(&dir).unwrap();
        assert!(
            target
                .verify_entry()
                .unwrap_err()
                .to_string()
                .contains("changed since selection")
        );
    }

    #[cfg(unix)]
    #[test]
    fn verifies_the_symlink_and_not_just_its_referent() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        let directory = root.path().join("elsewhere");
        fs::create_dir(&directory).unwrap();
        let shortcut = root.path().join("shortcut");
        symlink(&directory, &shortcut).unwrap();
        let target = resolve_one(&repo, "../shortcut").unwrap();
        assert!(target.verify_entry().unwrap());
        fs::remove_file(&shortcut).unwrap();
        symlink(&directory, &shortcut).unwrap();
        assert!(
            target
                .verify_entry()
                .unwrap_err()
                .to_string()
                .contains("changed since selection")
        );
    }

    #[test]
    fn containment_compares_absolute_path_components_not_string_prefixes() {
        let root = std::env::temp_dir();
        let base = root.join("project");
        assert!(within(&base.join("..notes"), &base));
        assert!(!within(&root.join("project-backup"), &base));
        assert!(!within(&base.join("../project-backup"), &base));
        assert!(!within(Path::new("relative/path"), Path::new("relative")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_containment_ignores_case_and_distinguishes_drives() {
        assert!(within(
            Path::new(r"c:\project\Topic"),
            Path::new(r"C:\PROJECT")
        ));
        assert!(!within(
            Path::new(r"D:\project\Topic"),
            Path::new(r"C:\PROJECT")
        ));
    }
}
