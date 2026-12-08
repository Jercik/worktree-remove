mod git;
mod removal;
mod target;
mod ui;

use std::env;
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::Parser;
use ui::Cli;

fn run(cli: &Cli) -> Result<()> {
    ui::install_interrupt_handler()?;
    git::ensure_available()?;
    let cwd = env::current_dir()?;
    if cli.interactive && !cli.allow_prompt() {
        bail!(
            "Interactive selection is disabled in non-interactive mode. Provide a target or re-run without CI/--no-interactive."
        );
    }
    if !cli.interactive && cli.targets.is_empty() {
        bail!("Missing target worktree. Provide a target or use --interactive.");
    }

    let repo = git::Repo::discover()?;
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
            ));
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

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.kind() == clap::error::ErrorKind::DisplayVersion => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let code = if error.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
            let _ = error.print();
            return code;
        }
    };
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            cli.error(&format!("Error: {error:#}"));
            ExitCode::FAILURE
        }
    }
}
