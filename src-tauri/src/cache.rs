use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

#[cfg(test)]
use crate::discovery_orchestrator;
use crate::git::CommitSummary;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    /// `repos.rowid` — the integer the `commits` cache stores as `repo_id`.
    /// The windowed timeline filters by these ids (`TimelineFilters`). 0 for
    /// a `Repo` value that did not come from `list_repos` (the legacy
    /// `discover_repos` upsert path, whose values never reach the UI).
    #[serde(default)]
    pub id: i64,
    pub path: String,
    pub name: String,
    /// Lifecycle status: "active" | "missing" | "removed". Frontend
    /// greys out "missing" rows and filters out "removed". Defaults to
    /// "active" for old rows that predate the lifecycle migration.
    #[serde(default = "default_status")]
    pub status: String,
}

fn default_status() -> String {
    "active".to_string()
}

/// Default ceiling for the diffs blob store. Older entries are evicted in
/// LRU order (by last_accessed_at) on startup to bring the total back to
/// half the cap.
pub const DIFF_CACHE_MAX_BYTES: i64 = 500 * 1024 * 1024;

/// DDL for the `commits` table and its indexes (schema v4). Shared by the
/// `open()` migration and the test fixtures so the two never drift.
///
/// `repo_id`, `sort_ts` and `first_seen_generation` are `NOT NULL DEFAULT 0`
/// so the table tolerates writes from older builds during the rollout — the
/// shared cache.db is also opened by pre-v4 releases, which omit those
/// columns rather than hitting a constraint error. v4's own `upsert_commits`
/// always supplies real values.
///
/// `first_seen_generation` records the generation counter (see
/// `next_generation`) in effect when the row was first inserted, and is
/// never rewritten by a later conflict-update. A reader pinned to generation
/// N filters `first_seen_generation <= N` for an MVCC-lite snapshot the
/// background scanner's subsequent inserts cannot disturb.
const COMMITS_SCHEMA_V5: &str = r#"
CREATE TABLE commits (
    repo_path TEXT NOT NULL,
    hash TEXT NOT NULL,
    repo_id INTEGER NOT NULL DEFAULT 0,
    repo_name TEXT NOT NULL,
    short_hash TEXT NOT NULL,
    summary TEXT NOT NULL,
    author TEXT NOT NULL,
    email TEXT NOT NULL,
    timestamp INTEGER NOT NULL,
    sort_ts INTEGER NOT NULL DEFAULT 0,
    branch_label TEXT,
    is_merge INTEGER NOT NULL DEFAULT 0,
    is_tagged INTEGER NOT NULL DEFAULT 0,
    parents TEXT NOT NULL DEFAULT '[]',
    message TEXT NOT NULL DEFAULT '',
    remote_tip_label TEXT,
    remote_tip_extra_count INTEGER NOT NULL DEFAULT 0,
    first_seen_generation INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo_path, hash)
);
-- Total-order index for keyset window queries. Newest-first = ascending on
-- sort_ts (= -timestamp). (repo_path, hash) is the table's primary key, so
-- (sort_ts, repo_path, hash) is a genuinely unique + stable total order —
-- repo_id is denormalised and mutable, so it must not key the cursor.
CREATE INDEX idx_commits_timeline ON commits(sort_ts, repo_path, hash);
-- Retained for the legacy since-filtered list_recent_commits.
CREATE INDEX idx_commits_ts ON commits(timestamp);
"#;

fn db_path(app: &AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_config_dir()
        .context("resolving app config dir")?;
    std::fs::create_dir_all(&dir).with_context(|| format!("mkdir {}", dir.display()))?;
    Ok(dir.join("cache.db"))
}

/// Paths this process has already migrated. `open()` is called per IPC
/// command, per watcher refresh and per orchestrator pass — replaying the
/// whole DDL + ALTER + user_version ritual (which takes an IMMEDIATE write
/// lock) on every one of those serialized all opens behind any in-flight
/// writer. The schema can only change across process restarts, so once per
/// (process, path) is exactly as safe and far cheaper. Keyed by path so
/// unit tests / multiple profiles each still migrate their own file.
fn migrated_paths() -> &'static Mutex<HashSet<PathBuf>> {
    static MIGRATED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    MIGRATED.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn open(app: &AppHandle) -> Result<Connection> {
    let path = db_path(app)?;
    let mut conn = Connection::open(&path).with_context(|| format!("open {}", path.display()))?;
    // The cache is opened on separate connections from several threads — the
    // file watcher, command spawn_blocking tasks, the discovery orchestrator.
    // Without a busy timeout a concurrent writer fails immediately with
    // SQLITE_BUSY; 5s lets the short upsert transactions queue instead.
    // Phase 2's per-batch generation bump makes every `upsert_commits` a
    // (slightly longer) write transaction, so this keeps that contention
    // invisible.
    let _ = conn.busy_timeout(Duration::from_secs(5));
    // WAL lets timeline reads proceed concurrently with the scanner's write
    // batches (rollback-journal mode blocks readers for the whole write txn,
    // and pays a journal create+fsync+delete per batch). journal_mode
    // persists in the DB file but is cheap to re-assert; synchronous is
    // per-connection so it must be set on every open. Best-effort: a cache
    // that stays in the old mode is slower, not broken. NORMAL is only
    // applied when WAL actually took — rollback-journal + NORMAL has a
    // theoretical corruption window on power loss that FULL doesn't.
    let wal_ok = conn
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
        .map(|mode| mode.eq_ignore_ascii_case("wal"))
        .unwrap_or(false);
    if wal_ok {
        let _ = conn.execute_batch("PRAGMA synchronous=NORMAL;");
    }

    let already_migrated = migrated_paths()
        .lock()
        .map(|set| set.contains(&path))
        .unwrap_or(false);
    // Self-heal check: the once-per-process guard assumes the file persists
    // for the process lifetime. If cache.db was deleted/replaced while we
    // run (manual wipe), Connection::open just recreated an EMPTY file —
    // without this probe every later query would fail until restart. One
    // indexed sqlite_master lookup, negligible next to the old full-DDL
    // replay this guard removed.
    let schema_present = already_migrated
        && conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'commits'",
                [],
                |_| Ok(()),
            )
            .is_ok();
    if !schema_present {
        migrate(&mut conn)?;
        if let Ok(mut set) = migrated_paths().lock() {
            set.insert(path);
        }
    }
    Ok(conn)
}

#[cfg(test)]
pub(crate) fn migrated_test_db() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn).unwrap();
    conn
}

/// One-time-per-process schema setup: tables, idempotent ALTERs, the
/// user_version-gated `commits` rebuild, and the Windows UNC dedup pass.
/// Concurrent first opens may both run this — every step is idempotent and
/// the user_version block serializes via its IMMEDIATE transaction.
fn migrate(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS repos (
            path TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            discovered_at INTEGER NOT NULL,
            last_seen_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_repos_last_seen ON repos(last_seen_at);

        CREATE TABLE IF NOT EXISTS diffs (
            repo_path TEXT NOT NULL,
            hash TEXT NOT NULL,
            file_path TEXT NOT NULL,
            patch_text TEXT NOT NULL,
            last_accessed_at INTEGER NOT NULL,
            bytes INTEGER NOT NULL,
            PRIMARY KEY (repo_path, hash, file_path)
        );
        CREATE INDEX IF NOT EXISTS idx_diffs_lru ON diffs(last_accessed_at);
        "#,
    )?;
    // Migrations: idempotent ALTERs for columns added after the original
    // schema. SQLite raises "duplicate column" on a fresh DB; ignored.
    // (The `commits` table is a pure cache recreated by the schema-v3
    // block below — its columns all live in that CREATE, no ALTERs here.)

    // v0.1.1 discovery lifecycle migration. `repos` gains identity +
    // status + provenance fields so the tiered scanner can express
    // "this row came from VS Code recents, confidence 80, last verified
    // 3 minutes ago, currently missing on disk." All ALTERs are
    // idempotent ("duplicate column" errors swallowed on warm DBs).
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN canonical_path TEXT", []);
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN gitdir_path TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE repos ADD COLUMN status TEXT NOT NULL DEFAULT 'active'",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE repos ADD COLUMN user_state TEXT NOT NULL DEFAULT 'normal'",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE repos ADD COLUMN primary_source TEXT NOT NULL DEFAULT 'unknown'",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE repos ADD COLUMN confidence INTEGER NOT NULL DEFAULT 50",
        [],
    );
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN first_seen_at INTEGER", []);
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN last_verified_at INTEGER", []);
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN missing_since INTEGER", []);
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN removed_at INTEGER", []);
    let _ = conn.execute("ALTER TABLE repos ADD COLUMN last_emit_at INTEGER", []);
    let _ = conn.execute(
        "ALTER TABLE repos ADD COLUMN repo_kind TEXT NOT NULL DEFAULT 'workdir'",
        [],
    );
    // Backfill canonical_path for rows from older versions so the
    // unique index has something to grab onto.
    let _ = conn.execute(
        "UPDATE repos SET canonical_path = path WHERE canonical_path IS NULL",
        [],
    );

    conn.execute_batch(
        r#"
        CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_canonical_path
            ON repos(canonical_path);
        CREATE INDEX IF NOT EXISTS idx_repos_paint_order
            ON repos(user_state, status, confidence, last_seen_at);

        -- Per-source provenance: a repo can be known to multiple sources
        -- (VS Code recents AND fs walk AND manual), each with its own
        -- confidence + last-seen so source-level decay/learning works.
        CREATE TABLE IF NOT EXISTS repo_sources (
            repo_canonical_path TEXT NOT NULL,
            source TEXT NOT NULL,
            source_path TEXT,
            source_mtime INTEGER,
            raw_hint TEXT,
            confidence INTEGER NOT NULL,
            first_seen_at INTEGER NOT NULL,
            last_seen_at INTEGER NOT NULL,
            last_success_at INTEGER,
            fail_count INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(repo_canonical_path, source)
        );

        -- Learned scan roots. When we find a repo at C:\k2\keymall\workspace
        -- we learn C:\k2\keymall (score 0.95) and conservatively C:\k2
        -- (score 0.65), so next pass finds siblings without making the
        -- user re-enter paths.
        CREATE TABLE IF NOT EXISTS discovery_roots (
            root_path TEXT PRIMARY KEY,
            root_kind TEXT NOT NULL,
            created_from_repo TEXT,
            score REAL NOT NULL,
            max_depth INTEGER NOT NULL,
            entry_budget INTEGER NOT NULL,
            repo_hits INTEGER NOT NULL DEFAULT 0,
            miss_count INTEGER NOT NULL DEFAULT 0,
            last_scan_at INTEGER,
            cooldown_until INTEGER,
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_discovery_roots_priority
            ON discovery_roots(enabled, cooldown_until, score DESC, last_scan_at);

        -- "User hid this repo, do not auto-rediscover it." Survives even if
        -- a tier source still reports the path next scan.
        CREATE TABLE IF NOT EXISTS discovery_tombstones (
            canonical_path TEXT PRIMARY KEY,
            removed_at INTEGER NOT NULL,
            reason TEXT NOT NULL,
            last_known_name TEXT,
            last_known_source TEXT
        );

        -- observed path → canonical path mapping, so symlinks/case
        -- variants from different IDEs don't double-count.
        CREATE TABLE IF NOT EXISTS path_aliases (
            observed_path TEXT NOT NULL,
            canonical_path TEXT NOT NULL,
            source TEXT NOT NULL,
            first_seen_at INTEGER NOT NULL,
            last_seen_at INTEGER NOT NULL,
            PRIMARY KEY(observed_path, source)
        );

        -- Per-tier-run audit log. Mostly for debugging "why didn't my
        -- repo appear?" — keep tiny, GC the oldest entries periodically.
        CREATE TABLE IF NOT EXISTS discovery_runs (
            run_id TEXT PRIMARY KEY,
            tier TEXT NOT NULL,
            started_at INTEGER NOT NULL,
            finished_at INTEGER,
            budget_ms INTEGER,
            candidates_seen INTEGER NOT NULL DEFAULT 0,
            candidates_valid INTEGER NOT NULL DEFAULT 0,
            repos_emitted INTEGER NOT NULL DEFAULT 0,
            cancelled INTEGER NOT NULL DEFAULT 0
        );

        -- One-row table for app-wide flags (e.g. first-run scan completion).
        -- Lives in cache.db rather than settings.json so a wiped cache
        -- correctly re-triggers the first-run scan.
        CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        "#,
    )?;

    // Schema v3 gave `commits` `repo_id` + `sort_ts`; v4 added
    // `first_seen_generation`; v5 re-keys the timeline index to
    // `(sort_ts, repo_path, hash)` — `(repo_path, hash)` is the table's
    // primary key, a genuinely unique + stable total order (`repo_id` can
    // be 0 mid-discovery and is mutable, so it must not key the cursor).
    // `commits` is a pure cache the scanner refills, so each step drops &
    // recreates it; `repos` / `meta` (user state, the generation counter)
    // are untouched.
    //
    // The whole migration runs inside an IMMEDIATE transaction so that
    // concurrent `open()` calls (file watcher, orchestrator, IPC workers)
    // serialize: the first takes the write lock and migrates, the rest
    // block then re-read `user_version` inside their own transaction and
    // skip. Without it two opens could both see `user_version < 5` and
    // race the DROP / CREATE.
    {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut schema_ver: i64 = tx
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if schema_ver < 5 {
            tx.execute_batch("DROP TABLE IF EXISTS commits;")?;
            tx.execute_batch(COMMITS_SCHEMA_V5)?;
            schema_ver = 5;
        }
        // The history schema preserves v5 commit rows/rowids, then adds progressive
        // coverage, published reachability membership and an initially-empty
        // external-content FTS index. Legacy FTS seeding is lazy + batched;
        // migrate/open never performs an O(history) rebuild.
        if schema_ver < crate::history_schema::HISTORY_SCHEMA_VERSION {
            crate::history_schema::migrate(&tx)?;
            schema_ver = crate::history_schema::HISTORY_SCHEMA_VERSION;
        }
        tx.pragma_update(None, "user_version", schema_ver)?;
        tx.commit()?;
    }

    // v0.10.x cleanup: file_diff used fnmatch pathspec semantics, so cached
    // patches for paths containing fnmatch metachars ([, *, ?) could hold
    // OTHER files' hunks (pages/[id].tsx also matched pages/i.tsx). The
    // pathspec is literal now — purge the possibly-poisoned rows once; they
    // recompute correctly on next view. Gated via `meta` so a healthy,
    // freshly-cached bracketed diff isn't re-evicted every launch.
    let purged: bool = conn
        .query_row(
            "SELECT 1 FROM meta WHERE key = 'diffs_fnmatch_purge_v1'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !purged {
        // Only mark done when the DELETE actually ran — a locked/failed pass
        // must retry next launch, not leave poisoned rows behind forever.
        if conn
            .execute(
                "DELETE FROM diffs WHERE file_path GLOB '*[[]*' \
                 OR file_path GLOB '*[*]*' OR file_path GLOB '*[?]*'",
                [],
            )
            .is_ok()
        {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO meta (key, value, updated_at) \
                 VALUES ('diffs_fnmatch_purge_v1', '1', strftime('%s','now'))",
                [],
            );
        }
    }

    // v0.1.2 cleanup: the v0.1.1 orchestrator used `fs::canonicalize`
    // and stored its `\\?\…` Windows extended-length output as
    // canonical_path. Existing rows from v0.1.0 / migration backfill
    // used the non-prefixed form, so the same repo on disk ended up as
    // two rows with no way for the unique index to dedup them. Strip
    // the prefix here once — idempotent on warm DBs that have no
    // prefixed rows.
    #[cfg(target_os = "windows")]
    dedupe_unc_canonical_paths(conn)?;

    Ok(())
}

/// Walk every repos row whose canonical_path starts with `\\?\`. If a
/// non-prefixed twin already exists, drop the prefixed row (the twin is
/// the keeper). Otherwise rename in place. Disposable cache/history rows
/// under the obsolete spelling are purged before its catalog owner changes,
/// preventing dangling nonzero repo_id rows from bypassing exclusion gates.
/// Same treatment for provenance references. Extended UNC paths are folded
/// with the required leading `\\` (`\\?\UNC\server\share` →
/// `\\server\share`) rather than naively stripping into `UNC\server`.
#[cfg(target_os = "windows")]
fn dedupe_unc_canonical_paths(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    let prefixed: Vec<String> = match tx.prepare(
        // LIKE pattern `\\?\%` with ESCAPE not needed — `?` isn't a
        // SQL wildcard, `_` is.
        "SELECT canonical_path FROM repos WHERE canonical_path LIKE '\\\\?\\%'",
    ) {
        Ok(mut stmt) => stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default(),
        Err(error) => return Err(error.into()),
    };

    for prefixed_path in prefixed {
        let Some(rest) = prefixed_path.strip_prefix(r"\\?\") else {
            continue;
        };
        let unprefixed = rest
            .strip_prefix("UNC\\")
            .map(|share| format!(r"\\{share}"))
            .unwrap_or_else(|| rest.to_string());

        // Twin exists → drop the prefixed row + its dangling source/alias rows.
        let twin: bool = tx
            .query_row(
                "SELECT 1 FROM repos WHERE canonical_path = ?1",
                params![&unprefixed],
                |_| Ok(true),
            )
            .unwrap_or(false);

        if twin {
            // Preserve the strictest durable preference and any known storage
            // identity before retiring the duplicate catalog owner.
            tx.execute(
                "UPDATE repos SET \
                   user_state = CASE \
                     WHEN (SELECT user_state FROM repos WHERE canonical_path = ?2) = 'removed' \
                       THEN 'removed' \
                     WHEN user_state != 'removed' \
                      AND (SELECT user_state FROM repos WHERE canonical_path = ?2) = 'pinned' \
                       THEN 'pinned' ELSE user_state END, \
                   removed_at = COALESCE(removed_at, \
                     (SELECT removed_at FROM repos WHERE canonical_path = ?2)), \
                   repo_storage_identity = COALESCE(repo_storage_identity, \
                     (SELECT repo_storage_identity FROM repos WHERE canonical_path = ?2)), \
                   lifecycle_epoch = MAX(lifecycle_epoch, COALESCE( \
                     (SELECT lifecycle_epoch FROM repos WHERE canonical_path = ?2), 0)) \
                 WHERE canonical_path = ?1",
                params![&unprefixed, &prefixed_path],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO discovery_tombstones( \
                    canonical_path, removed_at, reason, last_known_name, last_known_source) \
                 SELECT ?1, removed_at, reason, last_known_name, last_known_source \
                 FROM discovery_tombstones WHERE canonical_path = ?2",
                params![&unprefixed, &prefixed_path],
            )?;
            purge_obsolete_repo_cache(&tx, &prefixed_path)?;
            tx.execute(
                "DELETE FROM repos WHERE canonical_path = ?1",
                params![&prefixed_path],
            )?;
            tx.execute(
                "UPDATE OR IGNORE repo_sources SET repo_canonical_path = ?1 \
                 WHERE repo_canonical_path = ?2",
                params![&unprefixed, &prefixed_path],
            )?;
            tx.execute(
                "DELETE FROM repo_sources WHERE repo_canonical_path = ?1",
                params![&prefixed_path],
            )?;
            tx.execute(
                "UPDATE path_aliases SET canonical_path = ?1 WHERE canonical_path = ?2",
                params![&unprefixed, &prefixed_path],
            )?;
            tx.execute(
                "UPDATE discovery_roots SET created_from_repo = ?1 WHERE created_from_repo = ?2",
                params![&unprefixed, &prefixed_path],
            )?;
            tx.execute(
                "DELETE FROM discovery_tombstones WHERE canonical_path = ?1",
                params![&prefixed_path],
            )?;
            continue;
        }

        // No twin → discard path-keyed cache truth, then rename the durable
        // owner and its provenance. A normal refill reconstructs recent rows.
        purge_obsolete_repo_cache(&tx, &prefixed_path)?;
        tx.execute(
            "UPDATE repos SET canonical_path = ?1, path = ?1 WHERE canonical_path = ?2",
            params![&unprefixed, &prefixed_path],
        )?;
        tx.execute(
            "UPDATE repo_sources SET repo_canonical_path = ?1 WHERE repo_canonical_path = ?2",
            params![&unprefixed, &prefixed_path],
        )?;
        tx.execute(
            "UPDATE path_aliases SET canonical_path = ?1 WHERE canonical_path = ?2",
            params![&unprefixed, &prefixed_path],
        )?;
        tx.execute(
            "UPDATE discovery_roots SET created_from_repo = ?1 WHERE created_from_repo = ?2",
            params![&unprefixed, &prefixed_path],
        )?;
        tx.execute(
            "UPDATE discovery_tombstones SET canonical_path = ?1 WHERE canonical_path = ?2",
            params![&unprefixed, &prefixed_path],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn purge_obsolete_repo_cache(conn: &Connection, repo_path: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM commits WHERE repo_path = ?1 OR repo_id IN ( \
             SELECT rowid FROM repos WHERE canonical_path = ?1)",
        params![repo_path],
    )?;
    conn.execute("DELETE FROM diffs WHERE repo_path = ?1", params![repo_path])?;
    conn.execute(
        "DELETE FROM history_membership WHERE repo_path = ?1",
        params![repo_path],
    )?;
    conn.execute(
        "DELETE FROM history_roots WHERE repo_path = ?1",
        params![repo_path],
    )?;
    conn.execute(
        "DELETE FROM history_coverage WHERE repo_path = ?1",
        params![repo_path],
    )?;
    Ok(())
}

// ----- repos -----

pub fn list_repos(conn: &Connection) -> Result<Vec<Repo>> {
    // Filter out user-excluded (tombstoned) rows so an ignored repo
    // doesn't reappear in the chip dropdown. Missing rows DO come
    // through — the UI greys them out so the user can decide.
    let mut stmt = conn.prepare(
        r#"
        SELECT rowid, path, name, status
        FROM repos
        WHERE user_state != 'removed'
        ORDER BY name COLLATE NOCASE
        "#,
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok(Repo {
                id: row.get(0)?,
                path: row.get(1)?,
                name: row.get(2)?,
                status: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn upsert_repos(conn: &mut Connection, repos: &[Repo]) -> Result<()> {
    let now = unix_now();
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare(
            r#"
            INSERT INTO repos (
                path, name, discovered_at, last_seen_at,
                canonical_path, first_seen_at, last_verified_at
            )
            VALUES (?1, ?2, ?3, ?3, ?1, ?3, ?3)
            ON CONFLICT(path) DO UPDATE SET
                name = excluded.name,
                last_seen_at = excluded.last_seen_at,
                last_verified_at = excluded.last_verified_at,
                -- Restore from missing if the path showed up again
                status = CASE
                    WHEN repos.status = 'missing' THEN 'active'
                    ELSE repos.status
                END,
                missing_since = CASE
                    WHEN repos.status = 'missing' THEN NULL
                    ELSE repos.missing_since
                END,
                lifecycle_epoch = CASE
                    WHEN repos.status = 'missing' THEN repos.lifecycle_epoch + 1
                    ELSE repos.lifecycle_epoch
                END
            "#,
        )?;
        for r in repos {
            stmt.execute(params![r.path, r.name, now])?;
        }
    }
    tx.commit()?;
    Ok(())
}

// ----- meta (app-wide flags lived in cache.db so wiping cache resets them) -----

/// Read a value from the meta table. None if the key has never been set.
#[allow(dead_code)] // wired up by orchestrator
pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    let res = conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
        r.get::<_, String>(0)
    });
    match res {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Upsert a value into the meta table.
#[allow(dead_code)] // wired up by orchestrator
pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO meta (key, value, updated_at) VALUES (?1, ?2, ?3)
        ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at
        "#,
        params![key, value, unix_now()],
    )?;
    Ok(())
}

// ----- commit generation (Phase 2: MVCC-lite snapshot) -----

/// `meta` key holding the monotonic commit-generation counter.
const GENERATION_KEY: &str = "commit_generation";

/// Atomically bump the commit generation and return the new value.
///
/// The generation is a counter the scanner advances exactly once per write
/// batch (see `upsert_commits`); every commit a batch newly inserts is
/// stamped with the generation then in effect. A reader that pins
/// `view_generation = N` then sees a stable snapshot — later batches insert
/// at a generation > N and stay invisible until the reader re-pins.
///
/// MUST be called as the first statement of the same transaction that
/// writes the batch's commits, so the bump and the rows it stamps commit
/// together: a reader can never observe a half-applied batch, and two
/// concurrent batches can never share a generation.
pub(crate) fn next_generation(conn: &Connection) -> Result<i64> {
    conn.execute(
        r#"
        INSERT INTO meta (key, value, updated_at) VALUES (?1, '1', ?2)
        ON CONFLICT(key) DO UPDATE SET
            value = CAST(value AS INTEGER) + 1,
            updated_at = excluded.updated_at
        "#,
        params![GENERATION_KEY, unix_now()],
    )?;
    let generation: i64 = conn.query_row(
        "SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?1",
        params![GENERATION_KEY],
        |r| r.get(0),
    )?;
    Ok(generation)
}

/// The current commit generation — what a fresh reader should pin as its
/// `view_generation`. 0 before the scanner has written any batch.
pub fn current_generation(conn: &Connection) -> Result<i64> {
    let raw = meta_get(conn, GENERATION_KEY)?;
    Ok(raw.and_then(|s| s.parse().ok()).unwrap_or(0))
}

const LAST_DESTRUCTIVE_GENERATION_KEY: &str = "timeline_last_destructive_generation";

/// Record the generation at which rows were removed. Insert-only generations
/// are naturally handled by `first_seen_generation`; deletions need this
/// second fence because an old pinned reader cannot otherwise distinguish
/// "row did not exist yet" from "row existed and was just removed".
pub(crate) fn record_destructive_generation(conn: &Connection, generation: i64) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO meta(key, value, updated_at)
        VALUES (?1, ?2, strftime('%s','now'))
        ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at
        "#,
        params![LAST_DESTRUCTIVE_GENERATION_KEY, generation.to_string()],
    )?;
    Ok(())
}

/// Reject a pinned read after any destructive publication newer than its
/// generation. Callers check both before and after their query; the normal
/// invalidation event then re-pins and retries the whole coherent snapshot.
pub fn ensure_timeline_snapshot_valid(conn: &Connection, filters: &TimelineFilters) -> Result<()> {
    if let Some(query) = filters.query.as_deref() {
        let scalar_count = query.chars().take(513).count();
        if scalar_count > 512 || query.len() > 2_048 {
            anyhow::bail!("search query exceeds the 512-character limit");
        }
    }
    let Some(view_generation) = filters.view_generation else {
        return Ok(());
    };
    let destructive = last_destructive_generation(conn)?;
    if destructive > view_generation {
        anyhow::bail!("timeline snapshot invalidated by destructive generation {destructive}");
    }
    Ok(())
}

pub(crate) fn last_destructive_generation(conn: &Connection) -> Result<i64> {
    let destructive: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![LAST_DESTRUCTIVE_GENERATION_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(destructive
        .as_deref()
        .map(str::parse)
        .transpose()?
        .unwrap_or(0))
}

// ----- commits -----

/// What a `upsert_commits` batch did. `generation` is the new generation the
/// batch's freshly-inserted commits were stamped with; `inserted` counts only
/// genuinely-new commits — a conflict-update of an already-cached commit is
/// not counted, and does not change that commit's `first_seen_generation`.
/// Callers that emit a `timeline://invalidated` event forward both fields;
/// callers that only need the rows persisted ignore the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    pub generation: i64,
    pub inserted: usize,
    /// Rows `reconcile_repo_commits` removed because the repo no longer
    /// reaches them (amend / rebase rewrote history). Always 0 straight out
    /// of `upsert_commits`; callers that reconcile after upserting fold the
    /// reconcile count in before emitting `timeline://invalidated`.
    pub deleted: usize,
}

/// Lightweight scanner→UI invalidation signal, emitted as the
/// `timeline://invalidated` event. The windowed-pull model never pushes
/// commit arrays to the frontend: the scanner writes to the cache and only
/// announces "generation N landed, touching `repo_path`, +`inserted` new
/// commits". The UI then re-pulls whatever windows it currently shows. The
/// payload is tiny, so it stays cheap even when a discovery sweep emits one
/// per repo. camelCase to match the other event payloads.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineInvalidated {
    pub generation: i64,
    pub inserted: usize,
    /// Ghost commits reconciled away (history was rewritten under us).
    pub deleted: usize,
    pub repo_path: String,
}

/// Insert or update a batch of commits, advancing the commit generation by
/// one. Freshly-inserted rows are stamped with the new generation;
/// already-cached rows keep their original `first_seen_generation` (only
/// their mutable fields — branch labels, remote tips — are refreshed).
/// Returns the new generation and the count of genuinely-new commits. An
/// empty batch is a no-op and returns the `generation: 0` sentinel.
pub fn upsert_commits(conn: &mut Connection, commits: &[CommitSummary]) -> Result<UpsertOutcome> {
    if commits.is_empty() {
        return Ok(UpsertOutcome {
            generation: 0,
            inserted: 0,
            deleted: 0,
        });
    }
    let tx = conn.transaction()?;
    // One generation per batch — bumped first, before any row is written, so
    // the whole batch (counter + rows) commits atomically.
    let generation = next_generation(&tx)?;
    let mut inserted = 0usize;
    {
        let mut stmt = tx.prepare(
            r#"
            INSERT INTO commits (repo_path, hash, repo_id, repo_name, short_hash, summary, author, email, timestamp, sort_ts, branch_label, is_merge, is_tagged, parents, message, remote_tip_label, remote_tip_extra_count, first_seen_generation)
            VALUES (?1, ?2, COALESCE((SELECT rowid FROM repos WHERE path = ?1), 0), ?3, ?4, ?5, ?6, ?7, ?8, -?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
            ON CONFLICT(repo_path, hash) DO UPDATE SET
                repo_id = excluded.repo_id,
                sort_ts = excluded.sort_ts,
                repo_name = excluded.repo_name,
                summary = excluded.summary,
                author = excluded.author,
                email = excluded.email,
                timestamp = excluded.timestamp,
                branch_label = excluded.branch_label,
                is_merge = excluded.is_merge,
                is_tagged = excluded.is_tagged,
                parents = excluded.parents,
                message = excluded.message,
                remote_tip_label = excluded.remote_tip_label,
                remote_tip_extra_count = excluded.remote_tip_extra_count
            RETURNING first_seen_generation
            "#,
        )?;
        for c in commits {
            let parents_json = serde_json::to_string(&c.parents).unwrap_or_else(|_| "[]".into());
            // RETURNING yields the row's `first_seen_generation` after the
            // statement. A fresh insert stamped it with `generation`; a
            // conflict-update left the (necessarily older) original value in
            // place. Since `generation` is strictly greater than every prior
            // generation, a match means "this row is new".
            let row_generation: i64 = stmt.query_row(
                params![
                    c.repo_path,
                    c.hash,
                    c.repo_name,
                    c.short_hash,
                    c.summary,
                    c.author,
                    c.email,
                    c.timestamp,
                    c.branch_label,
                    c.is_merge as i32,
                    c.is_tagged as i32,
                    parents_json,
                    c.message,
                    c.remote_tip_label,
                    c.remote_tip_extra_count as i64,
                    generation,
                ],
                |r| r.get(0),
            )?;
            if row_generation == generation {
                inserted += 1;
            }
            // Epoch 0 is the pre-complete rolling cache. Once a complete
            // history epoch has been published (or while one is actively
            // building), ordinary recent-cache writes must not contaminate
            // that published reachability snapshot. The history writer adds
            // its own staging membership explicitly.
            tx.execute(
                r#"
                INSERT OR IGNORE INTO history_membership(repo_path, scan_epoch, hash)
                SELECT ?1,
                       COALESCE((SELECT published_epoch FROM history_coverage
                                 WHERE repo_path = ?1), 0),
                       ?2
                WHERE NOT EXISTS (
                          SELECT 1 FROM history_coverage WHERE repo_path = ?1
                      )
                   OR EXISTS (
                          SELECT 1 FROM history_coverage
                          WHERE repo_path = ?1
                            AND scan_epoch = 0
                            AND published_epoch = 0
                            AND state != 'indexing'
                      )
                "#,
                params![c.repo_path, c.hash],
            )?;
        }
    }
    tx.commit()?;
    Ok(UpsertOutcome {
        generation,
        inserted,
        deleted: 0,
    })
}

/// Reconcile one repo's cached rows against a freshly-walked live set:
/// delete every cached commit inside the walked span whose hash the repo no
/// longer reaches. This is what makes the timeline truthful after an agent
/// amends or rebases — without it the pre-rewrite commits sit in the
/// append-only cache forever, and the "did the agent do this right?" glance
/// shows history the repo no longer contains.
///
/// `live` is the complete walk result for `repo_path` (every local head +
/// remote tip + HEAD, newest-first) bounded by `cutoff`. When the walk hit
/// its row cap (`walk_capped`), it only proves liveness down to its oldest
/// returned commit — so the reconcile floor conservatively moves up to just
/// above that timestamp, and older cached rows are left alone rather than
/// risk deleting live history the capped walk never reached.
///
/// Deletions bump the generation (inside the same transaction) so pinned
/// windowed readers re-pull a consistent view. Returns the new generation
/// (0 if nothing was deleted) and the delete count.
pub fn reconcile_repo_commits(
    conn: &mut Connection,
    repo_path: &str,
    live: &[CommitSummary],
    cutoff: i64,
    walk_capped: bool,
) -> Result<UpsertOutcome> {
    // An EMPTY live set proves nothing safe to act on: it can mean "the
    // repo genuinely has no in-window commits" — but it can also mean the
    // TIME-sorted walk's frontier got exhausted behind skew-dated commits
    // (CUTOFF_SLOP in git.rs bounds, not eliminates, that hazard), or an
    // unborn/odd HEAD state. Deleting a repo's entire cached window on an
    // ambiguous signal is the wrong trade for a read-only glance tool —
    // skip, and let truly-dead rows age out of the time window instead.
    if live.is_empty() {
        return Ok(UpsertOutcome {
            generation: 0,
            inserted: 0,
            deleted: 0,
        });
    }
    let floor = if walk_capped {
        match live.iter().map(|c| c.timestamp).min() {
            // Strictly above the boundary: a same-second sibling the capped
            // walk cut off must survive.
            Some(oldest) => oldest + 1,
            None => unreachable!("guarded by the empty-live check above"),
        }
    } else {
        // Uncapped walk: liveness is proven for the whole window — the walk
        // emits in TIME order and only stops after CUTOFF_SLOP consecutive
        // sub-cutoff commits, so every commit with timestamp >= cutoff was
        // reachable-and-emitted (up to pathological >32-deep date skew,
        // which the slop bounds).
        cutoff.max(0)
    };

    // IMMEDIATE: this transaction reads (the cached-hash scan) before it
    // writes (the deletes). Under WAL a DEFERRED read→write upgrade fails
    // with SQLITE_BUSY_SNAPSHOT immediately — the busy_timeout never gets
    // a chance — whenever another writer committed since our snapshot.
    // Taking the write lock up front keeps the 5s queueing behaviour.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let cached: Vec<String> = {
        // A DELETE also cascades to history_membership. Only the full-history
        // writer can replace its published graph or retire a staging epoch.
        // Freeze the rolling fallback during the first scan, too. Check under
        // the write lock so a scan cannot begin between this and the deletes.
        let mut stmt = tx.prepare(
            "SELECT hash FROM commits
             WHERE repo_path = ?1 AND timestamp >= ?2 AND history_scan_epoch = 0
               AND NOT EXISTS (
                   SELECT 1 FROM history_coverage WHERE repo_path = ?1
                     AND (published_epoch > 0 OR state = 'indexing')
               )",
        )?;
        let rows = stmt
            .query_map(params![repo_path, floor], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let live_set: HashSet<&str> = live.iter().map(|c| c.hash.as_str()).collect();
    let ghosts: Vec<&String> = cached
        .iter()
        .filter(|h| !live_set.contains(h.as_str()))
        .collect();
    if ghosts.is_empty() {
        // Nothing to do — don't commit a write or burn a generation.
        return Ok(UpsertOutcome {
            generation: 0,
            inserted: 0,
            deleted: 0,
        });
    }
    let generation = next_generation(&tx)?;
    let mut deleted = 0usize;
    {
        let mut del = tx.prepare("DELETE FROM commits WHERE repo_path = ?1 AND hash = ?2")?;
        for h in &ghosts {
            deleted += del.execute(params![repo_path, h])?;
        }
    }
    record_destructive_generation(&tx, generation)?;
    tx.commit()?;
    Ok(UpsertOutcome {
        generation,
        inserted: 0,
        deleted,
    })
}

/// Drop every cached commit belonging to `repo_path` — the cache half of
/// "exclude repo". Without this the excluded repo's rows stay in the all-repos
/// timeline forever (nothing else ever deletes from `commits`). Bumps the
/// generation when rows were actually removed so windowed readers re-pull
/// a consistent view.
#[cfg(test)]
pub fn delete_repo_commits(conn: &mut Connection, repo_path: &str) -> Result<UpsertOutcome> {
    let tx = conn.transaction()?;
    let mut deleted = tx.execute(
        "DELETE FROM commits WHERE repo_path = ?1 \
         OR repo_id IN (SELECT rowid FROM repos WHERE canonical_path = ?1)",
        params![repo_path],
    )?;
    // Legacy rows inserted before the catalog resolved carry repo_id=0. A
    // Windows repository may also have been cached under the ordinary UNC
    // spelling while its durable row used the extended spelling (or vice
    // versa). Purge every equivalent identity so exclusion cannot leak those
    // orphan rows through the repo_id defense gate.
    let target_key = discovery_orchestrator::repo_identity_match_key(repo_path);
    let unresolved_paths: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT DISTINCT repo_path FROM commits WHERE repo_id = 0 AND repo_path != ?1",
        )?;
        let rows = statement
            .query_map(params![repo_path], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    for unresolved in unresolved_paths {
        if discovery_orchestrator::repo_identity_match_key(&unresolved) == target_key {
            deleted += tx.execute(
                "DELETE FROM commits WHERE repo_id = 0 AND repo_path = ?1",
                params![unresolved],
            )?;
        }
    }
    if deleted == 0 {
        return Ok(UpsertOutcome {
            generation: 0,
            inserted: 0,
            deleted: 0,
        });
    }
    let generation = next_generation(&tx)?;
    record_destructive_generation(&tx, generation)?;
    tx.commit()?;
    Ok(UpsertOutcome {
        generation,
        inserted: 0,
        deleted,
    })
}

pub fn list_recent_commits(
    conn: &Connection,
    since: i64,
    limit: usize,
) -> Result<Vec<CommitSummary>> {
    let sql = format!(
        r#"
        SELECT repo_path, repo_name, hash, short_hash, summary, author, email, timestamp, branch_label, is_merge, is_tagged, parents, message, remote_tip_label, remote_tip_extra_count
        FROM commits
        WHERE timestamp >= ?1{PUBLISHED_HISTORY_VISIBILITY}{EXCLUDED_REPO_VISIBILITY}
        ORDER BY timestamp DESC
        LIMIT ?2
        "#
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![since, limit as i64], |row| {
            let parents_json: String = row.get(11)?;
            let parents: Vec<String> = serde_json::from_str(&parents_json).unwrap_or_default();
            Ok(CommitSummary {
                repo_path: row.get(0)?,
                repo_name: row.get(1)?,
                hash: row.get(2)?,
                short_hash: row.get(3)?,
                summary: row.get(4)?,
                author: row.get(5)?,
                email: row.get(6)?,
                timestamp: row.get(7)?,
                branch_label: row.get(8)?,
                is_merge: row.get::<_, i32>(9)? != 0,
                is_tagged: row.get::<_, i32>(10)? != 0,
                parents,
                message: row.get(12)?,
                remote_tip_label: row.get(13)?,
                remote_tip_extra_count: row.get::<_, i64>(14)? as usize,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ----- timeline window queries (Phase 1: windowed-pull) -----

/// A keyset cursor into the timeline's total order. `(sort_ts, repo_path,
/// hash)` is unique across `commits` — `(repo_path, hash)` is the table's
/// primary key — so a cursor points unambiguously between two rows and
/// stays valid + stable under concurrent scanner inserts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub sort_ts: i64,
    pub repo_path: String,
    pub hash: String,
}

/// Which way a window query reads from its cursor. `Older` walks toward
/// older commits (down the timeline), `Newer` toward newer (up).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowDirection {
    Older,
    Newer,
}

/// Server-side timeline filters. Every `None` field means "no restriction".
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineFilters {
    /// Restrict to these repo ids. `None` = all repos.
    pub repo_ids: Option<Vec<i64>>,
    /// Restrict to these author names. `None` = all authors.
    pub authors: Option<Vec<String>>,
    /// Only commits at/after this unix-seconds timestamp. `None` = all time.
    pub since: Option<i64>,
    /// MVCC-lite snapshot pin. When `Some(n)`, only commits whose
    /// `first_seen_generation <= n` are visible — commits the background
    /// scanner inserted after the UI pinned generation `n` stay hidden
    /// until it re-pins. `None` = no pin, every commit visible (the
    /// pre-Phase-2 behaviour the legacy non-windowed paths still rely on).
    pub view_generation: Option<i64>,
    /// Free-text commit search. Whitespace-separated terms AND together;
    /// each term is a literal Unicode substring of summary, message, author,
    /// email or repo name, or — when it looks like a hex prefix of 4+ chars —
    /// may lead the commit hash. `None`/empty = no restriction.
    pub query: Option<String>,
}

/// One page of the timeline plus the cursors/flags the UI needs to fetch
/// adjacent pages. `rows` is always newest-first (sort_ts ascending).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitWindow {
    pub rows: Vec<CommitSummary>,
    pub start_cursor: Option<Cursor>,
    pub end_cursor: Option<Cursor>,
    pub has_newer: bool,
    pub has_older: bool,
}

/// The 15 CommitSummary fields. The cursor's `repo_path` + `hash` are reused
/// from here (col 0 + col 2); `sort_ts` is derived (= -timestamp).
const TIMELINE_COLS: &str = "repo_path, repo_name, hash, short_hash, summary, \
    author, email, timestamp, branch_label, is_merge, is_tagged, parents, \
    message, remote_tip_label, remote_tip_extra_count";

/// A complete-history scan writes canonical commit metadata progressively but
/// publishes reachability atomically. Every user-facing cache read applies
/// this predicate so staging rows can never leak through the older timeline
/// paths that query `commits` directly:
///
/// - no coverage row: legacy rolling cache, every row is visible;
/// - first scan not yet published (`published_epoch = 0`): only baseline rows
///   that predate the scan (`history_scan_epoch = 0`) are visible;
/// - published history: exact membership in that published epoch is required.
const PUBLISHED_HISTORY_VISIBILITY: &str = r#"
 AND (
      NOT EXISTS (
          SELECT 1 FROM history_coverage coverage
          WHERE coverage.repo_path = commits.repo_path
      )
      OR EXISTS (
          SELECT 1 FROM history_coverage coverage
          WHERE coverage.repo_path = commits.repo_path
            AND (
                (coverage.published_epoch = 0 AND commits.history_scan_epoch = 0)
                OR EXISTS (
                    SELECT 1 FROM history_membership membership
                    WHERE membership.repo_path = commits.repo_path
                      AND membership.hash = commits.hash
                      AND membership.scan_epoch = coverage.published_epoch
                      AND coverage.published_epoch > 0
                )
            )
      )
 )
"#;

/// Fail closed for excluded repositories even when disposable cache cleanup
/// fails or a legacy commit has `repo_id = 0`. Exact catalog paths cover the
/// normal case; observed aliases cover older path spellings. The tombstone
/// checks keep the gate durable even if a malformed legacy catalog row was
/// already retired.
const EXCLUDED_REPO_VISIBILITY: &str = r#"
 AND NOT EXISTS (
      SELECT 1 FROM repos excluded
      WHERE excluded.user_state = 'removed'
        AND (excluded.rowid = commits.repo_id
             OR excluded.path = commits.repo_path
             OR excluded.canonical_path = commits.repo_path)
 )
 AND NOT EXISTS (
      SELECT 1 FROM discovery_tombstones tombstone
      WHERE tombstone.canonical_path = commits.repo_path
 )
 AND NOT EXISTS (
      SELECT 1 FROM path_aliases alias
      WHERE alias.observed_path = commits.repo_path
        AND (
            EXISTS (
                SELECT 1 FROM repos excluded
                WHERE excluded.canonical_path = alias.canonical_path
                  AND excluded.user_state = 'removed'
            )
            OR EXISTS (
                SELECT 1 FROM discovery_tombstones tombstone
                WHERE tombstone.canonical_path = alias.canonical_path
            )
        )
 )
"#;

/// Map a row selecting `TIMELINE_COLS` to a CommitSummary + its cursor.
fn row_to_window_item(row: &rusqlite::Row) -> rusqlite::Result<(CommitSummary, Cursor)> {
    let parents_json: String = row.get(11)?;
    let parents: Vec<String> = serde_json::from_str(&parents_json).unwrap_or_default();
    let timestamp: i64 = row.get(7)?;
    let repo_path: String = row.get(0)?;
    let hash: String = row.get(2)?;
    let summary = CommitSummary {
        repo_path: repo_path.clone(),
        repo_name: row.get(1)?,
        hash: hash.clone(),
        short_hash: row.get(3)?,
        summary: row.get(4)?,
        author: row.get(5)?,
        email: row.get(6)?,
        timestamp,
        branch_label: row.get(8)?,
        is_merge: row.get::<_, i32>(9)? != 0,
        is_tagged: row.get::<_, i32>(10)? != 0,
        parents,
        message: row.get(12)?,
        remote_tip_label: row.get(13)?,
        remote_tip_extra_count: row.get::<_, i64>(14)? as usize,
    };
    let cursor = Cursor {
        sort_ts: -timestamp,
        repo_path,
        hash,
    };
    Ok((summary, cursor))
}

/// Search terms beyond this are ignored — keeps a pathological paste from
/// exploding the WHERE clause. Six AND-ed terms already over-specify any
/// realistic lookup.
const QUERY_MAX_TERMS: usize = 6;

/// Escape `%`, `_` and `\` for a `LIKE … ESCAPE '\'` pattern, so user-typed
/// query text always matches literally.
fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Build the SQL filter fragment (each piece prefixed with " AND ") plus
/// the bound params it introduces. `repo_ids` go inline as an integer
/// literal — they are our own row ids, never user text, and a huge
/// multi-repo selection would otherwise blow past SQLite's bound-variable
/// limit. `authors` (bounded, small), `since`, `view_generation` and
/// `query` terms use bound params.
fn build_filter_sql(
    conn: &Connection,
    filters: &TimelineFilters,
) -> (String, Vec<Box<dyn rusqlite::ToSql>>) {
    let mut sql = String::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    // Defense-in-depth for excluded repos: exclude_repo deletes the repo's
    // cached commits and detaches its watcher, but a refresh already in
    // flight at exclude time can still upsert rows for it afterwards. Never
    // surface a commit whose repo row is user-removed. repo_id = 0 rows
    // (repo not yet registered at insert time) pass — they can't be excluded.
    sql.push_str(EXCLUDED_REPO_VISIBILITY);
    sql.push_str(PUBLISHED_HISTORY_VISIBILITY);

    if let Some(since) = filters.since {
        if since > 0 {
            // sort_ts = -timestamp and leads idx_commits_timeline, so a
            // sort_ts bound is an index range — `timestamp >= ?` would
            // only ever be a residual filter.
            sql.push_str(" AND sort_ts <= ?");
            params.push(Box::new(-since));
        }
    }
    if let Some(repo_ids) = &filters.repo_ids {
        // An explicit empty selection genuinely means "no repos" — the UI
        // sends `None` for the all-repos case.
        if repo_ids.is_empty() {
            sql.push_str(" AND 0");
        } else {
            let list = repo_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            sql.push_str(&format!(" AND repo_id IN ({list})"));
        }
    }
    if let Some(authors) = &filters.authors {
        if authors.is_empty() {
            sql.push_str(" AND 0");
        } else {
            let marks = vec!["?"; authors.len()].join(",");
            sql.push_str(&format!(" AND author IN ({marks})"));
            for a in authors {
                params.push(Box::new(a.clone()));
            }
        }
    }
    // Free-text search. Trigram FTS supplies instant, case-insensitive
    // substring candidates for terms of three or more characters, but only
    // after its explicit coverage ledger is complete. A cold first search
    // deliberately falls back to the exact LIKE contract instead of waiting
    // for legacy indexing; the command schedules that one-time maintenance
    // after returning the result. New rows are covered by trigger, so the
    // completed FTS then remains a safe hard gate.
    if let Some(query) = &filters.query {
        if crate::history_fts::is_ready(conn) {
            if let Some(expression) = crate::history_query::substring_expression(query) {
                sql.push_str(
                    " AND rowid IN (SELECT rowid FROM commits_fts WHERE commits_fts MATCH ?)",
                );
                params.push(Box::new(expression));
            }
        }
        for term in query.split_whitespace().take(QUERY_MAX_TERMS) {
            let pat = format!("%{}%", escape_like(term));
            sql.push_str(
                " AND (summary LIKE ? ESCAPE '\\' \
                 OR message LIKE ? ESCAPE '\\' \
                 OR author LIKE ? ESCAPE '\\' \
                 OR email LIKE ? ESCAPE '\\' \
                 OR repo_name LIKE ? ESCAPE '\\'",
            );
            for _ in 0..5 {
                params.push(Box::new(pat.clone()));
            }
            // A hex-looking term of 4+ chars can also be a SHA prefix.
            // Hashes are stored as lowercase hex, so prefix-match the
            // lowered term (hex needs no LIKE escaping).
            if term.len() >= 4 && term.chars().all(|c| c.is_ascii_hexdigit()) {
                sql.push_str(" OR hash LIKE ?");
                params.push(Box::new(format!("{}%", term.to_ascii_lowercase())));
            }
            sql.push(')');
        }
    }
    // MVCC-lite snapshot pin: hide commits first seen after the caller's
    // pinned generation. `first_seen_generation` is a residual predicate on
    // the `idx_commits_timeline` scan — the keyset order is unaffected, so
    // pagination over the pinned subset stays gap- and dupe-free.
    if let Some(view_generation) = filters.view_generation {
        sql.push_str(" AND first_seen_generation <= ?");
        params.push(Box::new(view_generation));
    }
    (sql, params)
}

/// Fetch one keyset-paginated page of the timeline. `cursor == None` reads
/// from the appropriate end (top for `Older`).
pub fn list_commits_window(
    conn: &Connection,
    filters: &TimelineFilters,
    cursor: Option<&Cursor>,
    direction: WindowDirection,
    limit: usize,
) -> Result<CommitWindow> {
    let (filter_sql, mut bind) = build_filter_sql(conn, filters);

    // Overfetch one row to learn whether a further page exists in the
    // reading direction. Newer pages read DESC and get reversed so the
    // result is always newest-first.
    let keep = limit.saturating_add(1);
    let (order, keyset_op) = match direction {
        WindowDirection::Older => ("ASC", ">"),
        WindowDirection::Newer => ("DESC", "<"),
    };

    let mut sql = format!("SELECT {TIMELINE_COLS} FROM commits WHERE 1=1{filter_sql}");
    if cursor.is_some() {
        sql.push_str(&format!(
            " AND (sort_ts, repo_path, hash) {keyset_op} (?, ?, ?)"
        ));
    }
    sql.push_str(&format!(
        " ORDER BY sort_ts {order}, repo_path {order}, hash {order} LIMIT ?"
    ));

    if let Some(c) = cursor {
        bind.push(Box::new(c.sort_ts));
        bind.push(Box::new(c.repo_path.clone()));
        bind.push(Box::new(c.hash.clone()));
    }
    bind.push(Box::new(keep as i64));

    let mut stmt = conn.prepare(&sql)?;
    let mut items: Vec<(CommitSummary, Cursor)> = stmt
        .query_map(rusqlite::params_from_iter(bind.iter()), row_to_window_item)?
        .collect::<Result<Vec<_>, _>>()?;

    // Newer pages came back DESC — flip to newest-first.
    if direction == WindowDirection::Newer {
        items.reverse();
    }

    // Trim the overfetched row, if any. After the Newer reverse it sits at
    // the front; for Older it sits at the back.
    let has_more = items.len() > limit;
    if has_more {
        match direction {
            WindowDirection::Older => items.truncate(limit),
            WindowDirection::Newer => {
                items.remove(0);
            }
        }
    }

    let start_cursor = items.first().map(|(_, c)| c.clone());
    let end_cursor = items.last().map(|(_, c)| c.clone());
    // A non-null cursor means we paged off a known row, so the opposite
    // direction is populated; the reading direction's flag is `has_more`.
    let (has_newer, has_older) = match direction {
        WindowDirection::Older => (cursor.is_some(), has_more),
        WindowDirection::Newer => (has_more, cursor.is_some()),
    };

    Ok(CommitWindow {
        rows: items.into_iter().map(|(s, _)| s).collect(),
        start_cursor,
        end_cursor,
        has_newer,
        has_older,
    })
}

/// Total commit count under `filters` — drives the virtual scrollbar size.
pub fn count_commits(conn: &Connection, filters: &TimelineFilters) -> Result<i64> {
    let (filter_sql, bind) = build_filter_sql(conn, filters);
    let sql = format!("SELECT COUNT(*) FROM commits WHERE 1=1{filter_sql}");
    let n: i64 = conn.query_row(&sql, rusqlite::params_from_iter(bind.iter()), |r| r.get(0))?;
    Ok(n)
}

/// Require *all* rows to be visible. A private staged hash and an unrelated
/// visible ghost can otherwise masquerade as the expected number of commits.
pub(crate) fn window_is_visible(
    conn: &Connection,
    path: &str,
    since: i64,
    expected: usize,
) -> Result<bool> {
    let sql = format!(
        "SELECT COUNT(*) = ?3 AND COUNT(*) FILTER (
             WHERE repo_id = (SELECT rowid FROM repos WHERE path = ?1)
             {PUBLISHED_HISTORY_VISIBILITY} {EXCLUDED_REPO_VISIBILITY}
         ) = ?3
         FROM commits WHERE repo_path = ?1 AND sort_ts <= ?2"
    );
    Ok(conn.query_row(&sql, params![path, -since, expected], |row| row.get(0))?)
}

/// Count of commits strictly newer than `cursor` under `filters` — i.e. the
/// 0-based global rank `cursor`'s row holds (or would hold) in the filtered
/// total order. O(rank); only on the discrete filter-change recovery path.
fn count_newer_than(conn: &Connection, filters: &TimelineFilters, cursor: &Cursor) -> Result<i64> {
    let (filter_sql, mut bind) = build_filter_sql(conn, filters);
    let sql = format!(
        "SELECT COUNT(*) FROM commits WHERE 1=1{filter_sql} \
         AND (sort_ts, repo_path, hash) < (?, ?, ?)"
    );
    bind.push(Box::new(cursor.sort_ts));
    bind.push(Box::new(cursor.repo_path.clone()));
    bind.push(Box::new(cursor.hash.clone()));
    let n: i64 = conn.query_row(&sql, rusqlite::params_from_iter(bind.iter()), |r| r.get(0))?;
    Ok(n)
}

/// One author's commit tally under the active filters — the AuthorsChip
/// facet. Mirrors the frontend `AuthorTally`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorTally {
    pub name: String,
    pub count: i64,
    pub last_activity: i64,
}

/// Per-repo commit count under the active filters — the RepoChip facet.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoCommitCount {
    pub repo_id: i64,
    pub count: i64,
}

/// The timeline's contextual filter facets: author tallies + per-repo commit
/// counts. Phase 3's windowed timeline drops the full client-side commit
/// array, so the AuthorsChip / RepoChip can't tally these themselves — this
/// is their facet source, computed in one call.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterFacets {
    pub authors: Vec<AuthorTally>,
    pub repos: Vec<RepoCommitCount>,
}

/// Compute contextual author + repo facets. Each facet applies every active
/// dimension except its own:
///
/// - author tallies respect repo/time/query/generation, but ignore the current
///   author selection so another author remains selectable;
/// - repo tallies respect author/time/query/generation, but ignore the current
///   repo selection so another repo remains selectable.
///
/// This is the standard faceted-filter contract: OR within one dimension,
/// AND across dimensions, and no facet hides the options needed to widen
/// itself.
pub fn list_filter_facets(
    conn: &Connection,
    filters: &TimelineFilters,
    include_authors: bool,
    include_repos: bool,
) -> Result<FilterFacets> {
    let authors = if include_authors {
        let mut author_filters = filters.clone();
        author_filters.authors = None;
        let (author_filter_sql, author_bind) = build_filter_sql(conn, &author_filters);
        let sql = format!(
            "SELECT author, COUNT(*) AS cnt, MAX(timestamp) AS last \
             FROM commits WHERE 1=1{author_filter_sql} \
             GROUP BY author ORDER BY last DESC"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(author_bind.iter()), |row| {
                Ok(AuthorTally {
                    name: row.get(0)?,
                    count: row.get(1)?,
                    last_activity: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    } else {
        Vec::new()
    };

    let repos = if include_repos {
        let mut repo_filters = filters.clone();
        repo_filters.repo_ids = None;
        let (repo_filter_sql, repo_bind) = build_filter_sql(conn, &repo_filters);
        let sql = format!(
            "SELECT repo_id, COUNT(*) AS cnt \
             FROM commits WHERE 1=1{repo_filter_sql} GROUP BY repo_id"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(repo_bind.iter()), |row| {
                Ok(RepoCommitCount {
                    repo_id: row.get(0)?,
                    count: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    } else {
        Vec::new()
    };

    Ok(FilterFacets { authors, repos })
}

/// Rows centred on an anchor cursor — `before` rows newer + the anchor row
/// (when a commit sits exactly there and passes the filter) + `after` rows
/// older. Restores the viewport after a filter change, where the previous
/// anchor commit may or may not survive the new filter.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitAround {
    pub rows: Vec<CommitSummary>,
    pub anchor_found: bool,
    /// 0-based global rank of `rows[0]` in the filtered total order — lets
    /// the UI drop the loaded window into a `count`-tall virtual scroll
    /// space. 0 when `rows` is empty.
    pub base_index: i64,
    pub start_cursor: Option<Cursor>,
    pub end_cursor: Option<Cursor>,
    pub has_newer: bool,
    pub has_older: bool,
}

pub fn list_commits_around_anchor(
    conn: &Connection,
    filters: &TimelineFilters,
    anchor: &Cursor,
    before: usize,
    after: usize,
    anchor_rank: Option<i64>,
) -> Result<CommitAround> {
    let newer = list_commits_window(conn, filters, Some(anchor), WindowDirection::Newer, before)?;
    let newer_count = newer.rows.len() as i64;
    let older = list_commits_window(conn, filters, Some(anchor), WindowDirection::Older, after)?;

    // The window queries are strict (`<` / `>`), so the anchor row itself
    // lands in neither — fetch it directly to learn whether it survives the
    // filter and to place it between the two halves.
    let (filter_sql, filter_bind) = build_filter_sql(conn, filters);
    let anchor_sql = format!(
        "SELECT {TIMELINE_COLS} FROM commits \
         WHERE sort_ts = ? AND repo_path = ? AND hash = ?{filter_sql}"
    );
    let mut anchor_bind: Vec<Box<dyn rusqlite::ToSql>> = vec![
        Box::new(anchor.sort_ts),
        Box::new(anchor.repo_path.clone()),
        Box::new(anchor.hash.clone()),
    ];
    anchor_bind.extend(filter_bind);
    let anchor_row = match conn.query_row(
        &anchor_sql,
        rusqlite::params_from_iter(anchor_bind.iter()),
        row_to_window_item,
    ) {
        Ok(item) => Some(item),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => return Err(e.into()),
    };
    let anchor_found = anchor_row.is_some();

    let mut rows: Vec<CommitSummary> = Vec::with_capacity(newer.rows.len() + older.rows.len() + 1);
    rows.extend(newer.rows);
    if let Some((summary, _)) = anchor_row {
        rows.push(summary);
    }
    rows.extend(older.rows);

    let start_cursor = newer
        .start_cursor
        .or(if anchor_found {
            Some(anchor.clone())
        } else {
            None
        })
        .or(older.start_cursor);
    let end_cursor = older
        .end_cursor
        .or(if anchor_found {
            Some(anchor.clone())
        } else {
            None
        })
        .or(newer.end_cursor);

    // `rows[0]`'s global rank. When the caller resolved the anchor by rank
    // (`list_commits_at_rank`), rows[0] sits exactly `newer_count` rows
    // above it — no scan needed. Otherwise count the commits ahead of it.
    let base_index = match anchor_rank {
        Some(rank) => (rank - newer_count).max(0),
        None => match &start_cursor {
            Some(c) => count_newer_than(conn, filters, c)?,
            None => 0,
        },
    };

    Ok(CommitAround {
        rows,
        anchor_found,
        base_index,
        start_cursor,
        end_cursor,
        has_newer: newer.has_newer,
        has_older: older.has_older,
    })
}

/// The keyset cursor of the row at 0-based `rank` in the filtered total
/// order, or `None` when `rank` is past the end. Backs the random-access
/// scrollbar: the UI turns a scrollbar position into a rank, this resolves
/// the anchor `list_commits_at_rank` then centres a window on. The `OFFSET`
/// scan is O(rank) — fine for a discrete jump, never on the scroll path.
pub fn cursor_at_rank(
    conn: &Connection,
    filters: &TimelineFilters,
    rank: i64,
) -> Result<Option<Cursor>> {
    let (filter_sql, mut bind) = build_filter_sql(conn, filters);
    let sql = format!(
        "SELECT sort_ts, repo_path, hash FROM commits WHERE 1=1{filter_sql} \
         ORDER BY sort_ts ASC, repo_path ASC, hash ASC LIMIT 1 OFFSET ?"
    );
    bind.push(Box::new(rank.max(0)));
    match conn.query_row(&sql, rusqlite::params_from_iter(bind.iter()), |r| {
        Ok(Cursor {
            sort_ts: r.get(0)?,
            repo_path: r.get(1)?,
            hash: r.get(2)?,
        })
    }) {
        Ok(c) => Ok(Some(c)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A window centred on the row at 0-based `rank` — the random-access
/// scrollbar's jump-load. Resolves the anchor by rank, then defers to
/// `list_commits_around_anchor` (so `base_index` lands at ≈ `rank - before`).
/// An out-of-range `rank` yields an empty window pinned at the end.
pub fn list_commits_at_rank(
    conn: &Connection,
    filters: &TimelineFilters,
    rank: i64,
    before: usize,
    after: usize,
) -> Result<CommitAround> {
    match cursor_at_rank(conn, filters, rank)? {
        Some(anchor) => {
            list_commits_around_anchor(conn, filters, &anchor, before, after, Some(rank))
        }
        None => Ok(CommitAround {
            rows: Vec::new(),
            anchor_found: false,
            base_index: count_commits(conn, filters)?,
            start_cursor: None,
            end_cursor: None,
            has_newer: false,
            has_older: false,
        }),
    }
}

// ----- diffs -----

#[allow(dead_code)] // wired up by Phase D (separate diff window)
pub fn get_diff(
    conn: &Connection,
    repo_path: &str,
    hash: &str,
    file_path: &str,
) -> Result<Option<String>> {
    let mut stmt = conn.prepare(
        "SELECT patch_text FROM diffs WHERE repo_path = ?1 AND hash = ?2 AND file_path = ?3",
    )?;
    let res = stmt.query_row(params![repo_path, hash, file_path], |r| {
        r.get::<_, String>(0)
    });
    match res {
        Ok(s) => {
            conn.execute(
                "UPDATE diffs SET last_accessed_at = ?1 WHERE repo_path = ?2 AND hash = ?3 AND file_path = ?4",
                params![unix_now(), repo_path, hash, file_path],
            )?;
            Ok(Some(s))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[allow(dead_code)] // wired up by Phase D (separate diff window)
pub fn put_diff(
    conn: &Connection,
    repo_path: &str,
    hash: &str,
    file_path: &str,
    patch: &str,
) -> Result<()> {
    let now = unix_now();
    let bytes = patch.len() as i64;
    conn.execute(
        r#"
        INSERT INTO diffs (repo_path, hash, file_path, patch_text, last_accessed_at, bytes)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(repo_path, hash, file_path) DO UPDATE SET
            patch_text = excluded.patch_text,
            last_accessed_at = excluded.last_accessed_at,
            bytes = excluded.bytes
        "#,
        params![repo_path, hash, file_path, patch, now, bytes],
    )?;
    Ok(())
}

/// Evict diff rows in LRU order (oldest `last_accessed_at` first) until
/// the total size drops to ~half the cap. Returns how many rows were
/// removed. Safe to call when the cache is small — it is a no-op then.
pub fn gc_diffs(conn: &mut Connection, max_bytes: i64) -> Result<usize> {
    let total: i64 = conn.query_row("SELECT COALESCE(SUM(bytes), 0) FROM diffs", [], |r| {
        r.get(0)
    })?;
    if total <= max_bytes {
        return Ok(0);
    }
    let target = max_bytes / 2;
    let to_remove = total - target;

    let mut victims: Vec<i64> = Vec::new();
    {
        let mut stmt =
            conn.prepare("SELECT rowid, bytes FROM diffs ORDER BY last_accessed_at ASC")?;
        let mut rows = stmt.query([])?;
        let mut acc: i64 = 0;
        while let Some(row) = rows.next()? {
            if acc >= to_remove {
                break;
            }
            let rowid: i64 = row.get(0)?;
            let bytes: i64 = row.get(1)?;
            victims.push(rowid);
            acc += bytes;
        }
    }

    let tx = conn.transaction()?;
    let mut removed = 0;
    {
        let mut del = tx.prepare("DELETE FROM diffs WHERE rowid = ?1")?;
        for rowid in &victims {
            removed += del.execute(params![rowid])?;
        }
    }
    tx.commit()?;
    Ok(removed)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh in-memory DB carrying the v5 `commits` schema plus the
    /// minimal `repos` table the window queries' removed-repo guard joins
    /// against.
    fn test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(COMMITS_SCHEMA_V5).unwrap();
        conn.execute_batch(
            "CREATE TABLE repos (path TEXT PRIMARY KEY, name TEXT NOT NULL, \
             canonical_path TEXT, \
             user_state TEXT NOT NULL DEFAULT 'normal'); \
             CREATE TABLE discovery_tombstones ( \
               canonical_path TEXT PRIMARY KEY, removed_at INTEGER NOT NULL, \
               reason TEXT NOT NULL, last_known_name TEXT, last_known_source TEXT); \
             CREATE TABLE path_aliases ( \
               observed_path TEXT NOT NULL, canonical_path TEXT NOT NULL, \
               source TEXT NOT NULL, first_seen_at INTEGER NOT NULL, \
               last_seen_at INTEGER NOT NULL, PRIMARY KEY(observed_path, source));",
        )
        .unwrap();
        {
            let tx = conn.transaction().unwrap();
            crate::history_schema::migrate(&tx).unwrap();
            tx.commit().unwrap();
        }
        conn
    }

    /// A fresh in-memory DB with the v5 `commits` schema plus the minimal
    /// `repos` + `meta` tables `upsert_commits` touches — the `repos` rowid
    /// lookup and the `meta` generation counter respectively — upgraded to
    /// v6 so the ordinary writer's epoch-0 membership hook is exercised too.
    fn upsert_test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(COMMITS_SCHEMA_V5).unwrap();
        conn.execute_batch(
            "CREATE TABLE repos (path TEXT PRIMARY KEY, name TEXT NOT NULL, \
             canonical_path TEXT, \
             user_state TEXT NOT NULL DEFAULT 'normal');\
             CREATE TABLE discovery_tombstones ( \
               canonical_path TEXT PRIMARY KEY, removed_at INTEGER NOT NULL, \
               reason TEXT NOT NULL, last_known_name TEXT, last_known_source TEXT); \
             CREATE TABLE path_aliases ( \
               observed_path TEXT NOT NULL, canonical_path TEXT NOT NULL, \
               source TEXT NOT NULL, first_seen_at INTEGER NOT NULL, \
               last_seen_at INTEGER NOT NULL, PRIMARY KEY(observed_path, source));\
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL, \
             updated_at INTEGER NOT NULL);",
        )
        .unwrap();
        {
            let tx = conn.transaction().unwrap();
            crate::history_schema::migrate(&tx).unwrap();
            tx.commit().unwrap();
        }
        conn
    }

    /// Build a minimal `CommitSummary` for `upsert_commits` tests.
    fn sample_commit(repo_path: &str, hash: &str, ts: i64) -> CommitSummary {
        CommitSummary {
            repo_path: repo_path.to_string(),
            repo_name: "repo".to_string(),
            hash: hash.to_string(),
            short_hash: hash.chars().take(7).collect(),
            summary: "summary".to_string(),
            author: "alice".to_string(),
            email: "alice@example.com".to_string(),
            timestamp: ts,
            branch_label: None,
            is_merge: false,
            is_tagged: false,
            parents: Vec::new(),
            message: "message".to_string(),
            remote_tip_label: None,
            remote_tip_extra_count: 0,
        }
    }

    /// Insert one commit at an explicit `first_seen_generation`. `sort_ts`
    /// is derived from `ts` exactly as `upsert_commits` does (= -timestamp).
    fn insert_gen(
        conn: &Connection,
        repo_id: i64,
        hash: &str,
        ts: i64,
        author: &str,
        generation: i64,
    ) {
        conn.execute(
            "INSERT INTO commits (repo_path, hash, repo_id, repo_name, \
             short_hash, summary, author, email, timestamp, sort_ts, \
             first_seen_generation) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                format!("/repo/{repo_id}"),
                hash,
                repo_id,
                format!("repo{repo_id}"),
                hash,
                "summary",
                author,
                "dev@example.com",
                ts,
                -ts,
                generation,
            ],
        )
        .unwrap();
    }

    /// Insert one commit at generation 0 (the always-visible default).
    fn insert(conn: &Connection, repo_id: i64, hash: &str, ts: i64, author: &str) {
        insert_gen(conn, repo_id, hash, ts, author, 0);
    }

    /// Insert one commit with explicit summary + message text (query tests).
    fn insert_text(
        conn: &Connection,
        repo_id: i64,
        hash: &str,
        ts: i64,
        author: &str,
        summary: &str,
        message: &str,
    ) {
        conn.execute(
            "INSERT INTO commits (repo_path, hash, repo_id, repo_name, \
             short_hash, summary, author, email, timestamp, sort_ts, message) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                format!("/repo/{repo_id}"),
                hash,
                repo_id,
                format!("repo{repo_id}"),
                hash,
                summary,
                author,
                "dev@example.com",
                ts,
                -ts,
                message,
            ],
        )
        .unwrap();
    }

    /// Page through the whole timeline (Older direction) via the cursor
    /// chain, returning hashes newest-first.
    fn walk(conn: &Connection, filters: &TimelineFilters, page: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut cursor: Option<Cursor> = None;
        loop {
            let w =
                list_commits_window(conn, filters, cursor.as_ref(), WindowDirection::Older, page)
                    .unwrap();
            out.extend(w.rows.iter().map(|c| c.hash.clone()));
            if !w.has_older {
                break;
            }
            cursor = Some(w.end_cursor.expect("has_older implies an end cursor"));
        }
        out
    }

    #[test]
    fn window_paginates_without_gaps_or_dupes() {
        let conn = test_db();
        for i in 0..50 {
            insert(&conn, 1, &format!("h{i:03}"), 1_000 + i, "alice");
        }
        let walked = walk(&conn, &TimelineFilters::default(), 7);
        assert_eq!(walked.len(), 50);
        let unique: std::collections::HashSet<_> = walked.iter().collect();
        assert_eq!(unique.len(), 50, "no duplicates across pages");
        assert_eq!(walked.first().unwrap().as_str(), "h049", "newest first");
        assert_eq!(walked.last().unwrap().as_str(), "h000", "oldest last");
    }

    #[test]
    fn identical_timestamps_keep_a_stable_total_order() {
        let conn = test_db();
        // 30 commits sharing one timestamp across 3 repos — the
        // (sort_ts, repo_path, hash) total order must still paginate cleanly.
        for repo in 1..=3 {
            for i in 0..10 {
                insert(&conn, repo, &format!("r{repo}c{i}"), 5_000, "bob");
            }
        }
        let f = TimelineFilters::default();
        let walked = walk(&conn, &f, 4);
        assert_eq!(walked.len(), 30);
        assert_eq!(
            walked
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            30,
            "identical timestamps still paginate without gaps or dupes"
        );
        assert_eq!(walk(&conn, &f, 9), walked, "ordering is deterministic");
    }

    #[test]
    fn count_and_filters() {
        let conn = test_db();
        for i in 0..20 {
            insert(&conn, 1, &format!("a{i:02}"), 1_000 + i, "alice");
        }
        for i in 0..15 {
            insert(&conn, 2, &format!("b{i:02}"), 1_000 + i, "bob");
        }
        assert_eq!(
            count_commits(&conn, &TimelineFilters::default()).unwrap(),
            35
        );

        let repo2 = TimelineFilters {
            repo_ids: Some(vec![2]),
            ..Default::default()
        };
        assert_eq!(count_commits(&conn, &repo2).unwrap(), 15);
        assert_eq!(walk(&conn, &repo2, 6).len(), 15);

        let alice = TimelineFilters {
            authors: Some(vec!["alice".to_string()]),
            ..Default::default()
        };
        assert_eq!(count_commits(&conn, &alice).unwrap(), 20);

        // An explicit empty repo selection genuinely means "nothing".
        let none = TimelineFilters {
            repo_ids: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(count_commits(&conn, &none).unwrap(), 0);
    }

    #[test]
    fn query_matches_text_author_repo_and_hash_prefix() {
        let mut conn = test_db();
        insert_text(
            &conn,
            1,
            "abc1234deadbeef",
            1_000,
            "alice",
            "fix login flow",
            "fix login flow\n\nbody mentions OAuth scopes",
        );
        insert_text(
            &conn,
            1,
            "fffe1111",
            1_001,
            "bob",
            "popup api",
            "popup api\n\nfullscreen popup close handling",
        );
        insert_text(
            &conn,
            2,
            "9999aaaa",
            1_002,
            "carol",
            "위치권한 수정",
            "위치권한 수정\n\nios location permission",
        );

        let q = |s: &str| TimelineFilters {
            query: Some(s.into()),
            ..Default::default()
        };
        // summary / message-body substring (ASCII case-insensitive).
        assert_eq!(count_commits(&conn, &q("LOGIN")).unwrap(), 1);
        assert_eq!(
            count_commits(&conn, &q("gin")).unwrap(),
            1,
            "indexed trigram search preserves mid-token substring semantics"
        );
        assert_eq!(count_commits(&conn, &q("oauth")).unwrap(), 1);
        // multi-term = AND.
        assert_eq!(count_commits(&conn, &q("popup fullscreen")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("popup oauth")).unwrap(), 0);
        // author + repo name + non-ASCII substring.
        assert_eq!(count_commits(&conn, &q("carol")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("repo2")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("위치권한")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("치권한")).unwrap(), 1);
        // hash prefix needs 4+ hex chars; 3 fall back to text-only (no hit).
        assert_eq!(count_commits(&conn, &q("abc1")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("ABC1")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("abc")).unwrap(), 0);
        // composes with the other filters and the pagination machinery.
        let scoped = TimelineFilters {
            repo_ids: Some(vec![1]),
            query: Some("api".into()),
            ..Default::default()
        };
        assert_eq!(count_commits(&conn, &scoped).unwrap(), 1);
        assert_eq!(walk(&conn, &scoped, 3), vec!["fffe1111".to_string()]);

        let differential_queries = [
            "LOGIN",
            "gin",
            "popup fullscreen",
            "alice oauth",
            "치권한",
            "abc1",
            "repo2 location",
        ];
        let cold: Vec<(i64, Vec<String>)> = differential_queries
            .iter()
            .map(|query| {
                let filters = q(query);
                (
                    count_commits(&conn, &filters).unwrap(),
                    walk(&conn, &filters, 2),
                )
            })
            .collect();
        let promoted = crate::history_fts::backfill_batch(&mut conn, 1_024).unwrap();
        assert!(!promoted.has_more);
        assert!(crate::history_fts::is_ready(&conn));
        let accelerated: Vec<(i64, Vec<String>)> = differential_queries
            .iter()
            .map(|query| {
                let filters = q(query);
                (
                    count_commits(&conn, &filters).unwrap(),
                    walk(&conn, &filters, 2),
                )
            })
            .collect();
        assert_eq!(
            accelerated, cold,
            "compressed trigram candidates preserve exact keys/count/order"
        );
    }

    #[test]
    fn cold_legacy_search_is_exact_before_and_after_fts_promotion() {
        let mut conn = crate::history_schema::test_support::legacy_v5_connection();
        crate::history_schema::test_support::insert_commit(
            &conn,
            "legacy123",
            "legacy optimization",
            "first-run body",
        );
        crate::history_schema::test_support::migrate_to_current(&mut conn);
        let filters = TimelineFilters {
            query: Some("tim".into()),
            ..Default::default()
        };

        assert!(!crate::history_fts::is_ready(&conn));
        assert_eq!(
            count_commits(&conn, &filters).unwrap(),
            1,
            "the first cold query must not wait for or depend on FTS"
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM commits_fts WHERE commits_fts MATCH 'tim'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );

        let outcome = crate::history_fts::backfill_batch(&mut conn, 100).unwrap();
        assert_eq!(outcome.indexed, 1);
        assert!(!outcome.has_more);
        assert!(crate::history_fts::is_ready(&conn));
        assert_eq!(
            count_commits(&conn, &filters).unwrap(),
            1,
            "FTS acceleration must preserve the exact substring result set"
        );
    }

    #[test]
    fn query_like_wildcards_match_literally() {
        let mut conn = test_db();
        insert_text(&conn, 1, "h1", 1_000, "alice", "100% coverage", "");
        insert_text(&conn, 1, "h2", 1_001, "alice", "100 coverage", "");
        insert_text(&conn, 1, "h3", 1_002, "alice", "a_b token", "");
        insert_text(&conn, 1, "h4", 1_003, "alice", "axb token", "");
        let q = |s: &str| TimelineFilters {
            query: Some(s.into()),
            ..Default::default()
        };
        assert_eq!(count_commits(&conn, &q("100%")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("a_b")).unwrap(), 1);
        crate::history_fts::backfill_batch(&mut conn, 100).unwrap();
        assert!(crate::history_fts::is_ready(&conn));
        assert_eq!(count_commits(&conn, &q("100%")).unwrap(), 1);
        assert_eq!(count_commits(&conn, &q("a_b")).unwrap(), 1);
    }

    #[test]
    fn around_anchor_centres_on_a_present_anchor() {
        let conn = test_db();
        for i in 0..40 {
            insert(&conn, 1, &format!("c{i:02}"), 2_000 + i, "alice");
        }
        let anchor = Cursor {
            sort_ts: -2_020,
            repo_path: "/repo/1".to_string(),
            hash: "c20".to_string(),
        };
        let around =
            list_commits_around_anchor(&conn, &TimelineFilters::default(), &anchor, 5, 5, None)
                .unwrap();
        assert!(around.anchor_found);
        assert_eq!(around.rows.len(), 11, "5 newer + anchor + 5 older");
        assert_eq!(around.rows[0].hash.as_str(), "c25");
        assert_eq!(around.rows[5].hash.as_str(), "c20", "anchor in the middle");
        assert_eq!(around.rows[10].hash.as_str(), "c15");
    }

    #[test]
    fn around_anchor_handles_a_missing_anchor() {
        let conn = test_db();
        for i in 0..20 {
            insert(&conn, 1, &format!("d{i:02}"), 3_000 + i * 10, "alice");
        }
        // A cursor at a timestamp where no commit sits (between d09 and
        // d10) is still a valid position in the total order.
        let anchor = Cursor {
            sort_ts: -3_095,
            repo_path: "/repo/1".to_string(),
            hash: "zzz".to_string(),
        };
        let around =
            list_commits_around_anchor(&conn, &TimelineFilters::default(), &anchor, 3, 3, None)
                .unwrap();
        assert!(!around.anchor_found);
        assert_eq!(around.rows.len(), 6, "3 newer + 3 older, no anchor row");
    }

    #[test]
    fn cursor_at_rank_resolves_positions() {
        let conn = test_db();
        for i in 0..30 {
            insert(&conn, 1, &format!("e{i:02}"), 4_000 + i, "alice");
        }
        let f = TimelineFilters::default();
        // rank 0 = newest (e29); rank 29 = oldest (e00).
        assert_eq!(cursor_at_rank(&conn, &f, 0).unwrap().unwrap().hash, "e29");
        assert_eq!(cursor_at_rank(&conn, &f, 29).unwrap().unwrap().hash, "e00");
        // Past the end → None.
        assert!(cursor_at_rank(&conn, &f, 30).unwrap().is_none());
    }

    #[test]
    fn at_rank_centres_a_window_and_reports_base_index() {
        let conn = test_db();
        for i in 0..40 {
            insert(&conn, 1, &format!("f{i:02}"), 5_000 + i, "alice");
        }
        let f = TimelineFilters::default();
        // rank 0 = f39 (newest), so rank 20 = f19.
        let w = list_commits_at_rank(&conn, &f, 20, 5, 5).unwrap();
        assert!(w.anchor_found);
        assert_eq!(w.rows.len(), 11, "5 newer + anchor + 5 older");
        assert_eq!(w.base_index, 15, "rows[0] sits at rank 20 - 5");
        assert_eq!(w.rows[0].hash, "f24", "rank 15 = f24");
        assert_eq!(w.rows[5].hash, "f19", "anchor at the requested rank");
        // A rank past the end → empty window pinned at the count.
        let end = list_commits_at_rank(&conn, &f, 999, 5, 5).unwrap();
        assert!(end.rows.is_empty());
        assert_eq!(end.base_index, 40);
    }

    #[test]
    fn around_anchor_reports_base_index() {
        let conn = test_db();
        for i in 0..40 {
            insert(&conn, 1, &format!("g{i:02}"), 6_000 + i, "alice");
        }
        // g20 sits at rank 19 (g39 = rank 0); window rows[0] = g25 at rank 14.
        let anchor = Cursor {
            sort_ts: -6_020,
            repo_path: "/repo/1".to_string(),
            hash: "g20".to_string(),
        };
        let around =
            list_commits_around_anchor(&conn, &TimelineFilters::default(), &anchor, 5, 5, None)
                .unwrap();
        assert_eq!(around.base_index, 14);
        assert_eq!(around.rows[0].hash, "g25");
    }

    #[test]
    fn generation_counter_is_monotonic() {
        let mut conn = upsert_test_db();
        assert_eq!(current_generation(&conn).unwrap(), 0, "0 before any batch");

        // upsert_commits bumps the generation exactly once per batch.
        let o1 = upsert_commits(&mut conn, &[sample_commit("/r/a", "h1", 100)]).unwrap();
        assert_eq!(o1.generation, 1);
        let o2 = upsert_commits(&mut conn, &[sample_commit("/r/a", "h2", 200)]).unwrap();
        assert_eq!(o2.generation, 2);
        assert_eq!(current_generation(&conn).unwrap(), 2);

        // An empty batch is a no-op: no bump, `generation: 0` sentinel.
        let o3 = upsert_commits(&mut conn, &[]).unwrap();
        assert_eq!(
            o3,
            UpsertOutcome {
                generation: 0,
                inserted: 0,
                deleted: 0
            }
        );
        assert_eq!(
            current_generation(&conn).unwrap(),
            2,
            "empty batch did not bump"
        );
    }

    #[test]
    fn upsert_stamps_generation_and_counts_only_new_rows() {
        let mut conn = upsert_test_db();

        // Batch 1: three brand-new commits.
        let batch1 = [
            sample_commit("/r/a", "h1", 100),
            sample_commit("/r/a", "h2", 200),
            sample_commit("/r/a", "h3", 300),
        ];
        let o1 = upsert_commits(&mut conn, &batch1).unwrap();
        assert_eq!(
            o1,
            UpsertOutcome {
                generation: 1,
                inserted: 3,
                deleted: 0
            }
        );

        // Batch 2: one repeat (h3) + one new (h4) — only h4 counts as inserted.
        let batch2 = [
            sample_commit("/r/a", "h3", 300),
            sample_commit("/r/a", "h4", 400),
        ];
        let o2 = upsert_commits(&mut conn, &batch2).unwrap();
        assert_eq!(
            o2,
            UpsertOutcome {
                generation: 2,
                inserted: 1,
                deleted: 0
            }
        );

        // h3 keeps its original generation — it was *first* seen in batch 1,
        // so batch 2's conflict-update must not rewrite first_seen_generation.
        let h3_gen: i64 = conn
            .query_row(
                "SELECT first_seen_generation FROM commits WHERE hash = 'h3'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(h3_gen, 1, "first_seen_generation survives a re-upsert");

        // h4 is stamped with batch 2's generation.
        let h4_gen: i64 = conn
            .query_row(
                "SELECT first_seen_generation FROM commits WHERE hash = 'h4'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(h4_gen, 2);
    }

    #[test]
    fn window_view_generation_hides_later_batches() {
        let conn = test_db();
        // Generation 1: 10 commits at the even timestamps.
        for i in 0..10 {
            insert_gen(&conn, 1, &format!("g1c{i:02}"), 1_000 + i * 2, "alice", 1);
        }
        // Generation 2: 10 commits interleaved at the odd timestamps between
        // them — the scanner inserting into the middle of the timeline.
        for i in 0..10 {
            insert_gen(&conn, 1, &format!("g2c{i:02}"), 1_001 + i * 2, "alice", 2);
        }

        // A reader pinned to generation 1 sees only the generation-1 commits.
        let pinned = TimelineFilters {
            view_generation: Some(1),
            ..Default::default()
        };
        let walked = walk(&conn, &pinned, 4);
        assert_eq!(walked.len(), 10, "generation-2 inserts stay invisible");
        assert!(
            walked.iter().all(|h| h.starts_with("g1c")),
            "only generation-1 commits, none from the later batch"
        );
        assert_eq!(count_commits(&conn, &pinned).unwrap(), 10);

        // No pin sees every commit.
        let all = TimelineFilters::default();
        assert_eq!(walk(&conn, &all, 4).len(), 20);
        assert_eq!(count_commits(&conn, &all).unwrap(), 20);

        // Pinned to generation 2 also sees everything (1 <= 2 and 2 <= 2).
        let pinned2 = TimelineFilters {
            view_generation: Some(2),
            ..Default::default()
        };
        assert_eq!(walk(&conn, &pinned2, 4).len(), 20);
    }

    #[test]
    fn pinned_window_paginates_cleanly_while_newer_batches_arrive() {
        let conn = test_db();
        // The snapshot the reader pins: 40 commits at generation 1.
        for i in 0..40 {
            insert_gen(&conn, 1, &format!("base{i:02}"), 5_000 + i, "alice", 1);
        }
        let pinned = TimelineFilters {
            view_generation: Some(1),
            ..Default::default()
        };

        // Walk the snapshot a small page at a time; between every page a
        // concurrent "scanner" batch lands at a later generation, interleaved
        // into the same timestamp range. The pinned walk must be unaffected.
        let mut out: Vec<String> = Vec::new();
        let mut cursor: Option<Cursor> = None;
        let mut intruder = 0;
        loop {
            let w = list_commits_window(&conn, &pinned, cursor.as_ref(), WindowDirection::Older, 6)
                .unwrap();
            out.extend(w.rows.iter().map(|c| c.hash.clone()));
            insert_gen(
                &conn,
                1,
                &format!("new{intruder:02}"),
                5_000 + intruder,
                "bob",
                2,
            );
            intruder += 1;
            if !w.has_older {
                break;
            }
            cursor = Some(w.end_cursor.expect("has_older implies an end cursor"));
        }
        assert_eq!(out.len(), 40, "exactly the pinned snapshot, no extra rows");
        let unique: std::collections::HashSet<_> = out.iter().collect();
        assert_eq!(unique.len(), 40, "no duplicates despite concurrent inserts");
        assert!(out.iter().all(|h| h.starts_with("base")));
    }

    #[test]
    fn filter_facets_tally_authors_and_repos() {
        let conn = test_db();
        // repo 1: 3 by alice + 2 by bob. repo 2: 4 by alice.
        for i in 0..3 {
            insert(&conn, 1, &format!("a{i}"), 1_000 + i, "alice");
        }
        for i in 0..2 {
            insert(&conn, 1, &format!("b{i}"), 2_000 + i, "bob");
        }
        for i in 0..4 {
            insert(&conn, 2, &format!("c{i}"), 3_000 + i, "alice");
        }

        let facets = list_filter_facets(&conn, &TimelineFilters::default(), true, true).unwrap();

        // Authors: alice 7 (3 + 4), bob 2.
        let alice = facets.authors.iter().find(|a| a.name == "alice").unwrap();
        assert_eq!(alice.count, 7);
        let bob = facets.authors.iter().find(|a| a.name == "bob").unwrap();
        assert_eq!(bob.count, 2);

        // Repos: repo 1 → 5, repo 2 → 4.
        let r1 = facets.repos.iter().find(|r| r.repo_id == 1).unwrap();
        assert_eq!(r1.count, 5);
        let r2 = facets.repos.iter().find(|r| r.repo_id == 2).unwrap();
        assert_eq!(r2.count, 4);
    }

    #[test]
    fn filter_facets_apply_other_dimensions_but_not_their_own() {
        let conn = test_db();
        // repo 1: alice 3 + bob 2. repo 2: alice 4.
        for i in 0..3 {
            insert(&conn, 1, &format!("a{i}"), 1_000 + i, "alice");
        }
        for i in 0..2 {
            insert(&conn, 1, &format!("b{i}"), 2_000 + i, "bob");
        }
        for i in 0..4 {
            insert(&conn, 2, &format!("c{i}"), 3_000 + i, "alice");
        }

        let facets = list_filter_facets(
            &conn,
            &TimelineFilters {
                repo_ids: Some(vec![1]),
                authors: Some(vec!["alice".to_string()]),
                ..Default::default()
            },
            true,
            true,
        )
        .unwrap();

        // Author facet ignores the selected author, but respects repo 1.
        assert_eq!(facets.authors.len(), 2);
        assert_eq!(
            facets
                .authors
                .iter()
                .find(|author| author.name == "alice")
                .unwrap()
                .count,
            3
        );
        assert_eq!(
            facets
                .authors
                .iter()
                .find(|author| author.name == "bob")
                .unwrap()
                .count,
            2
        );

        // Repo facet ignores repo 1, but respects the selected author.
        assert_eq!(facets.repos.len(), 2);
        assert_eq!(
            facets
                .repos
                .iter()
                .find(|repo| repo.repo_id == 1)
                .unwrap()
                .count,
            3
        );
        assert_eq!(
            facets
                .repos
                .iter()
                .find(|repo| repo.repo_id == 2)
                .unwrap()
                .count,
            4
        );
    }

    #[test]
    fn search_facets_intersect_query_with_other_dimensions() {
        let conn = test_db();
        for (repo, author, count, prefix) in [
            (1, "alice", 2, "r1a"),
            (1, "bob", 1, "r1b"),
            (2, "alice", 3, "r2a"),
            (2, "bob", 2, "r2b"),
        ] {
            for i in 0..count {
                insert_text(
                    &conn,
                    repo,
                    &format!("{prefix}{i}"),
                    5_000 + repo * 100 + i,
                    author,
                    "needle change",
                    "needle change",
                );
            }
        }
        insert_text(&conn, 1, "noise", 9_000, "bob", "unrelated", "unrelated");

        let facets = list_filter_facets(
            &conn,
            &TimelineFilters {
                repo_ids: Some(vec![1]),
                authors: Some(vec!["alice".to_string()]),
                query: Some("needle".to_string()),
                ..Default::default()
            },
            true,
            true,
        )
        .unwrap();

        // The author facet drops only its own dimension: query + repo 1 stay.
        assert_eq!(
            facets
                .authors
                .iter()
                .find(|a| a.name == "alice")
                .unwrap()
                .count,
            2
        );
        assert_eq!(
            facets
                .authors
                .iter()
                .find(|a| a.name == "bob")
                .unwrap()
                .count,
            1
        );

        // The repo facet drops only repo scope: query + alice stay.
        assert_eq!(
            facets.repos.iter().find(|r| r.repo_id == 1).unwrap().count,
            2
        );
        assert_eq!(
            facets.repos.iter().find(|r| r.repo_id == 2).unwrap().count,
            3
        );
    }

    #[test]
    fn reconcile_deletes_ghosts_inside_the_window() {
        let mut conn = upsert_test_db();
        // Cache: old1/old2 (pre-rewrite) + keep1, all inside the window.
        let batch = vec![
            sample_commit("/r", "old1", 1_000),
            sample_commit("/r", "old2", 1_100),
            sample_commit("/r", "keep1", 1_200),
        ];
        upsert_commits(&mut conn, &batch).unwrap();

        // The agent rebased: old1/old2 vanished, new1 replaced them.
        let live = vec![
            sample_commit("/r", "new1", 1_300),
            sample_commit("/r", "keep1", 1_200),
        ];
        upsert_commits(&mut conn, &live).unwrap();
        let o = reconcile_repo_commits(&mut conn, "/r", &live, 900, false).unwrap();
        assert_eq!(o.deleted, 2, "both ghosts removed");
        assert!(o.generation > 0, "deletion bumps the generation");

        let hashes: Vec<String> = conn
            .prepare("SELECT hash FROM commits WHERE repo_path = '/r' ORDER BY hash")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(hashes, vec!["keep1".to_string(), "new1".to_string()]);

        // Idempotent: a second reconcile finds nothing and burns no generation.
        let o2 = reconcile_repo_commits(&mut conn, "/r", &live, 900, false).unwrap();
        assert_eq!(o2.deleted, 0);
        assert_eq!(o2.generation, 0);
    }

    #[test]
    fn reconcile_leaves_other_repos_and_pre_window_rows_alone() {
        let mut conn = upsert_test_db();
        let batch = vec![
            sample_commit("/r", "ancient", 100), // before the cutoff
            sample_commit("/r", "ghost", 1_000),
            sample_commit("/other", "ghost", 1_000), // same hash, other repo
        ];
        upsert_commits(&mut conn, &batch).unwrap();

        let live: Vec<CommitSummary> = vec![sample_commit("/r", "fresh", 1_500)];
        let o = reconcile_repo_commits(&mut conn, "/r", &live, 900, false).unwrap();
        assert_eq!(o.deleted, 1, "only /r's in-window ghost");

        let remaining: Vec<(String, String)> = conn
            .prepare("SELECT repo_path, hash FROM commits ORDER BY repo_path, hash")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(remaining.contains(&("/other".into(), "ghost".into())));
        assert!(remaining.contains(&("/r".into(), "ancient".into())));
        assert!(!remaining.contains(&("/r".into(), "ghost".into())));
    }

    #[test]
    fn capped_reconcile_only_trusts_the_covered_span() {
        let mut conn = upsert_test_db();
        // Two cached rows: one inside the capped walk's span, one older.
        let batch = vec![
            sample_commit("/r", "older_maybe_live", 1_000),
            sample_commit("/r", "ghost_in_span", 2_000),
        ];
        upsert_commits(&mut conn, &batch).unwrap();

        // Capped walk returned only the newest commits, oldest ts = 1_500.
        // It proves nothing about rows at/below 1_500.
        let live = vec![
            sample_commit("/r", "tip", 2_500),
            sample_commit("/r", "mid", 1_500),
        ];
        let o = reconcile_repo_commits(&mut conn, "/r", &live, 0, true).unwrap();
        assert_eq!(o.deleted, 1, "only the ghost above the proven floor");
        let survives: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM commits WHERE repo_path = '/r' AND hash = 'older_maybe_live'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(survives, 1, "rows the capped walk never covered survive");
    }

    #[test]
    fn reconcile_with_empty_live_set_is_a_noop() {
        let mut conn = upsert_test_db();
        upsert_commits(&mut conn, &[sample_commit("/r", "a", 1_000)]).unwrap();
        // Empty live set = ambiguous walk (skew-stuck frontier, odd HEAD) —
        // must never wipe the cached window.
        let o = reconcile_repo_commits(&mut conn, "/r", &[], 0, false).unwrap();
        assert_eq!(o.deleted, 0);
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM commits", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn removed_repos_are_invisible_to_window_queries() {
        let conn = test_db();
        conn.execute_batch(
            "INSERT INTO repos (path, name, canonical_path, user_state) \
             VALUES ('/repo/1', 'one', '/repo/1', 'normal');\
             INSERT INTO repos (path, name, canonical_path, user_state) \
             VALUES ('/repo/2', 'two', '/repo/2', 'removed');",
        )
        .unwrap();
        // insert() keys repo_path as /repo/<id> and repo_id as given — match
        // rowids 1 and 2 from the inserts above.
        insert(&conn, 1, "visible", 1_000, "alice");
        insert(&conn, 2, "hidden", 1_001, "alice");

        let walked = walk(&conn, &TimelineFilters::default(), 10);
        assert_eq!(walked, vec!["visible".to_string()]);
        assert_eq!(
            count_commits(&conn, &TimelineFilters::default()).unwrap(),
            1
        );
    }

    #[test]
    fn excluded_path_and_alias_rows_fail_closed_without_cache_purge() {
        let conn = test_db();
        conn.execute_batch(
            "INSERT INTO repos(path, name, canonical_path, user_state) \
               VALUES ('/canonical', 'hidden', '/canonical', 'removed'); \
             INSERT INTO path_aliases(observed_path, canonical_path, source, first_seen_at, last_seen_at) \
               VALUES ('/legacy-alias', '/canonical', 'test', 1, 1); \
             INSERT INTO discovery_tombstones(canonical_path, removed_at, reason) \
               VALUES ('/retired-only', 1, 'user_exclude:normal');",
        )
        .unwrap();
        for (path, hash) in [
            ("/canonical", "exact-orphan"),
            ("/legacy-alias", "alias-orphan"),
            ("/retired-only", "tombstone-orphan"),
        ] {
            conn.execute(
                "INSERT INTO commits(repo_path, hash, repo_id, repo_name, short_hash, \
                   summary, author, email, timestamp, sort_ts) \
                 VALUES (?1, ?2, 0, 'hidden', ?2, 'hidden', 'alice', 'a@b', 1, -1)",
                params![path, hash],
            )
            .unwrap();
        }
        assert_eq!(
            count_commits(&conn, &TimelineFilters::default()).unwrap(),
            0
        );
        assert!(walk(&conn, &TimelineFilters::default(), 10).is_empty());
    }

    #[test]
    fn delete_repo_commits_clears_only_that_repo() {
        let mut conn = upsert_test_db();
        let batch = vec![
            sample_commit("/r", "a", 1_000),
            sample_commit("/other", "b", 1_000),
        ];
        upsert_commits(&mut conn, &batch).unwrap();
        let o = delete_repo_commits(&mut conn, "/r").unwrap();
        assert_eq!(o.deleted, 1);
        assert!(o.generation > 0);
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM commits", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn delete_repo_commits_purges_unresolved_extended_unc_alias() {
        let mut conn = upsert_test_db();
        let batch = vec![
            sample_commit(r"\\?\UNC\server\share\repo", "alias", 1_000),
            sample_commit(r"\\server\share\other", "other", 1_000),
        ];
        upsert_commits(&mut conn, &batch).unwrap();

        let outcome = delete_repo_commits(&mut conn, r"\\server\share\repo").unwrap();
        assert_eq!(outcome.deleted, 1);
        let hashes: Vec<String> = conn
            .prepare("SELECT hash FROM commits ORDER BY hash")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(hashes, vec!["other"]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn startup_unc_dedupe_purges_duplicate_owner_cache_before_row_delete() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE repos (
                path TEXT PRIMARY KEY, canonical_path TEXT UNIQUE,
                user_state TEXT NOT NULL, removed_at INTEGER,
                repo_storage_identity TEXT, lifecycle_epoch INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE commits (repo_path TEXT, hash TEXT, repo_id INTEGER);
            CREATE TABLE diffs (repo_path TEXT);
            CREATE TABLE history_membership (repo_path TEXT);
            CREATE TABLE history_roots (repo_path TEXT);
            CREATE TABLE history_coverage (repo_path TEXT);
            CREATE TABLE repo_sources (
                repo_canonical_path TEXT, source TEXT,
                PRIMARY KEY(repo_canonical_path, source)
            );
            CREATE TABLE path_aliases (canonical_path TEXT);
            CREATE TABLE discovery_roots (created_from_repo TEXT);
            CREATE TABLE discovery_tombstones (
                canonical_path TEXT PRIMARY KEY, removed_at INTEGER,
                reason TEXT, last_known_name TEXT, last_known_source TEXT
            );
            "#,
        )
        .unwrap();
        let ordinary = r"\\server\share\repo";
        let extended = r"\\?\UNC\server\share\repo";
        conn.execute(
            "INSERT INTO repos(path, canonical_path, user_state) VALUES (?1, ?1, 'normal')",
            [ordinary],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO repos(path, canonical_path, user_state) VALUES (?1, ?1, 'normal')",
            [extended],
        )
        .unwrap();
        let duplicate_id: i64 = conn
            .query_row(
                "SELECT rowid FROM repos WHERE canonical_path = ?1",
                [extended],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO commits(repo_path, hash, repo_id) VALUES (?1, 'legacy', ?2)",
            params![extended, duplicate_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history_coverage(repo_path) VALUES (?1)",
            [extended],
        )
        .unwrap();

        dedupe_unc_canonical_paths(&mut conn).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM repos", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT canonical_path FROM repos", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            ordinary
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM commits", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM history_coverage", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
            0
        );
    }

    #[test]
    fn destructive_generation_invalidates_older_pinned_snapshot() {
        let mut conn = upsert_test_db();
        let first = sample_commit("/r", "keep", 1_000);
        let ghost = sample_commit("/r", "ghost", 1_001);
        upsert_commits(&mut conn, &[first.clone(), ghost]).unwrap();
        let pinned_generation = current_generation(&conn).unwrap();
        let outcome = reconcile_repo_commits(&mut conn, "/r", &[first], 0, false).unwrap();
        assert_eq!(outcome.deleted, 1);

        let stale = TimelineFilters {
            view_generation: Some(pinned_generation),
            ..TimelineFilters::default()
        };
        assert!(ensure_timeline_snapshot_valid(&conn, &stale).is_err());
        let current = TimelineFilters {
            view_generation: Some(outcome.generation),
            ..TimelineFilters::default()
        };
        ensure_timeline_snapshot_valid(&conn, &current).unwrap();
    }
}
