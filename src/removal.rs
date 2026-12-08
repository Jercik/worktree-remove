use std::io::ErrorKind;
use std::path::Path;
use std::{env, fs};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::git::{Changes, Repo};
use crate::target::{Target, within};
use crate::ui::{Cli, Confirmation};

fn warnings(targets: &[Target]) -> Vec<String> {
    let mut dirty = Vec::new();
    let mut warnings = Vec::new();
    for target in targets {
        match &target.changes {
            Changes::Clean => {}
            Changes::Dirty => dirty.push(target.name.as_str()),
            Changes::Unknown(reason) => warnings.push(format!(
                "Could not check '{}' for uncommitted changes: {reason}",
                target.name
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
        target.status, target.name, target.display
    )
}

pub(crate) fn run(cli: &Cli, repo: &Repo, cwd: &Path, targets: &[Target]) -> Result<()> {
    let Some(first) = targets.first() else {
        bail!("No valid targets to remove.");
    };
    if targets.iter().any(|target| target.registered) {
        for git in repo.git.executable_paths() {
            if let Some(target) = targets.iter().find(|target| within(git, &target.path)) {
                bail!(
                    "The Git executable '{}' is inside '{}'; set WORKTREE_REMOVE_GIT_PATH to a Git executable outside the removal targets.",
                    git.display(),
                    target.path.display()
                );
            }
        }
    }

    let warnings = warnings(targets);
    if !warnings.is_empty() {
        let confirmation = if cli.force {
            Confirmation::AssumedYes
        } else {
            let warning = warnings.join("\n");
            cli.confirm(
                &format!("{warning}\nRemove anyway?"),
                &format!(
                    "{warning}\nRe-run with --yes or --dry-run to proceed in non-interactive mode."
                ),
            )?
        };
        match confirmation {
            Confirmation::AssumedYes => {
                for warning in warnings {
                    cli.warn(&warning);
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
        cli.warn(&format!("Current directory is inside '{}'. The command {verb} switch to '{main}' before removing it, and your shell directory will not change.", target.name));
    }
    let question = if targets.len() == 1 {
        format!("Remove {}?", describe(first))
    } else {
        let lines: Vec<_> = targets
            .iter()
            .map(|target| format!("  {}", describe(target)))
            .collect();
        format!("Remove {} worktrees?\n{}", targets.len(), lines.join("\n"))
    };
    match cli.confirm(
        &question,
        "Confirmation required. Re-run with --yes or --dry-run to proceed in non-interactive mode.",
    )? {
        Confirmation::PromptedYes => crate::target::verify_registrations(repo, cwd, targets)?,
        Confirmation::AssumedYes => {}
        Confirmation::Declined => {
            cli.notice("Removal cancelled.");
            return Ok(());
        }
    }
    if switch.is_some() {
        if cli.dry_run {
            cli.info(&format!(
                "Would switch process working directory to '{main}' before removal."
            ));
            cli.warn(&format!("Dry run only. In a real run, your shell may still point to the removed directory. Switch it to '{main}' or another existing path."));
        } else {
            env::set_current_dir(&repo.main).with_context(|| {
                format!("Could not switch working directory to main worktree '{main}'")
            })?;
            cli.info(&format!(
                "Switched process working directory to '{main}' before removal."
            ));
            cli.warn(&format!("After removal, your shell may still point to a removed directory. Switch it to '{main}' or another existing path."));
        }
    }
    if targets.len() == 1 {
        return remove(cli, repo, first, false);
    }
    let workers = rayon::ThreadPoolBuilder::new()
        .num_threads(4.min(targets.len()))
        .build()?;
    let results: Vec<_> = workers.install(|| {
        targets
            .par_iter()
            .map(|target| remove(cli, repo, target, true))
            .collect()
    });
    let mut failures = Vec::new();
    for (target, result) in targets.iter().zip(results) {
        if let Err(error) = result {
            cli.error(&format!("Failed to remove '{}': {error:#}", target.name));
            failures.push(target.name.as_str());
        }
    }
    let verb = if cli.dry_run {
        "Would remove"
    } else {
        "Removed"
    };
    cli.notice(&format!(
        "{verb} {} of {} worktrees.",
        targets.len() - failures.len(),
        targets.len()
    ));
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

fn remove(cli: &Cli, repo: &Repo, target: &Target, batch: bool) -> Result<()> {
    let path = target.path.display();
    let name = &target.name;
    let prefix = if batch {
        format!("[{name}] ")
    } else {
        String::new()
    };
    let info = |message: &str| cli.info(&format!("{prefix}{message}"));
    info(&format!("Removing {} '{name}'...", target.status));
    let present = target.verify_entry()?;
    if cli.dry_run {
        if present {
            info(&format!("Would move '{path}' to trash."));
        }
        if target.registered {
            info(&format!("Would unregister '{path}' from Git."));
        }
        info("Done.");
        return Ok(());
    }

    let mut delete_with_git = false;
    if present {
        info("Moving directory to trash...");
        match move_to_trash(&target.path) {
            Ok(()) => info("Directory moved to trash."),
            Err(error) => {
                if !target.registered {
                    bail!("Could not move directory to trash: {error:#}. Remove manually.");
                }
                if batch && !cli.force {
                    bail!(
                        "Could not move directory '{name}' to trash: {error:#}. Re-run with --force to allow Git to permanently delete it."
                    );
                }
                let question = format!(
                    "Could not move directory '{name}' to trash: {error:#}. Proceed with unregistering anyway? (Git may permanently delete it)"
                );
                if !cli.force && cli.confirm(&question,
                    "Trash move failed. Re-run with --yes to let Git permanently delete this worktree.")? == Confirmation::Declined {
                    cli.notice("Removal cancelled.");
                    return Ok(());
                }
                delete_with_git = target.verify_entry()?;
                if delete_with_git {
                    cli.warn(&format!("{prefix}Could not move directory to trash: {error:#}. Git may permanently delete it."));
                }
            }
        }
    }
    if target.registered {
        if !delete_with_git {
            match fs::symlink_metadata(&target.path) {
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Ok(_) => bail!("'{path}' appeared before unregistering; refusing to delete it."),
                Err(err) => return Err(err).with_context(|| format!("Could not inspect '{path}'")),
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
