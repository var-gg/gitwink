import type { ReviewFile } from "./ipc";

type Selection = { active: string | null; selected: Set<string> };

/** A refresh can retain tracked choices. Never grant access to a new or
 * untracked path just because another snapshot happened to use its name. */
export function initialReviewSelection(files: ReviewFile[], previous?: Selection): Selection {
  const tracked = files.filter(file => file.group !== "untracked");
  return {
    active: tracked.find(f => previous?.active === f.id)?.id ?? tracked[0]?.id ?? null,
    selected: new Set(tracked.filter(f => !previous || previous.selected.has(f.id)).map(f => f.id)),
  };
}

/** One projection for the list, count, clipboard payload and IPC allowlist.
 * Clearing the filter restores choices outside it without copying them early. */
export function reviewScope(files: ReviewFile[], query: string, selected: Set<string>) {
  const needle = query.toLowerCase();
  const visible = needle ? files.filter(f => f.path.toLowerCase().includes(needle)
    || f.oldPath?.toLowerCase().includes(needle)) : files;
  const copyIds = new Set(visible.filter(f => selected.has(f.id)).map(f => f.id));
  return { visible, copyIds, hidden: selected.size - copyIds.size };
}
