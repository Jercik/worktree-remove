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

Run `worktree-remove --help` for the available options. From any worktree of your project, pass a target or use `--interactive` to choose from a list. A batch cannot include both a directory and one of its descendants.

Use `--dry-run` to preview a removal. Use `--quiet` to show only errors and prompts. It hides previews and separate warnings. With `--quiet`, either `--yes` or `--force` can leave uncommitted changes unmentioned, even at the final `--force` prompt.

Before removing a worktree, the command asks for confirmation. For a worktree registered with this repository, uncommitted changes or a failed Git status check trigger an extra question. `--force` skips the extra question. `--yes` approves all confirmations, including the final one even with `--force`.

If a registered worktree cannot be moved to trash, `--force` authorizes Git to delete it permanently. `--yes` alone authorizes permanent deletion only when the sole target is a registered worktree. Multiple names for the same worktree count once.

If you remove the worktree your shell is in, change to a surviving directory afterward: the command cannot change its parent shell's working directory.

### Interactive Mode (Recommended)

With a terminal on stdin and stderr and `CI` unset, use `-i` to choose worktrees from a list. The picker ignores any targets you pass on the command line. With `--yes` and no `--dry-run`, pressing Enter approves removal even if the checks find local changes.

If trash fails during removal:

- With `--force`, approving removal also permits Git to delete any selected worktree permanently.
- With `--yes` alone, Git can permanently delete a worktree only if you selected just one.
- Without either flag, the command asks separately before permanently deleting a single selection. In a batch, it reports the failure instead of asking Git to delete that worktree.

Preview your selection without `--quiet` so you can read the proposed actions on stderr:

```bash
# inside any worktree for the repository
worktree-remove -i --dry-run
```

To remove worktrees, run the picker again without `--dry-run` and check your selection. The command checks selected checkouts for uncommitted changes. Unless you pass `--yes`, it asks you to confirm your selection. If you select more than one worktree, it removes them in parallel.

### Manual Mode

Select a registered worktree by branch, path, or directory name. Prefix a relative path with `./` to avoid matching a branch first. For a detached HEAD, use the path or directory name. From the root of the linked worktree you want to remove, you can pass `.`.

Unregistered directories are looked up by name beside the main worktree, regardless of where you run the command. For example, if the main worktree is `project`, an orphaned sibling named `project-topic` can be selected as `project-topic` or `topic`. To select an unregistered directory by name, its `.git` file must point into this repository.

Explicit paths, including names starting with a dot, can select directories unrelated to this repository. Check the directory before approving removal. It can contain an unlocked worktree that moves to trash with its parent and stays registered in Git.

The command follows symlinks in parent directories. If a registered checkout now resolves to a different location, the command refuses to remove it by either path or to remove a directory containing its new location. It also protects links along the registered path, directories containing those links and directories traversed before a `..` step in a link. If you moved the checkout, use `git worktree repair` with its new path.

If the target itself is a symlink, it must point to a directory. When the preview says `unregistered symlink (link only)`, only the link moves to trash.

Preview the target with `--dry-run` without `--quiet`. The command does not check unregistered directories for local changes. Inspect them yourself before approving removal.

For safety, unregistered directories inside the main worktree are refused. Locked worktrees are refused too, even with `--force`; run `git worktree unlock <path>` first.

If the repository uses a separate Git directory and Git cannot identify the main checkout from a linked worktree, run the command from the main checkout.

To remove a checkout with a detached HEAD, preview the path first. Check that the target is registered. Then run the command without `--dry-run` and look for `detached HEAD` in the confirmation before approving removal:

```bash
worktree-remove --dry-run ../my-app-test-29
```

To select a sibling by name, preview that name first. A matching branch takes precedence. Omit `--dry-run` only after checking the path:

```bash
worktree-remove --dry-run my-app-test-29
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
worktree-remove .
```

## Automation Notes

In CI or non-interactive shells, supply targets without `--interactive`. For a preview on stderr, use `--dry-run` without `--quiet`. Use `--no-interactive` to prevent prompts. Removal without prompts requires `--yes`.

`--yes` approves removal even with uncommitted changes. If trash fails, Git may permanently delete a registered worktree with `--yes` alone when it’s the only target after resolving aliases. Adding `--force` extends this permission to registered worktrees in a batch.

## Agent Rule

Add this rule to `AGENTS.md`. To share it with Claude Code, import it from `CLAUDE.md` with `@AGENTS.md`.

```markdown
# Rule: `worktree-remove` Usage

Preview all intended targets together with `worktree-remove --dry-run <target>...`. Read stderr and omit `--quiet`.
Check the paths. An explicit path can select an unrelated directory. Check for local changes yourself in targets labeled `unregistered directory` or `orphaned directory`.

`--yes` approves removal even with uncommitted changes. If trash fails for a registered worktree, `--force` lets Git delete it permanently. `--yes` alone also permits permanent deletion when that worktree is the sole target after resolving aliases.
```

## After a stable release

After the release archives are available, [update the Homebrew formula](https://code.j4k.dev/j4k-oss/homebrew-tools#update-a-formula) and [publish the new npm version](https://code.j4k.dev/j4k-oss/npm-tools#publish-a-package).

## License

MIT
