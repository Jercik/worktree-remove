use std::io::ErrorKind;
use std::path::Path;
use std::{env, fs};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::git::{Changes, Repo};
use crate::target::{Target, TargetKind, within};
use crate::ui::{Cli, Confirmation};

fn warnings(targets: &[Target]) -> Vec<String> {
    let mut dirty = Vec::new();
    let mut warnings = Vec::new();
    for target in targets {
        match &target.changes {
            Changes::Clean => {}
            Changes::Dirty => dirty.push(target.display.as_str()),
            Changes::Unknown(reason) => warnings.push(format!(
                "Could not check '{}' for uncommitted changes: {reason}",
                target.display
            )),
        }
    }
    if !dirty.is_empty() {
        let subject = if dirty.len() == 1 {
            "worktree has"
        } else {
            "worktrees have"
        };
        warnings.insert(
            0,
            format!(
                "{} {subject} uncommitted changes: {}",
                dirty.len(),
                dirty.join(", ")
            ),
        );
    }
    warnings
}

fn describe(target: &Target) -> String {
    let reference = target
        .reference
        .as_ref()
        .map(|value| format!(", {value}"))
        .unwrap_or_default();
    format!(
        "{} '{}' ({}{reference})",
        target.status(),
        target.name,
        target.display
    )
}

#[derive(Clone, Copy)]
enum GitFallback {
    Force,
    RetryAlone,
    Confirm,
}

enum Recovery {
    Cancelled,
    UnregisterOnly,
    DeleteWithGit,
}

struct RemovalPlan<'a> {
    cli: &'a Cli,
    targets: &'a [Target],
    registered_fallback: GitFallback,
    approval_warning: String,
    retry: String,
}

impl<'a> RemovalPlan<'a> {
    fn verify_git(&self, repo: &Repo) -> Result<()> {
        if self.targets.iter().any(Target::registered) {
            crate::target::verify_git_location(&repo.git, self.targets)?;
        }
        Ok(())
    }

    fn question(&self) -> String {
        let question = if let [target] = self.targets {
            format!("Remove {}?", describe(target))
        } else {
            let lines: Vec<_> = self
                .targets
                .iter()
                .map(|target| format!("  {}", describe(target)))
                .collect();
            format!(
                "Remove {} targets?\n{}",
                self.targets.len(),
                lines.join("\n")
            )
        };
        format!("{}{question}", self.approval_warning)
    }

    fn new(cli: &'a Cli, targets: &'a [Target]) -> Self {
        let batch = targets.len() > 1;
        let mut labels = std::collections::BTreeSet::new();
        let registered_fallback = if cli.force {
            GitFallback::Force
        } else if batch {
            GitFallback::RetryAlone
        } else {
            GitFallback::Confirm
        };
        let mut fallback = None;
        for target in targets {
            match target.kind {
                TargetKind::Registered => fallback = Some(registered_fallback),
                TargetKind::Symlink => {}
                TargetKind::Unregistered | TargetKind::Orphan => {
                    labels.insert(target.status());
                }
            }
        }
        let mut approval_warning = String::new();
        if !labels.is_empty() {
            let labels = labels.into_iter().collect::<Vec<_>>().join("' or '");
            approval_warning =
                format!("Check targets labeled '{labels}' for local changes yourself. ");
        }
        if matches!(fallback, Some(GitFallback::Force)) {
            approval_warning.push_str(
                "With --force, Git may permanently delete registered worktrees if trash fails. ",
            );
        }
        let retry_warning = match fallback {
            Some(GitFallback::Confirm) => {
                "If trash fails, --yes also permits permanent deletion by Git. "
            }
            Some(GitFallback::RetryAlone) => {
                "If you retry a registered worktree alone, --yes permits permanent deletion by Git if trash fails. "
            }
            Some(GitFallback::Force) | None => "",
        };
        let retry = format!(
            "Preview all targets together with --dry-run and omit --quiet. Check stderr. {approval_warning}{retry_warning}Use --yes without --dry-run to approve removal without prompts."
        );
        Self {
            cli,
            targets,
            registered_fallback,
            approval_warning,
            retry,
        }
    }
}

pub(crate) fn run(cli: &Cli, repo: &Repo, cwd: &Path, targets: &[Target]) -> Result<()> {
    let plan = RemovalPlan::new(cli, targets);
    if targets.is_empty() {
        bail!("No valid targets to remove.");
    }
    plan.verify_git(repo)?;

    let retry = &plan.retry;
    let warnings = warnings(targets);
    if !warnings.is_empty() {
        let confirmation = if cli.force {
            Confirmation::AssumedYes
        } else {
            let warning = warnings.join("\n");
            cli.confirm(
                &format!("{warning}\nRemove anyway?"),
                &format!("{warning}\n{retry}"),
            )?
        };
        match confirmation {
            Confirmation::AssumedYes => {
                for warning in warnings {
                    cli.warn(&warning)?;
                }
            }
            Confirmation::Declined => {
                cli.notice("Removal cancelled.");
                return Ok(());
            }
            Confirmation::PromptedYes => {}
        }
    }

    let switch = targets.iter().find(|target| within(cwd, &target.path));
    let main = repo.main.display();
    if let Some(target) = switch {
        let verb = if cli.dry_run { "would" } else { "will" };
        let name = &target.display;
        cli.warn(&format!("Current directory is inside '{name}'. Before removal the command {verb} switch to '{main}'. Your shell stays in its current directory. Switch it to '{main}' or another existing path after removal."))?;
    }
    let question = plan.question();
    match cli.confirm(&question, &format!("Confirmation required. {retry}"))? {
        Confirmation::PromptedYes | Confirmation::AssumedYes => {}
        Confirmation::Declined => {
            cli.notice("Removal cancelled.");
            return Ok(());
        }
    }
    crate::target::verify_registrations(repo, cwd, targets)?;
    plan.verify_git(repo)?;
    if switch.is_some() && !cli.dry_run {
        env::set_current_dir(&repo.main).with_context(|| {
            format!("Could not switch working directory to main worktree '{main}'")
        })?;
        cli.progress(&format!(
            "Switched process working directory to '{main}' before removal."
        ));
    }
    if let [target] = targets {
        return plan.remove(repo, target);
    }
    let workers = rayon::ThreadPoolBuilder::new()
        .num_threads(4.min(targets.len()))
        .build()?;
    let results: Vec<_> = workers.install(|| {
        targets
            .par_iter()
            .map(|target| plan.remove(repo, target))
            .collect()
    });
    let mut failures = Vec::new();
    for (target, result) in targets.iter().zip(results) {
        if let Err(error) = result {
            let path = target.path.display().to_string();
            let action = if cli.dry_run {
                "preview removal of"
            } else {
                "remove"
            };
            cli.error(&format!("Failed to {action} '{path}': {error:#}"));
            failures.push(path);
        }
    }
    cli.batch_summary(targets.len() - failures.len(), targets.len())?;
    if !failures.is_empty() {
        bail!("Failed: {}", failures.join(", "));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn move_to_trash(path: &Path) -> Result<()> {
    // Foundation moves the entry without asking Finder for Automation access.
    let script = r#"use framework "Foundation"
on run argv
    set fileURL to current application's NSURL's fileURLWithPath:(item 1 of argv)
    set fm to current application's NSFileManager's defaultManager()
    set {ok, failure} to fm's trashItemAtURL:fileURL resultingItemURL:(missing value) |error|:(reference)
    if not ok then error (failure's localizedDescription() as text)
end run"#;
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-l", "AppleScript", "-e", script])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim_end());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn move_to_trash(path: &Path) -> Result<()> {
    Ok(trash::delete(path)?)
}

impl RemovalPlan<'_> {
    fn recover(
        &self,
        repo: &Repo,
        target: &Target,
        prefix: &str,
        error: anyhow::Error,
    ) -> Result<Recovery> {
        let path = target.path.display();
        let cli = self.cli;
        let approval = match target.kind {
            TargetKind::Unregistered | TargetKind::Orphan => bail!(
                "Could not move '{path}' to trash: {error:#}. Check the directory for local changes before removing it manually."
            ),
            TargetKind::Symlink => bail!(
                "Could not move '{path}' to trash: {error:#}. Remove only the link, not its destination."
            ),
            TargetKind::Registered => match self.registered_fallback {
                GitFallback::RetryAlone => bail!(
                    "Could not move directory '{path}' to trash: {error:#}. If your checkout was removed, switch to the main worktree at '{}' before retrying. Omit -i and --interactive for both commands. Preview only this explicit path with --dry-run and omit --quiet. Check the preview on stderr. For separate confirmation before permanent deletion by Git, run worktree-remove with only this explicit path and no options. {}",
                    repo.main.display(),
                    Cli::PROMPT_REQUIREMENTS
                ),
                GitFallback::Confirm => {
                    let question = format!(
                        "Could not move directory '{path}' to trash: {error:#}. Allow Git to unregister the worktree and permanently delete the directory if it still exists?"
                    );
                    cli.confirm(
                        &question,
                        "Trash move failed. Re-run with --yes to let Git permanently delete this worktree.",
                    )?
                }
                GitFallback::Force => Confirmation::AssumedYes,
            },
        };
        match approval {
            Confirmation::Declined => {
                cli.notice("Removal cancelled.");
                return Ok(Recovery::Cancelled);
            }
            Confirmation::AssumedYes | Confirmation::PromptedYes => {}
        }
        crate::target::verify_registrations(repo, &repo.main, std::slice::from_ref(target))?;
        crate::target::verify_git_location(&repo.git, std::slice::from_ref(target))?;

        if !target.verify_entry()? {
            return Ok(Recovery::UnregisterOnly);
        }
        cli.warn(&format!("{prefix}Could not move directory '{path}' to trash: {error:#}. Git may permanently delete it."))?;
        Ok(Recovery::DeleteWithGit)
    }

    fn remove(&self, repo: &Repo, target: &Target) -> Result<()> {
        let cli = self.cli;
        let path = target.path.display();
        let name = &target.name;
        let prefix = if self.targets.len() > 1 {
            format!("[{path}] ")
        } else {
            String::new()
        };
        let info = |message: &str| cli.progress(&format!("{prefix}{message}"));
        if cli.dry_run {
            cli.preview(&format!(
                "{prefix}Would remove {} '{name}'.",
                target.status()
            ))?;
        } else {
            info(&format!("Removing {} '{name}'...", target.status()));
        }
        let present = target.verify_entry()?;
        if cli.dry_run {
            if present {
                cli.preview(&format!("{prefix}Would move '{path}' to trash."))?;
            }
            if target.registered() {
                cli.preview(&format!("{prefix}Would unregister '{path}' from Git."))?;
            }
            return Ok(());
        }

        let delete_with_git = if present {
            info("Moving to trash...");
            match move_to_trash(&target.path) {
                Ok(()) => {
                    info("Moved to trash.");
                    false
                }
                Err(error) => match self.recover(repo, target, &prefix, error)? {
                    Recovery::Cancelled => return Ok(()),
                    Recovery::UnregisterOnly => false,
                    Recovery::DeleteWithGit => true,
                },
            }
        } else {
            false
        };
        if target.registered() {
            if !delete_with_git {
                match fs::symlink_metadata(&target.path) {
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Ok(_) => {
                        bail!("'{path}' appeared before unregistering; refusing to delete it.")
                    }
                    Err(err) => {
                        return Err(err).with_context(|| format!("Could not inspect '{path}'"));
                    }
                }
            }
            info("Unregistering from Git...");
            repo.unregister(&target.path, delete_with_git)
                .context("Could not fully unregister from Git")?;
            info("Unregistered from Git.");
            if delete_with_git {
                info("Directory was removed by Git.");
            }
        }
        info("Done.");
        Ok(())
    }
}
