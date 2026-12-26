import type { FilePatch } from "../../types";
import type { ReviewSnapshot } from "./ipc";
import { boundedContext, CONTEXT_BYTE_BUDGET, patchForClipboard, utf8Bytes } from "../contextBudget";

/** Plan once. The metadata list can outlive the much smaller patch budget. */
export function planReviewCopy(snapshot: ReviewSnapshot, selected: Set<string>) {
  const files = snapshot.files.filter(f => selected.has(f.id));
  if (files.some(f => f.untrackedState)) throw new Error("Untracked file has not been loaded for review");
  const patchIds = new Set(files.filter(f => !f.isBinary && f.insertions + f.deletions <= 1200)
    .slice(0, 32).map(f => f.id));
  return { snapshot, files, patchIds };
}

/** Injectable reader keeps the byte/omission policy testable without native IPC. */
export async function buildReviewContext({ snapshot, files, patchIds }: ReturnType<typeof planReviewCopy>,
  read: (id: string) => Promise<FilePatch>): Promise<string> {
  const overLimit = snapshot.files.filter(f => f.untrackedState === "size_limit").length;
  const lines = ["# gitwink work review", `Repository: ${snapshot.repoName}`,
    `Mode: ${snapshot.mode}`, `Branch: ${snapshot.branch}`,
    `Base: ${snapshot.base ?? "empty tree"}`, `Head: ${snapshot.head ?? "unborn HEAD"}`,
    `Snapshot: ${snapshot.id} at ${new Date(snapshot.createdAt * 1000).toISOString()}`,
    ...(snapshot.fingerprint ? [`Index/tracked content and worktree metadata fingerprint: ${snapshot.fingerprint}`] : []),
    `Selected: ${files.length}/${snapshot.files.length} changed files`, "", "## Selected files"];
  let listed = 0;
  let used = utf8Bytes(lines.join("\n"));
  for (const f of files) {
    const line = `- [${f.group}/${f.status}] ${JSON.stringify(f.path)}${f.oldPath ? ` (from ${JSON.stringify(f.oldPath)})` : ""} +${f.insertions} -${f.deletions}; bytes ${f.oldSize ?? "absent"} → ${f.newSize ?? "absent"}${f.isBinary ? " [binary omitted]" : ""}`;
    if (used + utf8Bytes(line) > 16 * 1024) break;
    lines.push(line); used += utf8Bytes(line) + 1; listed++;
  }
  if (listed < files.length) lines.push(`[OMITTED: ${files.length - listed} selected file descriptions exceed metadata budget]`);
  if (files.length < snapshot.files.length) lines.push(`[OMITTED: ${snapshot.files.length - files.length} files were not selected]`);
  if (overLimit) lines.push(`[OMITTED: ${overLimit} untracked files exceed the 256 MiB review budget]`);
  lines.push("", "## Patches");
  used = utf8Bytes(lines.join("\n"));
  for (const f of files) {
    if (f.isBinary) continue;
    if (!patchIds.has(f.id)) {
      const notice = `[OMITTED: ${JSON.stringify(f.path)} exceeds patch count/line budget]`;
      if (used + utf8Bytes(notice) > CONTEXT_BYTE_BUDGET - 512) break;
      lines.push(notice); used += utf8Bytes(notice) + 1; continue;
    }
    const patch = patchForClipboard(await read(f.id));
    if (used + utf8Bytes(patch) > CONTEXT_BYTE_BUDGET - 512) {
      lines.push(`[OMITTED: ${JSON.stringify(f.path)} and remaining patches exceed byte budget]`); break;
    }
    lines.push(patch); used += utf8Bytes(patch) + 1;
  }
  return boundedContext(lines.join("\n"));
}
