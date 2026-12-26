import { useEffect, useMemo, useRef, useState } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { Repo } from "../types";
import { onPanelShown, onTimelineInvalidated } from "../lib/ipc";
import { sameCanonicalPath } from "../lib/repoCatalog";
import { allocateHistoryDemandId } from "../lib/searchDemand";
import {
  requestQueue, releaseQueue, summarizeQueue, type QueueEntry, type QueueRow,
} from "../lib/review/queue";

interface Progress { requestId: number; rows: QueueRow[] }
type Item = { row?: QueueRow; checking: boolean; failed?: boolean; removed?: boolean };
type Model = { key: string; items: Map<string, Item> };

export function useReviewQueue(active: boolean, repos: Repo[]) {
  const [model, setModel] = useState<Model>({ key: "", items: new Map() });
  const labels = useRef(new Map<string, Item>());
  const actions = useRef<{
    reload: () => void;
    retry: (path: string) => void;
    status: (path: string, state: Repo["status"]) => void;
  } | null>(null);
  // Status and recency can change *during* a retry. Only membership
  // changes start a different demand and discard explicit drive checks.
  const key = active && repos.length ? JSON.stringify(repos.map(r => r.path).sort()) : "";
  const statuses = useRef(new Map<string, Repo["status"]>());
  useEffect(() => {
    const next = new Map<string, Repo["status"]>();
    if (active) for (const repo of repos) {
      next.set(repo.path, repo.status);
      const was = statuses.current.get(repo.path);
      if (was && was !== repo.status) actions.current?.status(repo.path, repo.status);
    }
    statuses.current = next;
  }, [active, repos]);

  useEffect(() => {
    if (!key) {
      setModel(previous => previous.key ? { key: "", items: new Map() } : previous);
      return;
    }
    const paths = Array.from(statuses.current.keys());
    const allowed = new Set(paths);
    const demandId = allocateHistoryDemandId();
    const subscriptions: UnlistenFn[] = [];
    const latest = new Map<string, number>();
    const pending = new Set<string>();
    const directPaths = new Set<string>();
    const probing = new Set<string>();
    const timers = new Set<number>();
    const items = new Map<string, Item>();
    let disposed = false;
    let pendingTimer: number | undefined;
    const publish = () => {
      if (disposed) return;
      labels.current = items;
      setModel({ key, items: new Map(items) });
    };
    // Retain the old labels in place while rechecking. A pending row is
    // never included in a confirmed count and cannot open a stale target.
    const markPending = (path: string) => {
      const row = items.get(path)?.row;
      items.set(path, { row, checking: true });
    };
    function progress({ requestId, rows }: Progress) {
      if (disposed) return;
      let changed = false;
      for (const row of rows) {
        if (latest.get(row.repoPath) !== requestId) continue;
        changed = true;
        items.set(row.repoPath, { row, checking: false });
      }
      if (changed) publish();
    }
    async function load(batch: string[], direct = false) {
      if (disposed || !batch.length) return;
      const id = allocateHistoryDemandId();
      for (const path of batch) {
        if (direct) probing.add(path);
        pending.delete(path);
        latest.set(path, id);
        markPending(path);
      }
      publish();
      let timeout: number | undefined;
      try {
        const task = requestQueue(demandId, id, batch, direct);
        const rows = await (direct ? Promise.race([task, new Promise<never>((_, reject) => {
          timeout = window.setTimeout(() => reject(new Error("Drive unavailable")), 8000);
          timers.add(timeout);
        })]) : task);
        if (disposed) return;
        // The final result is authoritative, even if an intermediate event
        // was lost. Omitted paths are excluded, stale or duplicate aliases.
        const resolved = new Map(rows.map(row => [row.repoPath, row]));
        for (const path of batch) {
          if (latest.get(path) !== id) continue;
          latest.delete(path);
          const row = resolved.get(path);
          if (direct && !row?.target) directPaths.delete(path);
          items.set(path, { row, checking: false, removed: !row });
        }
      } catch {
        if (disposed) return;
        for (const path of batch) {
          if (latest.get(path) !== id) continue;
          latest.delete(path);
          if (direct) directPaths.delete(path);
          items.set(path, { checking: false, failed: true,
            row: { repoPath: path, target: null, state: "unreadable", subject: "", timestamp: 0 } });
        }
      } finally {
        if (timeout != null) { window.clearTimeout(timeout); timers.delete(timeout); }
        if (direct) {
          probing.delete(batch[0]);
          if (pending.has(batch[0])) scheduleRefresh();
        }
        publish();
      }
    }
    function refresh(batch: string[]) {
      const available = batch.filter(path => !probing.has(path));
      void load(available.filter(path => !directPaths.has(path)));
      // A drive the user checked explicitly keeps using the isolated lane
      // until the scope closes. Do not run several probes into its one slot.
      void (async () => {
        for (const path of available.filter(p => directPaths.has(p))) {
          if (disposed) return;
          await load([path], true);
        }
      })();
    }
    function scheduleRefresh() {
      if (disposed || pendingTimer != null) return;
      pendingTimer = window.setTimeout(() => {
        pendingTimer = undefined;
        refresh([...pending]);
      }, 100);
    }
    function invalidate(path: string) {
      if (disposed || !path) return;
      const match = allowed.has(path) ? path : paths.find(p => sameCanonicalPath(path, p));
      if (!match) return;
      latest.delete(match);
      pending.add(match);
      markPending(match);
      publish();
      scheduleRefresh();
    }
    async function subscribe(subscription: Promise<UnlistenFn>) {
      const stop = await subscription;
      if (disposed) stop(); else subscriptions.push(stop);
    }
    for (const path of paths) items.set(path, { row: labels.current.get(path)?.row, checking: true });
    publish();
    void Promise.allSettled([
      subscribe(listen<Progress>("review://queue-rows", e => progress(e.payload))),
      subscribe(listen<string>("review://baseline-changed", e => invalidate(e.payload))),
      subscribe(onTimelineInvalidated(change => invalidate(change.repoPath))),
      subscribe(onPanelShown(() => { if (!disposed) refresh(paths); })),
    ]).then(() => {
      if (disposed) return;
      actions.current = {
        reload: () => refresh(paths),
        retry: path => {
          if (!allowed.has(path) || probing.has(path)) return;
          directPaths.add(path);
          void load([path], true);
        },
        status: (path, state) => {
          if (state !== "active") directPaths.delete(path);
          if (state === "active" && probing.has(path)) return;
          invalidate(path);
        },
      };
      void load(paths);
    });
    return () => {
      disposed = true;
      actions.current = null;
      subscriptions.forEach(stop => stop());
      window.clearTimeout(pendingTimer);
      timers.forEach(t => window.clearTimeout(t));
      void releaseQueue(demandId).catch(() => {});
    };
  }, [key]);

  return useMemo(() => {
    const entries: QueueEntry[] = [];
    let failed = false;
    for (const repo of repos) {
      const item = key && key === model.key ? model.items.get(repo.path) : undefined;
      if (item?.removed) continue;
      if (item?.failed) failed = true;
      entries.push({ repo, row: item?.row, checking: item?.checking ?? true });
    }
    return {
      ...summarizeQueue(entries), entries, failed,
      retry: (path: string) => actions.current?.retry(path),
      refresh: () => actions.current?.reload(),
    };
  }, [key, model, repos]);
}

export type ReviewQueueResult = ReturnType<typeof useReviewQueue>;
