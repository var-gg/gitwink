use super::*;
use crate::history_fts;
use git2::{Repository, Signature, Time};
use tempfile::TempDir;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn register(conn: &mut Connection, dir: &Path) -> Repository {
    let repo = Repository::init(dir).unwrap();
    cache::upsert_repos(
        conn,
        &[cache::Repo {
            id: 0,
            name: "orbit".into(),
            path: dir.to_string_lossy().into_owned(),
            status: "active".into(),
        }],
    )
    .unwrap();
    repo
}

fn commit(repo: &Repository, time: i64, message: &str) {
    let tree = repo
        .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
        .unwrap();
    let sig = Signature::new("fixture", "local@example.invalid", &Time::new(time, 0)).unwrap();
    let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        message,
        &tree,
        &parent.iter().collect::<Vec<_>>(),
    )
    .unwrap();
}

fn fill(conn: &mut Connection, windows: &SearchWindows, days: i64) -> SearchWindowStatus {
    let scope = commands::history_repo_scope(conn, None).unwrap();
    windows
        .fill(
            conn,
            &scope,
            NOW - DAY * days,
            None,
            &CancellationToken::new(),
        )
        .unwrap()
}

fn count(conn: &Connection, days: i64, query: &str) -> i64 {
    let filter = cache::TimelineFilters {
        since: Some(NOW - DAY * days),
        query: Some(query.into()),
        ..Default::default()
    };
    cache::count_commits(conn, &filter).unwrap()
}

fn receipt(db: &Connection, dir: &Path, rows: usize) -> Receipt {
    Receipt {
        fence: lifecycle::capture_active_repo_lifecycle_fence(db, &dir.to_string_lossy())
            .unwrap()
            .unwrap(),
        refs: git::repo_refs_fingerprint(dir, None).unwrap(),
        since: NOW - DAY * 7,
        destructive_generation: cache::last_destructive_generation(db).unwrap(),
        limited: false,
        rows,
    }
}

#[test]
fn widening_and_narrowing_reuses_only_a_matching_window_and_ref_set() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let repo = register(&mut db, dir.path());
    commit(&repo, NOW - 32 * DAY, "old tidepool");
    commit(&repo, NOW - 14 * DAY, "fix tidepool");
    commit(&repo, NOW - DAY, "new shoreline");
    let windows = SearchWindows::default();
    let recent = git::recent_commits_scan(dir.path(), 100, NOW - DAY * 7).unwrap();
    cache::upsert_commits(&mut db, &recent.rows).unwrap();
    windows.remember_retained(&recent.rows, std::iter::once(receipt(&db, dir.path(), 1)));
    assert_eq!(fill(&mut db, &windows, 7).scanned_repos, 0);
    assert_eq!(count(&db, 30, "tidepool"), 0);
    let wider = fill(&mut db, &windows, 30);
    assert_eq!(
        (wider.inserted, wider.limited_repos, wider.unavailable_repos),
        (1, 0, 0)
    );
    assert_eq!(count(&db, 30, "tidepool"), 1);
    assert_eq!(fill(&mut db, &windows, 7).scanned_repos, 0);
    assert_eq!(count(&db, 7, "tidepool"), 0);
    commit(&repo, NOW, "tidepool today");
    assert_eq!(fill(&mut db, &windows, 7).inserted, 1);
    assert_eq!(count(&db, 7, "tidepool"), 1);
    assert_eq!(count(&db, 30, "tidepool"), 2);
}

#[test]
fn equal_size_rewrite_and_rewind_cannot_reuse_a_window_with_different_commits() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let repo = register(&mut db, dir.path());
    let path = dir.path().to_string_lossy();
    commit(&repo, NOW - DAY, "base");
    let base = repo.head().unwrap().target().unwrap();
    commit(&repo, NOW, "original");
    let original = repo.head().unwrap().target().unwrap();
    let windows = SearchWindows::default();
    assert_eq!(fill(&mut db, &windows, 7).inserted, 2);
    let move_to = |oid| {
        repo.head().unwrap().set_target(oid, "test rewind").unwrap();
    };
    move_to(base);
    commit(&repo, NOW, "alternate");
    let live = git::recent_commits_scan(dir.path(), 100, NOW - DAY * 7).unwrap();
    cache::upsert_commits(&mut db, &live.rows).unwrap();
    let rewritten =
        cache::reconcile_repo_commits(&mut db, &path, &live.rows, NOW - DAY * 7, false).unwrap();
    assert_eq!(rewritten.deleted, 1);
    assert_eq!(count(&db, 7, "original"), 0);
    move_to(original);
    let restored = fill(&mut db, &windows, 7);
    assert_eq!(count(&db, 7, "original"), 1);
    // The window may add missing commits, but must not certify surplus rows
    // as authoritative or take over the rolling writer's job of removing them.
    assert_eq!((restored.scanned_repos, restored.limited_repos), (1, 1));
    let live = git::recent_commits_scan(dir.path(), 100, NOW - DAY * 7).unwrap();
    cache::reconcile_repo_commits(&mut db, &path, &live.rows, NOW - DAY * 7, false).unwrap();
    assert_eq!(count(&db, 7, "alternate"), 0);
    assert_eq!(fill(&mut db, &windows, 7).limited_repos, 0);
    assert_eq!(fill(&mut db, &windows, 7).scanned_repos, 0);
}

#[test]
fn a_staged_hash_and_a_visible_ghost_are_not_coverage() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let repo = register(&mut db, dir.path());
    let path = dir.path().to_string_lossy();
    commit(&repo, NOW, "ghost");
    let recent = git::recent_commits_scan(dir.path(), 100, NOW - DAY * 7).unwrap();
    cache::upsert_commits(&mut db, &recent.rows).unwrap();
    let old = repo.head().unwrap().peel_to_commit().unwrap();
    old.amend(Some("HEAD"), None, None, None, Some("actual"), None)
        .unwrap();
    let roots = history_git::snapshot_roots(dir.path()).unwrap();
    let lease = history_store::begin_scan(&mut db, &path, roots.clone()).unwrap();
    history_git::walk_history(dir.path(), &roots, 32, &CancellationToken::new(), |batch| {
        history_store::upsert_batch(&mut db, &lease, batch)?;
        Ok(())
    })
    .unwrap();
    let result = fill(&mut db, &SearchWindows::default(), 7);
    assert_eq!((result.limited_repos, result.unavailable_repos), (1, 0));
    assert_eq!(count(&db, 7, "ghost"), 1);
    assert_eq!(count(&db, 7, "actual"), 0);
}

#[test]
fn search_finds_rank_108_and_streams_past_single_repo_cap_without_all_time_indexing() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let repo = register(&mut db, dir.path());
    let windows = SearchWindows::default();
    let single = commands::single_repo_cap(Some(7));
    for n in 0..116 {
        commit(
            &repo,
            NOW - 116 + n,
            if n == 8 { "tidepool" } else { "shoreline" },
        );
    }
    let recent =
        git::recent_commits_scan(dir.path(), commands::per_repo_cap(Some(7)), NOW - DAY * 7)
            .unwrap();
    assert!(recent.hit_row_cap);
    cache::upsert_commits(&mut db, &recent.rows).unwrap();
    history_fts::backfill_batch(&mut db, 256).unwrap();
    assert!(history_fts::is_ready(&db));
    assert_eq!(count(&db, 7, "tidepool"), 0);
    assert_eq!(fill(&mut db, &windows, 7).inserted, 116 - recent.rows.len());
    assert_eq!(count(&db, 7, "tidepool"), 1);
    for n in 0..single + 1 {
        commit(&repo, NOW, if n == 0 { "far beyond cap" } else { "later" });
    }
    let result = fill(&mut db, &windows, 7);
    assert_eq!((result.inserted, result.limited_repos), (single + 1, 0));
    assert_eq!(count(&db, 7, "beyond"), 1);
    assert_eq!(count(&db, 7, "tidepool"), 1);
    assert!(history_store::coverage(&db, &dir.path().to_string_lossy())
        .unwrap()
        .is_none());
}

#[test]
fn merged_cap_rescans_only_omitted_repos_and_scoped_search_never_widens() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let mut rows = Vec::new();
    let mut receipts = Vec::new();
    let mut last_path = String::new();
    let mut i = 0;
    let cap = commands::total_cap(Some(7));
    while rows.len() <= cap {
        let path = dir.path().join(format!("fixture-{i}"));
        let repo = register(&mut db, &path);
        let size = (cap + 1 - rows.len()).min(commands::per_repo_cap(Some(7)) - 1);
        for n in 0..size {
            commit(
                &repo,
                NOW - i * 1000 + n as i64,
                if rows.len() + size == cap + 1 && n == 0 {
                    "omitted"
                } else {
                    "present"
                },
            );
        }
        let scan = git::recent_commits_scan(&path, commands::per_repo_cap(Some(7)), NOW - DAY * 7)
            .unwrap();
        receipts.push(receipt(&db, &path, scan.rows.len()));
        rows.extend(scan.rows);
        last_path = path.to_string_lossy().into_owned();
        i += 1;
    }
    rows.sort_by_key(|c| std::cmp::Reverse(c.timestamp));
    rows.truncate(cap);
    cache::upsert_commits(&mut db, &rows).unwrap();
    let windows = SearchWindows::default();
    windows.remember_retained(&rows, receipts.into_iter());
    let other = cache::list_repos(&db)
        .unwrap()
        .into_iter()
        .find(|r| r.path != last_path)
        .unwrap();
    let scope = commands::history_repo_scope(&db, Some(&[other.id])).unwrap();
    assert_eq!(scope.len(), 1);
    assert!(commands::history_repo_scope(&db, Some(&[]))
        .unwrap()
        .is_empty());
    assert_eq!(
        windows
            .fill(
                &mut db,
                &scope,
                NOW - DAY * 7,
                None,
                &CancellationToken::new()
            )
            .unwrap()
            .scanned_repos,
        0
    );
    assert_eq!(count(&db, 7, "omitted"), 0);
    let result = fill(&mut db, &windows, 7);
    assert_eq!((result.scanned_repos, result.inserted), (1, 1));
    assert_eq!(count(&db, 7, "omitted"), 1);
}

#[test]
fn uncertain_windows_do_not_claim_or_mutate_published_coverage() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let repo = register(&mut db, dir.path());
    commit(&repo, NOW - 2 * DAY, "behind skew");
    // A tagged commit is itself a walk root. Keep an untagged, skewed
    // chain longer than the time frontier behind even the oldest tag.
    for _ in 0..git::CUTOFF_SLOP + 1 {
        commit(&repo, NOW - 45 * DAY, "old untagged");
    }
    for i in 0..git::CUTOFF_SLOP + 1 {
        commit(&repo, NOW - 40 * DAY, "skew");
        repo.reference(
            &format!("refs/tags/old-{i}"),
            repo.head().unwrap().target().unwrap(),
            false,
            "fixture",
        )
        .unwrap();
    }
    commit(&repo, NOW, "tip");
    let windows = SearchWindows::default();
    let partial = fill(&mut db, &windows, 7);
    assert_eq!((partial.limited_repos, partial.inserted), (1, 1));
    assert_eq!(count(&db, 7, "tip"), 1);
    assert_eq!(count(&db, 7, "behind"), 0);
    history_indexer::run_full_scan(&mut db, dir.path(), 16, &CancellationToken::new()).unwrap();
    assert_eq!(fill(&mut db, &windows, 7).limited_repos, 0);
    assert_eq!(count(&db, 7, "behind"), 1);
    commit(&repo, NOW, "unpublished");
    let stale = fill(&mut db, &windows, 7);
    assert_eq!((stale.limited_repos, stale.inserted), (1, 0));
    assert_eq!(count(&db, 7, "unpublished"), 0);
    db.execute("UPDATE repos SET status='missing'", []).unwrap();
    assert_eq!(fill(&mut db, &windows, 7).unavailable_repos, 1);
    db.execute("UPDATE repos SET user_state='removed'", [])
        .unwrap();
    assert!(commands::history_repo_scope(&db, None).unwrap().is_empty());
    assert_eq!(count(&db, 7, "behind"), 0);
}

#[test]
fn unreadable_roots_are_unverified_and_never_replace_a_publication() {
    let mut db = cache::migrated_test_db();
    let dir = TempDir::new().unwrap();
    let repo = register(&mut db, dir.path());
    let windows = SearchWindows::default();
    assert_eq!(fill(&mut db, &windows, 7).unavailable_repos, 0);
    commit(&repo, NOW, "stable");
    let blob = repo.blob(b"release asset").unwrap();
    repo.reference("refs/tags/asset", blob, false, "valid blob")
        .unwrap();
    assert_eq!(fill(&mut db, &windows, 7).inserted, 1);
    history_indexer::run_full_scan(&mut db, dir.path(), 16, &CancellationToken::new()).unwrap();
    let coverage = history_store::coverage(&db, &dir.path().to_string_lossy())
        .unwrap()
        .unwrap();
    std::fs::write(
        repo.path().join("refs/tags/broken"),
        format!("{}\n", "1".repeat(40)),
    )
    .unwrap();
    assert_eq!(fill(&mut db, &windows, 7).unavailable_repos, 1);
    assert!(
        history_indexer::run_full_scan(&mut db, dir.path(), 16, &CancellationToken::new()).is_err()
    );
    assert_eq!(
        history_store::coverage(&db, &dir.path().to_string_lossy())
            .unwrap()
            .unwrap(),
        coverage
    );
    assert_eq!(count(&db, 7, "stable"), 1);
}

#[test]
fn cancellation_and_late_releases_cannot_take_over_a_newer_query() {
    let windows = SearchWindows::default();
    let old = windows.begin(1).unwrap();
    let active = windows.begin(2).unwrap();
    assert!(old.is_cancelled());
    windows.release(1);
    assert!(!active.is_cancelled());
    assert!(windows.begin(1).is_none());
    windows.release(3);
    assert!(active.is_cancelled());
    assert!(windows.begin(3).is_none());
    let mut db = cache::migrated_test_db();
    assert!(windows.fill(&mut db, &[], NOW - DAY, None, &old).is_err());
}
