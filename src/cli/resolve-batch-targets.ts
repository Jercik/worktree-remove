/**
 * Resolve multiple worktree targets for batch removal.
 *
 * For each target: resolves path, asserts safety, checks directory existence,
 * checks uncommitted changes, and gathers display info.
 */

import { directoryExists } from "../fs/check-directory-exists.js";
import { normalizePathKey } from "../fs/normalize-path-key.js";
import { checkUncommittedChanges } from "../git/check-uncommitted-changes.js";
import { assertRemovalSafe } from "../worktree/assert-removal-safe.js";
import { getRemovalDisplayInfo, type RemovalDisplayInfo } from "../worktree/get-removal-display.js";
import { resolveRemovalTarget } from "../worktree/resolve-removal-target.js";
import type { UncommittedChanges } from "../git/check-uncommitted-changes.js";
import type { WorktreeEntry } from "../git/worktree-entry.js";

export interface ResolvedTarget {
  targetPath: string;
  registeredPath: string | undefined;
  directoryExists: boolean;
  uncommittedChanges: UncommittedChanges;
  displayInfo: RemovalDisplayInfo;
}

interface ResolveBatchInput {
  targets: string[];
  cwd: string;
  mainPath: string;
  commonDir: string;
  worktrees: WorktreeEntry[];
}

export async function resolveBatchTargets(input: ResolveBatchInput): Promise<ResolvedTarget[]> {
  const resolved: ResolvedTarget[] = [];
  const seenPaths = new Set<string>();

  // Failing on the first invalid target is safe because resolution runs before
  // confirmation or removal (Phase 1), so no worktrees have been modified yet.
  for (const target of input.targets) {
    const trimmedInput = target.trim();
    if (!trimmedInput) {
      continue;
    }

    const resolvedTarget = await resolveRemovalTarget({
      input: trimmedInput,
      cwd: input.cwd,
      mainPath: input.mainPath,
      commonDir: input.commonDir,
      worktrees: input.worktrees,
      platform: process.platform,
    });

    const pathKey = normalizePathKey(resolvedTarget.targetPath);
    if (seenPaths.has(pathKey)) {
      continue;
    }
    seenPaths.add(pathKey);

    assertRemovalSafe({
      targetPath: resolvedTarget.targetPath,
      mainPath: input.mainPath,
      registeredWorktree: resolvedTarget.registeredWorktree,
    });

    const registeredPath = resolvedTarget.registeredWorktree?.path;
    const directoryExists_ = await directoryExists(resolvedTarget.targetPath);
    const uncommittedChanges: UncommittedChanges =
      registeredPath !== undefined && directoryExists_
        ? checkUncommittedChanges(registeredPath)
        : { state: "none" };

    const displayInfo = getRemovalDisplayInfo({
      cwd: input.cwd,
      ...resolvedTarget,
    });

    resolved.push({
      targetPath: resolvedTarget.targetPath,
      registeredPath,
      directoryExists: directoryExists_,
      uncommittedChanges,
      displayInfo,
    });
  }

  return resolved;
}
