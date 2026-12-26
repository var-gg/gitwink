# gitwink architecture

> High-level map. Domain-specific contracts live in focused documents beside it.

## Layers

```
+-----------------------------------------------------+
|  React + TypeScript (panel UI)                      |
|  src/                                               |
|    components/  Timeline · CommitDetail · DiffView  |
|    lib/ipc.ts   typed wrappers over @tauri-apps/api |
|    types.ts     mirrored from Rust serde structs    |
+--------------------------|--------------------------+
                           | invoke() / events
+--------------------------v--------------------------+
|  Rust (Tauri 2 backend)                             |
|  src-tauri/src/                                     |
|    commands.rs   Tauri command handlers             |
|    discovery.rs  ignore + walkdir repo scan         |
|    git.rs        git2 read-only wrappers            |
|    cache.rs      rusqlite layer                     |
|    search_window.rs  date-scoped history demand     |
|    history_*.rs  walks, publishing and search       |
|    review_*.rs   snapshots, local baselines, copy   |
|    tray.rs       tray icon + menu                   |
|    window.rs     panel show/hide/position           |
+-----------------------------------------------------+
```

## Hard rules

- **Read-only against your work.** gitwink never commits, merges, rebases,
  pushes, or rewrites — it cannot alter or lose your repo. `git.rs` must never
  call any `git2` API that mutates a repo or touches the network (no commits,
  no fetch, no merges, no working-tree writes); libgit2 here is built without
  a network transport. The one network operation against a repo is an
  `origin` fetch, triggered on panel-open (on by default, toggleable) or by the
  explicit ↻ action. It shells out to the system `git` through `fetch.rs`,
  pinned to `origin` with a branch-only refspec so it can only write
  `refs/remotes/origin/*`, with repo hooks disabled and submodule recursion
  off, and still never touches branches, the working tree, or history. Fetches
  are single-flight per common Git directory: linked worktrees and a manual
  request join an existing automatic request instead of racing its ref
  transaction. Repository resolution, origin preflight, bounded ref-lock
  retries and transfer all share one absolute deadline (30 seconds manual,
  150 seconds automatic). Timeout cleanup owns the complete Git helper process
  tree. Started/completed flight events update the panel, and every success is
  also scheduled through the watcher debounce lane so a missed OS event cannot
  leave the cache stale.
- **No telemetry, no analytics, no auto-uploads**, and no repo data ever
  leaves the machine to us. The only outbound network is the self-updater
  (GitHub Releases for standalone/Scoop installs, the device's Microsoft Store
  catalog for Store installs) and the panel-open auto-fetch (your repo's own
  `origin`, via your own Git credentials).
- **Cold start ≤300ms / idle RAM ≤100MB.** Architecture preserves this:
  - Lazy-load git data, eager-load only the cached timeline.
  - No long-lived per-repo polling; rely on `notify` (v0.2) for refresh.
  - Repository discovery runs at startup and on panel summon, not on an idle
    timer. Summon-triggered learned-root scans are off-thread, single-flight,
    and process-cooled for 60 seconds.
- **Errors are silent unless critical.** Repo failing to load → small
  indicator next to that repo's commits. Never blocks the UI.

## Data locations

- `cache.db` and `settings.json` use Tauri's app config directory for
  the configured identifier (`gg.var.gitwink`).
- `review.sqlite` lives in Tauri's app data directory. These user decisions
  survive cache maintenance. Do not treat this database as a rebuildable index.
- The app config directory also contains `scan.log`, a bounded local log
  of discovery summaries and categorized fetch attempts and timings.
  It excludes remote URLs and raw Git stderr.

## Focused contracts

- [Update delivery](update-delivery.md) — distribution matrix, capability
  boundary and provider safety invariants.
- [Review queue and first run](review-queue-and-first-run.md) — launch
  behavior, checkout states, acceptance scenarios and proposed pilot.

### Panel and first review

- Timeline is the default. Opening the queue copies the current repository
  scope. Queue selection is temporary. Time, author, branch, file history
  and search belong to the timeline. Leaving the queue restores its context.
- The panel requests current checkout metadata while the queue is active or
  for a single introduction target. Two local workers check branch tips and
  ancestry. A separate, explicit retry handles deferred drives. Invalidation
  drops stale results. Opening a row rechecks its saved point, path, identity,
  full ref and HEAD before computing the comparison.
- The optional `panel_intro_v1` setting is prepared before cache creation.
  Existing profiles without it retain their previous tray behavior. A fresh
  profile stays pending until the visible panel paints the hint and returns
  its current token. Hiding or receiving a targeted request cancels the token.
- A new branch offers the latest commit (first parent or empty tree), current
  changes and an explicit range. Opening a comparison does not save a point.
  Queries use a read-only database or an empty in-memory schema. When SQLite
  reports a hot rollback journal, let SQLite recover the existing file and
  reopen it read-only. Propagate other errors. Only a confirmed action can
  create a persistent review database.

### Search and history

- A date-scoped query paints cached results first. `useSearchWindow` keys
  demand by repository scope, availability and date. The Rust worker can
  reuse a retained scan or stream missing rows in batches. Reuse checks the
  catalog fence, refs, date, last destructive generation and visible row
  counts. An incomplete walk, a shallow clone, an offline path or a stale
  publication keeps the result provisional. Choosing **Check full history**
  requests the full worker without clearing filters.
- The full worker publishes membership after exhaustive traversal and root
  validation. During a rebuild, readers stay on the last publication. Rolling
  reconciliation must preserve published and staging rows and the first
  scan's fallback. Cancelling a scan leaves the previous results readable.
  Full walks stream without a preliminary time sort. SQLite orders the
  visible result. Hiding the panel releases demand and stops status polling.
- Learned roots rotate by least recent attempt with score as a tie-break.
  Each traversal enforces its own depth and entry limits. Branch counts
  reuse identical tips with the same count cap within one request.

### Review and copy

- A review binds a worktree path, physical repository identity, branch,
  exact revisions and the prior local baseline. A normal acknowledgement
  advances an existing baseline only from that revision through live HEAD.
  Moving from a different point or reconnecting a replacement clone needs
  separate confirmation. An empty explicit range cannot write. After the
  SQLite writer lock is acquired, compare the stored record and revalidate
  catalog membership, identity, branch and HEAD immediately before writing.
- Current changes use logical index entries and tracked content. Untracked
  content is read on demand and pinned to that snapshot. A 256 MiB budget
  covers changed tracked content and selected untracked files. A large
  unselected untracked file does not block other paths.
- The filtered selection drives the visible count, patch IDs and final
  clipboard context. Share a rename-aware comparison within a batch.
  At most 32 text patches and 40 KiB of patch text fit in a request. The
  64 KiB total includes revisions, descriptions and omissions. Validate all
  selected paths again before writing, including metadata-only selections.
  A file filter narrows copying. Clear a filter hiding files before
  acknowledging or moving the baseline for the entire commit interval.

## v0.1 → v0.2 sketch

v0.1 ships the homepage timeline, commit drill-down, diff view, and "Copy as
AI context." v0.2 adds the `notify`-backed file watcher (so the badge updates
without re-scan), the global hotkey binding, and a custom commit graph.
