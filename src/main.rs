mod git;
mod removal;
mod target;
mod ui;

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use ui::Cli;

fn run(cli: &Cli) -> Result<()> {
    ui::install_interrupt_handler()?;
    let git = git::Git::locate()?;
    let cwd = env::current_dir().context(
        "Cannot determine the current directory; switch to an existing checkout and retry",
    )?;
    if cli.interactive && !cli.allow_prompt() {
        bail!(
            "Interactive selection requires a terminal on stdin and stderr with CI unset. Provide a target without --interactive instead."
        );
    }
    if !cli.interactive && cli.targets.is_empty() {
        bail!("Missing target worktree. Provide a target or use --interactive.");
    }

    let repo = git.repo_at(&cwd)?;
    let selection;
    let inputs = if cli.interactive {
        if !cli.targets.is_empty() {
            let names: Vec<_> = cli
                .targets
                .iter()
                .map(|name| name.to_string_lossy())
                .collect();
            let plural = if names.len() == 1 { "" } else { "s" };
            cli.warn(&format!(
                "Ignoring target{plural} '{}' because --interactive was specified.",
                names.join("', '")
            ))?;
        }
        selection = cli.select(&repo, &cwd)?;
        if selection.is_empty() {
            return Ok(());
        }
        &selection
    } else {
        &cli.targets
    };
    let targets = target::resolve(&repo, &cwd, inputs)?;
    removal::run(cli, &repo, &cwd, &targets)
}

fn write_stdout(message: std::fmt::Arguments<'_>) -> io::Result<()> {
    #[cfg(unix)]
    let stdout = {
        use std::os::fd::AsFd;
        std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
    };
    #[cfg(not(unix))]
    let stdout = io::stdout().lock();
    let mut output = anstream::AutoStream::auto(stdout);
    output.write_fmt(message)?;
    output.flush()
}

fn stdout_status(message: std::fmt::Arguments<'_>) -> ExitCode {
    match write_stdout(message) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(141),
        Err(error) => {
            ui::write_diagnostic(format_args!("Error: Could not write to stdout: {error}"));
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.kind() == clap::error::ErrorKind::DisplayVersion => {
            return stdout_status(format_args!("{}\n", env!("CARGO_PKG_VERSION")));
        }
        Err(error) if error.use_stderr() => {
            if let Err(failure) = error.print() {
                ui::write_diagnostic(format_args!("Could not show the usage error: {failure}"));
            }
            return ExitCode::FAILURE;
        }
        Err(help) => return stdout_status(format_args!("{}", help.render().ansi())),
    };
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            cli.error(&format!("Error: {error:#}"));
            ExitCode::FAILURE
        }
    }
}
