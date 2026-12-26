import { invoke } from "@tauri-apps/api/core";
import type { Repo } from "../../types";
import type { ReviewTarget } from "./ipc";

export type QueueScope = { path: string | null; paths: string[] | "all" };
export type QueueState = "changed" | "current" | "missing" | "unborn"
  | "detached" | "diverged" | "repository_changed" | "missing_commit"
  | "unreadable" | "offline" | "remote";
export interface QueueRow {
  repoPath: string;
  state: QueueState;
  target: ReviewTarget | null;
  subject: string;
  timestamp: number;
}
export interface QueueEntry {
  repo: Repo;
  row?: QueueRow;
  checking: boolean;
}
export const queueGroups = ["changed", "attention", "unavailable", "unborn", "missing", "current"] as const;
export type QueueGroup = typeof queueGroups[number];

export function groupOf(row: QueueRow): QueueGroup {
  switch (row.state) {
    case "detached": case "diverged": case "repository_changed": case "missing_commit": return "attention";
    case "unreadable": case "offline": case "remote": return "unavailable";
    default: return row.state;
  }
}

export function queueRepos(repos: Repo[], scope: QueueScope): Repo[] {
  const selected = scope.path != null ? new Set([scope.path])
    : scope.paths === "all" ? null : new Set(scope.paths);
  return repos.filter(r => r.status !== "removed" && (!selected || selected.has(r.path)));
}

export function summarizeQueue(entries: QueueEntry[]) {
  const grouped = new Map<QueueGroup, QueueEntry[]>(queueGroups.map(k => [k, []]));
  let ready = 0, checking = 0, attention = 0;
  for (const entry of entries) {
    if (entry.checking) checking++;
    if (!entry.row) continue;
    const group = groupOf(entry.row);
    grouped.get(group)!.push(entry);
    if (entry.checking) continue;
    if (group === "changed") ready++;
    if (group === "attention" || group === "unavailable") attention++;
  }
  for (const list of grouped.values()) {
    list.sort((a, b) => b.row!.timestamp - a.row!.timestamp
      || a.repo.path.localeCompare(b.repo.path)
      || (a.row!.target?.branch ?? "").localeCompare(b.row!.target?.branch ?? ""));
  }
  return { grouped, ready, checking, attention };
}

// Resolve duplicate bare names by the shortest distinguishing path suffix.
// Path case on a case-sensitive volume remains meaningful.
export function parentLabels(repos: Repo[]) {
  const byName = new Map<string, string[][]>();
  const parts = repos.map(repo => {
    const parent = repo.path.replace(/\\/g, "/").split("/").slice(0, -1);
    const key = repo.name.toLocaleLowerCase();
    const group = byName.get(key) ?? [];
    group.push(parent);
    byName.set(key, group);
    return { parent, group, path: repo.path };
  });
  const labels = new Map<string, string>();
  for (const { parent, group, path } of parts) {
    if (group.length === 1) continue;
    let length = 1;
    while (length < parent.length && group.some(other => other !== parent &&
      other.slice(-length).join("/") === parent.slice(-length).join("/"))) length++;
    labels.set(path, parent.slice(-length).join("/") || "/");
  }
  return labels;
}

export const requestQueue = (demandId: number, requestId: number, paths: string[], direct: boolean) =>
  invoke<QueueRow[]>("request_review_queue", { demandId, requestId, paths, direct });
export const releaseQueue = (demandId: number) => invoke<void>("release_review_queue", { demandId });
