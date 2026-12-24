# worktree-remove

Source: https://code.j4k.dev/j4k-oss/worktree-remove. github.com/Jercik/worktree-remove is a read-only mirror; open issues and pull requests on the Forge.

Remove one or more Git worktrees, check for uncommitted changes, and move their directories to the system trash.

## Install

Choose one installation method. Before switching from a global npm or pnpm install to Homebrew or a standalone binary, remove the old command with the same package manager, for example `npm uninstall -g @j4k-oss/worktree-remove`.

On macOS or Linux, install with Homebrew:

```sh
brew tap j4k-oss/tools https://code.j4k.dev/j4k-oss/homebrew-tools.git
brew trust --formula j4k-oss/tools/worktree-remove
brew install j4k-oss/tools/worktree-remove
worktree-remove --version
```

To upgrade, run `brew update` followed by `brew upgrade j4k-oss/tools/worktree-remove`.

To install a standalone binary, download the archive for your system from the [latest release](https://code.j4k.dev/j4k-oss/worktree-remove/releases/latest) and extract `worktree-remove` to a directory on your `PATH`:

- Apple Silicon on macOS 15 or later: `aarch64-apple-darwin`
- Linux with glibc on ARM64: `aarch64-unknown-linux-gnu`
- Linux with glibc on x86-64: `x86_64-unknown-linux-gnu`

The macOS binary is not notarized. If macOS blocks it, build from source instead.

For a project install on those platforms, [configure the npm registry](https://code.j4k.dev/j4k-oss/npm-tools#install-a-published-tool), then run `pnpm add -D @j4k-oss/worktree-remove@^2.1.0` and `pnpm exec worktree-remove --version`.

On Windows, or to install from source without Homebrew, use Rust and Cargo. From a checkout of the release you want, run:

```sh
cargo install --locked --path .
worktree-remove --version
```

## Requirements

- Git with `git worktree` support
- Optional: set `WORKTREE_REMOVE_GIT_PATH` to override the git executable

## Usage

Run `worktree-remove --help` for the available options. From any worktree of your project, pass a target or use `--interactive` to choose from a list. Only the selected worktrees are unregistered.

Use `--dry-run` to preview a removal. Use `--quiet` to show only errors and prompts. It hides warnings too, so `--yes --quiet` removes a worktree with uncommitted changes without mentioning them.

Before removing a worktree, the command asks for confirmation. Uncommitted changes or a failed Git status check trigger an extra question. `--yes` approves removal even then; `--force` skips the extra question but still requires final confirmation.

If a registered worktree cannot be moved to trash, `--force` authorizes Git to delete it permanently. `--yes` alone also authorizes permanent deletion for a single registered worktree, but not for a batch.

If you remove the worktree your shell is in, change to a surviving directory afterward: the command cannot change its parent shell's working directory.

### Interactive Mode (Recommended)

Use the `-i` flag to open an interactive multi-select list of worktrees:

```bash
# inside any worktree for the repository
worktree-remove -i
```

This allows you to select one or more worktrees to remove from a list. All selected worktrees are checked for uncommitted changes upfront, confirmed in a single batch, and removed in parallel. A batch cannot include both a directory and one of its descendants.

### Manual Mode

Select a registered worktree by branch, path, or directory name. For a detached HEAD, use the path or directory name. From the root of the linked worktree you want to remove, you can pass `.`.

Unregistered directories are looked up by name beside the main worktree, regardless of where you run the command. For example, if the main worktree is `project`, an orphaned sibling named `project-topic` can be selected as `project-topic` or `topic`. Its `.git` file must point into this repository. An explicit path can select an unregistered directory even if it has no connection to this repository. Check the target with `--dry-run` before moving it to trash.

For safety, unregistered directories inside the main worktree are refused. Locked worktrees are refused too, even with `--force`; run `git worktree unlock <path>` first.

If the repository uses a separate Git directory and Git cannot identify the main checkout from a linked worktree, run the command from the main checkout.

```bash
worktree-remove <target...>
```

Detached HEAD example:

```bash
worktree-remove ../my-app-test-29
```

Sibling directory name example:

```bash
worktree-remove my-app-test-29
```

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
# from a linked worktree's root, remove that worktree
worktree-remove . --yes
```

## Automation Notes

In CI or non-interactive shells, pass `--yes` or `--dry-run`. Use `--no-interactive` to prevent any prompts.

## Agent Rule

Add to your `CLAUDE.md` or `AGENTS.md`:

```markdown
# Rule: `worktree-remove` Usage

Use the installed `worktree-remove` command when you need to safely remove Git worktrees.
Preview removals with `--dry-run`. `--yes` removes worktrees even when
they contain uncommitted changes, without asking for confirmation.
The command moves directories to the system trash. If that move fails for a registered
worktree, `--force` (or `--yes` for a single worktree) lets Git delete
it permanently; without them, removal asks first or fails.
```

## After a stable release

After the release archives are available, [update the Homebrew formula](https://code.j4k.dev/j4k-oss/homebrew-tools#update-a-formula) and [publish the new npm version](https://code.j4k.dev/j4k-oss/npm-tools#publish-a-package).

## License

MIT
