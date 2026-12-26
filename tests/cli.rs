use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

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
        let output = self.command("git").args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn linked(&self, branch: &str, directory: &str) -> PathBuf {
        let path = self.path(directory);
        self.git(&["worktree", "add", "-b", branch, path.to_str().unwrap()]);
        path
    }

    fn cli(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_worktree-remove"))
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
        Command::new(env!("CARGO_BIN_EXE_worktree-remove"))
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
    let result = isolated_command(root.path(), env!("CARGO_BIN_EXE_worktree-remove"))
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
    let result = Command::new(env!("CARGO_BIN_EXE_worktree-remove"))
        .arg(flag)
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(diagnostics(&result, 141), "");
}

#[test]
fn missing_target_and_redirected_interactive_selection_are_not_authorization() {
    let root = tempfile::tempdir().unwrap();
    let cli = || isolated_command(root.path(), env!("CARGO_BIN_EXE_worktree-remove"));
    let missing = cli().arg("--yes").output().unwrap();
    assert!(diagnostics(&missing, 1).to_lowercase().contains("target"));

    let disabled = cli().args(["--interactive", "--yes"]).output().unwrap();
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
        stderr.contains("below the root of a linked worktree"),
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
    assert!(stderr.contains("to remove that worktree."), "{stderr}");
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
    assert!(stderr.contains("git worktree unlock"), "{stderr}");
    assert!(stderr.contains("just this directory"), "{stderr}");
    assert!(!stderr.contains("to remove that worktree"), "{stderr}");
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
    assert!(
        stderr.contains("Preview with --dry-run") && stderr.contains("Use --yes"),
        "{stderr}"
    );
    assert!(!stderr.contains("--force"), "{stderr}");
    assert!(!stderr.contains("permanent deletion"), "{stderr}");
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
    repo.linked("locked", "locked");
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
    assert!(stderr.contains("unlock"), "{stderr}");
    assert!(repo.worktrees().contains("branch refs/heads/absent\n"));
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
            env!("CARGO_BIN_EXE_worktree-remove"),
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
    assert!(stderr.to_lowercase().contains("multiple"), "{stderr}");
    assert!(stderr.contains("build"), "{stderr}");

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
        stderr.contains("unregistered directory 'shortcut'"),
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
    use std::os::unix::fs::PermissionsExt;

    let repo = Repository::new();
    let target = repo.linked("topic", "topic");
    let launcher = repo.path("fixture-git");
    fs::write(
        &launcher,
        r#"#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = status ]; then
        git worktree lock --reason "held after selection" "$HOME/topic" || exit 1
        break
    fi
done
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    let result = repo
        .cli()
        .env("WORKTREE_REMOVE_GIT_PATH", launcher)
        .args(["--yes", "topic"])
        .output()
        .unwrap();
    assert!(target.join(".git").is_file());
    assert!(repo.worktrees().contains("locked held after selection"));
    assert!(diagnostics(&result, 1).contains("held after selection"));
}

#[cfg(unix)]
#[test]
fn a_failed_git_probe_reports_the_launchers_diagnostic() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let launcher = root.path().join("fixture-git");
    fs::write(
        &launcher,
        "#!/bin/sh\n[ \"$1\" = --version ] || exit 77\necho missing-runtime >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    let result = isolated_command(root.path(), env!("CARGO_BIN_EXE_worktree-remove"))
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
fn write_git_wrapper(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, "#!/bin/sh\nexec git \"$@\"\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn git_launcher_keeps_its_invocation_name_and_survives_the_removal() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let repo = Repository::new();
    let linked = repo.linked("topic", "topic");
    let dispatcher = repo.path("dispatcher");
    fs::write(
        &dispatcher,
        "#!/bin/sh\n[ \"${0##*/}\" = fixture-git ] || exit 77\nexec git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&dispatcher, fs::Permissions::from_mode(0o755)).unwrap();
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
            stderr.contains("omit both --yes and --force")
                && stderr.contains("only this explicit path"),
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
        use std::os::unix::fs::PermissionsExt;
        let repo = Repository::new();
        let target = repo.linked("topic", "topic");
        block_trash(&repo);
        let launcher = repo.path("fixture-git");
        fs::write(
            &launcher,
            r#"#!/bin/sh
set -eu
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
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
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
    assert!(preview.contains("registered worktree 'topic'"), "{preview}");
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
    let output = Command::new(env!("CARGO_BIN_EXE_worktree-remove"))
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
