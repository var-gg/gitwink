use super::*;
use crate::{
    review_store,
    review_tests::commit,
    review_types::{ReviewRequest, ReviewSnapshot},
};
use git2::Repository;

fn store() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    review_store::initialize(&db).unwrap();
    db
}

fn register(db: &mut Connection, path: &Path) -> String {
    let path = catalog::canonical_repo_identity(path);
    cache::upsert_repos(
        db,
        &[cache::Repo {
            id: 0,
            path: path.clone(),
            name: "orbit".into(),
            status: "active".into(),
        }],
    )
    .unwrap();
    path
}

fn start(db: &mut Connection, path: &str) -> ReviewSnapshot {
    let snapshot = review_git::snapshot(
        &ReviewRequest::SinceReviewed {
            repo_path: path.into(),
        },
        None,
    )
    .unwrap();
    review_store::mark(db, &snapshot, None, || Ok(())).unwrap();
    snapshot
}

fn open(row: &QueueRow, worktree: bool) -> ReviewSnapshot {
    let target = row.target.as_ref().unwrap().clone();
    review_git::snapshot(
        &ReviewRequest::FromQueue {
            repo_path: row.repo_path.clone(),
            target: target.clone(),
            worktree,
        },
        target.baseline,
    )
    .unwrap()
}

fn rows(db: &Connection, store: &mut Connection, paths: &[String]) -> Vec<QueueRow> {
    let token = CancellationToken::new();
    candidates(db, store, paths)
        .unwrap()
        .iter()
        .filter_map(|item| inspect(db, item, false, &token).unwrap())
        .collect()
}

#[test]
fn reading_a_checkout_does_not_create_or_modify_review_storage() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("review.sqlite");
    let repo = Repository::init(root.path().join("project")).unwrap();
    let head = commit(&repo, "readme", "start");
    let mut db = cache::migrated_test_db();
    let paths = [register(&mut db, repo.workdir().unwrap())];
    let list = || rows(&db, &mut review_store::reader(&file).unwrap(), &paths);
    assert_eq!(list()[0].state, "missing");
    assert!(!file.exists());

    // An interrupted first open can leave an empty file.
    std::fs::write(&file, []).unwrap();
    assert_eq!(list()[0].state, "missing");
    assert_eq!(file.metadata().unwrap().len(), 0);
    let mut writer = Connection::open(&file).unwrap();
    review_store::initialize(&writer).unwrap();
    let snapshot = start(&mut writer, &paths[0]);
    let reader = review_store::reader(&file).unwrap();
    assert!(reader
        .execute("DELETE FROM reviewed_baselines", [])
        .is_err());
    assert_eq!(list()[0].state, "current");
    let saved = review_store::load(&reader, &paths[0], &snapshot.branch)
        .unwrap()
        .unwrap();
    assert_eq!(saved.head, head);
    drop(reader);
    drop(writer);

    // A failure to read an existing store cannot become a fresh checkout.
    std::fs::write(&file, b"invalid sqlite file").unwrap();
    assert!(review_store::reader(&file)
        .and_then(|mut c| candidates(&db, &mut c, &paths))
        .is_err());
}

#[test]
fn queue_recovers_an_interrupted_baseline_write_before_reading() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("review.sqlite");
    let source = root.path().join("fixture.sqlite");
    let repo = Repository::init(root.path().join("project")).unwrap();
    let head = commit(&repo, "readme", "committed");
    let mut db = cache::migrated_test_db();
    let paths = [register(&mut db, repo.workdir().unwrap())];
    {
        let mut writer = Connection::open(&source).unwrap();
        review_store::initialize(&writer).unwrap();
        start(&mut writer, &paths[0]);
        // Spill uncommitted pages and capture both files as a crash would
        // leave them. No other process accesses this temporary fixture.
        writer
            .execute_batch(
                "PRAGMA journal_mode=DELETE;
             PRAGMA cache_size=4;
             BEGIN IMMEDIATE;
             UPDATE reviewed_baselines SET head='partial';
             INSERT INTO reviewed_baselines VALUES('temp','temp','temp',zeroblob(131072));",
            )
            .unwrap();
        std::fs::copy(&source, &file).unwrap();
        std::fs::copy(
            source.with_extension("sqlite-journal"),
            file.with_extension("sqlite-journal"),
        )
        .unwrap();
    }
    let mut reader = review_store::reader(&file).unwrap();
    let list = rows(&db, &mut reader, &paths);
    assert_eq!(list[0].state, "current");
    let target = list[0].target.as_ref().unwrap();
    assert_eq!(target.baseline.as_ref().unwrap().head, head);
    assert!(reader
        .execute("DELETE FROM reviewed_baselines", [])
        .is_err());
    assert!(!file.with_extension("sqlite-journal").exists());
}

#[test]
fn linked_worktrees_and_an_independent_clone_keep_separate_baselines() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("orbit");
    let main = Repository::init(&dir).unwrap();
    let a = commit(&main, "readme", "a");
    let linked = root.path().join("orbit-agent");
    main.worktree("agent", &linked, None).unwrap();
    let agent = Repository::open(&linked).unwrap();
    let clone = root.path().join("orbit-copy");
    drop(Repository::clone(dir.to_str().unwrap(), &clone).unwrap());
    let mut db = cache::migrated_test_db();
    let mut saved = store();
    let paths = [&dir, &linked, &clone].map(|p| register(&mut db, p));
    let original = start(&mut saved, &paths[0]);
    let tracked = start(&mut saved, &paths[1]);
    assert_eq!(original.identity, tracked.identity);
    let b = commit(&agent, "billing.ts", "b");
    let c = commit(&agent, "badge.ts", "c");
    let initial = rows(&db, &mut saved, &paths);
    assert_eq!(
        initial.iter().map(|r| r.state).collect::<Vec<_>>(),
        ["current", "changed", "missing"]
    );
    assert_eq!(initial[1].target.as_ref().unwrap().head, Some(c.clone()));
    let review = open(&initial[1], false);
    assert_eq!(review.base.as_ref(), Some(&a));
    assert_eq!(review.files.len(), 2);
    let narrow = review_git::snapshot(
        &ReviewRequest::Range {
            repo_path: paths[1].clone(),
            base: b,
            head: c,
        },
        review.baseline.clone(),
    )
    .unwrap();
    assert_eq!(narrow.files.len(), 1);
    assert!(review_store::mark(&mut saved, &narrow, None, || Ok(())).is_err());
    let d = commit(&agent, "new", "d");
    assert!(review_store::mark(&mut saved, &review, None, || Ok(())).is_err());
    for worktree in [false, true] {
        let stale = open(&initial[1], worktree);
        assert_eq!(stale.mode, "targetChanged");
        assert!(stale.files.is_empty() && stale.fingerprint.is_none());
        assert!(!stale.can_mark_reviewed && !stale.can_reset_baseline);
        assert_eq!(stale.head.as_ref(), Some(&d));
    }
    let fresh = rows(&db, &mut saved, &paths[1..2]);
    let full = open(&fresh[0], false);
    assert_eq!(full.base.as_ref(), Some(&a));
    assert_eq!(full.files.len(), 3);
    review_store::mark(&mut saved, &full, None, || Ok(())).unwrap();
    let after = rows(&db, &mut saved, &paths);
    assert_eq!(
        after.iter().map(|r| r.state).collect::<Vec<_>>(),
        ["current", "current", "missing"]
    );
    assert_eq!(
        after[0]
            .target
            .as_ref()
            .unwrap()
            .baseline
            .as_ref()
            .unwrap()
            .head,
        a
    );
    assert_eq!(
        after[1]
            .target
            .as_ref()
            .unwrap()
            .baseline
            .as_ref()
            .unwrap()
            .head,
        d
    );
    assert!(after[2].target.as_ref().unwrap().baseline.is_none());

    agent
        .head()
        .unwrap()
        .set_target(git2::Oid::from_str(&a).unwrap(), "rewind")
        .unwrap();
    assert_eq!(rows(&db, &mut saved, &paths)[1].state, "diverged");
    db.execute(
        "UPDATE repos SET user_state='removed' WHERE path=?1",
        [&paths[1]],
    )
    .unwrap();
    assert_eq!(rows(&db, &mut saved, &paths).len(), 2);
    db.execute(
        "UPDATE repos SET user_state='auto' WHERE path=?1",
        [&paths[1]],
    )
    .unwrap();
    assert_eq!(rows(&db, &mut saved, &paths)[1].state, "diverged");
}

#[test]
fn branch_switch_and_baseline_change_at_the_same_tip_need_a_fresh_choice() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let mut db = cache::migrated_test_db();
    let path = register(&mut db, dir.path());
    let mut saved = store();
    let one = |saved: &mut Connection| rows(&db, saved, std::slice::from_ref(&path)).pop().unwrap();
    assert_eq!(one(&mut saved).state, "unborn");
    let id = commit(&repo, "readme", "a");
    let row = one(&mut saved);
    let snapshot = start(&mut saved, &path);
    let old = row.target.unwrap();
    let current = one(&mut saved);
    let stale = review_git::snapshot(
        &ReviewRequest::FromQueue {
            repo_path: path.clone(),
            target: old,
            worktree: false,
        },
        current.target.as_ref().unwrap().baseline.clone(),
    )
    .unwrap();
    assert_eq!(stale.mode, "targetChanged");
    let oid = git2::Oid::from_str(&id).unwrap();
    repo.branch("other", &repo.find_commit(oid).unwrap(), false)
        .unwrap();
    repo.set_head("refs/heads/other").unwrap();
    assert_eq!(open(&current, false).mode, "targetChanged");
    assert_eq!(one(&mut saved).state, "missing");
    repo.set_head_detached(oid).unwrap();
    assert_eq!(one(&mut saved).state, "detached");
    repo.set_head(&snapshot.branch).unwrap();
    assert_eq!(one(&mut saved).state, "current");
    std::fs::write(dir.path().join("untracked"), "not a commit").unwrap();
    assert_eq!(one(&mut saved).state, "current");
    assert_eq!(open(&current, true).files.len(), 1);
}

#[test]
fn listing_never_needs_a_patch_or_file_body_and_distinguishes_reverted_work() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let mut db = cache::migrated_test_db();
    let path = register(&mut db, dir.path());
    let mut saved = store();
    commit(&repo, "readme", "original");
    start(&mut saved, &path);
    commit(&repo, "readme", "temporary");
    commit(&repo, "readme", "original");
    let one = || std::slice::from_ref(&path);
    let row = rows(&db, &mut saved, one()).pop().unwrap();
    assert_eq!(row.state, "changed");
    let snapshot = open(&row, false);
    assert!(snapshot.files.is_empty() && snapshot.can_mark_reviewed);
    let history = serde_json::to_value(review_git::history(&snapshot).unwrap()).unwrap();
    assert_eq!(history["commits"].as_array().unwrap().len(), 2);
    assert_eq!(history["truncated"], false);

    // Remove the loose tree of a new commit in this disposable fixture.
    // A diff or worktree inventory would now fail, but the commit is readable.
    commit(
        &repo,
        "another",
        "nobody needs this file to list a checkout",
    );
    let tree = repo
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .tree_id()
        .to_string();
    let object = repo
        .path()
        .join("objects")
        .join(&tree[..2])
        .join(&tree[2..]);
    std::fs::rename(object, dir.path().join("held-tree")).unwrap();
    let row = rows(&db, &mut saved, one()).pop().unwrap();
    assert_eq!(row.state, "changed");
    assert!(review_git::snapshot(
        &ReviewRequest::SinceReviewed {
            repo_path: path.clone()
        },
        row.target.unwrap().baseline
    )
    .is_err());
    assert!(review_git::history(&snapshot).is_err());
}

#[test]
fn remote_and_unknown_paths_are_never_bulk_probed_and_aliases_cannot_revive_exclusions() {
    let mut db = cache::migrated_test_db();
    let mut saved = store();
    let unc = r"\\server\offline\orbit".to_owned();
    let alias = r"\\?\UNC\server\offline\orbit".to_owned();
    for path in [&unc, &alias] {
        cache::upsert_repos(
            &mut db,
            &[cache::Repo {
                id: 0,
                path: path.clone(),
                name: "orbit".into(),
                status: "active".into(),
            }],
        )
        .unwrap();
    }
    let paths = vec![unc.clone(), alias.clone(), "/unknown".into(), unc];
    let found = rows(&db, &mut saved, &paths);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].state, "remote");
    assert!(found[0].target.is_none());
    let items = candidates(&db, &mut saved, &paths).unwrap();
    db.execute(
        "UPDATE repos SET user_state='removed' WHERE path=?1",
        [&alias],
    )
    .unwrap();
    assert!(inspect(&db, &items[0], false, &CancellationToken::new())
        .unwrap()
        .is_none());
    assert!(rows(&db, &mut saved, &paths).is_empty());
    assert!(rows(&db, &mut saved, &[]).is_empty());
}

#[test]
fn release_before_and_after_request_discards_queued_work() {
    let queue = ReviewQueue::default();
    queue.release(10);
    assert!(queue.enter(10).is_err());
    let old = queue.enter(11).unwrap();
    let new = queue.enter(12).unwrap();
    assert!(old.is_cancelled());
    queue.release(11);
    assert!(!new.is_cancelled());
    queue.release(12);
    assert!(new.is_cancelled());
    assert!(queue.enter(10).is_err());
}
