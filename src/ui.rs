use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use clap::Parser;
use dialoguer::{MultiSelect, console::Term};

use crate::git::{Repo, Worktree};
use crate::target::{containing_worktree, within};

#[derive(Parser)]
#[command(
    version,
    about,
    args_override_self = true,
    after_help = "Examples:
  worktree-remove --interactive
  worktree-remove feature/login
  worktree-remove feature/login feature/signup
  worktree-remove --dry-run feature/login feature/signup
  worktree-remove --yes feature/login

Notes:
  Requires git. Override the path with WORKTREE_REMOVE_GIT_PATH.
  Warnings and batch summaries appear by default. Use --verbose for progress or --dry-run for a preview.
  If inside a target directory, the process switches to the main worktree before removal.
  In CI or non-interactive shells, supply targets without --interactive. Use --dry-run to preview on stderr or --yes to approve removal."
)]
pub(crate) struct Cli {
    #[arg(
        value_name = "TARGET",
        help = "Branch names, directory names or paths to remove. Prefix a relative path with ./ to avoid matching a branch first. A name starting with a dot counts as an explicit path. An explicit path can move an unrelated directory to trash. Preview with --dry-run and omit --quiet. Check for local changes yourself in targets labeled 'unregistered directory' or 'orphaned directory'."
    )]
    pub targets: Vec<OsString>,
    #[arg(
        short,
        long,
        overrides_with = "no_interactive",
        help = "Choose worktrees from a list. Ignores all command-line targets. Requires a terminal on stdin and stderr with CI unset."
    )]
    pub interactive: bool,
    #[arg(
        long,
        overrides_with = "interactive",
        help = "Disable all prompts and interactive selection"
    )]
    pub no_interactive: bool,
    #[arg(
        short,
        long,
        help = "Approve all confirmations, even with uncommitted changes or a failed status check. If trash fails, --yes alone allows permanent deletion by Git only when the sole target is a registered worktree. Multiple names for the same worktree count once."
    )]
    pub yes: bool,
    #[arg(
        short,
        long,
        help = "Skip the prompt about uncommitted changes or a failed status check, and allow Git to delete a registered worktree permanently if trash fails"
    )]
    pub force: bool,
    #[arg(long, help = "Preview removals on stderr without making changes")]
    pub dry_run: bool,
    #[arg(long, help = "Show detailed progress output")]
    pub verbose: bool,
    #[arg(
        long,
        help = "Hide progress, notices, warnings and dry-run previews. With --force, the final prompt does not report local changes. Preview first with --dry-run without --quiet. Use --no-interactive to disable prompts."
    )]
    pub quiet: bool,
}

#[derive(PartialEq, Eq)]
pub(crate) enum Confirmation {
    AssumedYes,
    PromptedYes,
    Declined,
}

static SELECTING: AtomicBool = AtomicBool::new(false);

pub(crate) fn write_diagnostic(message: fmt::Arguments<'_>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a failed stderr write leaves nowhere to report it, and must not stop a removal or Ctrl-C"
    )]
    let _ = writeln!(io::stderr().lock(), "{message}");
}

fn report_unrestored_terminal<E: fmt::Display>(result: Result<(), E>) {
    if let Err(error) = result {
        write_diagnostic(format_args!("Could not restore the terminal: {error}"));
    }
}

fn interrupted() -> ! {
    static REPORT: Once = Once::new();
    REPORT.call_once(|| {
        if SELECTING.load(Ordering::SeqCst) {
            report_unrestored_terminal(Term::stderr().show_cursor());
        }
        write_diagnostic(format_args!("\nInterrupted"));
    });
    process::exit(130);
}

#[cfg(unix)]
pub(crate) fn install_interrupt_handler() -> Result<()> {
    use nix::sys::termios::{SetArg, tcgetattr, tcsetattr};
    use signal_hook::{consts::SIGINT, iterator::Signals};

    let terminal_mode = io::stdin()
        .is_terminal()
        .then(|| tcgetattr(io::stdin()))
        .transpose()?;
    let mut signals = Signals::new([SIGINT]).context("Could not install interrupt handler")?;
    std::thread::Builder::new()
        .spawn(move || {
            if signals.forever().next().is_some() {
                if SELECTING.load(Ordering::SeqCst)
                    && let Some(mode) = &terminal_mode
                {
                    report_unrestored_terminal(tcsetattr(io::stdin(), SetArg::TCSANOW, mode));
                }
                interrupted();
            }
        })
        .context("Could not start interrupt listener")?;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn install_interrupt_handler() -> Result<()> {
    ctrlc::set_handler(|| interrupted()).context("Could not install interrupt handler")
}

impl Cli {
    pub const PROMPT_REQUIREMENTS: &str =
        "For prompts, use a terminal for stdin and stderr, unset CI and omit --no-interactive.";

    pub fn allow_prompt(&self) -> bool {
        !self.no_interactive
            && env::var_os("CI").is_none()
            && io::stdin().is_terminal()
            && io::stderr().is_terminal()
    }

    pub fn confirm(&self, question: &str, disabled_message: &str) -> Result<Confirmation> {
        if self.yes || self.dry_run {
            return Ok(Confirmation::AssumedYes);
        }
        if !self.allow_prompt() {
            bail!("{disabled_message}");
        }
        write_prompt(format_args!("{question} [y/N] "))?;
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .context("Could not read confirmation")?;
        let answer = answer.trim_end_matches(['\r', '\n']);
        Ok(
            if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
                Confirmation::PromptedYes
            } else {
                Confirmation::Declined
            },
        )
    }

    fn picker_prompt(&self) -> String {
        let enter = if self.dry_run && self.quiet {
            "finish without a preview. Omit --quiet to see proposed actions"
        } else if self.dry_run {
            "preview"
        } else if self.yes {
            "approve removal even with local changes. If trash fails, Git may permanently delete a single selection or, with --force, any selected worktree"
        } else {
            "continue"
        };
        format!("Select worktrees to remove: ↑/↓ to move, space to toggle, Enter to {enter}")
    }

    pub fn select(&self, repo: &Repo, cwd: &Path) -> Result<Vec<OsString>> {
        let mut worktrees: Vec<_> = repo.worktrees.iter().collect();
        if worktrees.is_empty() {
            self.warn("No removable worktrees found. The main worktree is not selectable.")?;
            return Ok(Vec::new());
        }
        worktrees.sort_by(|a, b| sort_key(a).cmp(sort_key(b)));
        let current = containing_worktree(repo, cwd).map(|tree| &tree.path);
        let current_main = current.is_none() && within(cwd, &repo.main);
        write_prompt(format_args!(
            "main worktree ({}, cannot remove){}\n",
            relative_label(&repo.main, cwd, "main"),
            if current_main { " [current]" } else { "" }
        ))?;

        let labels = worktrees.iter().map(|tree| {
            let reference = tree.reference();
            let marker = if current == Some(&tree.path) {
                " [current]"
            } else {
                ""
            };
            format!(
                "{reference} ({}){marker}",
                relative_label(&tree.path, cwd, ".")
            )
        });
        let selector = MultiSelect::new()
            .with_prompt(self.picker_prompt())
            .items(labels)
            .max_length(15)
            .report(false);
        let term = Term::stderr();
        loop {
            if term.size().0 < 3 {
                bail!(
                    "Terminal is too short to show worktrees. Enlarge it or pass a target without -i or --interactive."
                );
            }
            SELECTING.store(true, Ordering::SeqCst);
            let result = selector.clone().interact_on(&term);
            let indices = match result {
                Err(dialoguer::Error::IO(err)) if err.kind() == io::ErrorKind::Interrupted => {
                    interrupted()
                }
                other => other,
            };
            SELECTING.store(false, Ordering::SeqCst);
            let indices = match indices {
                Ok(indices) => indices,
                Err(error) => return Err(selection_error(error, term.show_cursor())),
            };
            if !indices.is_empty() {
                return Ok(indices
                    .into_iter()
                    .map(|index| {
                        worktrees
                            .get(index)
                            .expect("a selected index names a listed worktree")
                            .path
                            .as_os_str()
                            .to_owned()
                    })
                    .collect());
            }
            write_prompt(format_args!(
                "Select at least one worktree, or press Ctrl-C to cancel.\n"
            ))?;
        }
    }

    pub fn preview(&self, message: &str) -> Result<()> {
        if !self.quiet {
            write_stderr(format_args!("DRY RUN: {message}\n"))
                .context("Could not display preview")?;
        }
        Ok(())
    }

    pub fn batch_summary(&self, successful: usize, total: usize) -> Result<()> {
        let counts = format!("{successful} of {total} targets.");
        if self.dry_run {
            return self.preview(&format!("Would remove {counts}"));
        }
        self.notice(&format!("Removed {counts}"));
        Ok(())
    }

    pub fn progress(&self, message: &str) {
        if self.verbose {
            self.notice(message);
        }
    }

    pub fn notice(&self, message: &str) {
        if !self.quiet {
            write_diagnostic(format_args!("{message}"));
        }
    }

    pub fn warn(&self, message: &str) -> Result<()> {
        if !self.quiet {
            write_stderr(format_args!("{}\n", diagnostic("33", message)))
                .context("Could not display warning")?;
        }
        Ok(())
    }

    pub fn error(&self, message: &str) {
        write_diagnostic(format_args!("{}", diagnostic("31", message)));
    }
}

fn selection_error(error: dialoguer::Error, restored: io::Result<()>) -> anyhow::Error {
    let cause = anyhow::Error::new(error);
    match restored {
        Ok(()) => cause.context("Could not select worktrees"),
        Err(cleanup) => cause.context(format!(
            "Could not select worktrees (could not restore cursor: {cleanup})"
        )),
    }
}

fn write_prompt(message: fmt::Arguments<'_>) -> Result<()> {
    write_stderr(message).context("Could not display prompt")
}

fn write_stderr(message: fmt::Arguments<'_>) -> io::Result<()> {
    let stderr = io::stderr().lock();
    #[cfg(unix)]
    let mut output = {
        use std::os::fd::AsFd;
        // Stderr silently accepts EBADF, including writes to a read-only terminal.
        static OUTPUT: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
        match OUTPUT.get() {
            Some(file) => file,
            None => {
                let file = std::fs::File::from(stderr.as_fd().try_clone_to_owned()?);
                OUTPUT.get_or_init(|| file)
            }
        }
    };
    #[cfg(windows)]
    let mut output = stderr;
    output.write_fmt(message)?;
    output.flush()
}

fn sort_key(tree: &Worktree) -> &OsStr {
    tree.branch
        .as_deref()
        .unwrap_or_else(|| tree.path.as_os_str())
}

fn relative_label(path: &Path, cwd: &Path, same: &str) -> String {
    let relative = pathdiff::diff_paths(path, cwd);
    let path = relative.as_deref().unwrap_or(path);
    if path.as_os_str().is_empty() {
        same.to_owned()
    } else {
        path.display().to_string()
    }
}

fn diagnostic(color: &str, message: &str) -> String {
    let colored = match env::var_os("FORCE_COLOR").as_deref() {
        Some(force) => force != "0",
        None => {
            io::stderr().is_terminal()
                && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
                && env::var_os("TERM").as_deref() != Some(OsStr::new("dumb"))
        }
    };
    if colored {
        format!("\x1b[{color}m{message}\x1b[39m")
    } else {
        message.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_warns_before_enter_can_approve_permanent_deletion() {
        let prompt = Cli::try_parse_from(["worktree-remove", "-i", "--yes"])
            .unwrap()
            .picker_prompt();
        assert!(
            prompt.contains("Enter to approve removal even with local changes"),
            "{prompt}"
        );
        assert!(
            prompt.contains("If trash fails, Git may permanently delete a single selection"),
            "{prompt}"
        );
        assert!(
            prompt.contains("with --force, any selected worktree"),
            "{prompt}"
        );
    }

    #[test]
    fn picker_previews_even_with_assumed_consent() {
        let prompt = Cli::try_parse_from(["worktree-remove", "-i", "--yes", "--dry-run"])
            .unwrap()
            .picker_prompt();
        assert!(prompt.contains("Enter to preview"), "{prompt}");
        assert!(!prompt.contains("approve"), "{prompt}");
    }

    #[test]
    fn quiet_dry_run_picker_explains_how_to_see_the_preview() {
        let prompt = Cli::try_parse_from(["worktree-remove", "-i", "--quiet", "--dry-run"])
            .unwrap()
            .picker_prompt();
        assert!(
            prompt.contains("Enter to finish without a preview"),
            "{prompt}"
        );
        assert!(prompt.contains("Omit --quiet"), "{prompt}");
    }

    #[test]
    fn cursor_failure_does_not_replace_the_selection_failure() {
        let error = selection_error(
            dialoguer::Error::IO(io::Error::other("selection failed")),
            Err(io::Error::other("cursor failed")),
        );
        let message = format!("{error:#}");
        assert!(message.contains("Could not select worktrees"), "{message}");
        assert!(message.contains("selection failed"), "{message}");
        assert!(message.contains("cursor failed"), "{message}");
    }
}
