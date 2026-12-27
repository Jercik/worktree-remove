use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const CLI: &str = env!("CARGO_BIN_EXE_worktree-remove");

fn isolated_cli(root: &Path) -> Command {
    isolated_command(root, CLI)
}

fn isolated_command(root: &Path, executable: &str) -> Command {
    let mut command = Command::new(executable);
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(root)
        .env_remove("CI")
        .env_remove("WORKTREE_REMOVE_GIT_PATH")
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
        .env("GIT_AUTHOR_NAME", "Example")
        .env("GIT_AUTHOR_EMAIL", "example@example.org")
        .env("GIT_COMMITTER_NAME", "Example")
        .env("GIT_COMMITTER_EMAIL", "example@example.org")
        .env("LC_ALL", "C");
    command
}

struct Repository {
    root: TempDir,
    main: PathBuf,
}

impl Repository {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("app");
        fs::create_dir(&main).unwrap();
        let repository = Self { root, main };
        repository.git(&["init", "--initial-branch=main"]);
        repository.git(&["commit", "--allow-empty", "-m", "initial"]);
        repository
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn command(&self, executable: &str) -> Command {
        let mut command = isolated_command(self.root.path(), executable);
        command.current_dir(&self.main);
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command("git")
            .args(["-c", "maintenance.auto=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn linked(&self, branch: &str, directory: &str) -> PathBuf {
        let path = self.path(directory);
        self.git(&["worktree", "add", "-b", branch, path.to_str().unwrap()]);
        path
    }

    fn cli(&self) -> Command {
        self.command(CLI)
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cli().args(args).output().unwrap()
    }

    fn worktrees(&self) -> String {
        self.git(&["worktree", "list", "--porcelain"])
    }
}

fn diagnostics(output: &Output, code: i32) -> &str {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    std::str::from_utf8(&output.stderr).unwrap()
}

#[test]
fn help_and_version_do_not_need_a_repository_or_git() {
    let empty = tempfile::tempdir().unwrap();
    let invoke = |arg: &str| {
        Command::new(CLI)
            .arg(arg)
            .current_dir(empty.path())
            .env("WORKTREE_REMOVE_GIT_PATH", empty.path().join("no-git"))
            .output()
            .unwrap()
    };
    let help = invoke("--help");
    assert!(help.status.success(), "{help:?}");
    assert!(help.stderr.is_empty(), "{help:?}");
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--dry-run")
    );

    let version = invoke("-V");
    assert!(version.status.success(), "{version:?}");
    assert!(version.stderr.is_empty(), "{version:?}");
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim_end(),
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn a_missing_git_path_reports_the_lookup_error() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("no-git");
    let cause = which::which(&missing).unwrap_err();
    let result = isolated_cli(root.path())
        .env("WORKTREE_REMOVE_GIT_PATH", &missing)
        .args(["--yes", "topic"])
        .output()
        .unwrap();
    let stderr = diagnostics(&result, 1);
    assert!(
        stderr.contains("Check WORKTREE_REMOVE_GIT_PATH"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&missing.display().to_string()) && stderr.contains(&cause.to_string()),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn version_exits_with_the_closed_pipe_status_when_its_reader_is_gone() {
    assert_closed_pipe("--version");
}

#[cfg(unix)]
fn assert_closed_pipe(flag: &str) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let result = Command::new(CLI).arg(flag).stdout(writer).output().unwrap();
    assert_eq!(diagnostics(&result, 141), "");
}

#[test]
fn missing_target_and_redirected_interactive_selection_are_not_authorization() {
    let root = tempfile::tempdir().unwrap();
    let missing = isolated_cli(root.path()).arg("--yes").output().unwrap();
    assert!(diagnostics(&missing, 1).to_lowercase().contains("target"));

    let disabled = isolated_cli(root.path())
        .args(["--interactive", "--yes"])
        .output()
        .unwrap();
    let stderr = diagnostics(&disabled, 1);
    assert!(stderr.contains("terminal on stdin and stderr"), "{stderr}");
}

#[test]
fn dot_below_a_linked_root_does_not_remove_either_directory() {
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let nested = linked.join("src");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("draft"), "unsaved work").unwrap();

    let result = repo
        .cli()
        .current_dir(&nested)
        .args(["--yes", "."])
        .output()
        .unwrap();
    let stderr = diagnostics(&result, 1);
    assert!(
        stderr.contains("below the root of a linked worktree")
            && stderr.contains("the entire worktree")
            && stderr.contains("only that path and no options")
            && stderr.contains("terminal for stdin and stderr")
            && stderr.contains("unset CI")
            && stderr.contains("Check stderr"),
        "{stderr}"
    );
    assert!(
        stderr.contains("check it for local changes yourself"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(nested.join("draft")).unwrap(),
        "unsaved work"
    );
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
}

#[test]
fn dot_inside_the_main_worktree_does_not_suggest_a_refused_removal() {
    let repo = Repository::new();
    let linked = repo.linked("topic", "app/.worktrees/topic");
    let nested = linked.join("src");
    fs::create_dir(&nested).unwrap();

    let result = repo
        .cli()
        .current_dir(&nested)
        .args(["--yes", "."])
        .output()
        .unwrap();
    let stderr = diagnostics(&result, 1);
    let linked = dunce::canonicalize(linked).unwrap();
    assert!(
        stderr.contains(&format!("preview '{}' with --dry-run", linked.display())),
        "{stderr}"
    );
    assert!(!stderr.contains("just this directory"), "{stderr}");
}

#[test]
fn dot_below_a_locked_worktree_does_not_suggest_removing_it() {
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let nested = linked.join("src");
    fs::create_dir(&nested).unwrap();
    repo.git(&["worktree", "lock", "../topic"]);

    let result = repo
        .cli()
        .current_dir(&nested)
        .args(["--yes", "."])
        .output()
        .unwrap();
    let stderr = diagnostics(&result, 1);
    let nested = dunce::canonicalize(nested).unwrap();
    assert!(stderr.contains("git worktree unlock"), "{stderr}");
    assert!(
        stderr.contains("just this directory")
            && stderr.contains("check it for local changes yourself")
            && stderr.contains(&format!("before passing '{}'", nested.display())),
        "{stderr}"
    );
    assert!(!stderr.contains("the entire worktree"), "{stderr}");
}

#[test]
fn preview_deduplicates_a_branch_alias_and_path_and_keeps_untracked_changes() {
    let repo = Repository::new();
    let linked = repo.linked("feature/topic", "topic checkout");
    repo.git(&["config", "status.showUntrackedFiles", "no"]);
    fs::write(linked.join("draft"), "unsaved work").unwrap();

    let preview = repo.run(&["--dry-run", "origin/feature/topic", "../topic checkout"]);
    let stderr = diagnostics(&preview, 0);
    assert!(stderr.contains("uncommitted changes"), "{stderr}");
    assert!(stderr.contains("topic checkout"), "{stderr}");
    assert_eq!(stderr.matches("Would unregister").count(), 1, "{stderr}");
    assert_eq!(
        fs::read_to_string(linked.join("draft")).unwrap(),
        "unsaved work"
    );
    assert!(
        repo.worktrees()
            .contains("branch refs/heads/feature/topic\n")
    );
}

#[test]
fn a_status_failure_is_not_a_clean_worktree() {
    let repo = Repository::new();
    repo.linked("topic", "unreadable");
    let index = repo.git(&[
        "-C",
        "../unreadable",
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "index",
    ]);
    fs::write(index.trim_end(), "not an index").unwrap();

    let removal = repo.run(&["topic"]);
    let stderr = diagnostics(&removal, 1);
    assert!(
        stderr.replace('\\', "/").contains("../unreadable"),
        "{stderr}"
    );
    assert!(stderr.contains("uncommitted changes"), "{stderr}");
    assert!(stderr.to_lowercase().contains("index"), "{stderr}");
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
}

#[test]
fn dirty_batch_refuses_before_final_confirmation_when_stdin_is_redirected() {
    let repo = Repository::new();
    let first = repo.linked("first", "first");
    let second = repo.linked("second", "second");
    fs::write(first.join("draft"), "private notes").unwrap();

    let result = repo.run(&["first", "second"]);
    let stderr = diagnostics(&result, 1);
    assert!(
        stderr
            .replace('\\', "/")
            .contains("1 worktree has uncommitted changes: ../first"),
        "{stderr}"
    );
    assert!(!stderr.contains("Confirmation required."), "{stderr}");
    let (advice, _) = stderr.split_once("Use --yes").unwrap();
    assert!(
        advice.contains("Preview all targets together with --dry-run"),
        "{stderr}"
    );
    assert!(advice.contains("retry a registered worktree alone, --yes permits permanent deletion by Git if trash fails"), "{stderr}");
    assert!(!stderr.contains("--force"), "{stderr}");
    let aliases = repo.run(&["--quiet", "first", "../first"]);
    let retry = diagnostics(&aliases, 1);
    assert!(
        retry.contains("--yes also permits permanent deletion by Git")
            && retry.contains("omit --quiet"),
        "{retry}"
    );
    assert!(!stderr.contains("[y/N]"), "{stderr}");
    assert_eq!(
        fs::read_to_string(first.join("draft")).unwrap(),
        "private notes"
    );
    assert!(second.join(".git").is_file());
}

#[test]
fn force_does_not_authorize_final_confirmation() {
    let repo = Repository::new();
    let first = repo.linked("first", "first");
    let second = repo.linked("second", "second");
    fs::write(first.join("draft"), "keep me").unwrap();

    let result = repo.run(&["--force", "--no-interactive", "first", "second"]);
    let stderr = diagnostics(&result, 1);
    assert!(
        stderr.contains("Confirmation required.")
            && stderr.contains("--yes")
            && stderr.contains("permanently"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(first.join("draft")).unwrap(), "keep me");
    assert!(second.join(".git").is_file());
    let worktrees = repo.worktrees();
    assert!(worktrees.contains("branch refs/heads/first\n"));
    assert!(worktrees.contains("branch refs/heads/second\n"));
}

#[test]
fn a_locked_target_rejects_the_whole_batch_even_with_force_and_yes() {
    let repo = Repository::new();
    let absent = repo.linked("absent", "absent");
    fs::remove_dir_all(absent).unwrap();
    let locked = repo.linked("locked", "locked");
    repo.git(&[
        "worktree",
        "lock",
        "--reason",
        "offline backup",
        "../locked",
    ]);

    let result = repo.run(&["--force", "--yes", "--quiet", "absent", "locked"]);
    let stderr = diagnostics(&result, 1);
    assert!(stderr.contains("offline backup"), "{stderr}");
    assert!(stderr.contains("git worktree unlock <path>"), "{stderr}");
    assert!(locked.join(".git").is_file());
    let worktrees = repo.worktrees();
    assert!(worktrees.contains("branch refs/heads/absent\n"));
    assert!(
        worktrees.contains("branch refs/heads/locked\nlocked offline backup\n"),
        "{worktrees}"
    );
}

#[test]
fn removing_a_missing_worktree_leaves_its_branch_and_other_stale_entries() {
    let repo = Repository::new();
    let absent = repo.linked("topic", "worktree missing");
    let unrelated = repo.linked("unrelated", "unrelated");
    fs::remove_dir_all(absent).unwrap();
    fs::remove_dir_all(unrelated).unwrap();

    let result = repo.run(&["--yes", "topic"]);
    assert_eq!(diagnostics(&result, 0), "");
    let worktrees = repo.worktrees();
    assert!(
        !worktrees.contains("branch refs/heads/topic\n"),
        "{worktrees}"
    );
    assert!(
        worktrees.contains("branch refs/heads/unrelated\n"),
        "{worktrees}"
    );
    repo.git(&["show-ref", "--verify", "refs/heads/topic"]);
}

#[test]
fn a_named_orphan_must_belong_to_this_repository_but_explicit_paths_need_not() {
    let repo = Repository::new();
    let linked = repo.linked("topic", "app-topic");
    let parked = repo.path("parked");
    fs::rename(&linked, &parked).unwrap();
    repo.git(&["worktree", "prune", "--expire=now"]);
    fs::rename(&parked, &linked).unwrap();
    repo.git(&["init", "../other"]);

    let own = repo.run(&["--dry-run", "topic"]);
    let stderr = diagnostics(&own, 0);
    assert!(
        stderr.contains("orphaned directory 'app-topic'"),
        "{stderr}"
    );
    assert!(!stderr.contains("Would unregister"), "{stderr}");

    let retry = repo.run(&["--no-interactive", "topic"]);
    assert!(
        diagnostics(&retry, 1)
            .contains("Check targets labeled 'orphaned directory' for local changes")
    );

    let by_name = repo.run(&["--dry-run", "other"]);
    assert!(diagnostics(&by_name, 1).contains("not a worktree"));
    let by_path = repo.run(&["--dry-run", "topic", "../other"]);
    let stderr = diagnostics(&by_path, 0);
    assert!(stderr.contains("Would remove 2 of 2 targets."));
    assert!(stderr.contains("unregistered directory 'other'"));
}

#[test]
fn a_foreign_linked_worktree_is_not_a_named_orphan_of_this_repository() {
    let repo = Repository::new();
    repo.git(&["init", "../other"]);
    repo.git(&["-C", "../other", "commit", "--allow-empty", "-m", "initial"]);
    repo.git(&[
        "-C",
        "../other",
        "worktree",
        "add",
        "-b",
        "topic",
        "../app-topic",
    ]);
    let foreign = repo.path("app-topic");
    let parked = repo.path("parked");
    fs::rename(&foreign, &parked).unwrap();
    repo.git(&["-C", "../other", "worktree", "prune", "--expire=now"]);
    fs::rename(&parked, &foreign).unwrap();

    let result = repo.run(&["--dry-run", "topic"]);
    let stderr = diagnostics(&result, 1);
    assert!(stderr.contains("app-topic"), "{stderr}");
    assert!(stderr.contains("not a worktree"), "{stderr}");
    assert!(
        stderr.contains("local changes yourself")
            && stderr.contains("--dry-run")
            && stderr.contains("omit --quiet"),
        "{stderr}"
    );
    assert!(foreign.join(".git").is_file());
}

#[test]
fn ambiguous_unregistered_directories_require_a_path_not_the_picker() {
    let repo = Repository::new();
    fs::create_dir(repo.path("app-draft")).unwrap();
    fs::create_dir(repo.path("draft")).unwrap();
    let output = repo.run(&["--dry-run", "draft"]);
    let stderr = diagnostics(&output, 1);
    assert!(stderr.contains("Pass the full path"), "{stderr}");
    assert!(
        stderr.contains("local changes yourself")
            && stderr.contains("--dry-run")
            && stderr.contains("omit --quiet"),
        "{stderr}"
    );
    assert!(!stderr.contains("--interactive"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn deleted_working_directory_names_the_directory_problem() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("gone");
    fs::create_dir(&directory).unwrap();
    let output = isolated_command(root.path(), "sh")
        .current_dir(&directory)
        .args([
            "-c",
            r#"rmdir ../gone && exec "$@""#,
            "sh",
            CLI,
            "--dry-run",
            ".",
        ])
        .output()
        .unwrap();
    let stderr = diagnostics(&output, 1);
    assert!(
        stderr.contains("Cannot determine the current directory"),
        "{stderr}"
    );
}

#[test]
fn an_ambiguous_basename_does_not_guess_between_detached_worktrees() {
    let repo = Repository::new();
    repo.git(&["worktree", "add", "--detach", "../one/build"]);
    repo.git(&["worktree", "add", "--detach", "../two/build"]);
    let ambiguous = repo.run(&["--dry-run", "build"]);
    let stderr = diagnostics(&ambiguous, 1);
    assert!(
        stderr.contains(
            "Multiple worktrees match 'build'. Re-run with --interactive or pass a full path."
        ),
        "{stderr}"
    );

    let by_path = repo.run(&["--dry-run", "../two/build"]);
    let stderr = diagnostics(&by_path, 0).replace('\\', "/");
    assert!(stderr.contains("two/build"), "{stderr}");
    assert!(!stderr.contains("one/build"), "{stderr}");
}

#[test]
fn a_preview_from_inside_the_target_warns_without_changing_it() {
    let repo = Repository::new();
    let target = repo.linked("topic", "worktree");
    let result = repo
        .cli()
        .current_dir(&target)
        .args(["--dry-run", "."])
        .output()
        .unwrap();
    let stderr = diagnostics(&result, 0).replace('\\', "/");
    let main = dunce::canonicalize(&repo.main).unwrap();
    let destination = main.display().to_string().replace('\\', "/");
    assert!(
        stderr.contains(&format!(
            "Current directory is inside '{}'",
            dunce::canonicalize(&target)
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("Switch it to '{destination}'")),
        "{stderr}"
    );
    assert!(target.join(".git").is_file());
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
}

#[cfg(unix)]
#[test]
fn a_link_at_the_registered_path_cannot_authorize_unregistering_the_moved_checkout() {
    let repo = moved_checkout_with_link("topic");
    let original = repo.path("topic");
    let result = repo.run(&["--dry-run", "--force", "--yes", "../topic"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("symlink") && error.contains("git worktree repair"),
        "{error}"
    );
    assert!(original.is_symlink());
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
    assert_eq!(
        repo.git(&["-C", "../moved", "branch", "--show-current"])
            .trim(),
        "topic"
    );
}

#[cfg(unix)]
fn moved_checkout_with_link(path: &str) -> Repository {
    let repo = Repository::new();
    let original = repo.linked("topic", path);
    let moved = repo.path("moved");
    fs::rename(&original, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &original).unwrap();
    repo
}

#[cfg(unix)]
#[test]
#[ignore = "requires a case-insensitive temporary directory"]
fn an_alias_of_a_registered_link_is_refused_on_case_insensitive_volumes() {
    let repo = moved_checkout_with_link("topic");
    assert!(
        repo.path("Topic").is_symlink(),
        "Set TMPDIR to a case-insensitive directory"
    );
    let result = repo.run(&["--dry-run", "../Topic"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("symlink") && error.contains("git worktree repair"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires a case-sensitive temporary directory"]
fn separate_links_are_independent_on_case_sensitive_volumes() {
    let repo = moved_checkout_with_link("topic");
    assert!(
        !repo.path("Topic").try_exists().unwrap(),
        "Set TMPDIR to a case-sensitive directory"
    );
    std::os::unix::fs::symlink(repo.path("moved"), repo.path("Topic")).unwrap();
    let result = repo.run(&["--dry-run", "../Topic"]);
    assert!(diagnostics(&result, 0).contains("unregistered symlink (link only)"));
}

#[cfg(unix)]
#[test]
fn another_hard_link_to_a_registered_symlink_is_independent() {
    let repo = moved_checkout_with_link("topic");
    fs::hard_link(repo.path("topic"), repo.path("shortcut")).unwrap();
    let result = repo.run(&["--dry-run", "../shortcut"]);
    assert!(diagnostics(&result, 0).contains("unregistered symlink (link only)"));
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
#[test]
#[ignore = "requires an unprivileged user without permission overrides"]
fn previewing_a_shortcut_needs_no_directory_listing() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repository::new();
    let parent = repo.path("pool");
    fs::create_dir(&parent).unwrap();
    let shortcut = parent.join("shortcut");
    std::os::unix::fs::symlink(repo.path("app"), &shortcut).unwrap();
    let original = fs::metadata(&parent).unwrap().permissions();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o300)).unwrap();
    let listing = fs::read_dir(&parent);
    let result = repo.run(&["--dry-run", shortcut.to_str().unwrap()]);
    fs::set_permissions(parent, original).unwrap();
    assert_eq!(
        listing.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(diagnostics(&result, 0).contains("unregistered symlink (link only)"));
}

#[cfg(unix)]
fn checkout_with_shortcut() -> Repository {
    let repo = Repository::new();
    repo.linked("topic", "pool/sub/topic");
    std::os::unix::fs::symlink(repo.path("app"), repo.path("shortcut")).unwrap();
    repo
}

#[cfg(unix)]
#[test]
fn a_loop_in_a_registration_with_the_same_basename_does_not_block_a_shortcut() {
    let repo = Repository::new();
    repo.linked("topic", "pool/sub/topic");
    std::os::unix::fs::symlink(repo.path("app"), repo.path("topic")).unwrap();
    fs::rename(repo.path("pool"), repo.path("park")).unwrap();
    std::os::unix::fs::symlink("pool", repo.path("pool")).unwrap();
    let result = repo.run(&["--dry-run", "../topic"]);
    assert!(diagnostics(&result, 0).contains("unregistered symlink (link only)"));
}

#[cfg(unix)]
#[test]
#[ignore = "requires an unprivileged user without permission overrides"]
fn a_different_basename_needs_no_access_to_the_registered_parent() {
    use std::os::unix::fs::PermissionsExt;
    let repo = checkout_with_shortcut();
    let parent = repo.path("pool");
    let original = fs::metadata(&parent).unwrap().permissions();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o400)).unwrap();
    let access = fs::symlink_metadata(repo.path("pool/sub"));
    let result = repo.run(&["--dry-run", "../shortcut"]);
    fs::set_permissions(parent, original).unwrap();
    assert_eq!(
        access.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(diagnostics(&result, 0).contains("unregistered symlink (link only)"));
}

#[cfg(unix)]
#[test]
#[ignore = "requires a case-insensitive temporary directory"]
fn a_case_alias_of_a_shortcut_produces_one_move() {
    let repo = checkout_with_shortcut();
    assert!(
        repo.path("Shortcut").is_symlink(),
        "Set TMPDIR to a case-insensitive directory"
    );
    let result = repo.run(&["--dry-run", "../shortcut", "../Shortcut"]);
    let preview = diagnostics(&result, 0);
    assert_eq!(preview.matches("Would move").count(), 1, "{preview}");
}

#[cfg(unix)]
#[test]
#[ignore = "requires a case-insensitive temporary directory"]
fn a_case_alias_of_a_hard_link_does_not_silently_drop_a_target() {
    let repo = checkout_with_shortcut();
    fs::hard_link(repo.path("shortcut"), repo.path("another")).unwrap();
    assert!(repo.path("Shortcut").is_symlink());
    let result = repo.run(&["--dry-run", "../Shortcut", "../another"]);
    let error = diagnostics(&result, 1);
    assert!(error.contains("exact spelling"), "{error}");
}

#[cfg(unix)]
#[test]
fn hard_linked_shortcut_names_produce_separate_moves() {
    let repo = checkout_with_shortcut();
    fs::hard_link(repo.path("shortcut"), repo.path("another")).unwrap();
    let result = repo.run(&["--dry-run", "../shortcut", "../another"]);
    let preview = diagnostics(&result, 0);
    assert_eq!(preview.matches("Would move").count(), 2, "{preview}");
    let root = dunce::canonicalize(repo.root.path()).unwrap();
    let shortcut = root.join("shortcut");
    let other = root.join("another");
    assert!(
        preview.contains(&format!("Would move '{}' to trash.", shortcut.display())),
        "{preview}"
    );
    assert!(
        preview.contains(&format!("Would move '{}' to trash.", other.display())),
        "{preview}"
    );
    assert!(!preview.contains("Would unregister"), "{preview}");
}

#[cfg(unix)]
fn checkout_through_redirected_parent() -> Repository {
    let repo = Repository::new();
    repo.linked("topic", "pool/topic");
    repo.git(&["worktree", "lock", "--reason", "offline", "../pool/topic"]);
    fs::rename(repo.path("pool"), repo.path("other")).unwrap();
    std::os::unix::fs::symlink(repo.path("other"), repo.path("pool")).unwrap();
    repo
}

#[cfg(unix)]
#[test]
fn the_physical_path_cannot_bypass_a_redirected_registration() {
    let repo = checkout_through_redirected_parent();
    let result = repo.run(&["--dry-run", "--force", "--yes", "../other/topic"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("pool/topic") && error.contains("git worktree repair"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn the_physical_parent_cannot_hide_a_locked_checkout() {
    let repo = checkout_through_redirected_parent();
    let result = repo.run(&["--dry-run", "../other"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("pool/topic") && error.contains("git worktree repair"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn a_locked_registration_protects_intermediate_links_and_their_parents() {
    use std::os::unix::fs::symlink;
    let repo = Repository::new();
    let original = repo.linked("topic", "topic");
    repo.git(&["worktree", "lock", "../topic"]);
    fs::rename(&original, repo.path("actual")).unwrap();
    fs::create_dir(repo.path("bridge")).unwrap();
    symlink("../actual", repo.path("bridge/link")).unwrap();
    symlink("bridge/link", original).unwrap();
    symlink("actual", repo.path("shortcut")).unwrap();
    let parent = repo.run(&["--dry-run", "../bridge"]);
    let link = repo.run(&["--dry-run", "../bridge/link"]);
    let shortcut = repo.run(&["--dry-run", "../shortcut"]);
    for result in [&parent, &link] {
        let error = diagnostics(result, 1);
        assert!(
            error.contains("topic") && error.contains("git worktree repair"),
            "{error}"
        );
    }
    assert!(diagnostics(&shortcut, 0).contains("link only"));
}

#[cfg(unix)]
#[test]
fn a_parent_step_in_a_locked_link_still_requires_the_preceding_directory() {
    let repo = Repository::new();
    let original = repo.linked("topic", "topic");
    repo.git(&["worktree", "lock", "../topic"]);
    fs::rename(&original, repo.path("actual")).unwrap();
    fs::create_dir(repo.path("bridge")).unwrap();
    std::os::unix::fs::symlink("bridge/../actual", &original).unwrap();
    assert!(original.join(".git").is_file());
    let result = repo.run(&["--dry-run", "../bridge"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("bridge") && error.contains("git worktree repair"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn the_physical_parent_of_a_locked_link_cannot_be_trashed() {
    let repo = moved_checkout_with_link("pool/topic");
    repo.git(&["worktree", "lock", "../pool/topic"]);
    fs::rename(repo.path("pool"), repo.path("other")).unwrap();
    std::os::unix::fs::symlink(repo.path("other"), repo.path("pool")).unwrap();
    let result = repo.run(&["--dry-run", "../other"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("pool/topic") && error.contains("git worktree repair"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn a_redirected_parent_cannot_hide_a_registered_link() {
    let repo = moved_checkout_with_link("pool/topic");
    fs::rename(repo.path("pool"), repo.path("other")).unwrap();
    std::os::unix::fs::symlink(repo.path("other"), repo.path("pool")).unwrap();
    let result = repo.run(&["--dry-run", "../other/topic"]);
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("symlink") && error.contains("git worktree repair"),
        "{error}"
    );
}

#[test]
fn mixed_retry_advice_requires_inspecting_unregistered_directories() {
    let repo = Repository::new();
    repo.linked("topic", "topic");
    fs::create_dir(repo.path("other")).unwrap();
    fs::create_dir(repo.path("third")).unwrap();
    let result = repo.run(&["--no-interactive", "topic", "../other", "../third"]);
    let error = diagnostics(&result, 1);
    let (before_approval, _) = error.split_once("Use --yes").unwrap();
    assert!(
        before_approval
            .contains("Check targets labeled 'unregistered directory' for local changes"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn follows_a_symlinked_parent_but_never_follows_the_final_symlink() {
    use std::os::unix::fs::symlink;

    let repo = Repository::new();
    let target = repo.linked("topic", "topic");
    symlink(&target, repo.path("shortcut")).unwrap();
    symlink(repo.root.path(), repo.path("alias")).unwrap();

    let parent = repo.run(&["--dry-run", "../alias/topic"]);
    assert!(diagnostics(&parent, 0).contains("Would unregister"));
    let final_link = repo.run(&["--dry-run", "../alias/shortcut"]);
    let stderr = diagnostics(&final_link, 0);
    assert!(
        stderr.contains("unregistered symlink (link only) 'shortcut'"),
        "{stderr}"
    );
    assert!(!stderr.contains("Would unregister"), "{stderr}");

    let main_alias = repo.run(&["--dry-run", "../alias/app"]);
    assert!(diagnostics(&main_alias, 1).contains("main worktree"));

    fs::remove_dir_all(&target).unwrap();
    let missing = repo.run(&["--dry-run", "../alias/topic"]);
    let stderr = diagnostics(&missing, 0);
    assert!(stderr.contains("Would unregister"), "{stderr}");
    assert!(!stderr.contains("Would move"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn parent_steps_use_the_directory_reached_through_a_symlink() {
    use std::os::unix::fs::symlink;

    let repo = Repository::new();
    repo.linked("unrelated", "topic");
    fs::create_dir_all(repo.path("elsewhere/nested")).unwrap();
    fs::create_dir(repo.path("elsewhere/topic")).unwrap();
    symlink(repo.path("elsewhere/nested"), repo.path("alias")).unwrap();

    let preview = repo.run(&["--dry-run", "../alias/../topic"]);
    let stderr = diagnostics(&preview, 0);
    assert!(stderr.contains("elsewhere/topic"), "{stderr}");
    assert!(!stderr.contains("Would unregister"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn assumed_consent_does_not_override_a_lock_added_during_selection() {
    let repo = Repository::new();
    let target = repo.linked("topic", "topic");
    let launcher = repo.path("fixture-git");
    write_launcher(
        &launcher,
        r#"for arg in "$@"; do
    if [ "$arg" = status ]; then
        git worktree lock --reason "held after selection" "$HOME/topic" || exit 1
        break
    fi
done
exec git "$@"
"#,
    );
    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", launcher)
        .args(["--yes", "topic"])
        .output()
        .unwrap();
    assert!(target.join(".git").is_file());
    assert!(repo.worktrees().contains("locked held after selection"));
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("Refusing to remove locked worktree")
            && error.contains("(reason: held after selection)"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_git_probe_reports_the_diagnostic_from_the_launcher() {
    let root = tempfile::tempdir().unwrap();
    let launcher = root.path().join("fixture-git");
    write_launcher(
        &launcher,
        "[ \"$1\" = --version ] || exit 77\necho missing-runtime >&2\nexit 1\n",
    );
    let result = isolated_cli(root.path())
        .env("WORKTREE_REMOVE_GIT_PATH", launcher)
        .args(["--yes", "topic"])
        .output()
        .unwrap();
    let stderr = diagnostics(&result, 1);
    assert!(
        stderr.contains("Check WORKTREE_REMOVE_GIT_PATH"),
        "{stderr}"
    );
    assert!(stderr.contains("fixture-git' --version"), "{stderr}");
    assert!(stderr.contains("missing-runtime"), "{stderr}");
}

#[cfg(unix)]
fn write_launcher(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn write_git_wrapper(path: &Path) {
    write_launcher(path, "exec git \"$@\"\n");
}

#[cfg(unix)]
#[test]
fn git_launcher_keeps_its_invocation_name_and_blocks_removal_of_its_worktree() {
    use std::os::unix::fs::symlink;
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let dispatcher = repo.path("dispatcher");
    write_launcher(
        &dispatcher,
        "[ \"${0##*/}\" = fixture-git ] || exit 77\nexec git \"$@\"\n",
    );
    let launcher = linked.join("fixture-git");
    symlink(&dispatcher, &launcher).unwrap();
    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", &launcher)
        .args(["--yes", "topic"])
        .output()
        .unwrap();
    assert!(diagnostics(&result, 1).contains("outside the removal targets"));
    assert!(launcher.is_symlink());
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));

    let outside = repo.path("fixture-git");
    symlink(&dispatcher, &outside).unwrap();
    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", outside)
        .args(["--dry-run", "topic"])
        .output()
        .unwrap();
    assert!(diagnostics(&result, 0).contains("Would unregister"));
}

#[cfg(unix)]
#[test]
fn a_launcher_cannot_depend_on_a_link_inside_the_checkout_being_removed() {
    use std::os::unix::fs::symlink;
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let launcher = repo.path("launcher");
    symlink(which::which("git").unwrap(), linked.join("driver")).unwrap();
    symlink("topic/driver", &launcher).unwrap();
    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", launcher)
        .args(["--dry-run", "topic"])
        .output()
        .unwrap();
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("driver") && error.contains("outside the removal targets"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn launcher_dependencies_are_checked_again_after_selection() {
    use std::os::unix::fs::symlink;
    let repo = Repository::new();
    let target = repo.linked("topic", "topic");
    let launcher = repo.path("launcher");
    let initial = repo.path("initial");
    write_launcher(
        &initial,
        r#"set -eu
case " $* " in
    *" status "*) touch "$HOME/selected" ;;
    *" worktree list "*)
        if [ -f "$HOME/selected" ]; then
            ln -sf topic/driver "$HOME/launcher"
        fi ;;
esac
exec git "$@"
"#,
    );
    symlink(&initial, &launcher).unwrap();
    write_git_wrapper(&target.join("driver"));
    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", &launcher)
        .args(["--dry-run", "topic"])
        .output()
        .unwrap();
    assert_eq!(fs::read_link(launcher).unwrap(), Path::new("topic/driver"));
    let error = diagnostics(&result, 1);
    assert!(
        error.contains("driver") && error.contains("outside the removal targets"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn a_launcher_on_path_cannot_remove_the_git_executable_it_points_to() {
    use std::os::unix::fs::symlink;

    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let wrapper = linked.join("driver");
    write_git_wrapper(&wrapper);
    let launchers = repo.path("bin");
    fs::create_dir(&launchers).unwrap();
    symlink(&wrapper, launchers.join("fixture-git")).unwrap();
    let search = env::join_paths(
        std::iter::once(launchers).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();

    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", "fixture-git")
        .env("PATH", search)
        .args(["--no-interactive", "topic"])
        .output()
        .unwrap();
    assert!(diagnostics(&result, 1).contains("outside the removal targets"));
    assert!(wrapper.is_file());
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
}

#[cfg(target_os = "linux")]
mod freedesktop_trash {
    use super::*;

    fn block_trash(repo: &Repository) {
        fs::create_dir(repo.path("data")).unwrap();
        fs::write(repo.path("data/Trash"), "not a directory").unwrap();
    }

    #[test]
    fn relative_git_path_survives_switching_out_of_the_selected_worktree() {
        let repo = Repository::new();
        let tools = repo.path("tools");
        fs::create_dir(&tools).unwrap();
        write_git_wrapper(&tools.join("fixture-git"));
        fs::create_dir(repo.path("linked")).unwrap();
        let target = repo.linked("topic", "linked/topic");
        fs::create_dir(repo.path("data")).unwrap();

        let result = repo
            .cli()
            .current_dir(&target)
            .env("WORKTREE_REMOVE_GIT_PATH", "../../tools/fixture-git")
            .args(["--yes", "."])
            .output()
            .unwrap();
        diagnostics(&result, 0);
        assert!(repo.path("data/Trash/files/topic/.git").is_file());
        assert!(!repo.worktrees().contains("branch refs/heads/topic\n"));
    }

    #[test]
    fn an_unwritable_dirty_worktree_warning_stops_removal() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        fs::write(target.join("draft"), "keep").unwrap();
        fs::create_dir(repo.path("data")).unwrap();
        let result = repo
            .cli()
            .args(["--yes", "topic"])
            .stderr(fs::File::open("/dev/null").unwrap())
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(1));
        assert!(target.join("draft").is_file());
        assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
    }

    #[test]
    fn an_unwritable_warning_keeps_the_current_worktree() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        fs::create_dir(repo.path("data")).unwrap();
        let result = repo
            .cli()
            .current_dir(&target)
            .args(["--yes", "."])
            .stderr(fs::File::open("/dev/null").unwrap())
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(1));
        assert!(target.join(".git").is_file());
        assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
    }

    #[test]
    fn an_unwritable_fallback_warning_prevents_permanent_deletion() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        block_trash(&repo);
        let result = repo
            .cli()
            .args(["--yes", "topic"])
            .stderr(fs::File::open("/dev/null").unwrap())
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(1));
        assert!(target.join(".git").is_file());
        assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
    }

    #[test]
    fn trashing_a_symlink_preserves_the_registered_checkout() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        std::os::unix::fs::symlink(&target, repo.path("shortcut")).unwrap();
        fs::create_dir(repo.path("data")).unwrap();
        let result = repo.run(&["--quiet", "--yes", "../shortcut"]);
        assert_eq!(diagnostics(&result, 0), "");
        assert_eq!(
            fs::symlink_metadata(repo.path("shortcut"))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            fs::read_link(repo.path("data/Trash/files/shortcut")).unwrap(),
            target
        );
        assert!(target.join(".git").is_file());
        assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
    }

    #[test]
    fn forced_batch_fallback_deletes_only_the_registered_target_and_explains_link_recovery() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        std::os::unix::fs::symlink(&target, repo.path("shortcut")).unwrap();
        let other = repo.linked("other", "other");
        block_trash(&repo);
        let result = repo.run(&["--quiet", "--yes", "--force", "../shortcut", "other"]);
        let error = diagnostics(&result, 1);
        assert!(
            error.contains("Remove only the link")
                && !error.to_lowercase().contains("remove the directory")
                && !error.contains("removing it manually"),
            "{error}"
        );
        assert!(!other.try_exists().unwrap());
        assert_eq!(fs::read_link(repo.path("shortcut")).unwrap(), target);
        assert!(target.join(".git").is_file());
        let worktrees = repo.worktrees();
        assert!(
            !worktrees.contains("branch refs/heads/other\n"),
            "{worktrees}"
        );
        assert!(
            worktrees.contains("branch refs/heads/topic\n"),
            "{worktrees}"
        );
    }

    #[test]
    fn failed_trash_requires_manual_inspection_before_directory_removal() {
        let repo = Repository::new();
        let other = repo.path("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("draft"), "keep").unwrap();
        block_trash(&repo);
        let result = repo.run(&["--yes", "../other"]);
        let error = diagnostics(&result, 1);
        assert!(
            error.contains("Check the directory for local changes before removing it manually."),
            "{error}"
        );
        assert_eq!(fs::read(other.join("draft")).unwrap(), b"keep");
    }

    #[test]
    fn successful_removal_leaves_dirty_files_recoverable_in_trash() {
        let repo = Repository::new();
        let target = repo.linked("topic", "local changes");
        fs::write(target.join("draft"), "recover this").unwrap();
        fs::create_dir(repo.path("data")).unwrap();

        let result = repo.run(&["--quiet", "--yes", "topic"]);
        assert_eq!(diagnostics(&result, 0), "");
        assert!(!target.exists());
        assert_eq!(
            fs::read_to_string(repo.path("data/Trash/files/local changes/draft")).unwrap(),
            "recover this"
        );
        assert!(!repo.worktrees().contains("branch refs/heads/topic\n"));
        repo.git(&["show-ref", "--verify", "refs/heads/topic"]);
    }

    #[test]
    fn yes_without_force_keeps_failed_batch_targets_and_removes_successful_ones() {
        let repo = Repository::new();
        let keep = repo.linked("topic", "keep");
        fs::write(keep.join("draft"), "irreplaceable").unwrap();
        let gone = repo.linked("gone", "missing");
        fs::remove_dir_all(gone).unwrap();
        block_trash(&repo);

        let result = repo.run(&["--yes", "topic", "gone"]);
        let stderr = diagnostics(&result, 1);
        let path = keep.display();
        assert!(
            stderr.contains(&format!("Failed to remove '{path}'")),
            "{stderr}"
        );
        assert!(stderr.contains(&format!("Failed: {path}")), "{stderr}");
        assert!(
            stderr.contains(&format!(
                "switch to the main worktree at '{}'",
                dunce::canonicalize(&repo.main).unwrap().display()
            )) && stderr.contains("terminal for stdin and stderr")
                && stderr.contains("unset CI")
                && stderr.contains("omit --no-interactive")
                && stderr.contains("only this explicit path and no options")
                && stderr.contains("confirmation before permanent deletion")
                && stderr.contains("Omit -i and --interactive"),
            "{stderr}"
        );
        assert!(stderr.contains("1 of 2"), "{stderr}");
        assert_eq!(
            fs::read_to_string(keep.join("draft")).unwrap(),
            "irreplaceable"
        );
        let worktrees = repo.worktrees();
        assert!(worktrees.contains("branch refs/heads/topic\n"));
        assert!(!worktrees.contains("branch refs/heads/gone\n"));
    }

    #[test]
    fn force_and_yes_authorize_the_batch_fallback_on_registered_targets() {
        let repo = Repository::new();
        let first = repo.linked("first", "first");
        let second = repo.linked("second", "second");
        fs::write(first.join("draft"), "authorized for deletion").unwrap();
        fs::write(second.join("draft"), "also authorized").unwrap();
        block_trash(&repo);

        let result = repo.run(&["--force", "--yes", "first", "second"]);
        let stderr = diagnostics(&result, 0);
        assert!(stderr.contains("2 of 2"), "{stderr}");
        assert!(!first.exists());
        assert!(!second.exists());
        let worktrees = repo.worktrees();
        assert!(!worktrees.contains("branch refs/heads/first\n"));
        assert!(!worktrees.contains("branch refs/heads/second\n"));
    }

    #[test]
    fn trash_failure_never_permanently_deletes_an_unregistered_directory() {
        let repo = Repository::new();
        fs::create_dir(repo.path("orphan")).unwrap();
        fs::write(repo.path("orphan/draft"), "recover this").unwrap();
        block_trash(&repo);

        let result = repo.run(&["--yes", "--force", "../orphan"]);
        let stderr = diagnostics(&result, 1);
        assert!(stderr.to_lowercase().contains("trash"), "{stderr}");
        assert_eq!(
            fs::read_to_string(repo.path("orphan/draft")).unwrap(),
            "recover this"
        );
    }

    #[test]
    fn fallback_rechecks_the_branch_after_the_initial_approval() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        block_trash(&repo);
        let launcher = repo.path("fixture-git");
        write_launcher(
            &launcher,
            r#"set -eu
case " $* " in
    *" status "*) touch "$HOME/selected" ;;
    *" worktree list "*)
        if [ -f "$HOME/selected" ]; then
            git "$@"
            mv "$HOME/selected" "$HOME/switched"
            git -C "$HOME/topic" checkout -q -b replacement
            exit 0
        fi ;;
esac
exec git "$@"
"#,
        );
        let result = repo
            .cli()
            .env("WORKTREE_REMOVE_GIT_PATH", launcher)
            .args(["--yes", "topic"])
            .output()
            .unwrap();
        let stderr = diagnostics(&result, 1);
        assert!(stderr.contains("changed since selection"), "{stderr}");
        assert!(target.join(".git").is_file());
        assert!(repo.worktrees().contains("branch refs/heads/replacement\n"));
    }

    #[test]
    fn declining_permanent_deletion_after_trash_fails_keeps_the_checkout() {
        let repo = Repository::new();
        let target = dunce::canonicalize(repo.linked("topic", "topic")).unwrap();
        block_trash(&repo);
        let mut terminal = Terminal::new();
        terminal.send(b"y\nn\n\x04");
        let result = terminal.cli(&repo).arg("topic").output().unwrap();
        assert!(result.status.success(), "{result:?}");
        let transcript = terminal.transcript();
        let (_, after_removal) = transcript
            .split_once("[y/N]")
            .unwrap_or_else(|| panic!("{transcript}"));
        let (fallback, _) = after_removal
            .split_once("[y/N]")
            .unwrap_or_else(|| panic!("{transcript}"));
        assert!(
            fallback.contains(&target.display().to_string())
                && fallback.contains("Allow Git to unregister")
                && fallback.contains("permanently delete the directory"),
            "{transcript}"
        );
        assert!(target.join(".git").is_file());
        assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
    }

    #[test]
    fn yes_authorizes_the_documented_single_worktree_fallback() {
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        fs::write(target.join("draft"), "authorized for deletion").unwrap();
        block_trash(&repo);

        let result = repo.run(&["--yes", "topic"]);
        let stderr = diagnostics(&result, 0);
        assert!(stderr.to_lowercase().contains("permanent"), "{stderr}");
        assert!(!target.exists());
        assert!(!repo.worktrees().contains("branch refs/heads/topic\n"));
    }
}

#[cfg(unix)]
struct Terminal {
    slave: fs::File,
    master: fs::File,
}

#[cfg(unix)]
impl Terminal {
    fn new() -> Self {
        let pty = nix::pty::openpty(None, None).unwrap();
        Self {
            slave: pty.slave.into(),
            master: pty.master.into(),
        }
    }

    fn send(&mut self, input: &[u8]) {
        use std::io::Write;
        self.master.write_all(input).unwrap();
    }

    fn cli(&self, repo: &Repository) -> Command {
        let mut cli = repo.cli();
        cli.stdin(self.slave.try_clone().unwrap())
            .stderr(self.slave.try_clone().unwrap());
        cli
    }

    fn read_only(&self) -> fs::File {
        fs::File::open(nix::unistd::ttyname(&self.slave).unwrap()).unwrap()
    }

    fn transcript(&mut self) -> String {
        use std::io::{BufRead, BufReader, Write};
        // Keep the slave open while draining: Darwin discards unread bytes on close.
        self.slave.write_all(b"\x1e").unwrap();
        let mut transcript = Vec::new();
        BufReader::new(&self.master)
            .read_until(0x1e, &mut transcript)
            .unwrap();
        String::from_utf8(transcript).unwrap()
    }
}

#[cfg(unix)]
#[test]
fn confirmation_warns_about_manual_inspection_before_approval() {
    let repo = Repository::new();
    let target = repo.path("other");
    fs::create_dir(&target).unwrap();
    let mut terminal = Terminal::new();
    terminal.send(b"n\n\x04");
    let result = terminal
        .cli(&repo)
        .args(["--quiet", "../other"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let transcript = terminal.transcript();
    let (warning, _) = transcript
        .split_once("[y/N]")
        .unwrap_or_else(|| panic!("{transcript}"));
    assert!(
        warning
            .contains("Check targets labeled 'unregistered directory' for local changes yourself"),
        "{transcript}"
    );
    assert!(target.is_dir());
}

#[cfg(unix)]
#[test]
fn force_warns_about_permanent_deletion_before_approval_even_when_quiet() {
    let repo = Repository::new();
    let target = repo.linked("topic", "topic");
    let mut terminal = Terminal::new();
    terminal.send(b"n\n\x04");
    let result = terminal
        .cli(&repo)
        .args(["--force", "--quiet", "topic"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let transcript = terminal.transcript();
    let (warning, _) = transcript
        .split_once("[y/N]")
        .unwrap_or_else(|| panic!("{transcript}"));
    assert!(
        warning.contains("Git may permanently delete registered worktrees if trash fails")
            && warning.contains("Remove registered worktree 'topic'"),
        "{transcript}"
    );
    assert!(target.join(".git").is_file());
}

#[cfg(unix)]
#[test]
fn dirty_targets_share_one_warning_and_declining_final_confirmation_keeps_both() {
    let repo = Repository::new();
    let first = repo.linked("first", "first");
    let second = repo.linked("second", "second");
    fs::write(first.join("draft"), "first draft").unwrap();
    fs::write(second.join("draft"), "second draft").unwrap();

    let mut terminal = Terminal::new();
    terminal.send(b"YES\nn\n\x04");
    let result = terminal
        .cli(&repo)
        .args(["first", "second"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    let transcript = terminal.transcript();
    assert!(
        transcript.contains("2 worktrees have uncommitted changes: ../first, ../second"),
        "{transcript}"
    );
    assert_eq!(
        transcript.matches("uncommitted changes").count(),
        1,
        "{transcript}"
    );
    let (_, after_warning) = transcript
        .split_once("Remove anyway?")
        .unwrap_or_else(|| panic!("{transcript}"));
    assert!(after_warning.contains("Remove 2 targets?"), "{transcript}");
    assert_eq!(transcript.matches("[y/N]").count(), 2, "{transcript}");
    assert!(transcript.contains("cancelled"), "{transcript}");
    assert_eq!(
        fs::read_to_string(first.join("draft")).unwrap(),
        "first draft"
    );
    assert_eq!(
        fs::read_to_string(second.join("draft")).unwrap(),
        "second draft"
    );
}

#[test]
fn registered_checkouts_inside_a_bare_repository_are_not_git_metadata() {
    let repo = Repository::new();
    repo.git(&["clone", "--bare", ".", "../bare"]);
    repo.git(&["-C", "../bare", "worktree", "add", "main", "main"]);
    repo.git(&["-C", "../bare", "worktree", "add", "-b", "topic", "topic"]);
    let output = repo
        .cli()
        .current_dir(repo.path("bare/main"))
        .args(["--dry-run", "topic"])
        .output()
        .unwrap();
    let preview = diagnostics(&output, 0);
    assert!(
        preview.contains("Would remove registered worktree 'topic'"),
        "{preview}"
    );
    assert!(preview.contains("Would unregister"), "{preview}");
    assert!(repo.path("bare/topic/.git").is_file());

    fs::rename(repo.path("bare/topic"), repo.path("parked")).unwrap();
    let output = repo
        .cli()
        .current_dir(repo.path("bare/main"))
        .args(["--dry-run", "topic"])
        .output()
        .unwrap();
    let preview = diagnostics(&output, 0);
    assert!(preview.contains("Would unregister"), "{preview}");
    assert!(!preview.contains("Would move"), "{preview}");
}

#[test]
fn a_closed_diagnostic_pipe_does_not_prevent_unregistering() {
    let repo = Repository::new();
    let gone = repo.linked("topic", "gone");
    fs::remove_dir_all(gone).unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);

    let result = repo
        .cli()
        .args(["--yes", "--verbose", "topic"])
        .stderr(writer)
        .status()
        .unwrap();

    assert_eq!(result.code(), Some(0));
    assert!(!repo.worktrees().contains("branch refs/heads/topic\n"));
}

#[cfg(unix)]
#[test]
fn an_empty_picker_must_be_able_to_explain_why() {
    let repo = Repository::new();
    let mut terminal = Terminal::new();
    let success = terminal
        .cli(&repo)
        .args(["--interactive", "topic"])
        .output()
        .unwrap();
    assert!(success.status.success(), "{success:?}");
    let transcript = terminal.transcript();
    assert!(
        transcript.contains("Ignoring target 'topic'"),
        "{transcript}"
    );
    assert!(
        transcript.contains("No removable worktrees found"),
        "{transcript}"
    );
    let result = terminal
        .cli(&repo)
        .arg("--interactive")
        .stderr(terminal.read_only())
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(1));
}

#[cfg(unix)]
#[test]
fn an_answer_cannot_authorize_an_invisible_confirmation() {
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let mut terminal = Terminal::new();
    terminal.send(b"yes\n\x04");
    let result = terminal
        .cli(&repo)
        .arg("topic")
        .stderr(terminal.read_only())
        .status()
        .unwrap();

    assert_eq!(result.code(), Some(1));
    assert!(linked.join(".git").is_file());
    assert!(repo.worktrees().contains("branch refs/heads/topic\n"));
}

#[cfg(unix)]
#[test]
fn version_reports_an_unwritable_stdout() {
    let output = Command::new(CLI)
        .arg("--version")
        .stdout(fs::File::open("/dev/null").unwrap())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Could not write to stdout"));
}

#[cfg(unix)]
#[test]
fn help_exits_with_the_closed_pipe_status_when_its_reader_is_gone() {
    assert_closed_pipe("--help");
}

#[cfg(unix)]
#[test]
fn an_unwritable_preview_is_a_failure() {
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let result = repo
        .cli()
        .args(["--dry-run", "topic"])
        .stderr(fs::File::open("/dev/null").unwrap())
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(1));
    assert!(linked.join(".git").is_file());
}
