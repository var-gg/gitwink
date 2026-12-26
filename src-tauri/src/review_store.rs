//! Local review metadata, separate from disposable timeline/diff caches.
use crate::{
    review_git,
    review_types::{ReviewBaseline, ReviewSnapshot},
};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::Path;

/// Merely inspecting a checkout must not create a profile or take the
/// writer path. Only a missing or never-initialized file means no history.
/// Propagate read and schema errors rather than offering to start over.
pub fn reader(path: &Path) -> Result<Connection> {
    let empty = match path.metadata() {
        Ok(meta) => meta.is_file() && meta.len() == 0,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => return Err(error.into()),
    };
    if empty {
        let conn = Connection::open_in_memory()?;
        initialize(&conn)?;
        return Ok(conn);
    }
    let open = |flags| -> rusqlite::Result<Connection> {
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Force the pager to inspect the journal before returning a reader.
        conn.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))?;
        Ok(conn)
    };
    match open(OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Err(rusqlite::Error::SqliteFailure(err, _))
            if err.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
        {
            // A crash left a hot journal. Only SQLite can safely roll back
            // the unfinished transaction. Never create a file or run DDL.
            drop(open(OpenFlags::SQLITE_OPEN_READ_WRITE)?);
            Ok(open(OpenFlags::SQLITE_OPEN_READ_ONLY)?)
        }
        result => Ok(result?),
    }
}

pub fn initialize(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS reviewed_baselines (
        repo_path TEXT NOT NULL, branch TEXT NOT NULL, identity TEXT NOT NULL,
        head TEXT NOT NULL, PRIMARY KEY(repo_path, branch));",
    )?;
    Ok(())
}

pub fn load(conn: &Connection, path: &str, branch: &str) -> Result<Option<ReviewBaseline>> {
    Ok(conn
        .query_row(
            "SELECT identity, head FROM reviewed_baselines WHERE repo_path=?1 AND branch=?2",
            params![path, branch],
            |row| {
                Ok(ReviewBaseline {
                    identity: row.get(0)?,
                    head: row.get(1)?,
                })
            },
        )
        .optional()?)
}

/// The native snapshot determines the allowed action. The optional old
/// revision distinguishes a deliberate reset from a regular acknowledgement.
/// The transaction still checks the full old record, including repository identity.
pub fn mark(
    conn: &mut Connection,
    snapshot: &ReviewSnapshot,
    reset_from: Option<&str>,
    check_active: impl FnOnce() -> Result<()>,
) -> Result<()> {
    match reset_from {
        None if snapshot.can_mark_reviewed => {}
        Some(from)
            if snapshot.can_reset_baseline
                && snapshot
                    .baseline
                    .as_ref()
                    .is_some_and(|old| old.head == from) => {}
        _ => bail!("Review from the saved baseline or explicitly confirm moving it."),
    }
    save(
        conn,
        &snapshot.repo_path,
        &snapshot.branch,
        snapshot.baseline.as_ref(),
        &ReviewBaseline {
            identity: snapshot.identity.clone(),
            head: snapshot
                .head
                .clone()
                .context("No commit to mark reviewed")?,
        },
        || {
            check_active()?;
            review_git::validate(snapshot)?;
            Ok(())
        },
    )
}

pub(crate) fn save(
    conn: &mut Connection,
    path: &str,
    branch: &str,
    expected: Option<&ReviewBaseline>,
    next: &ReviewBaseline,
    validate: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if load(&tx, path, branch)?.as_ref() != expected {
        bail!("Review baseline changed in another window. Refresh before marking reviewed.");
    }
    // Acquiring the write lock may have taken several seconds. Recheck the
    // catalog and the actual Git state after that wait, just before writing.
    validate()?;
    tx.execute(
        "INSERT INTO reviewed_baselines(repo_path,branch,identity,head) VALUES(?1,?2,?3,?4)
        ON CONFLICT(repo_path,branch) DO UPDATE SET identity=excluded.identity,head=excluded.head",
        params![path, branch, next.identity, next.head],
    )?;
    tx.commit()?;
    Ok(())
}
