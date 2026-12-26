use crate::{review_git, review_store, review_types::*};
use git2::{Repository, Signature};
use std::path::Path;

fn mark(
    conn: &mut rusqlite::Connection,
    snapshot: &ReviewSnapshot,
    reset_from: Option<&str>,
) -> anyhow::Result<()> {
    review_store::mark(conn, snapshot, reset_from, || Ok(()))
}

pub(crate) fn commit(repo: &Repository, name: &str, text: &str) -> String {
    std::fs::write(repo.workdir().unwrap().join(name), text).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new(name)).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = Signature::now("test", "test@example.com").unwrap();
    let parent = repo.head().ok().and_then(|r| r.peel_to_commit().ok());
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        "fixture",
        &tree,
        &parent.iter().collect::<Vec<_>>(),
    )
    .unwrap()
    .to_string()
}

#[test]
fn range_is_net_change_and_saved_baseline_uses_exact_commits() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let base = commit(&repo, "one.txt", "before\n");
    commit(&repo, "one.txt", "temporary\n");
    let head = commit(&repo, "one.txt", "after\n");
    let snapshot = review_git::snapshot(
        &ReviewRequest::Range {
            repo_path: dir.path().to_string_lossy().into(),
            base: base.clone(),
            head: "HEAD".into(),
        },
        None,
    )
    .unwrap();
    let patch = review_git::patch(&snapshot, &snapshot.files[0].id, 3).unwrap();
    assert!(patch.text.contains("-before"));
    assert!(patch.text.contains("+after"));
    assert!(!patch.text.contains("temporary"));
    assert_eq!(snapshot.head.as_deref(), Some(head.as_str()));
    assert!(snapshot.can_mark_reviewed);
    let baseline = ReviewBaseline {
        identity: snapshot.identity,
        head: base,
    };
    let since = review_git::snapshot(
        &ReviewRequest::SinceReviewed {
            repo_path: snapshot.repo_path,
        },
        Some(baseline),
    )
    .unwrap();
    assert_eq!(since.files.len(), 1);
    assert_eq!(since.baseline_status, "ready");
}

#[test]
fn current_changes_keep_three_groups_and_never_write_git_state() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    commit(&repo, "both.txt", "committed\n");
    std::fs::write(dir.path().join("both.txt"), "staged\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("both.txt")).unwrap();
    index.write().unwrap();
    std::fs::write(dir.path().join("both.txt"), "unstaged\n").unwrap();
    std::fs::write(dir.path().join("new.txt"), "untracked\n").unwrap();
    let index_before = std::fs::read(repo.path().join("index")).unwrap();
    let head_before = review_git::checkout(&repo).unwrap().head;
    let snapshot = review_git::snapshot(
        &ReviewRequest::Worktree {
            repo_path: dir.path().to_string_lossy().into(),
        },
        None,
    )
    .unwrap();
    assert_eq!(snapshot.files.len(), 3);
    for (group, before, after) in [
        ("staged", "committed", "staged"),
        ("unstaged", "staged", "unstaged"),
        ("untracked", "", "untracked"),
    ] {
        let file = snapshot.files.iter().find(|f| f.group == group).unwrap();
        let patch = review_git::patch(&snapshot, &file.id, 3).unwrap();
        if !before.is_empty() {
            assert!(patch.text.contains(&format!("-{before}")));
        }
        assert!(
            patch.text.contains(&format!("+{after}")),
            "{group}: {}",
            patch.text
        );
    }
    assert!(!snapshot.can_mark_reviewed);
    assert_eq!(
        std::fs::read(repo.path().join("index")).unwrap(),
        index_before
    );
    assert_eq!(review_git::checkout(&repo).unwrap().head, head_before);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("both.txt")).unwrap(),
        "unstaged\n"
    );
    std::fs::write(dir.path().join("both.txt"), "concurrent edit\n").unwrap();
    assert!(review_git::patch(&snapshot, &snapshot.files[0].id, 3).is_err());
}

#[test]
fn unborn_repository_exposes_untracked_and_staged_changes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    std::fs::write(dir.path().join("first.txt"), "first\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("first.txt")).unwrap();
    index.write().unwrap();
    let snapshot = review_git::snapshot(
        &ReviewRequest::Worktree {
            repo_path: dir.path().to_string_lossy().into(),
        },
        None,
    )
    .unwrap();
    assert!(snapshot.head.is_none());
    assert_eq!(snapshot.files[0].group, "staged");
    assert!(review_git::patch(&snapshot, &snapshot.files[0].id, 3)
        .unwrap()
        .text
        .contains("+first"));
}

#[test]
fn stale_head_and_rewritten_baseline_require_explicit_new_review() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let base = commit(&repo, "one.txt", "before\n");
    let request = ReviewRequest::SinceReviewed {
        repo_path: dir.path().to_string_lossy().into(),
    };
    let snapshot = review_git::snapshot(&request, None).unwrap();
    assert_eq!(snapshot.baseline_status, "missing");
    assert!(snapshot.files.is_empty());
    let head = commit(&repo, "one.txt", "after\n");
    assert!(review_git::validate(&snapshot).is_err());
    let baseline = ReviewBaseline {
        identity: snapshot.identity,
        head,
    };
    repo.head()
        .unwrap()
        .set_target(git2::Oid::from_str(&base).unwrap(), "fixture rewind")
        .unwrap();
    let rewound = review_git::snapshot(&request, Some(baseline)).unwrap();
    assert_eq!(rewound.baseline_status, "diverged");
    assert!(!rewound.can_mark_reviewed);
}

#[test]
fn baseline_persistence_is_scoped_and_compare_and_swap_guarded() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    review_store::initialize(&conn).unwrap();
    let first = ReviewBaseline {
        identity: "physical-repo".into(),
        head: "commit-a".into(),
    };
    review_store::save(&mut conn, "repo", "main", None, &first, || Ok(())).unwrap();
    assert_eq!(
        review_store::load(&conn, "repo", "main").unwrap(),
        Some(first.clone())
    );
    assert!(review_store::load(&conn, "repo", "other-branch")
        .unwrap()
        .is_none());
    assert!(review_store::load(&conn, "other-worktree", "main")
        .unwrap()
        .is_none());
    let next = ReviewBaseline {
        identity: first.identity.clone(),
        head: "commit-b".into(),
    };
    assert!(review_store::save(&mut conn, "repo", "main", None, &next, || Ok(())).is_err());
    review_store::save(&mut conn, "repo", "main", Some(&first), &next, || Ok(())).unwrap();
}

#[test]
fn clipboard_batch_is_bounded_and_rejects_files_outside_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let base = commit(&repo, "large.txt", "before\n");
    let head = commit(&repo, "large.txt", &"x".repeat(50 * 1024));
    let snapshot = review_git::snapshot(
        &ReviewRequest::Range {
            repo_path: dir.path().to_string_lossy().into(),
            base,
            head,
        },
        None,
    )
    .unwrap();
    let id = snapshot.files[0].id.clone();
    let result = crate::review_copy::patches(&snapshot, &[id.clone()]).unwrap();
    assert!(result[&id].truncated);
    assert_eq!(result[&id].reason.as_deref(), Some("clipboard_byte_limit"));
    assert!(result[&id].text.is_empty());
    assert!(crate::review_copy::patches(&snapshot, &["untracked:outside".into()]).is_err());
    assert!(crate::review_copy::patches(&snapshot, &vec![id; 33]).is_err());
}

#[test]
fn a_partial_or_empty_range_cannot_silently_advance_the_saved_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let path = dir.path().to_string_lossy().to_string();
    let a = commit(&repo, "start.md", "start\n");
    let b = commit(&repo, "billing.ts", "refund\n");
    let c = commit(&repo, "badge.ts", "badge\n");
    let baseline = ReviewBaseline {
        identity: crate::review_worktree::identity(dir.path()).unwrap(),
        head: a.clone(),
    };
    let range = |base: &str, head: &str| {
        review_git::snapshot(
            &ReviewRequest::Range {
                repo_path: path.clone(),
                base: base.into(),
                head: head.into(),
            },
            Some(baseline.clone()),
        )
        .unwrap()
    };
    let narrow = range(&b, &c);
    assert_eq!(narrow.files.len(), 1);
    assert!(!narrow.can_mark_reviewed);
    assert!(!range(&c, &c).can_mark_reviewed);
    assert!(!range(&a, &b).can_mark_reviewed);
    assert!(range(&a, &c).can_mark_reviewed);
    assert!(narrow.can_reset_baseline);
    assert!(!range(&c, &c).can_reset_baseline);
    assert!(!range(&a, &b).can_reset_baseline);

    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    review_store::initialize(&conn).unwrap();
    review_store::save(&mut conn, &path, &narrow.branch, None, &baseline, || Ok(())).unwrap();
    assert!(mark(&mut conn, &narrow, None).is_err());
    assert!(mark(&mut conn, &narrow, Some(&b)).is_err());
    assert_eq!(
        review_store::load(&conn, &path, &narrow.branch).unwrap(),
        Some(baseline.clone())
    );
    mark(&mut conn, &narrow, Some(&a)).unwrap();
    assert_eq!(
        review_store::load(&conn, &path, &narrow.branch)
            .unwrap()
            .unwrap()
            .head,
        c
    );
    assert!(mark(&mut conn, &narrow, Some(&a)).is_err());
    assert!(mark(&mut conn, &range(&a, &c), None).is_err());
}

#[test]
fn an_unselected_large_file_does_not_block_other_changes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    commit(&repo, "panel.ts", "before\n");
    std::fs::write(dir.path().join("panel.ts"), "after\n").unwrap();
    let large = std::fs::File::create(dir.path().join("capture.bin")).unwrap();
    large.set_len(256 * 1024 * 1024 + 1).unwrap();
    let s = review_git::snapshot(
        &ReviewRequest::Worktree {
            repo_path: dir.path().to_string_lossy().into(),
        },
        None,
    )
    .unwrap();
    assert_eq!(s.files.len(), 2);
    let patches = crate::review_copy::patches(&s, &["unstaged:panel.ts".into()]).unwrap();
    assert!(patches["unstaged:panel.ts"].text.contains("+after"));
    assert!(review_git::patch(&s, "untracked:capture.bin", 3).is_err());
}

#[test]
fn stat_only_index_refresh_preserves_review_but_staging_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    commit(&repo, "steady.txt", "steady\n");
    commit(&repo, "panel.ts", "before\n");
    std::fs::write(dir.path().join("panel.ts"), "after\n").unwrap();
    let s = review_git::snapshot(
        &ReviewRequest::Worktree {
            repo_path: dir.path().to_string_lossy().into(),
        },
        None,
    )
    .unwrap();
    let index_path = repo.path().join("index");
    let original = std::fs::read(&index_path).unwrap();
    let mut index = repo.index().unwrap();
    let mut steady = index.get_path(Path::new("steady.txt"), 0).unwrap();
    steady.mtime = git2::IndexTime::new(123, 0);
    index.add(&steady).unwrap();
    index.write().unwrap();
    assert_ne!(std::fs::read(&index_path).unwrap(), original);
    assert!(review_git::validate(&s).is_ok());
    index.add_path(Path::new("panel.ts")).unwrap();
    index.write().unwrap();
    assert!(review_git::validate(&s).is_err());
}

#[test]
fn opening_an_untracked_file_pins_only_its_literal_path_and_detects_same_stat_edits() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    commit(&repo, ".gitignore", "*.tmp\n");
    let path = dir.path().join("raw[1].txt");
    std::fs::write(&path, "good\n").unwrap();
    std::fs::write(dir.path().join("raw1.txt"), "sibling\n").unwrap();
    std::fs::write(dir.path().join("not-shown.tmp"), "ignored\n").unwrap();
    let s = review_git::snapshot(
        &ReviewRequest::Worktree {
            repo_path: dir.path().to_string_lossy().into(),
        },
        None,
    )
    .unwrap();
    assert_eq!(s.files.len(), 2);
    assert!(s
        .files
        .iter()
        .all(|f| f.untracked_state == Some("deferred") && f.pin.as_ref().unwrap().get().is_none()));
    let id = "untracked:raw[1].txt";
    let file = review_git::prepare_untracked(&s.clone(), id).unwrap();
    assert_eq!(file.file.insertions, 1);
    assert!(s
        .find_file("untracked:raw1.txt")
        .unwrap()
        .pin
        .as_ref()
        .unwrap()
        .get()
        .is_none());
    let p = review_git::patch(&s, id, 3).unwrap();
    assert!(p.text.contains("+good"));
    assert!(!p.text.contains("sibling"));
    assert!(p.new_revision.contains("/blob@"));
    let old = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "evil\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(review_git::patch(&s, id, 3).is_err());
    assert!(crate::review_copy::patches(&s, &[id.into()]).is_err());
    assert!(review_git::prepare_untracked(&s, "untracked:not-shown.tmp").is_err());
}

#[test]
fn context_validates_selected_metadata_beyond_patch_limits_and_keeps_binary_files_lazy() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    commit(&repo, "start.txt", "initial\n");
    for i in 0..33 {
        std::fs::write(dir.path().join(format!("asset-{i}.png")), b"binary").unwrap();
    }
    let long = dir.path().join("long.txt");
    std::fs::write(&long, "a\n".repeat(1201)).unwrap();
    let mut s = review_git::snapshot(
        &ReviewRequest::Worktree {
            repo_path: dir.path().to_string_lossy().into(),
        },
        None,
    )
    .unwrap();
    let ids: Vec<_> = s.files.iter().map(|f| f.id.clone()).collect();
    assert_eq!(ids.len(), 34);
    assert!(crate::review_copy::patches(&s, &ids).is_err());
    let long_id = "untracked:long.txt";
    let long_entry = review_git::prepare_untracked(&s, long_id).unwrap();
    assert_eq!(long_entry.file.insertions, 1201);
    review_git::validate_context(&s, &ids).unwrap();
    assert!(s
        .files
        .iter()
        .filter(|f| f.file.path.ends_with(".png"))
        .all(|f| f.file.is_binary && f.pin.as_ref().unwrap().get().is_none()));
    assert!(review_git::validate_context(&s, &["untracked:missing.txt".into()]).is_err());
    let mtime = std::fs::metadata(&long).unwrap().modified().unwrap();
    std::fs::write(&long, "b\n".repeat(1201)).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&long)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    // An edit with unchanged size and mtime matters only to a pinned selection.
    review_git::validate_context(&s, &["untracked:asset-0.png".into()]).unwrap();
    assert!(review_git::validate_context(&s, &ids).is_err());
    s.untracked_budget = 1;
    assert!(crate::review_worktree::verify_selection(None, &s, &ids).is_err());
}

#[test]
fn same_head_in_a_new_clone_requires_explicit_rebinding() {
    let dir = tempfile::tempdir().unwrap();
    let active = dir.path().join("active");
    let repo = Repository::init(&active).unwrap();
    let base = commit(&repo, "a", "old\n");
    let head = commit(&repo, "a", "new\n");
    let path = active.to_string_lossy().into_owned();
    let since = ReviewRequest::SinceReviewed {
        repo_path: path.clone(),
    };
    let initial = review_git::snapshot(&since, None).unwrap();
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    review_store::initialize(&conn).unwrap();
    mark(&mut conn, &initial, None).unwrap();
    let load = |db: &rusqlite::Connection| review_store::load(db, &path, &initial.branch).unwrap();
    let old = load(&conn).unwrap();
    let replacement = dir.path().join("replacement");
    drop(Repository::clone(&path, &replacement).unwrap());
    drop(repo);
    std::fs::rename(&active, dir.path().join("previous")).unwrap();
    std::fs::rename(&replacement, &active).unwrap();
    let changed = review_git::snapshot(&since, load(&conn)).unwrap();
    assert_eq!(changed.baseline_status, "repository_changed");
    assert!(!changed.can_mark_reviewed && changed.can_reset_baseline);
    let empty = review_git::snapshot(
        &ReviewRequest::Range {
            repo_path: path.clone(),
            base: head.clone(),
            head: "HEAD".into(),
        },
        load(&conn),
    )
    .unwrap();
    assert!(!empty.can_mark_reviewed && !empty.can_reset_baseline);
    let explicit = review_git::snapshot(
        &ReviewRequest::Range {
            repo_path: path.clone(),
            base,
            head: "HEAD".into(),
        },
        load(&conn),
    )
    .unwrap();
    assert_eq!(explicit.branch, initial.branch);
    assert_eq!(explicit.head, Some(old.head.clone()));
    assert!(!explicit.can_mark_reviewed);
    assert!(explicit.can_reset_baseline);
    assert!(mark(&mut conn, &explicit, None).is_err());
    assert_eq!(load(&conn), Some(old));
    mark(&mut conn, &explicit, Some(&head)).unwrap();
    assert_eq!(load(&conn).unwrap().identity, explicit.identity);
    assert_eq!(
        review_git::snapshot(&since, load(&conn))
            .unwrap()
            .baseline_status,
        "ready"
    );
    assert!(mark(&mut conn, &explicit, Some(&head)).is_err());
}

#[test]
fn recheck_head_after_waiting_for_the_review_database_writer() {
    use std::sync::{mpsc, OnceLock};
    use std::time::Duration;
    static BLOCKED: OnceLock<mpsc::Sender<()>> = OnceLock::new();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repo");
    let repo = Repository::init(&path).unwrap();
    commit(&repo, "a", "old\n");
    let since = ReviewRequest::SinceReviewed {
        repo_path: path.to_string_lossy().into_owned(),
    };
    let first = review_git::snapshot(&since, None).unwrap();
    let db = dir.path().join("review.sqlite");
    let mut writer = rusqlite::Connection::open(&db).unwrap();
    review_store::initialize(&writer).unwrap();
    mark(&mut writer, &first, None).unwrap();
    let load = |db: &rusqlite::Connection| {
        review_store::load(db, &first.repo_path, &first.branch).unwrap()
    };
    let old = load(&writer);
    commit(&repo, "a", "next\n");
    let next = review_git::snapshot(&since, old.clone()).unwrap();
    let other = rusqlite::Connection::open(&db).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (tx, rx) = mpsc::channel();
    BLOCKED.set(tx).unwrap();
    writer
        .busy_handler(Some(|attempt| {
            if attempt == 0 {
                let _ = BLOCKED.get().unwrap().send(());
            }
            std::thread::sleep(Duration::from_millis(5));
            attempt < 1000
        }))
        .unwrap();
    let waiting = std::thread::spawn(move || mark(&mut writer, &next, None));
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    commit(&repo, "a", "newer\n");
    other.execute_batch("ROLLBACK").unwrap();
    let err = waiting.join().unwrap().unwrap_err();
    assert!(err.to_string().contains("HEAD changed"), "{err}");
    assert_eq!(load(&other), old);
    let fresh = review_git::snapshot(&since, old).unwrap();
    let mut reopened = rusqlite::Connection::open(&db).unwrap();
    let denied = review_store::mark(&mut reopened, &fresh, None, || anyhow::bail!("excluded"));
    assert_eq!(denied.unwrap_err().to_string(), "excluded");
    assert_eq!(load(&other), fresh.baseline);
    reopened
        .execute_batch(
            "CREATE TEMP TRIGGER fail_after_update AFTER UPDATE ON reviewed_baselines
         BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
        )
        .unwrap();
    let write = mark(&mut reopened, &fresh, None);
    assert!(write
        .unwrap_err()
        .to_string()
        .contains("simulated write failure"));
    assert_eq!(load(&other), fresh.baseline);
    reopened
        .execute_batch("DROP TRIGGER fail_after_update")
        .unwrap();
    mark(&mut reopened, &fresh, None).unwrap();
    assert_eq!(load(&other).unwrap().head, fresh.head.unwrap());
}

#[test]
fn first_review_distinguishes_unborn_checkout_from_detached_and_unreadable_head() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let since = ReviewRequest::SinceReviewed {
        repo_path: dir.path().to_string_lossy().into_owned(),
    };
    let unborn = review_git::snapshot(&since, None).unwrap();
    assert_eq!(unborn.baseline_status, "unborn");
    assert!(unborn.head.is_none() && unborn.files.is_empty());
    assert!(!unborn.can_mark_reviewed && !unborn.can_reset_baseline);

    let head = commit(&repo, "readme", "first");
    let entry = review_git::snapshot(&since, None).unwrap();
    assert!(entry.base.is_none() && entry.can_mark_reviewed);
    repo.set_head_detached(git2::Oid::from_str(&head).unwrap())
        .unwrap();
    let detached = review_git::snapshot(&since, None).unwrap();
    assert_eq!(detached.baseline_status, "detached");
    assert!(!detached.can_mark_reviewed && !detached.can_reset_baseline);
    assert!(review_git::validate(&entry).is_err());
    std::fs::write(repo.path().join("HEAD"), "not a revision\n").unwrap();
    assert!(review_git::snapshot(&since, None).is_err());
}

#[test]
fn latest_is_pinned_and_read_only_including_root_and_first_parent_of_merge() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    let latest = |head: &str| {
        review_git::snapshot(
            &ReviewRequest::Latest {
                repo_path: path.clone(),
                head: head.to_owned(),
            },
            None,
        )
    };
    let root = commit(&repo, "file", "line one\n");
    let snapshot = latest(&root).unwrap();
    assert!(snapshot.base.is_none());
    assert_eq!(snapshot.head.as_ref(), Some(&root));
    assert_eq!(snapshot.files.len(), 1);
    assert!(review_git::patch(&snapshot, &snapshot.files[0].id, 3)
        .unwrap()
        .text
        .contains("+line one"));
    assert!(!snapshot.can_mark_reviewed && !snapshot.can_reset_baseline);
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    review_store::initialize(&db).unwrap();
    assert!(mark(&mut db, &snapshot, None).is_err());
    let first_parent = commit(&repo, "file", "line two\n");
    assert!(latest(&root).is_err());
    assert!(review_git::validate(&snapshot).is_err());
    let left = repo
        .find_commit(git2::Oid::from_str(&first_parent).unwrap())
        .unwrap();
    let right = repo
        .find_commit(git2::Oid::from_str(&root).unwrap())
        .unwrap();
    let sig = Signature::now("test", "test@example.com").unwrap();
    let merged = repo
        .commit(
            Some("HEAD"),
            &sig,
            &sig,
            "merge example",
            &right.tree().unwrap(),
            &[&left, &right],
        )
        .unwrap()
        .to_string();
    let merge = latest(&merged).unwrap();
    assert_eq!(merge.base.as_ref(), Some(&first_parent));
    assert_eq!(merge.parent_count, 2);
    assert_eq!(merge.subject, "merge example");
    let patch = review_git::patch(&merge, &merge.files[0].id, 3).unwrap();
    assert!(patch.text.contains("-line two"));
    assert!(patch.text.contains("+line one"));
    assert!(mark(&mut db, &merge, None).is_err());
    assert!(review_store::load(&db, &path, &merge.branch)
        .unwrap()
        .is_none());
}

#[test]
fn first_confirmation_refuses_head_or_baseline_changes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let request = ReviewRequest::SinceReviewed {
        repo_path: dir.path().to_string_lossy().into_owned(),
    };
    let original = commit(&repo, "file", "hello");
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    review_store::initialize(&db).unwrap();
    let old = review_git::snapshot(&request, None).unwrap();
    commit(&repo, "file", "new");
    assert!(mark(&mut db, &old, None).is_err());
    let fresh = review_git::snapshot(&request, None).unwrap();
    let other = ReviewBaseline {
        identity: fresh.identity.clone(),
        head: original,
    };
    review_store::save(
        &mut db,
        &fresh.repo_path,
        &fresh.branch,
        None,
        &other,
        || Ok(()),
    )
    .unwrap();
    assert!(mark(&mut db, &fresh, None).is_err());
    assert_eq!(
        review_store::load(&db, &fresh.repo_path, &fresh.branch).unwrap(),
        Some(other)
    );
}
