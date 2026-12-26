//! On-demand, checkout-only review queue. Never walk the worktree, read
//! patches, index history or fetch in order to decide which rows to show.
use crate::{
    cache, discovery_orchestrator as catalog, history_indexer, repo_exclusions, review_commands,
    review_git,
    review_types::{ReviewBaseline, ReviewTarget},
    review_worktree,
};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde::Serialize;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Emitter};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Scope {
    id: u64,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct ReviewQueue {
    scope: Mutex<Scope>,
    // Limits also apply when a user switches views during a slow Git read.
    local: [Mutex<()>; 2],
    direct: Mutex<()>,
}

impl ReviewQueue {
    fn enter(&self, id: u64) -> Result<CancellationToken> {
        let mut scope = self.scope.lock().unwrap_or_else(|e| e.into_inner());
        if id > scope.id {
            scope.cancel.cancel();
            *scope = Scope {
                id,
                cancel: CancellationToken::new(),
            };
        }
        ensure!(
            id == scope.id && !scope.cancel.is_cancelled(),
            "Review queue closed"
        );
        Ok(scope.cancel.clone())
    }

    fn release(&self, id: u64) {
        let mut scope = self.scope.lock().unwrap_or_else(|e| e.into_inner());
        if id >= scope.id {
            scope.cancel.cancel();
            scope.id = id;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueRow {
    repo_path: String,
    state: &'static str,
    target: Option<ReviewTarget>,
    subject: String,
    timestamp: i64,
}

impl QueueRow {
    fn unavailable(path: &str, reason: &'static str) -> Self {
        Self {
            repo_path: path.into(),
            state: reason,
            target: None,
            subject: String::new(),
            timestamp: 0,
        }
    }
}

struct Candidate {
    path: String,
    active: bool,
    saved: HashMap<String, ReviewBaseline>,
}

// Always use catalog spellings for Git and baseline keys. Client paths only
// restrict the allowed set. A legacy UNC twin cannot revive a tombstone.
fn candidates(
    catalog_db: &Connection,
    store: &mut Connection,
    paths: &[String],
) -> Result<Vec<Candidate>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let allowed = {
        let tx = catalog_db.unchecked_transaction()?;
        let excluded = catalog::load_exclusion_identities(&tx)?;
        let mut map = HashMap::new();
        let mut stmt = tx.prepare(
            "SELECT canonical_path,status FROM repos WHERE user_state != 'removed'
             ORDER BY status = 'active' DESC, canonical_path COLLATE BINARY",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let key = catalog::repo_identity_match_key(&path);
            if !excluded.contains(&key) {
                map.entry(key)
                    .or_insert((path, row.get::<_, String>(1)? == "active"));
            }
        }
        map
    };
    let mut allowed = allowed;
    let mut result = Vec::new();
    let tx = store.transaction()?;
    {
        let mut by_path =
            tx.prepare("SELECT branch,identity,head FROM reviewed_baselines WHERE repo_path=?1")?;
        for raw in paths {
            let Some((path, active)) = allowed.remove(&catalog::repo_identity_match_key(raw))
            else {
                continue;
            };
            let saved = by_path
                .query_map([&path], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        ReviewBaseline {
                            identity: row.get(1)?,
                            head: row.get(2)?,
                        },
                    ))
                })?
                .collect::<Result<HashMap<_, _>, _>>()?;
            result.push(Candidate {
                path,
                active,
                saved,
            });
        }
    }
    tx.commit()?;
    // Retain caller viewport order within each class.
    result.sort_by_key(|item| (item.saved.is_empty(), !item.active));
    Ok(result)
}

fn read_checkout(item: &Candidate) -> Result<QueueRow> {
    let path = Path::new(&item.path);
    let repo = git2::Repository::open(path)?;
    let actual = catalog::canonical_repo_identity(repo.workdir().context("No worktree")?);
    ensure!(
        catalog::repo_identity_match_key(&actual) == catalog::repo_identity_match_key(&item.path),
        "Worktree moved"
    );
    let identity = review_worktree::identity(path)?;
    let current = review_git::checkout(&repo)?;
    let baseline = item.saved.get(&current.branch).cloned();
    let state = match review_git::baseline_status(&repo, &current, &identity, baseline.as_ref())? {
        "ready" if baseline.as_ref().map(|b| &b.head) == current.head.as_ref() => "current",
        "ready" => "changed",
        other => other,
    };
    // The branch can switch without changing the commit, and a checkout can
    // be replaced while a long ancestry check is still in progress.
    ensure!(
        review_git::checkout(&repo)? == current && review_worktree::identity(path)? == identity,
        "Checkout changed while checking history"
    );
    Ok(QueueRow {
        repo_path: item.path.clone(),
        state,
        timestamp: current.timestamp,
        subject: current.subject,
        target: Some(ReviewTarget {
            identity,
            branch: current.branch,
            head: current.head,
            baseline,
        }),
    })
}

fn is_remote(path: &str) -> bool {
    // Volumes outside the startup volume may be network mounts on macOS.
    // Don't call statfs on a potentially disconnected mount to find out.
    history_indexer::is_network_path(path)
        || (cfg!(target_os = "macos")
            && (path.starts_with("/Volumes/") || path.starts_with("/Network/")))
}

fn inspect(
    db: &Connection,
    item: &Candidate,
    direct: bool,
    cancel: &CancellationToken,
) -> Result<Option<QueueRow>> {
    let path = &item.path;
    if cancel.is_cancelled() || catalog::repo_is_excluded(db, path)? {
        return Ok(None);
    }
    let Some(fence) = catalog::capture_non_removed_repo_lifecycle_fence(db, path)? else {
        return Ok(None);
    };
    let row = if !direct && is_remote(path) {
        QueueRow::unavailable(path, "remote")
    } else if (!item.active && !direct)
        || catalog::registered_active_repo_identity(db, path)?.is_none()
    {
        QueueRow::unavailable(path, "offline")
    } else {
        read_checkout(item).unwrap_or_else(|_| QueueRow::unavailable(path, "unreadable"))
    };
    if cancel.is_cancelled()
        || !catalog::repo_lifecycle_fence_matches(db, &fence)?
        || catalog::repo_is_excluded(db, path)?
    {
        return Ok(None);
    }
    Ok(Some(row))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress<'a> {
    request_id: u64,
    rows: &'a [QueueRow],
}

fn scan(
    app: &AppHandle,
    queue: &ReviewQueue,
    cancel: CancellationToken,
    paths: Vec<String>,
    request_id: u64,
    direct: bool,
) -> Result<Vec<QueueRow>> {
    ensure!(!direct || paths.len() == 1, "Retry just one checkout");
    if paths.is_empty() || cancel.is_cancelled() {
        return Ok(Vec::new());
    }
    let db = cache::open(app)?;
    let items = candidates(&db, &mut review_commands::reader(app)?, &paths)?;
    if items.is_empty() || cancel.is_cancelled() {
        return Ok(Vec::new());
    }
    if direct {
        // An explicitly requested network probe gets its own single slot.
        // A dead share can never make the local checks wait.
        let _slot = queue
            .direct
            .try_lock()
            .ok()
            .context("A direct check is still running")?;
        let item = &items[0];
        if !item.active && !cancel.is_cancelled() {
            // The catalog owns recovery, including identity, tombstones and
            // watch registration. Never re-add or restore an excluded path.
            let _ = repo_exclusions::recover_missing_repo(app, &item.path);
        }
        return Ok(inspect(&db, item, true, &cancel)?.into_iter().collect());
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let worker = |lane: usize, existing: Option<Connection>| -> Result<Vec<QueueRow>> {
        let _slot = queue.local[lane].lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let conn = match existing {
            Some(conn) => conn,
            None => cache::open(app)?,
        };
        let mut found = Vec::new();
        let mut sent = 0;
        while !cancel.is_cancelled() {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(item) = items.get(i) else { break };
            if let Some(row) = inspect(&conn, item, false, &cancel)? {
                found.push(row);
                // First rows paint immediately, subsequent rows in small
                // batches. The final command response covers missed events.
                if items.len() > 1 && (sent == 0 || found.len() >= sent + 8) {
                    let _ = app.emit_to(
                        "panel",
                        "review://queue-rows",
                        Progress {
                            request_id,
                            rows: &found[sent..],
                        },
                    );
                    sent = found.len();
                }
            }
        }
        Ok(found)
    };
    if items.len() == 1 {
        return worker(0, Some(db));
    }
    std::thread::scope(|scope| {
        let second = scope.spawn(|| worker(1, None));
        let mut rows = worker(0, Some(db))?;
        rows.extend(
            second
                .join()
                .map_err(|_| anyhow::anyhow!("Queue worker stopped"))??,
        );
        Ok(rows)
    })
}

#[tauri::command]
pub(crate) async fn request_review_queue(
    app: AppHandle,
    state: tauri::State<'_, Arc<ReviewQueue>>,
    paths: Vec<String>,
    demand_id: u64,
    request_id: u64,
    direct: bool,
) -> Result<Vec<QueueRow>, String> {
    let queue = Arc::clone(state.inner());
    let cancel = queue.enter(demand_id).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        scan(&app, &queue, cancel, paths, request_id, direct).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) fn release_review_queue(state: tauri::State<'_, Arc<ReviewQueue>>, demand_id: u64) {
    state.release(demand_id);
}

#[cfg(test)]
#[path = "review_queue_tests.rs"]
mod tests;
