use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use crate::git::{self, Changes, Repo, Worktree};
use anyhow::{Context, Result, bail};
use same_file::Handle;

enum TargetKind {
    Registered,
    Unregistered,
    Orphan,
    Symlink,
}

pub(crate) enum Registration {
    Registered,
    Directory,
    Link,
}

pub(crate) struct Target {
    pub path: PathBuf,
    kind: TargetKind,
    pub changes: Changes,
    pub name: String,
    pub display: String,
    pub reference: Option<String>,
    entry: Option<Entry>,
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

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn open_parent(path: &Path) -> io::Result<Handle> {
    use nix::libc;
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(target_vendor = "apple")]
    let flags = libc::O_SEARCH;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::O_PATH | libc::O_DIRECTORY;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    Handle::from_file(file)
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
fn open_parent(path: &Path) -> io::Result<Handle> {
    Handle::from_path(path)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Link {
    path: PathBuf,
    parent: Handle,
    handle: Handle,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Symlink(Link),
    Other(Handle),
}

fn entry_identity(path: &Path) -> Result<Option<Entry>> {
    match open_entry(path) {
        Ok(handle) => {
            let metadata = handle
                .as_file()
                .metadata()
                .with_context(|| format!("Cannot inspect '{}'", path.display()))?;
            Ok(Some(if metadata.is_symlink() {
                let parent = path.parent().context("Target link has no parent")?;
                Entry::Symlink(Link {
                    path: path.to_owned(),
                    parent: open_parent(parent)
                        .with_context(|| format!("Cannot identify '{}'", parent.display()))?,
                    handle,
                })
            } else {
                Entry::Other(handle)
            }))
        }
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("Cannot identify '{}'", path.display())),
    }
}

impl Target {
    pub(crate) fn registration(&self) -> Registration {
        match self.kind {
            TargetKind::Registered => Registration::Registered,
            TargetKind::Symlink => Registration::Link,
            TargetKind::Unregistered | TargetKind::Orphan => Registration::Directory,
        }
    }

    pub(crate) fn status(&self) -> &'static str {
        match self.kind {
            TargetKind::Registered => "registered worktree",
            TargetKind::Unregistered => "unregistered directory",
            TargetKind::Orphan => "orphaned directory",
            TargetKind::Symlink => "unregistered symlink (link only)",
        }
    }

    pub(crate) fn verify_entry(&self) -> Result<Option<&Entry>> {
        self.verify_identity(entry_identity(&self.path)?.as_ref())
    }

    fn verify_identity(&self, current: Option<&Entry>) -> Result<Option<&Entry>> {
        match (current, self.entry.as_ref()) {
            (None, _) => Ok(None),
            (Some(current), Some(original)) if current == original => Ok(Some(original)),
            (Some(_), _) => bail!(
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
        SafetyCheck::new(repo).inspect(&path)?.require_safe()?;
        bail!(
            "'{}' matches '{label}' but is not a worktree of this repository. Check it for local changes yourself. To remove it anyway, preview its full path with --dry-run and omit --quiet. Check stderr before rerunning without --dry-run.",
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
                    "Multiple directories exist for '{}': '{}' and '{}'. Check the intended directory for local changes yourself. Pass the full path with --dry-run and omit --quiet. Check stderr before rerunning without --dry-run.",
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

struct Redirect<'a> {
    recorded: &'a Path,
    physical: PathBuf,
}

fn redirects(repo: &Repo) -> Result<Vec<Redirect<'_>>> {
    let mut found = Vec::new();
    for registration in &repo.worktrees {
        let recorded = &registration.path;
        let physical = match dunce::canonicalize(recorded) {
            Ok(physical) => physical,
            Err(error) if unresolved_parent(&error) => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "Cannot resolve registered worktree '{}'",
                        recorded.display()
                    )
                });
            }
        };
        if path_key(&physical) != path_key(recorded) {
            found.push(Redirect { recorded, physical });
        }
    }
    Ok(found)
}

fn path_dependencies<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<Vec<Redirect<'a>>> {
    let mut found = Vec::new();
    let mut visited = HashSet::new();
    for recorded in paths {
        let mut pending = vec![recorded.to_owned()];
        while let Some(path) = pending.pop() {
            for part in path.ancestors() {
                if part.components().next_back() == Some(Component::ParentDir) {
                    let before = part.parent().context("Parent step has no prefix")?;
                    match dunce::canonicalize(before) {
                        Ok(physical) if physical.parent().is_none() => {}
                        Ok(physical) => found.push(Redirect { recorded, physical }),
                        Err(error)
                            if unresolved_parent(&error)
                                || error.kind() == ErrorKind::PermissionDenied => {}
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("Cannot resolve '{}'", before.display()));
                        }
                    }
                    continue;
                }
                match fs::symlink_metadata(part) {
                    Ok(meta) if meta.is_symlink() => {}
                    Ok(_) => continue,
                    Err(error)
                        if unresolved_parent(&error)
                            || error.kind() == ErrorKind::PermissionDenied =>
                    {
                        continue;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("Cannot inspect '{}'", part.display()));
                    }
                }
                let physical = resolve_parent(part)?;
                if !visited.insert(physical.clone()) {
                    continue;
                }
                let parent = physical.parent().context("Link has no parent")?;
                let destination = fs::read_link(&physical)
                    .with_context(|| format!("Cannot read link '{}'", physical.display()))?;
                pending.push(parent.join(destination));
                found.push(Redirect { recorded, physical });
            }
        }
    }
    Ok(found)
}

impl Entry {
    fn removes(&self, path: &Path, dependency: &Path) -> Result<bool> {
        match self {
            Entry::Other(_) => Ok(within(dependency, path)),
            Entry::Symlink(link) => link.same_entry(dependency),
        }
    }
}

pub(crate) fn verify_git_location<'a>(
    git: &git::Git,
    targets: impl Iterator<Item = &'a Target>,
) -> Result<()> {
    let paths = git.executable_paths()?;
    let endpoints = paths.each_ref().map(PathBuf::as_path);
    let dependencies = path_dependencies(endpoints)?;
    for target in targets {
        let Some(entry) = &target.entry else { continue };
        for path in endpoints.into_iter().chain(
            dependencies
                .iter()
                .map(|dependency| dependency.physical.as_path()),
        ) {
            if entry.removes(&target.path, path)? {
                bail!(
                    "Removing '{}' would remove '{}' needed by the Git executable; set WORKTREE_REMOVE_GIT_PATH to a Git executable outside the removal targets. Use a path that does not pass through any of them.",
                    target.path.display(),
                    path.display()
                );
            }
        }
    }
    Ok(())
}

struct Candidate<'a> {
    tree: Option<&'a Worktree>,
    entry: Option<Entry>,
    refusal: Option<String>,
}

impl<'a> Candidate<'a> {
    fn require_safe(self) -> Result<(Option<&'a Worktree>, Option<Entry>)> {
        if let Some(reason) = self.refusal {
            bail!(reason);
        }
        Ok((self.tree, self.entry))
    }
}

struct SafetyCheck<'a> {
    repo: &'a Repo,
    redirects: Option<Vec<Redirect<'a>>>,
    dependencies: Option<Vec<Redirect<'a>>>,
}

impl<'a> SafetyCheck<'a> {
    fn new(repo: &'a Repo) -> Self {
        Self {
            repo,
            redirects: None,
            dependencies: None,
        }
    }

    fn redirects(&mut self) -> Result<&[Redirect<'a>]> {
        match &mut self.redirects {
            Some(known) => Ok(known),
            slot @ None => Ok(slot.insert(redirects(self.repo)?)),
        }
    }

    fn dependencies(&mut self) -> Result<&[Redirect<'a>]> {
        match &mut self.dependencies {
            Some(known) => Ok(known),
            slot @ None => Ok(slot.insert(path_dependencies(
                self.repo.worktrees.iter().map(|tree| tree.path.as_path()),
            )?)),
        }
    }

    // An error means the path could not be inspected; `Some` says why removing it is refused.
    fn refusal(
        &mut self,
        path: &Path,
        tree: Option<&Worktree>,
        entry: Option<&Entry>,
    ) -> Result<Option<String>> {
        let repo = self.repo;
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
            || (within(path, repo.common())
                && !is_bare_checkout(repo, path, tree, entry.is_some())?)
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
                "Refusing to remove locked worktree '{}'{}. To unlock it, run 'git worktree unlock <path>' with the locked worktree path shown here.",
                locked.path.display(),
                suffix
            )));
        }
        if let Some(Entry::Other(_)) = entry {
            for Redirect { recorded, physical } in self.redirects()? {
                if path_key(recorded) == path_key(path) || within(physical, path) {
                    return Ok(Some(format!(
                        "Registered worktree '{}' now resolves to '{}'; refusing removal. If you moved the checkout, run git worktree repair with its new path.",
                        recorded.display(),
                        physical.display()
                    )));
                }
            }
        }
        if let Some(Entry::Symlink(link)) = entry {
            for tree in &repo.worktrees {
                if link.same_entry(&tree.path)? {
                    return Ok(Some(format!(
                        "Registered worktree '{}' is a symlink. Refusing removal. If you moved the checkout, run git worktree repair with its new path.",
                        tree.path.display()
                    )));
                }
            }
        }
        if let Some(entry) = entry {
            for Redirect { recorded, physical } in self.dependencies()? {
                if entry.removes(path, physical)? {
                    return Ok(Some(format!(
                        "Registered worktree '{}' depends on '{}'; refusing removal. If you moved the checkout, run git worktree repair with its new path.",
                        recorded.display(),
                        physical.display()
                    )));
                }
            }
        }
        Ok(None)
    }

    fn inspect(&mut self, path: &Path) -> Result<Candidate<'a>> {
        let tree = by_path(self.repo, path);
        let entry = entry_identity(path)?;
        let refusal = self.refusal(path, tree, entry.as_ref())?;
        Ok(Candidate {
            tree,
            entry,
            refusal,
        })
    }
}

fn below_root_advice(repo: &Repo, tree: &Worktree, directory: &Path) -> Result<String> {
    let mut safety = SafetyCheck::new(repo);
    let worktree_refusal = safety.inspect(&tree.path)?.refusal;
    let directory_refusal = safety.inspect(directory)?.refusal;
    let mut advice = worktree_refusal.unwrap_or_else(|| format!("To remove the entire worktree, preview '{}' with --dry-run and omit --quiet. Check stderr. For confirmation, run worktree-remove with only that path and no options. {}", tree.path.display(), crate::ui::Cli::PROMPT_REQUIREMENTS));
    if directory_refusal.is_none() {
        advice.push_str(&format!(" To trash just this directory, check it for local changes yourself before passing '{}'.", directory.display()));
    }
    Ok(advice)
}

pub(crate) fn verify_registrations<'a>(
    repo: &Repo,
    cwd: &Path,
    targets: impl IntoIterator<Item = &'a Target>,
) -> Result<()> {
    check_registrations(repo, &repo.git.repo_at(cwd)?, targets)
}

fn unresolved_parent(error: &io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(nix::libc::ELOOP) {
        return true;
    }
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn same_parent(left: &Path, right: &Path) -> Result<bool> {
    if left == right {
        return Ok(true);
    }
    let other = match fs::metadata(right) {
        Ok(metadata) if metadata.is_dir() => metadata,
        Ok(_) => return Ok(false),
        Err(error) if unresolved_parent(&error) => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect '{}'", right.display()));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let first =
            fs::metadata(left).with_context(|| format!("Cannot inspect '{}'", left.display()))?;
        Ok(first.dev() == other.dev() && first.ino() == other.ino())
    }
    #[cfg(not(unix))]
    {
        drop(other);
        Ok(same_file::is_same_file(left, right)?)
    }
}

impl Link {
    fn same_entry(&self, other: &Path) -> Result<bool> {
        let path = self.path.as_path();
        if path_key(other) == path_key(path) {
            return Ok(true);
        }
        let parent = path.parent().context("Target link has no parent")?;
        let other_parent = other.parent().context("Other link has no parent")?;
        let name = path.file_name().context("Target link has no name")?;
        let other_name = other.file_name().context("Other link has no name")?;
        if name == other_name {
            return same_parent(parent, other_parent);
        }
        let sibling = parent.join(other_name);
        match fs::symlink_metadata(&sibling) {
            Ok(metadata) if metadata.is_symlink() => {}
            Ok(_) => return Ok(false),
            Err(error) if unresolved_parent(&error) => return Ok(false),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot inspect '{}'", sibling.display()));
            }
        };
        if open_entry(&sibling)
            .with_context(|| format!("Cannot identify '{}'", sibling.display()))?
            != self.handle
            || !same_parent(parent, other_parent)?
        {
            return Ok(false);
        }
        self.names_alias(other)
    }

    fn same_link(&self, other: &Self) -> Result<bool> {
        if self.handle != other.handle || self.parent != other.parent {
            return Ok(false);
        }
        self.names_alias(&other.path)
    }

    fn names_alias(&self, other: &Path) -> Result<bool> {
        let path = self.path.as_path();
        let parent = path.parent().context("Target link has no parent")?;
        let name = path.file_name().context("Target link has no name")?;
        let other_name = other.file_name().context("Other link has no name")?;
        if name == other_name {
            return Ok(true);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = self
                .handle
                .as_file()
                .metadata()
                .with_context(|| format!("Cannot inspect '{}'", path.display()))?;
            if metadata.nlink() == 1 {
                return Ok(true);
            }
        }
        let mut found = false;
        let mut found_other = false;
        for entry in
            fs::read_dir(parent).with_context(|| format!("Cannot list '{}'", parent.display()))?
        {
            let actual = entry?.file_name();
            found |= actual == name;
            found_other |= actual == other_name;
            if found && found_other {
                return Ok(false);
            }
        }
        bail!(
            "Cannot distinguish hard-linked symlinks '{}' and '{}'. Use the exact spelling of each link.",
            path.display(),
            other.display()
        )
    }
}

fn check_registrations<'a>(
    before: &Repo,
    after: &Repo,
    targets: impl IntoIterator<Item = &'a Target>,
) -> Result<()> {
    if path_key(&before.main) != path_key(&after.main)
        || path_key(before.common()) != path_key(after.common())
    {
        bail!("Repository changed since selection; refusing removal.");
    }
    let mut safety = SafetyCheck::new(after);
    for target in targets {
        let candidate = safety.inspect(&target.path)?;
        target.verify_identity(candidate.entry.as_ref())?;
        let (registered, _) = candidate.require_safe()?;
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
    let mut safety = SafetyCheck::new(repo);
    let mut targets: Vec<Target> = Vec::new();
    let mut seen = HashSet::new();
    'input: for arg in inputs {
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
        if !seen.insert(path_key(&path)) {
            continue;
        }
        let (tree, entry) = safety.inspect(&path)?.require_safe()?;
        let existed = entry.is_some();
        let kind = match (tree, &entry, explicit) {
            (_, Some(Entry::Symlink(link)), _) => {
                for target in &targets {
                    if let Some(Entry::Symlink(previous)) = &target.entry
                        && link.same_link(previous)?
                    {
                        continue 'input;
                    }
                }
                TargetKind::Symlink
            }
            (Some(_), _, _) => TargetKind::Registered,
            (None, _, true) => TargetKind::Unregistered,
            (None, _, false) => TargetKind::Orphan,
        };
        if existed && !directory_exists(&path)? {
            bail!("Target '{}' is no longer a directory.", path.display());
        }
        let changes = if tree.is_some() && existed {
            repo.git.changes(&path)
        } else {
            Changes::Clean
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
            kind,
            changes,
            name,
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
    #[cfg(unix)]
    fn a_parent_redirected_onto_the_selected_link_prevents_removal() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let mut repo = repo(root.path());
        let pool = root.path().join("pool");
        let other = root.path().join("other");
        fs::create_dir_all(pool.join("topic")).unwrap();
        fs::create_dir(&other).unwrap();
        symlink(&repo.main, other.join("topic")).unwrap();
        repo.worktrees
            .push(worktree(pool.join("topic"), Some("topic")));
        let target = resolve_one(&repo, "../other/topic").unwrap();
        fs::rename(&pool, root.path().join("park")).unwrap();
        symlink(&other, &pool).unwrap();
        let error = check_registrations(&repo, &repo, &[target])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("symlink") && error.contains("git worktree repair"),
            "{error}"
        );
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
        assert!(message.contains(&root.join("features/locked").display().to_string()));
        assert!(message.contains("(reason: offline)"));
        let by_name = resolve_one(&repo, "features").err().unwrap().to_string();
        assert_eq!(by_name, message);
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
    fn refuses_a_new_lock_on_a_registration_with_no_checkout() {
        let root = tempdir().unwrap();
        let mut original = repo(root.path());
        original
            .worktrees
            .push(worktree(root.path().join("feature"), Some("topic")));
        let target = resolve_one(&original, "topic").unwrap();
        assert!(!target.path.try_exists().unwrap());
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
    fn redirected_registration(input: impl FnOnce(PathBuf) -> OsString) -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let mut repo = repo(&root);
        let path = root.join("pool/topic");
        repo.worktrees.push(worktree(path.clone(), Some("feature")));
        fs::create_dir_all(root.join("other/topic"))?;
        std::os::unix::fs::symlink(root.join("other"), root.join("pool"))?;

        let error = resolve(&repo, &repo.main, &[input(path)])
            .err()
            .context("redirected registration was accepted")?;
        assert!(error.to_string().contains("now resolves to"), "{error:#}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_an_absolute_registration_redirected_through_its_parent() -> Result<()> {
        redirected_registration(PathBuf::into_os_string)
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_relative_registration_redirected_through_its_parent() -> Result<()> {
        redirected_registration(|_| "../pool/topic".into())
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
        assert!(target.verify_entry().unwrap().is_some());
        fs::rename(&dir, root.path().join("moved")).unwrap();
        assert!(target.verify_entry().unwrap().is_none());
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
    fn redirecting_the_parent_to_another_hard_link_invalidates_selection() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let repo = repo(root.path());
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        symlink(&repo.main, first.join("shortcut")).unwrap();
        fs::hard_link(first.join("shortcut"), second.join("shortcut")).unwrap();
        let target = resolve_one(&repo, "../first/shortcut").unwrap();
        fs::rename(&first, root.path().join("park")).unwrap();
        symlink(&second, &first).unwrap();
        let error = target.verify_entry().unwrap_err().to_string();
        assert!(error.contains("changed since selection"), "{error}");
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
        assert!(target.verify_entry().unwrap().is_some());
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
