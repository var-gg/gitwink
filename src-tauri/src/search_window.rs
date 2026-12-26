//! Time-filtered commit search is independent of the timeline's display caps.
//! No work until a query is active. Reuse a verified recent scan when possible,
//! otherwise stream missing rows without publishing a full-history epoch.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde::Serialize;
use tauri::{AppHandle, Manager};
use tokio_util::sync::CancellationToken;

use crate::discovery_orchestrator::{self as lifecycle, RepoLifecycleFence};
use crate::history_git::{self, WalkCompletion};
use crate::{cache, commands, git, history_indexer, history_store, watcher::RepoWatcher};

#[derive(Default)]
struct Demand {
    id: u64,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct SearchWindows {
    demand: Mutex<Demand>,
    // Hints only. Validate Git roots, lifecycle, visibility and date on reuse.
    receipts: Mutex<HashMap<String, Receipt>>,
}

#[derive(Clone)]
pub(crate) struct Receipt {
    pub(crate) fence: RepoLifecycleFence,
    pub(crate) refs: String,
    pub(crate) since: i64,
    pub(crate) rows: usize,
    // A rewrite can replace the same number of rows and then rewind its refs.
    pub(crate) destructive_generation: i64,
    pub(crate) limited: bool,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchWindowStatus {
    unavailable_repos: usize,
    limited_repos: usize,
    scanned_repos: usize,
    inserted: usize,
}

impl SearchWindows {
    fn begin(&self, id: u64) -> Option<CancellationToken> {
        let mut demand = self.demand.lock().ok()?;
        if id <= demand.id {
            return None;
        }
        demand.cancel.cancel();
        *demand = Demand {
            id,
            cancel: CancellationToken::new(),
        };
        Some(demand.cancel.clone())
    }

    fn release(&self, id: u64) {
        if let Ok(mut demand) = self.demand.lock() {
            // A release may arrive even before its asynchronous request.
            if id >= demand.id {
                demand.cancel.cancel();
                demand.id = id;
            }
        }
    }

    pub(crate) fn remember_retained(
        &self,
        saved: &[git::CommitSummary],
        receipts: impl Iterator<Item = Receipt>,
    ) {
        let mut retained = HashMap::new();
        for row in saved {
            *retained.entry(row.repo_path.as_str()).or_insert(0usize) += 1;
        }
        for receipt in receipts {
            if retained
                .get(receipt.fence.canonical_path())
                .copied()
                .unwrap_or(0)
                == receipt.rows
            {
                self.remember(receipt);
            }
        }
    }

    fn remember(&self, receipt: Receipt) {
        if let Ok(mut receipts) = self.receipts.lock() {
            let key = receipt.fence.canonical_path().to_owned();
            if receipts.get(&key).is_some_and(|old| {
                old.fence == receipt.fence
                    && old.refs == receipt.refs
                    && old.destructive_generation == receipt.destructive_generation
                    && old.since < receipt.since
            }) {
                return;
            }
            receipts.insert(key, receipt);
        }
    }

    fn fill(
        &self,
        conn: &mut Connection,
        scope: &[(String, String)],
        since: i64,
        watcher: Option<&RepoWatcher>,
        cancel: &CancellationToken,
    ) -> Result<SearchWindowStatus> {
        let mut status = SearchWindowStatus::default();
        for (path, state) in scope {
            ensure!(!cancel.is_cancelled(), "superseded search");
            // Never stall local search on a dead share. Network repositories
            // remain searchable from cache and can use the isolated all-time worker.
            if state != "active" || history_indexer::is_network_path(path) {
                status.unavailable_repos += 1;
                continue;
            }
            match self.fill_repo(conn, path, since, watcher, cancel, &mut status) {
                Ok(true) => status.limited_repos += 1,
                Ok(false) => {}
                Err(_) => status.unavailable_repos += 1,
            }
        }
        ensure!(!cancel.is_cancelled(), "superseded search");
        Ok(status)
    }

    fn fill_repo(
        &self,
        conn: &mut Connection,
        path: &str,
        since: i64,
        watcher: Option<&RepoWatcher>,
        cancel: &CancellationToken,
        status: &mut SearchWindowStatus,
    ) -> Result<bool> {
        let fence = lifecycle::capture_active_repo_lifecycle_fence(conn, path)?
            .ok_or_else(|| anyhow::anyhow!("inactive repository"))?;
        let repo = Path::new(path);
        let epoch = watcher.map(|w| [(path.to_owned(), w.event_epoch(repo))]);
        let refs = git::repo_refs_fingerprint(repo, None)?;
        let shallow = git::repo_is_shallow(repo)?;
        let destructive_generation = cache::last_destructive_generation(conn)?;
        if let Some(coverage) = history_store::coverage(conn, path)? {
            if coverage.published_epoch > 0 {
                // Only the full-history worker may change published membership.
                // Do not mix a new rolling window into a stale publication.
                let current = coverage.state == history_store::CoverageState::Complete
                    && coverage.target_lifecycle_epoch
                        == history_store::active_lifecycle_epoch(conn, path)?
                    && history_git::snapshot_roots(repo)?.roots
                        == history_store::published_roots(conn, path)?;
                return Ok(!current || shallow);
            }
        }
        let receipt = self.receipts.lock().ok().and_then(|r| r.get(path).cloned());
        if let Some(old) = receipt {
            if old.fence == fence
                && old.refs == refs
                && old.since <= since
                && old.destructive_generation == destructive_generation
                && cache::window_is_visible(conn, path, old.since, old.rows)?
                && cache::last_destructive_generation(conn)? == destructive_generation
            {
                return Ok(old.limited || shallow);
            }
        }

        status.scanned_repos += 1;
        let snapshot = history_git::snapshot_roots(repo)?;
        let walked = history_git::walk_search_window(repo, &snapshot, since, cancel, |batch| {
            // Preserve previously resolved branch labels, full messages and
            // private staging rows. Only newly discovered hashes need writing.
            let missing = {
                let mut exists = conn.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM commits WHERE repo_path=?1 AND hash=?2)",
                )?;
                let mut missing = Vec::new();
                for item in batch {
                    let known: bool =
                        exists.query_row(params![path, item.summary.hash], |r| r.get(0))?;
                    if !known {
                        missing.push(item.summary.clone());
                    }
                }
                missing
            };
            if missing.is_empty() {
                return Ok(());
            }
            ensure!(
                !cancel.is_cancelled() && git::repo_refs_fingerprint(repo, None)? == refs,
                "refs moved"
            );
            let _events = match (watcher, &epoch) {
                (Some(w), Some(expected)) => Some(
                    w.guard_event_epochs(expected)
                        .ok_or_else(|| anyhow::anyhow!("watcher advanced"))?,
                ),
                _ => None,
            };
            let _guard = lifecycle::lock_repo_lifecycle();
            ensure!(
                !cancel.is_cancelled() && lifecycle::repo_lifecycle_fence_matches(conn, &fence)?,
                "repository changed"
            );
            ensure!(
                !history_store::coverage(conn, path)?.is_some_and(|c| c.published_epoch > 0),
                "publication changed"
            );
            status.inserted += cache::upsert_commits(conn, &missing)?.inserted;
            Ok(())
        })?;
        let (stats, limited) = match walked {
            WalkCompletion::Cancelled(_) => anyhow::bail!("superseded search"),
            WalkCompletion::TimeBoundary(stats) => (stats, true),
            WalkCompletion::Exhausted(stats) => (stats, false),
        };
        ensure!(
            git::repo_refs_fingerprint(repo, None)? == refs
                && lifecycle::repo_lifecycle_fence_matches(conn, &fence)?,
            "repository changed"
        );
        // Staged records, a concurrent rewrite, or surplus legacy cache rows
        // cannot prove a miss. Leave reconciliation to the authoritative writer.
        if !cache::window_is_visible(conn, path, since, stats.commits)?
            || cache::last_destructive_generation(conn)? != destructive_generation
        {
            return Ok(true);
        }
        self.remember(Receipt {
            fence,
            refs,
            since,
            rows: stats.commits,
            destructive_generation,
            limited,
        });
        Ok(limited || shallow)
    }
}

#[tauri::command]
pub(crate) async fn request_search_window(
    app: AppHandle,
    windows: tauri::State<'_, Arc<SearchWindows>>,
    repo_ids: Option<Vec<i64>>,
    window_days: i64,
    demand_id: u64,
) -> Result<SearchWindowStatus, String> {
    if !matches!(window_days, 1 | 3 | 7 | 30) {
        return Err("unknown search window".into());
    }
    let windows = Arc::clone(windows.inner());
    let cancel = windows.begin(demand_id).ok_or("superseded search")?;
    tauri::async_runtime::spawn_blocking(move || -> Result<SearchWindowStatus> {
        let mut conn = cache::open(&app)?;
        let scope = commands::history_repo_scope(&conn, repo_ids.as_deref())?;
        let watcher = app.try_state::<RepoWatcher>();
        windows.fill(
            &mut conn,
            &scope,
            commands::cutoff_for(Some(window_days)),
            watcher.as_deref(),
            &cancel,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn release_search_window(windows: tauri::State<'_, Arc<SearchWindows>>, demand_id: u64) {
    windows.release(demand_id);
}

#[cfg(test)]
#[path = "search_window_tests.rs"]
mod tests;
