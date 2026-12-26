use crate::{cache, discovery_orchestrator as catalog, review_git, review_store, review_types::*};
use anyhow::{bail, Context, Result};
use std::{collections::VecDeque, path::Path, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Default)]
pub struct ReviewSessions(Mutex<VecDeque<std::sync::Arc<ReviewSnapshot>>>);
impl ReviewSessions {
    fn get(&self, id: &str) -> Result<std::sync::Arc<ReviewSnapshot>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .context("Review expired. Refresh to open a new snapshot.")
    }
    fn insert(&self, snapshot: ReviewSnapshot) {
        let mut sessions = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // File lists only; patch payloads are never retained in a global cache.
        sessions.push_back(std::sync::Arc::new(snapshot));
        while sessions.len() > 8 {
            sessions.pop_front();
        }
    }
}

pub(crate) fn reader(app: &AppHandle) -> Result<rusqlite::Connection> {
    review_store::reader(&app.path().app_data_dir()?.join("review.sqlite"))
}

fn writer(app: &AppHandle) -> Result<rusqlite::Connection> {
    let dir = app.path().app_data_dir()?;
    std::fs::create_dir_all(&dir)?;
    let conn = rusqlite::Connection::open(dir.join("review.sqlite"))?;
    review_store::initialize(&conn)?;
    Ok(conn)
}

fn check_active(app: &AppHandle, path: &str) -> Result<()> {
    let conn = cache::open(app)?;
    if catalog::repo_is_excluded(&conn, path)? {
        bail!("Repository is excluded from gitwink");
    }
    let fence = catalog::capture_active_repo_lifecycle_fence(&conn, path)?
        .context("Repository must be registered and active in gitwink")?;
    if !catalog::repo_lifecycle_fence_matches(&conn, &fence)? {
        bail!("Repository changed. Refresh the review.");
    }
    Ok(())
}

#[tauri::command]
pub async fn review_copy_patches(
    app: AppHandle,
    snapshot_id: String,
    file_ids: Vec<String>,
) -> Result<std::collections::HashMap<String, crate::git_diff::FilePatch>, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        (|| -> Result<_> {
            let snapshot = app.state::<ReviewSessions>().get(&snapshot_id)?;
            check_active(&app, &snapshot.repo_path)?;
            let result = crate::review_copy::patches(&snapshot, &file_ids)?;
            check_active(&app, &snapshot.repo_path)?;
            Ok(result)
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn review_snapshot(
    app: AppHandle,
    request: ReviewRequest,
) -> Result<ReviewSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        (|| -> Result<_> {
            check_active(&app, request.repo_path())?;
            let repo = git2::Repository::open(Path::new(request.repo_path()))?;
            let branch = review_git::checkout(&repo)?.branch;
            let baseline = review_store::load(&reader(&app)?, request.repo_path(), &branch)?;
            let snapshot = review_git::snapshot(&request, baseline)?;
            if snapshot.branch != branch {
                bail!("Branch changed while opening review. Refresh the review.");
            }
            check_active(&app, request.repo_path())?;
            app.state::<ReviewSessions>().insert(snapshot.clone());
            Ok(snapshot)
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn review_prepare_untracked(
    app: AppHandle,
    snapshot_id: String,
    file_id: String,
) -> Result<ReviewFile, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        (|| -> Result<_> {
            let snapshot = app.state::<ReviewSessions>().get(&snapshot_id)?;
            check_active(&app, &snapshot.repo_path)?;
            let file = review_git::prepare_untracked(&snapshot, &file_id)?;
            check_active(&app, &snapshot.repo_path)?;
            Ok(file)
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn review_patch(
    app: AppHandle,
    snapshot_id: String,
    file_id: String,
    context: u32,
) -> Result<crate::git_diff::FilePatch, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        (|| -> Result<_> {
            let snapshot = app.state::<ReviewSessions>().get(&snapshot_id)?;
            check_active(&app, &snapshot.repo_path)?;
            let patch = review_git::patch(&snapshot, &file_id, context.min(25))?;
            check_active(&app, &snapshot.repo_path)?;
            Ok(patch)
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn review_validate(
    app: AppHandle,
    snapshot_id: String,
    file_ids: Option<Vec<String>>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        (|| -> Result<()> {
            let snapshot = app.state::<ReviewSessions>().get(&snapshot_id)?;
            check_active(&app, &snapshot.repo_path)?;
            let ids = file_ids.unwrap_or_default();
            review_git::validate_context(&snapshot, &ids)?;
            check_active(&app, &snapshot.repo_path)?;
            Ok(())
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn review_mark_reviewed(
    app: AppHandle,
    snapshot_id: String,
    reset_from: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        (|| -> Result<()> {
            let snapshot = app.state::<ReviewSessions>().get(&snapshot_id)?;
            review_store::mark(&mut writer(&app)?, &snapshot, reset_from.as_deref(), || {
                check_active(&app, &snapshot.repo_path)
            })?;
            // Commit succeeded. A closed panel must not turn this into a
            // failed save or prompt the user to write the same decision twice.
            let _ = app.emit_to("panel", "review://baseline-changed", &snapshot.repo_path);
            Ok(())
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn review_history(
    app: AppHandle,
    snapshot_id: String,
) -> Result<review_git::ReviewHistory, String> {
    tauri::async_runtime::spawn_blocking(move || {
        (|| -> Result<_> {
            let snapshot = app.state::<ReviewSessions>().get(&snapshot_id)?;
            check_active(&app, &snapshot.repo_path)?;
            let history = review_git::history(&snapshot)?;
            check_active(&app, &snapshot.repo_path)?;
            Ok(history)
        })()
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
