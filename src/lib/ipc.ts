import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  BranchCommitCount,
  BranchInfo,
  ChangedFile,
  CommitAround,
  CommitFileBlobs,
  FilePatch,
  CommitSummary,
  RepoCommitsResult,
  CommitWindow,
  Cursor,
  DiscoveredRepo,
  ExcludedRepo,
  FileHistoryResult,
  FilterFacets,
  HistoryIndexStatus,
  OrchestratorScanProgress,
  ReplacementConfirmation,
  Repo,
  RepoCatalogChangedPayload,
  RepoStatusPayload,
  ScanComplete,
  ScanProgress,
  TimelineFilters,
  TimelineInvalidated,
  UpdateProgress,
  UpdateStatePayload,
  UpstreamStatus,
  WindowDirection,
} from "../types";

export interface ControlSource {
  kind: string;
  name: string;
}

export interface ControlPresentation {
  focus: boolean;
  expand: boolean;
}

export type ControlDelivery =
  | {
      status: "ready";
      requestId: string;
      source: ControlSource;
      target:
        | { kind: "review"; request: import("./review/ipc").ReviewRequest }
        | {
            kind: "commit";
            repoPath: string;
            commit: CommitSummary;
            presentation: ControlPresentation;
          }
        | {
            kind: "fileHistory";
            repoPath: string;
            filePath: string;
            presentation: ControlPresentation;
          };
    }
  | {
      status: "error";
      requestId: string;
      source: ControlSource;
      error: {
        code: string;
        message: string;
      };
    };

/** Drain durable native control handoffs. The event below is only a wake
 * signal: keeping the payload backend-side closes both cold-start and
 * listener-registration races. */
export async function takePendingControlDeliveries(): Promise<ControlDelivery[]> {
  return invoke<ControlDelivery[]>("take_pending_control_deliveries");
}

export async function onControlPending(
  cb: () => void,
): Promise<UnlistenFn> {
  return listen("control://pending", () => cb());
}

export async function ping(): Promise<string> {
  return invoke<string>("ping");
}

export async function listRepos(): Promise<Repo[]> {
  return invoke<Repo[]>("list_repos");
}

export async function discoverRepos(): Promise<number> {
  return invoke<number>("discover_repos");
}

export async function listRecentCommitsCached(
  windowDays: number | null,
): Promise<CommitSummary[]> {
  return invoke<CommitSummary[]>("list_recent_commits_cached", {
    windowDays,
  });
}

export async function recentCommits(
  windowDays: number | null,
): Promise<CommitSummary[]> {
  return invoke<CommitSummary[]>("recent_commits", { windowDays });
}

/** Side-effect-only refill: same git→cache scan as `recentCommits`, but the
 *  backend returns just the merged row count. The windowed timeline re-pulls
 *  rows from the cache, so the full array over IPC was pure overhead. */
export async function refreshRecentCommits(
  windowDays: number | null,
): Promise<number> {
  return invoke<number>("refresh_recent_commits", { windowDays });
}

export async function listBranches(repoPath: string): Promise<BranchInfo[]> {
  return invoke<BranchInfo[]>("list_branches", { repoPath });
}

/** Count reachable commits for the given branch refs (called lazily for the
 * BranchChip rows currently on screen). Refs that can't be resolved are
 * omitted from the result. */
export async function countBranchCommits(
  repoPath: string,
  refNames: string[],
): Promise<BranchCommitCount[]> {
  return invoke<BranchCommitCount[]>("count_branch_commits", {
    repoPath,
    refNames,
  });
}

export async function currentUpstreamStatus(
  repoPath: string,
  branchName: string | null,
): Promise<UpstreamStatus | null> {
  return invoke<UpstreamStatus | null>("current_upstream_status", {
    repoPath,
    branchName,
  });
}

export type FetchRepoResult =
  | "ok"
  | "in_progress"
  | "busy"
  | "no_origin"
  | "authentication"
  | "network"
  | "ref_lock"
  | "timeout"
  | "unavailable"
  | "failed";

export type RepoFetchCapability = "available" | "no_origin" | "unavailable";

export interface FetchCommandResult {
  flightId: string | null;
  outcome: FetchRepoResult;
}

export type FetchTrigger = "auto" | "manual";

export type FetchStateEvent =
  | {
      flightId: string;
      repoPath: string;
      phase: "started";
      trigger: FetchTrigger;
    }
  | {
      flightId: string;
      repoPath: string;
      phase: "completed";
      trigger: FetchTrigger;
      outcome: Exclude<FetchRepoResult, "in_progress" | "busy">;
      elapsedMs: number;
    };

/** Local-only preflight for whether this repository can refresh `origin`. */
export async function repoFetchCapability(
  repoPath: string,
): Promise<RepoFetchCapability> {
  return invoke<RepoFetchCapability>("repo_fetch_capability", { repoPath });
}

/** Explicit user-initiated `git fetch origin`. It bypasses cooldown, joins a
 * same-repository auto-fetch, and returns a stable categorized outcome. */
export async function fetchRepoNow(repoPath: string): Promise<FetchCommandResult> {
  return invoke<FetchCommandResult>("fetch_repo_now", { repoPath });
}

/** Backend-owned lifecycle for both panel-open and explicit origin fetches. */
export async function onFetchState(
  cb: (event: FetchStateEvent) => void,
): Promise<UnlistenFn> {
  return listen<FetchStateEvent>("fetch://state", (event) => cb(event.payload));
}

/** Add a repo by absolute path (drag-drop / paste). Backend validates
 * via git2::Repository::discover (so a sub-folder of a repo also works).
 * Throws on non-Git paths so the UI can show an inline error. On
 * success the orchestrator has already emitted `timeline://repo-
 * discovered`, so the listener in App.tsx picks the new row up
 * automatically — the resolved Repo is also returned for callers that
 * want to show synchronous feedback. */
export async function explicitAddRepo(path: string): Promise<DiscoveredRepo> {
  return invoke<DiscoveredRepo>("explicit_add_repo", { path });
}

/** Reversibly exclude a repo from discovery, watching and the panel. */
export async function excludeRepo(canonicalPath: string): Promise<void> {
  await invoke("exclude_repo", { canonicalPath });
}

export async function listExcludedRepos(): Promise<ExcludedRepo[]> {
  return invoke<ExcludedRepo[]>("list_excluded_repos");
}

export async function restoreRepo(canonicalPath: string): Promise<void> {
  await invoke("restore_repo", { canonicalPath });
}

export async function inspectReplacementRepo(
  canonicalPath: string,
): Promise<ReplacementConfirmation> {
  return invoke<ReplacementConfirmation>("inspect_replacement_repo", {
    canonicalPath,
  });
}

export async function replaceExcludedRepo(
  confirmation: ReplacementConfirmation,
): Promise<void> {
  await invoke("replace_excluded_repo", { confirmation });
}

export async function repoCommits(
  repoPath: string,
  branches: string[] | null,
  windowDays: number | null,
): Promise<RepoCommitsResult> {
  return invoke<RepoCommitsResult>("repo_commits", {
    repoPath,
    branches,
    windowDays,
  });
}

/** Cheap change probe: the (ref, tip) pairs the repo_commits walk would
 * start from. Unchanged fingerprint ⇒ identical rows ⇒ the caller skips
 * re-shipping up to 2,000 commits on a plain re-summon. */
export async function repoRefsFingerprint(
  repoPath: string,
  branches: string[] | null,
): Promise<string> {
  return invoke<string>("repo_refs_fingerprint", { repoPath, branches });
}

/** A commit's changed files: the shipped list is capped backend-side for
 * vendor-bump-scale commits; `total` carries the true count so callers can
 * render "showing N of M". */
export interface ChangedFilesResult {
  files: ChangedFile[];
  total: number;
}

export async function changedFiles(
  repoPath: string,
  hash: string,
): Promise<ChangedFilesResult> {
  return invoke<ChangedFilesResult>("changed_files", { repoPath, hash });
}

/** Commits that changed `filePath` in this repo, newest first. Backs the
 *  file-history scope in the timeline — a live, capped libgit2 walk. */
export async function fileHistory(
  repoPath: string,
  filePath: string,
  operationId: string,
  flowId: string,
): Promise<FileHistoryResult | null> {
  return invoke<FileHistoryResult | null>("file_history", {
    repoPath,
    filePath,
    operationId,
    flowId,
  });
}

/** Supersede one in-flight file-history request. Operation identity makes a
 * late React cleanup harmless to the replacement request in the same flow. */
export async function cancelFileHistory(
  operationId: string,
  flowId: string,
): Promise<void> {
  await invoke("cancel_file_history", { operationId, flowId });
}

/** Fire-and-forget prefetch on hover. Errors are swallowed silently. */
export async function prefetchCommit(
  repoPath: string,
  hash: string,
): Promise<void> {
  try {
    await invoke("changed_files", { repoPath, hash });
  } catch {
    /* swallow */
  }
}

/** Phase 6 detail-tier prefetch — warm the changed-files cache for a set of
 * commits (the rows in/near the timeline viewport) so expanding one is
 * instant. Fire-and-forget; the backend skips already-cached commits. */
export async function changedFilesBatch(
  commits: { repoPath: string; hash: string }[],
): Promise<void> {
  try {
    await invoke("changed_files_batch", { commits });
  } catch {
    /* swallow */
  }
}

/** Context-line count that yields a whole-file diff: far larger than any
 * real file, so git emits the entire file as context with add/delete
 * tinting intact. Not cached (only the default ±3 view is). */
export const WHOLE_FILE_CONTEXT = 1_000_000;

export async function fileDiff(
  repoPath: string,
  hash: string,
  filePath: string,
  /** Unified-diff context lines. 3 = default hunk view; larger expands
   * context; a very large value (see WHOLE_FILE_CONTEXT) yields a
   * whole-file diff. Only the default is cached by the backend. */
  contextLines = 3,
): Promise<FilePatch> {
  return invoke<FilePatch>("file_diff", { repoPath, hash, filePath, contextLines });
}

export async function commitFileBlobs(
  repoPath: string,
  hash: string,
  filePath: string,
  oldPath: string | null,
): Promise<CommitFileBlobs> {
  return invoke<CommitFileBlobs>("commit_file_blobs", {
    repoPath,
    hash,
    filePath,
    oldPath,
  });
}

export async function openDiff(
  repoPath: string,
  repoName: string,
  hash: string,
  shortHash: string,
  summary: string,
  filePath: string,
): Promise<void> {
  await invoke("open_diff", {
    repoPath,
    repoName,
    hash,
    shortHash,
    summary,
    filePath,
  });
}

export interface DiffOpenPayload {
  repoPath: string;
  repoName: string;
  hash: string;
  shortHash: string;
  summary: string;
  filePath: string;
}

export async function takePendingDiffOpen(): Promise<DiffOpenPayload | null> {
  return invoke<DiffOpenPayload | null>("take_pending_diff_open");
}

/** Payload of the `history://open` event the diff window sends the panel. */
export interface FileHistoryOpen {
  repoPath: string;
  filePath: string;
}

/** From the diff window: bring the panel forward and scope its timeline to
 *  this file's history. */
export async function openFileHistory(
  repoPath: string,
  filePath: string,
): Promise<void> {
  await invoke("open_file_history", { repoPath, filePath });
}

/** Panel-side: fires when a diff window asks to show a file's history. */
export async function onFileHistoryOpen(
  cb: (p: FileHistoryOpen) => void,
): Promise<UnlistenFn> {
  return listen<FileHistoryOpen>("history://open", (e) => cb(e.payload));
}

export async function dismissPanel(): Promise<void> {
  await invoke("dismiss_panel");
}

export interface PanelWindowState {
  maximized: boolean;
  /** Windows follows the standard empty-titlebar double-click convention.
   * macOS leaves that gesture to the user's system preference. */
  chromeDoubleClickMaximize: boolean;
}

export type PanelSizePreset = "default" | "wide";

export async function getPanelWindowState(): Promise<PanelWindowState> {
  return invoke<PanelWindowState>("get_panel_window_state");
}

export async function togglePanelMaximized(): Promise<PanelWindowState> {
  return invoke<PanelWindowState>("toggle_panel_maximized");
}

export async function setPanelSizePreset(
  preset: PanelSizePreset,
): Promise<PanelWindowState> {
  return invoke<PanelWindowState>("set_panel_size_preset", { preset });
}

export async function onPanelWindowState(
  cb: (state: PanelWindowState) => void,
): Promise<UnlistenFn> {
  return listen<PanelWindowState>("panel://window-state", (event) =>
    cb(event.payload),
  );
}

/** Tell the backend whether the panel should resist blur-dismiss. Set
 * true while the empty-state add-repo screen is showing or a native
 * folder picker is open — focus legitimately leaves the panel in both
 * cases without the user meaning to dismiss it. */
export async function setPanelSticky(sticky: boolean): Promise<void> {
  await invoke("set_panel_sticky", { sticky });
}

/** Pull the orchestrator's current scan state. Used at startup: the
 * `scan-progress` 'complete' event can fire before this window's
 * listener registers (fast run on a repo-light machine), which would
 * otherwise leave the "Scanning…" indicator stuck on. */
export async function getScanState(): Promise<boolean> {
  return invoke<boolean>("get_scan_state");
}

export async function getPinnedRepos(): Promise<string[]> {
  return invoke<string[]>("get_pinned_repos");
}

export async function setPinnedRepos(repos: string[]): Promise<void> {
  await invoke("set_pinned_repos", { repos });
}

/** Saved branch selection for one repo — restored when the user
 * re-enters single-repo mode. An empty array means "all branches".
 * Persisted per repo in settings.json. */
export async function getBranchSelection(repoPath: string): Promise<string[]> {
  return invoke<string[]>("get_branch_selection", { repoPath });
}

export async function setBranchSelection(
  repoPath: string,
  selection: string[],
): Promise<void> {
  await invoke("set_branch_selection", { repoPath, selection });
}

export async function onScanProgress(
  cb: (p: ScanProgress) => void,
): Promise<UnlistenFn> {
  return listen<ScanProgress>("discovery://progress", (e) => cb(e.payload));
}

export async function onScanComplete(
  cb: (p: ScanComplete) => void,
): Promise<UnlistenFn> {
  return listen<ScanComplete>("discovery://complete", (e) => cb(e.payload));
}

/** v0.1.1 orchestrator scan progress. Fires roughly every 500ms while
 * the prewarm task is running and once more with state="complete" at
 * the end. Use this for the panel progress strip and tray tooltip
 * mirroring; the older `onScanProgress`/`onScanComplete` channels are
 * still supported for the manual `discover_repos` IPC path. */
export async function onOrchestratorProgress(
  cb: (p: OrchestratorScanProgress) => void,
): Promise<UnlistenFn> {
  return listen<OrchestratorScanProgress>("scan-progress", (e) => cb(e.payload));
}

/** v0.1.1 per-repo discovery event. Fires once per validated repo as
 * the orchestrator caches it. Frontend appends to its repo list and
 * triggers a recent-commits refetch if the repo isn't already known. */
export async function onRepoDiscovered(
  cb: (p: DiscoveredRepo) => void,
): Promise<UnlistenFn> {
  return listen<DiscoveredRepo>("timeline://repo-discovered", (e) => cb(e.payload));
}

export async function onRepoStatus(
  cb: (payload: RepoStatusPayload) => void,
): Promise<UnlistenFn> {
  return listen<RepoStatusPayload>("timeline://repo-status", (e) => cb(e.payload));
}

export async function onRepoCatalogChanged(
  cb: (payload: RepoCatalogChangedPayload) => void,
): Promise<UnlistenFn> {
  return listen<RepoCatalogChangedPayload>("timeline://repo-catalog-changed", (e) =>
    cb(e.payload),
  );
}

// ----- windowed-pull timeline (Phase 1-3) -----

/** One keyset-paginated page of the all-repos timeline. `cursor` null reads
 * from the top (newest); `direction` walks "older" (down) or "newer" (up). */
export async function listCommitsWindow(
  filters: TimelineFilters,
  cursor: Cursor | null,
  direction: WindowDirection,
  limit: number,
): Promise<CommitWindow> {
  return invoke<CommitWindow>("list_commits_window", {
    filters,
    cursor,
    direction,
    limit,
  });
}

/** A window of commits centred on an anchor cursor — filter-change viewport
 * recovery. The anchor need not survive the new filter; `anchorFound` says
 * whether it did, and the rows centre on where it sits (or would sit). */
export async function listCommitsAroundAnchor(
  filters: TimelineFilters,
  anchor: Cursor,
  before: number,
  after: number,
): Promise<CommitAround> {
  return invoke<CommitAround>("list_commits_around_anchor", {
    filters,
    anchor,
    before,
    after,
  });
}

/** A window of commits centred on a 0-based rank — the random-access
 * scrollbar's jump-load. `baseIndex` in the result places it in the
 * `count`-tall virtual scroll space. */
export async function listCommitsAtRank(
  filters: TimelineFilters,
  rank: number,
  before: number,
  after: number,
): Promise<CommitAround> {
  return invoke<CommitAround>("list_commits_at_rank", {
    filters,
    rank,
    before,
    after,
  });
}

/** Total commits under `filters` — the timeline's count label. */
export async function countCommits(filters: TimelineFilters): Promise<number> {
  return invoke<number>("count_commits", { filters });
}

/** The current commit generation. The windowed timeline pins this as its
 * `viewGeneration` so the scanner's later inserts don't disturb the page
 * sequence it is showing. */
export async function getTimelineGeneration(): Promise<number> {
  return invoke<number>("get_timeline_generation");
}

export interface SearchWindowStatus {
  unavailableRepos: number;
  limitedRepos: number;
  scannedRepos: number;
  inserted: number;
}

export function requestSearchWindow(
  repoIds: number[] | null,
  windowDays: number,
  demandId: number,
): Promise<SearchWindowStatus> {
  return invoke<SearchWindowStatus>("request_search_window", {
    repoIds, windowDays, demandId,
  });
}

export function releaseSearchWindow(demandId: number): Promise<void> {
  return invoke("release_search_window", { demandId });
}

/** Queue complete-history expansion for exactly this repository scope. */
export async function requestHistoryIndex(
  repoIds: number[] | null,
  demandId: number,
): Promise<HistoryIndexStatus> {
  return invoke<HistoryIndexStatus>("request_history_index", {
    repoIds,
    demandId,
  });
}

/** Release an exact complete-history UI lease. Late cleanups are ABA-safe. */
export async function releaseHistoryIndex(demandId: number): Promise<boolean> {
  return invoke<boolean>("release_history_index", { demandId });
}

/** Read progress without scheduling additional Git walks. */
export async function getHistoryIndexStatus(
  repoIds: number[] | null,
): Promise<HistoryIndexStatus> {
  return invoke<HistoryIndexStatus>("get_history_index_status", { repoIds });
}

/** Contextual filter facets. Each result applies the other active dimensions
 * but excludes its own, so users can widen Repo/Author selections. */
export async function listFilterFacets(
  filters: TimelineFilters,
  includeAuthors = true,
  includeRepos = true,
): Promise<FilterFacets> {
  return invoke<FilterFacets>("list_filter_facets", {
    filters,
    includeAuthors,
    includeRepos,
  });
}

/** Lightweight scanner→UI signal: a new generation landed (a `git commit`
 * in a watched repo, a discovery sweep, …). The windowed timeline re-pulls
 * the affected windows from the cache rather than receiving commit arrays. */
export async function onTimelineInvalidated(
  cb: (p: TimelineInvalidated) => void,
): Promise<UnlistenFn> {
  return listen<TimelineInvalidated>("timeline://invalidated", (e) =>
    cb(e.payload),
  );
}

/** Fires when the panel is summoned (tray click / global hotkey). The
 * webview is only un-hidden, never re-created, so the bootstrap commit
 * fetch runs once per launch — the frontend uses this to re-pull commits
 * as a fallback for anything the live file-watcher missed. */
export async function onPanelShown(cb: () => void): Promise<UnlistenFn> {
  return listen("panel://shown", () => cb());
}

/** Dismiss the one-time auto-fetch disclosure banner (persists so it never
 *  reappears). No fetch or network side effects. */
export async function ackAutoFetchNotice(): Promise<void> {
  return invoke("ack_auto_fetch_notice");
}

// ----- self-update -----

/** Snapshot the updater state and authoritative installer channel. */
export async function updateGetState(): Promise<UpdateStatePayload> {
  return invoke<UpdateStatePayload>("update_get_state");
}

/** Download + install the pending update, then relaunch. Resolves only
 * on failure — on success the app process is replaced before the
 * promise settles. */
export async function updateInstall(): Promise<void> {
  await invoke("update_install");
}

/** "Skip vX" — suppress the update indicator for the current version. */
export async function updateSkip(): Promise<void> {
  await invoke("update_skip");
}

/** "Later" — hide the update indicator for 24h. */
export async function updateSnooze(): Promise<void> {
  await invoke("update_snooze");
}

/** Ask the backend to re-emit the current (gated) update indicator — used on
 * mount so the header badge respects skip / snooze, matching the tray dot. */
export async function updateRefreshIndicator(): Promise<void> {
  await invoke("update_refresh_indicator");
}

/** Backend asks the panel to open the update modal — fired by the tray
 * "Update available" item, a manual check that found a release, or a
 * manual check on a Scoop install. */
export async function onUpdateShowModal(cb: () => void): Promise<UnlistenFn> {
  return listen("update://show-modal", () => cb());
}

/** A manual check found nothing — the panel shows a brief "up to date". */
export async function onUpdateNone(cb: () => void): Promise<UnlistenFn> {
  return listen("update://none", () => cb());
}

/** A user-triggered update check has started. */
export async function onUpdateChecking(cb: () => void): Promise<UnlistenFn> {
  return listen("update://checking", () => cb());
}

/** A user-triggered update check failed with an actionable backend detail. */
export async function onUpdateCheckError(
  cb: (message: string) => void,
): Promise<UnlistenFn> {
  return listen<string>("update://check-error", (e) => cb(e.payload));
}

/** Backend pushes the current update-available version (or null when there's
 * nothing to show — skipped / snoozed / disabled / up to date) whenever the
 * indicator state changes. Drives the header-icon update badge. */
export async function onUpdateIndicator(
  cb: (version: string | null) => void,
): Promise<UnlistenFn> {
  return listen<string | null>("update://indicator", (e) => cb(e.payload));
}

/** Normalized download/install progress from either the Direct or Store
 * installer. */
export async function onUpdateProgress(
  cb: (progress: UpdateProgress) => void,
): Promise<UnlistenFn> {
  return listen<UpdateProgress>("update://progress", (e) => cb(e.payload));
}
