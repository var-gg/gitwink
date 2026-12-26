// Single-repo timeline — virtualized DAG (lane graph).
//
// The repo's full commit list is held in memory (the lane algorithm has to
// thread parent links through the whole history), but only the rows in —
// and just around — the viewport are mounted as DOM; a top/bottom spacer
// stands in for the rest. The lane SVG is windowed the same way: only the
// nodes/edges intersecting the visible band are emitted. So a 100k-commit
// repo never puts 100k <li> + ~200k SVG nodes in the document.
//
// Lane geometry is COMPUTED from a fixed row height (plus the one measured
// inline expansion), never measured back from the DOM — the old per-row
// offsetTop sweep was an O(n) forced reflow on every layout change.

import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from "react";
import { useLingui } from "@lingui/react/macro";

import { bridgeParents } from "../lib/bridge";
import { colorForBranch } from "../lib/colors";
import {
  buildCommitMenuItems,
  copyCommitAiContext,
} from "../lib/commitClipboard";
import {
  shouldApplyAnchoredRow,
  shouldRestoreAnchorExpansion,
} from "../lib/controlHandoff";
import { computeLanes, type LaneEdge } from "../lib/lanes";
import { openDiff, prefetchCommit } from "../lib/ipc";
import { timeAgo } from "../lib/relativeTime";
import { timelineRowH, useUiScale } from "../lib/settings";
import type { BranchInfo, CommitSummary } from "../types";
import { ChangedFiles } from "./ChangedFiles";
import { CommitDetail } from "./CommitDetail";
import { ContextMenu, type MenuItem } from "./ContextMenu";
import type { ExpansionControl } from "./TimelineWindowed";
import { LaneGraph } from "./LaneGraph";
import { panelMessages } from "../i18n/messages/panel";
import { translate } from "../i18n/translate";
import { commitMenuLabels } from "../i18n/clipboard";

/** Extra rows rendered above/below the viewport for scroll smoothness. */
const OVERSCAN = 8;
/** Row-index chunk size for the edge bucket index. The visible-edge query
 * then touches only the one or two chunks the viewport spans, keeping it
 * sub-linear in the repo's commit count. */
const EDGE_CHUNK = 512;

interface Props {
  inactive?: boolean;
  /** The rows to render, newest-first (author filter already applied). */
  commits: CommitSummary[];
  /** The unfiltered list `commits` was narrowed from. When it differs
   *  from `commits`, the rows are not ancestry-closed — parent links are
   *  bridged through the hidden commits (lib/bridge.ts) so the DAG stays
   *  coherent instead of leaking a lane per filtered-out parent. */
  allCommits?: CommitSummary[];
  /** Branch list — colors the DAG lanes by branch identity. */
  branches?: BranchInfo[];
  /** Filter signature (branch / window / author). A change means the user
   *  picked a different view → reset selection / expansion / scroll. A pure
   *  commits refresh under the same signature (a background re-pull driven
   *  by refreshNonce) keeps the view, so a mid-view click isn't yanked back
   *  to the top. */
  resetKey?: string;
  /** Warp landing (search → jump). When `nonce` changes, the row for
   *  `hash` is selected, centred in the viewport and pulsed — retried as
   *  `commits` refreshes until the hash is actually loaded. */
  anchor?: { hash: string; nonce: number; expand?: boolean } | null;
  /** File-history "thread" mode: the rows are a sparse subset of history
   *  (the commits that touched one file), so their real parents aren't in
   *  the list and the DAG would shatter into disconnected lanes. Instead we
   *  draw a single spine linking each revision to the next older one —
   *  dashed, to signal the (untouching) commits bridged over. */
  linear?: boolean;
  /** Filled with the collapse control App's Esc cascade drives. */
  expansionControlRef?: React.MutableRefObject<ExpansionControl | null>;
}

/** Full local datetime for hover tooltips — 24-hour, 2-digit components in
 * the user's locale so it's unambiguous regardless of region. */
function formatFullTime(unixSeconds: number, locale?: string): string {
  return new Date(unixSeconds * 1000).toLocaleString(locale, {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
}

export function Timeline({
  inactive,
  commits,
  allCommits,
  branches,
  resetKey,
  anchor,
  linear,
  expansionControlRef,
}: Props) {
  const { i18n } = useLingui();
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportH, setViewportH] = useState(0);
  const [selected, setSelected] = useState(0);
  const [expandedHash, setExpandedHash] = useState<string | null>(null);
  // Live mirror so the stable measureExpansion ref callback can tell a real
  // collapse from the expansion merely leaving the render band.
  const expandedHashRef = useRef<string | null>(null);
  expandedHashRef.current = expandedHash;
  const [copyStatus, setCopyStatus] = useState<"idle" | "copied" | "error">(
    "idle",
  );
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
    items: MenuItem[];
  } | null>(null);
  // Measured pixel height of the one open inline expansion (0 = none) —
  // folded into the virtualization so the expanded row's extra height is
  // exact and the expansion survives scrolling.
  const [expansionH, setExpansionH] = useState(0);

  const scrollRef = useRef<HTMLDivElement | null>(null);
  const expansionObserver = useRef<ResizeObserver | null>(null);
  const hoverTimers = useRef(new Map<string, number>());
  // Track the open commit's previous index so a same-filter re-pull that
  // shifts indices can follow it (and adjust scroll) instead of leaving the
  // selection on whatever now sits at the old index.
  const prevExpandedIdxRef = useRef(-1);
  const prevExpandedHashRef = useRef<string | null>(null);
  const prevResetKeyRef = useRef(resetKey);

  const total = commits.length;

  // Single-repo row height tracks the UI-scale setting; the lane +
  // virtualization geometry below recomputes whenever it changes. ROW_H
  // stays an exact integer the CSS --timeline-row-h mirrors.
  const ROW_H = timelineRowH(useUiScale());

  // ----- lane layout: precomputed once over the full history -----
  const headBranch = branches?.find((b) => b.isHead)?.name ?? null;
  const graph = useMemo(() => {
    const colorFn = (c: CommitSummary) =>
      colorForBranch(c.branchLabel ?? headBranch);
    // File-history thread: link each revision to the NEXT older one in the
    // list, ignoring the real DAG (whose parents aren't in this sparse set).
    // One straight spine, dashed like a bridged view.
    if (linear) {
      const nextHash = new Map<string, string>();
      for (let i = 0; i < commits.length - 1; i++) {
        nextHash.set(commits[i].hash, commits[i + 1].hash);
      }
      return computeLanes(commits, colorFn, (c) => {
        const n = nextHash.get(c.hash);
        return n ? [{ hash: n, bridged: true }] : [];
      });
    }
    // Author-filtered view (rows ⊂ allCommits): bridge parent links
    // through the hidden commits. The unfiltered case passes the same
    // array reference, skipping the walk entirely.
    if (allCommits && allCommits !== commits) {
      const visible = new Set(commits.map((c) => c.hash));
      const effective = bridgeParents(allCommits, (c) => visible.has(c.hash));
      return computeLanes(commits, colorFn, (c) => effective.get(c.hash) ?? []);
    }
    return computeLanes(commits, colorFn);
  }, [commits, allCommits, headBranch, linear]);

  // Edge bucket index — each edge is filed under every row-index chunk it
  // spans. The visible-edge query then reads just the chunk(s) the viewport
  // covers instead of scanning every edge in the repo. Rebuilt only when the
  // commit list changes (the spans are index-space, expansion-independent).
  const edgeChunks = useMemo(() => {
    const chunks: number[][] = [];
    graph.edges.forEach((e, ei) => {
      const a = e.fromIdx;
      const b = e.toIdx >= 0 ? e.toIdx : total; // off-window parent → bottom
      const c0 = Math.floor(Math.min(a, b) / EDGE_CHUNK);
      const c1 = Math.floor(Math.max(a, b) / EDGE_CHUNK);
      for (let c = c0; c <= c1; c++) (chunks[c] ??= []).push(ei);
    });
    return chunks;
  }, [graph, total]);

  // ----- virtual range (the one open expansion folded into the geometry) ---
  // Global index of the open expansion's row, or -1 when nothing is open /
  // the expanded commit is no longer in the list. Memoized: with the full
  // commit array in hand this findIndex is O(n) — it must not re-run on
  // every scroll frame.
  const expandedIndex = useMemo(
    () =>
      expandedHash ? commits.findIndex((c) => c.hash === expandedHash) : -1,
    [commits, expandedHash],
  );
  const expH = expandedIndex >= 0 ? expansionH : 0;
  // content-Y of the top of row `i` — rows below the expansion sit `expH`
  // lower than their bare row-height position.
  const offsetOfRow = (i: number) =>
    i * ROW_H + (expandedIndex >= 0 && i > expandedIndex ? expH : 0);
  // inverse: the row index whose slot contains content-y `y`.
  const rowAtOffset = (y: number) => {
    if (expandedIndex < 0 || expH === 0) return Math.floor(y / ROW_H);
    const expTop = (expandedIndex + 1) * ROW_H;
    if (y < expTop) return Math.floor(y / ROW_H);
    if (y < expTop + expH) return expandedIndex;
    return expandedIndex + 1 + Math.floor((y - expTop - expH) / ROW_H);
  };
  const totalHeight = total * ROW_H + (expandedIndex >= 0 ? expH : 0);
  const first = Math.max(0, rowAtOffset(scrollTop) - OVERSCAN);
  const last = Math.min(
    total,
    rowAtOffset(scrollTop + viewportH) + OVERSCAN + 1,
  );
  const visible = commits.slice(first, last);
  const padTop = offsetOfRow(first);
  const padBottom = Math.max(0, totalHeight - offsetOfRow(last));
  const bandHeight = Math.max(0, offsetOfRow(last) - padTop);
  // content-Y centre of row `idx` — the lane SVG's node/edge anchor.
  const cy = (idx: number) => offsetOfRow(idx) + ROW_H / 2;
  // Ref mirror so the selection-scroll effect reads the live geometry
  // without depending on (and re-firing for) every expansion resize.
  const offsetOfRowRef = useRef(offsetOfRow);
  offsetOfRowRef.current = offsetOfRow;

  // Edges whose row span intersects the visible band — read from the bucket
  // index, then precisely re-tested (a chunk is coarser than the band).
  const visibleEdges = useMemo<LaneEdge[]>(() => {
    if (last <= first) return [];
    const c0 = Math.floor(first / EDGE_CHUNK);
    const c1 = Math.floor((last - 1) / EDGE_CHUNK);
    const seen = new Set<number>();
    const out: LaneEdge[] = [];
    for (let c = c0; c <= c1; c++) {
      const bucket = edgeChunks[c];
      if (!bucket) continue;
      for (const ei of bucket) {
        if (seen.has(ei)) continue;
        seen.add(ei);
        const e = graph.edges[ei];
        const a = e.fromIdx;
        const b = e.toIdx >= 0 ? e.toIdx : total;
        if (Math.min(a, b) < last && Math.max(a, b) >= first) out.push(e);
      }
    }
    return out;
  }, [edgeChunks, graph, total, first, last]);

  // ----- viewport height (fixed panel, but observe to stay robust) -----
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const measure = () => setViewportH(el.clientHeight);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  // Fresh filter (branch / window / author swap) — reset selection,
  // expansion, and scroll back to the newest commit. Keyed on the filter
  // signature, NOT the commits array: a background re-pull under the same
  // filter (a panel re-summon / scan-complete bumps refreshNonce, which
  // refetches commits into a new array) keeps the view, so a mid-view click
  // isn't yanked back to the top. The repo swap is handled one level up by
  // a remount (App keys Timeline on the repo path).
  useEffect(() => {
    setSelected(0);
    setExpandedHash(null);
    setScrollTop(0);
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
  }, [resetKey]);

  // Warp landing — select + centre + pulse the anchored commit. Declared
  // AFTER the resetKey effect so on a warp (which changes both) the anchor
  // scroll wins over the reset-to-top within the same effect pass. Retries
  // on every commits refresh until the hash is present (the repo's list
  // loads async after a warp switches repo/filters). A target beyond the
  // loaded cap can never apply — surface that as an inline notice instead
  // of silently opening the repo at the top.
  const [pulseHash, setPulseHash] = useState<string | null>(null);
  const [anchorMiss, setAnchorMiss] = useState<string | null>(null);
  const anchorAppliedRef = useRef(0);
  const anchorAppliedIndexRef = useRef(-1);
  const anchorTrackingNonceRef = useRef(0);
  const anchorResetKeyRef = useRef<string | undefined>(undefined);
  const anchorExpansionHashRef = useRef<string | null>(null);
  const anchorExpansionHeightRef = useRef(-1);
  const pulseTimerRef = useRef<number | null>(null);
  const retireAnchorTracking = useCallback(() => {
    anchorTrackingNonceRef.current = 0;
  }, []);

  useEffect(
    () => () => {
      if (pulseTimerRef.current != null) {
        window.clearTimeout(pulseTimerRef.current);
      }
    },
    [],
  );

  useEffect(() => {
    if (!anchor) {
      setAnchorMiss(null);
      anchorAppliedIndexRef.current = -1;
      anchorTrackingNonceRef.current = 0;
      anchorResetKeyRef.current = undefined;
      anchorExpansionHashRef.current = null;
      anchorExpansionHeightRef.current = -1;
      return;
    }
    const idx = commits.findIndex((c) => c.hash === anchor.hash);
    if (idx < 0) {
      // The list for this view has loaded and the target isn't in it — it's
      // older than the newest N commits the panel loads. Keep retrying on
      // later refreshes, but tell the user what happened meanwhile.
      if (commits.length > 0) setAnchorMiss(anchor.hash.slice(0, 7));
      return;
    }
    const rowNeedsLanding = shouldApplyAnchoredRow(
        anchor.nonce,
        anchorAppliedRef.current,
        anchorTrackingNonceRef.current,
        idx,
        anchorAppliedIndexRef.current,
      );
    const expansionLayoutChanged =
      anchorTrackingNonceRef.current === anchor.nonce &&
      anchor.expand === true &&
      expandedHash === anchor.hash &&
      (anchorExpansionHashRef.current !== expandedHash ||
        anchorExpansionHeightRef.current !== expansionH);
    const viewResetWhileTracking =
      anchorTrackingNonceRef.current === anchor.nonce &&
      anchorResetKeyRef.current !== resetKey;
    const expansionPresentationDrift = shouldRestoreAnchorExpansion(
      anchor.nonce,
      anchorTrackingNonceRef.current,
      anchor.hash,
      anchor.expand === true,
      expandedHash,
    );
    if (
      !rowNeedsLanding &&
      !expansionLayoutChanged &&
      !viewResetWhileTracking &&
      !expansionPresentationDrift
    ) {
      setAnchorMiss(null);
      return;
    }
    const isNewLanding = anchor.nonce !== anchorAppliedRef.current;
    const rowMoved = idx !== anchorAppliedIndexRef.current;
    setAnchorMiss(null);
    anchorAppliedRef.current = anchor.nonce;
    anchorAppliedIndexRef.current = idx;
    anchorTrackingNonceRef.current = anchor.nonce;
    anchorResetKeyRef.current = resetKey;
    if (expandedHash === anchor.hash) {
      anchorExpansionHashRef.current = expandedHash;
      anchorExpansionHeightRef.current = expansionH;
    } else {
      anchorExpansionHashRef.current = null;
      anchorExpansionHeightRef.current = -1;
    }
    setSelected(idx);
    if (
      isNewLanding ||
      viewResetWhileTracking ||
      expansionPresentationDrift
    ) {
      setExpandedHash(anchor.expand ? anchor.hash : null);
    }
    const el = scrollRef.current;
    if (el) {
      const top =
        offsetOfRowRef.current(idx) -
        Math.max(0, (el.clientHeight - ROW_H) / 2);
      el.scrollTop = Math.max(0, top);
      setScrollTop(el.scrollTop);
    }
    if (isNewLanding || rowMoved || viewResetWhileTracking) {
      setPulseHash(anchor.hash);
      if (pulseTimerRef.current != null) {
        window.clearTimeout(pulseTimerRef.current);
      }
      pulseTimerRef.current = window.setTimeout(() => {
        setPulseHash(null);
        pulseTimerRef.current = null;
      }, 2600);
    }
  }, [anchor, commits, expandedHash, expansionH, resetKey, ROW_H]);

  // Keep `selected` in range as the commit list changes.
  useEffect(() => {
    if (selected > total - 1) setSelected(Math.max(0, total - 1));
  }, [total, selected]);

  // Follow the open commit across a same-filter re-pull (refreshNonce can
  // prepend new commits, shifting indices) — keep selection + scroll on it.
  // Apply the scroll delta ONLY when the SAME commit stays open and its index
  // moved. A filter reset or opening a DIFFERENT commit (a normal click) just
  // re-seeds the anchor — otherwise a click would scroll-jump. Layout effect
  // so the scroll correction lands before paint.
  useLayoutEffect(() => {
    const resetChanged = prevResetKeyRef.current !== resetKey;
    const expandedChanged = prevExpandedHashRef.current !== expandedHash;
    prevResetKeyRef.current = resetKey;
    prevExpandedHashRef.current = expandedHash;
    const curIdx =
      expandedHash != null
        ? commits.findIndex((c) => c.hash === expandedHash)
        : -1;
    if (
      !resetChanged &&
      !expandedChanged &&
      expandedHash != null &&
      prevExpandedIdxRef.current >= 0 &&
      curIdx >= 0
    ) {
      const delta = curIdx - prevExpandedIdxRef.current;
      if (delta !== 0) {
        setSelected(curIdx);
        if (scrollRef.current) {
          scrollRef.current.scrollTop += delta * ROW_H;
          setScrollTop(scrollRef.current.scrollTop);
        }
      }
    }
    prevExpandedIdxRef.current = curIdx;
  }, [commits, resetKey, expandedHash, ROW_H]);

  const copyAiContext = useCallback(async (commit: CommitSummary) => {
    const result = await copyCommitAiContext(commit);
    setCopyStatus(result);
    setTimeout(() => setCopyStatus("idle"), result === "copied" ? 1500 : 2000);
  }, []);

  // Coarse clock tick so relative times ("3m") don't freeze on a pinned,
  // idle panel (see TimelineWindowed for rationale).
  const [, tickClock] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    const id = window.setInterval(() => {
      if (document.visibilityState === "visible") tickClock();
    }, 60_000);
    return () => window.clearInterval(id);
  }, []);

  const toggleExpand = useCallback((hash: string) => {
    retireAnchorTracking();
    setExpandedHash((cur) => (cur === hash ? null : hash));
  }, [retireAnchorTracking]);

  // Hand App's Esc cascade the collapse control (see ExpansionControl in
  // TimelineWindowed). Reads through the live ref — never re-registers.
  useEffect(() => {
    if (!expansionControlRef || inactive) return;
    expansionControlRef.current = {
      collapse: () => {
        if (expandedHashRef.current == null) return false;
        retireAnchorTracking();
        setExpandedHash(null);
        return true;
      },
    };
    return () => {
      expansionControlRef.current = null;
    };
  }, [expansionControlRef, retireAnchorTracking, inactive]);

  // `ref` for the open expansion's <li>: measure its height (it grows as
  // ChangedFiles loads in) and keep `expansionH` current. Called with null
  // when the expansion unmounts — on a real collapse AND when the open row
  // merely scrolls out of the render band. Zeroing in the second case shifts
  // every row below by expansionH under the cursor (mirror-jump on the way
  // back), so keep the last height while a row is still expanded; after a
  // real collapse expH gates on expandedIndex >= 0 anyway.
  const measureExpansion = useCallback((el: HTMLLIElement | null) => {
    expansionObserver.current?.disconnect();
    expansionObserver.current = null;
    if (!el) {
      if (expandedHashRef.current == null) setExpansionH(0);
      return;
    }
    setExpansionH(el.offsetHeight);
    const observer = new ResizeObserver(() => setExpansionH(el.offsetHeight));
    observer.observe(el);
    expansionObserver.current = observer;
  }, []);

  const onScroll = useCallback(() => {
    const el = scrollRef.current;
    if (el) setScrollTop(el.scrollTop);
  }, []);

  // ----- keyboard nav (j / k / Enter / c) -----
  useEffect(() => {
    if (inactive) return;
    function onKey(e: KeyboardEvent) {
      const target = e.target as HTMLElement | null;
      // Typing fields own EVERY key; other interactive controls own only
      // their ACTIVATION keys (see TimelineWindowed for rationale).
      if (target?.closest('input, textarea, [contenteditable="true"]')) {
        return;
      }
      if (
        (e.key === "Enter" || e.key === " ") &&
        target?.closest('button, a, select, [role="checkbox"]')
      ) {
        return;
      }
      if (e.key === "j" || e.key === "ArrowDown") {
        retireAnchorTracking();
        setSelected((s) => Math.min(s + 1, Math.max(0, total - 1)));
        e.preventDefault();
      } else if (e.key === "k" || e.key === "ArrowUp") {
        retireAnchorTracking();
        setSelected((s) => Math.max(s - 1, 0));
        e.preventDefault();
      } else if (e.key === "Enter") {
        const c = commits[selected];
        if (c) toggleExpand(c.hash);
        e.preventDefault();
      } else if (
        (e.key === "c" || e.key === "C") &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey
      ) {
        // Bare `c` only — Ctrl/Cmd+C must fall through to the browser's
        // native copy so a drag-selection copies normally. "Copy as AI
        // context" keeps its own button + the unmodified `c` shortcut.
        const c = commits[selected];
        if (c) {
          void copyAiContext(c);
          e.preventDefault();
        }
      }
      // Escape is NOT handled here: collapsing the expansion is a rung in
      // App's Esc cascade (via expansionControlRef), so the layer order can't
      // depend on window-listener registration order.
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    inactive,
    commits,
    selected,
    total,
    toggleExpand,
    copyAiContext,
    retireAnchorTracking,
  ]);

  // Bring the selected row into view. Uses the live row geometry so a
  // selection below the open expansion still lands right.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const top = offsetOfRowRef.current(selected);
    if (top < el.scrollTop) {
      el.scrollTop = top;
    } else if (top + ROW_H > el.scrollTop + el.clientHeight) {
      el.scrollTop = top + ROW_H - el.clientHeight;
    }
  }, [selected]);

  // Clean up pending hover-prefetch timers + the expansion observer on unmount.
  useEffect(() => {
    const timers = hoverTimers.current;
    return () => {
      for (const id of timers.values()) window.clearTimeout(id);
      timers.clear();
      expansionObserver.current?.disconnect();
    };
  }, []);

  function onRowEnter(c: CommitSummary) {
    const key = `${c.repoPath}:${c.hash}`;
    if (hoverTimers.current.has(key)) return;
    const id = window.setTimeout(() => {
      void prefetchCommit(c.repoPath, c.hash);
      hoverTimers.current.delete(key);
    }, 200);
    hoverTimers.current.set(key, id);
  }

  function onRowLeave(c: CommitSummary) {
    const key = `${c.repoPath}:${c.hash}`;
    const id = hoverTimers.current.get(key);
    if (id != null) {
      window.clearTimeout(id);
      hoverTimers.current.delete(key);
    }
  }

  function onTimelineContextMenu(e: React.MouseEvent) {
    const target = e.target as HTMLElement;
    if (target.closest('input, textarea, [contenteditable="true"]')) return;
    retireAnchorTracking();
    e.preventDefault();

    // Direct hit on a timeline row wins; otherwise inherit from the
    // currently-expanded commit (the click is inside its expansion).
    const row = target.closest<HTMLLIElement>("[data-row]");
    const idx = row ? parseInt(row.dataset.row ?? "-1", 10) : -1;
    let commit: CommitSummary | null = idx >= 0 ? commits[idx] ?? null : null;
    if (!commit && expandedHash) {
      commit = commits.find((c) => c.hash === expandedHash) ?? null;
    }
    const fileEl = target.closest<HTMLElement>("[data-file-path]");
    const filePath = fileEl?.dataset.filePath ?? null;
    const selection = window.getSelection()?.toString() ?? "";

    const items = buildCommitMenuItems({
      commit,
      filePath,
      selection,
      onCopyAiContext: (c) => void copyAiContext(c),
      labels: commitMenuLabels(i18n),
    });
    if (items.length === 0) return;
    setContextMenu({ x: e.clientX, y: e.clientY, items });
  }

  return (
    <div
      className="timeline-scroll"
      ref={scrollRef}
      onScroll={onScroll}
      onWheel={retireAnchorTracking}
      onPointerDown={retireAnchorTracking}
      onContextMenu={onTimelineContextMenu}
    >
      {contextMenu && (
        <ContextMenu
          items={contextMenu.items}
          x={contextMenu.x}
          y={contextMenu.y}
          onClose={() => setContextMenu(null)}
        />
      )}
      {/* Anchor stays mounted so the aria-live region exists BEFORE content
          arrives — screen readers only announce changes inside an existing
          live region, not regions mounted together with their content. */}
      <div className="timeline-copy-toast-anchor" aria-live="polite">
        {copyStatus !== "idle" && (
          <span
            className={
              "timeline-copy-toast" + (copyStatus === "error" ? " error" : "")
            }
          >
            {copyStatus === "copied"
              ? i18n._(panelMessages.copiedAi)
              : i18n._(panelMessages.copyFailedTry)}
          </span>
        )}
      </div>
      {anchorMiss && (
        <div className="timeline-anchor-miss" role="status">
          <span className="timeline-anchor-miss-text">
            {translate(i18n, panelMessages.anchorOlder, {
              hash: anchorMiss,
              count: commits.length,
            })}
          </span>
          <button
            type="button"
            className="timeline-anchor-miss-x"
            aria-label={i18n._(panelMessages.dismiss)}
            title={i18n._(panelMessages.dismiss)}
            onClick={() => setAnchorMiss(null)}
          >
            ✕
          </button>
        </div>
      )}
      {total === 0 ? (
        <p className="panel-empty">{i18n._(panelMessages.noCommits)}</p>
      ) : (
        <ul
          className="timeline-windowed-list timeline-single"
          style={{ paddingTop: padTop, paddingBottom: padBottom }}
        >
          <LaneGraph
            laneCommits={graph.laneCommits}
            edges={visibleEdges}
            totalLanes={graph.totalLanes}
            first={first}
            last={last}
            cy={cy}
            bottomY={totalHeight}
            bandTop={padTop}
            bandHeight={bandHeight}
          />
          {visible.map((c, i) => {
            const idx = first + i;
            return (
              <Fragment key={`${c.repoPath}:${c.hash}`}>
                <li
                  data-row={idx}
                  className={
                    "timeline-row" +
                    (idx === selected ? " selected" : "") +
                    (expandedHash === c.hash ? " expanded" : "") +
                    (pulseHash === c.hash ? " warp-pulse" : "")
                  }
                  onClick={() => {
                    retireAnchorTracking();
                    setSelected(idx);
                    toggleExpand(c.hash);
                  }}
                  onMouseEnter={() => onRowEnter(c)}
                  onMouseLeave={() => onRowLeave(c)}
                >
                  <span className="timeline-lane-spacer" aria-hidden="true" />
                  <span
                    className="timeline-time"
                    title={formatFullTime(c.timestamp, i18n.locale)}
                  >
                    {timeAgo(c.timestamp)}
                  </span>
                  <span className="timeline-summary" title={c.summary}>
                    {c.branchLabel && (
                      <span className="timeline-branch">[{c.branchLabel}]</span>
                    )}
                    {c.summary}
                    {c.remoteTipLabel && (
                      <span
                        className="timeline-remote-tip"
                        title={
                          c.remoteTipExtraCount > 0
                            ? translate(i18n, panelMessages.remoteTips, {
                                count: c.remoteTipExtraCount,
                              })
                            : i18n._(panelMessages.remoteTip)
                        }
                      >
                        {c.remoteTipLabel}
                        {c.remoteTipExtraCount > 0 &&
                          ` +${c.remoteTipExtraCount}`}
                      </span>
                    )}
                  </span>
                  <span className="timeline-author" title={c.email}>
                    {c.author}
                  </span>
                </li>
                {expandedHash === c.hash && (
                  <li
                    className="timeline-expansion"
                    ref={measureExpansion}
                    onClick={(e) => e.stopPropagation()}
                  >
                    <CommitDetail commit={c} />
                    <div className="commit-actions">
                      <button
                        type="button"
                        className="commit-copy-btn"
                        onClick={() => void copyAiContext(c)}
                        title={i18n._(panelMessages.copyAiTitle)}
                      >
                        {copyStatus === "copied"
                          ? i18n._(panelMessages.copied)
                          : copyStatus === "error"
                            ? i18n._(panelMessages.copyFailed)
                            : i18n._(panelMessages.copyAi)}
                      </button>
                    </div>
                    <ChangedFiles
                      repoPath={c.repoPath}
                      hash={c.hash}
                      onOpenDiff={(f) => {
                        void openDiff(
                          c.repoPath,
                          c.repoName,
                          c.hash,
                          c.shortHash,
                          c.summary,
                          f.path,
                        );
                      }}
                    />
                  </li>
                )}
              </Fragment>
            );
          })}
        </ul>
      )}
    </div>
  );
}
