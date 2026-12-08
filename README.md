# worktree-remove

Source: https://code.j4k.dev/j4k-oss/worktree-remove. github.com/Jercik/worktree-remove is a read-only mirror; open issues and pull requests on the Forge.

Safely remove one or more Git worktrees and their directories, handling uncommitted changes and orphaned folders.

## Install

Version 2 runs without Node.js. If you installed an earlier version globally with npm or pnpm, uninstall it with the same package manager before switching. For example, run `npm uninstall -g @j4k-oss/worktree-remove` for the scoped npm package. Replace any `npx` invocation in your scripts with `worktree-remove`.

On macOS or Linux, install with Homebrew:

```sh
brew tap j4k-oss/tools https://code.j4k.dev/j4k-oss/homebrew-tools.git
brew trust --formula j4k-oss/tools/worktree-remove
brew install j4k-oss/tools/worktree-remove
worktree-remove --version
```

To upgrade, run `brew update` followed by `brew upgrade j4k-oss/tools/worktree-remove`. On Apple Silicon with macOS 15 (Sequoia) or later, the formula installs the release binary. On other Macs and Linux it builds from source.

To install the Apple Silicon binary without Homebrew, download the archive from the [latest release](https://code.j4k.dev/j4k-oss/worktree-remove/releases/latest) and extract `worktree-remove` to a directory on your `PATH`.

On Windows, or to install from source without Homebrew, use Rust and Cargo. From a checkout of the release you want, run:

```sh
cargo install --locked --path .
worktree-remove --version
```

## What it does

Running `worktree-remove`:

1.  Resolves the target worktree/directory (branch name, worktree path, or parent-directory name; supports `<repo>-<branch>` naming).
2.  Checks if the worktree is registered with Git.
3.  Safely handles "orphaned" directories (directories that exist but Git no longer recognizes as worktrees).
4.  Checks for uncommitted changes (if registered) and, when it finds some or Git cannot check, asks "Remove anyway?" before proceeding.
5.  Asks for a final confirmation to remove the registered worktree or orphaned directory (unless `--yes` or `--dry-run`).
6.  If you are inside the target directory, warns and switches the process to the main worktree before removal (your shell directory does not change, so after removal it may still point to a directory that no longer exists).
7.  Moves the directory to the system trash when possible (safer than `rm -rf`).
8.  Unregisters that worktree with `git worktree remove`, without pruning other worktrees.
9.  Reports the outcome when `--verbose` or `--dry-run` is used.

## Requirements

- Git with `git worktree` support
- Optional: set `WORKTREE_REMOVE_GIT_PATH` to override the git executable

## Usage

Run this from any worktree of your project. You can remove a sibling worktree, or even the worktree you are currently in.

By default, the CLI is quiet and requires an explicit target (non-interactive selection). Pass a target explicitly, or use `--interactive` to pick from a list. In a TTY it will still prompt for confirmations unless `--no-interactive`, `--yes`, or `--dry-run` is used. Use `--force` to bypass safety prompts around failures and uncommitted changes.

### Interactive Mode (Recommended)

Use the `-i` flag to open an interactive multi-select list of worktrees:

```bash
# inside any worktree for the repository
worktree-remove -i
```

This allows you to select one or more worktrees to remove from a list. All selected worktrees are checked for uncommitted changes upfront, confirmed in a single batch, and removed in parallel. A batch cannot include both a directory and one of its descendants.

### Manual Mode

You can also specify the worktree directly by:

- branch name (for worktrees on a branch)
- worktree path (works for detached HEAD worktrees)
- directory name in the parent folder (useful when there's no branch)
- `.` from the root of the linked worktree you want to remove

Note: If you pass a path that exists but isn't a registered worktree, it will be treated as an orphaned directory and moved to trash after confirmation. Path targets can point anywhere, so use caution when providing absolute or home-relative paths.
A branch or directory name that matches no registered worktree is accepted only when the directory is an orphaned worktree of this repository, whose `.git` file points into this repository. Other directories are refused; pass their path to remove them.
For safety, unregistered directories inside the main worktree are refused. If the repository uses a separate Git directory and Git cannot identify the main checkout from a linked worktree, run the command from the main checkout.
Locked worktrees are refused too, even with `--force`; run `git worktree unlock <path>` first.

```bash
worktree-remove <target...>
```

The targeting modes above map onto concrete invocations; see [Examples](#examples) for the full command list.

Detached HEAD example:

```bash
worktree-remove ../my-app-test-29
```

Sibling directory name example:

```bash
worktree-remove my-app-test-29
```

## Options

- `-i, --interactive` interactively select worktrees to remove (multi-select)
- `--no-interactive` disable all prompts and interactive selection
- `-y, --yes` assume yes for all confirmation prompts
- `-f, --force` skip safety prompts on failures and uncommitted changes (final confirmation still required unless `--yes` or `--dry-run`)
- `--dry-run` show what would be removed without making changes
- `--verbose` show detailed progress output
- `--quiet` suppress non-error output

## Examples

```bash
# remove a worktree by branch name
worktree-remove feature/login-form
```

```bash
# remove multiple worktrees at once
worktree-remove feature/login-form feature/signup hotfix/typo
```

```bash
# preview what would be removed
worktree-remove --dry-run feature/login-form feature/signup
```

```bash
# pick worktrees to remove from a list
worktree-remove --interactive
```

```bash
# remove the worktree you are currently in
worktree-remove . --yes
```

## Automation Notes

In CI or non-interactive shells, pass `--yes` or `--dry-run`. Use `--no-interactive` to prevent any prompts.

## Agent Rule

Add to your `CLAUDE.md` or `AGENTS.md`:

```markdown
# Rule: `worktree-remove` Usage

Run `worktree-remove --help` to see the available options.

Use `worktree-remove` when you need to safely remove Git worktrees.
It handles uncommitted changes and orphaned directories, and moves
directories to the system trash. If that move fails for a registered
worktree, `--force` (or `--yes` for a single worktree) lets Git delete
it permanently; without them, removal asks first or fails.
```

## After a stable release

After the Apple Silicon archive is published, follow the [Homebrew tap's update instructions](https://code.j4k.dev/j4k-oss/homebrew-tools#update-a-formula) to submit the versioned URL and SHA-256 together in a tap pull request.

## License

MIT
