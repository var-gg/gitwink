use crate::{git_diff, review_types::*, review_worktree};
use anyhow::{bail, Context, Result};
use git2::Repository;
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

/// Read only the checked-out ref and commit header. A broken ref must not
/// be treated as a new, empty repository or as a writable branch.
#[derive(Debug, PartialEq)]
pub(crate) struct Checkout {
    pub branch: String,
    pub head: Option<String>,
    pub subject: String,
    pub parent_count: usize,
    pub timestamp: i64,
}

pub(crate) fn checkout(repo: &Repository) -> Result<Checkout> {
    let reference = match repo.head() {
        Ok(reference) => reference,
        Err(error) if error.code() == git2::ErrorCode::UnbornBranch => {
            let head = repo.find_reference("HEAD")?;
            let branch = head
                .symbolic_target()
                .filter(|r| r.starts_with("refs/heads/"))
                .context("Invalid unborn HEAD")?;
            return Ok(Checkout {
                branch: branch.to_owned(),
                head: None,
                subject: String::new(),
                parent_count: 0,
                timestamp: 0,
            });
        }
        Err(error) => return Err(error.into()),
    };
    let branch = if repo.head_detached()? {
        "detached HEAD"
    } else {
        reference
            .name()
            .filter(|r| r.starts_with("refs/heads/"))
            .context("HEAD does not refer to a readable local branch")?
    };
    let commit = reference.peel_to_commit()?;
    Ok(Checkout {
        branch: branch.to_owned(),
        head: Some(commit.id().to_string()),
        subject: commit
            .summary()
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect(),
        parent_count: commit.parent_count(),
        timestamp: commit.time().seconds(),
    })
}

pub(crate) fn baseline_status(
    repo: &Repository,
    current: &Checkout,
    identity: &str,
    baseline: Option<&ReviewBaseline>,
) -> Result<&'static str> {
    let Some(head) = current.head.as_deref() else {
        return Ok("unborn");
    };
    if !current.branch.starts_with("refs/heads/") {
        return Ok("detached");
    }
    let Some(old) = baseline else {
        return Ok("missing");
    };
    if old.identity != identity {
        return Ok("repository_changed");
    }
    if old.head == head {
        return Ok("ready");
    }
    let Ok(base) = git2::Oid::from_str(&old.head) else {
        return Ok("missing_commit");
    };
    if let Err(error) = repo.find_commit(base) {
        return if error.code() == git2::ErrorCode::NotFound {
            Ok("missing_commit")
        } else {
            Err(error.into())
        };
    }
    if repo.graph_descendant_of(git2::Oid::from_str(head)?, base)? {
        Ok("ready")
    } else {
        Ok("diverged")
    }
}

pub fn resolve(repo: &Repository, revision: &str) -> Result<String> {
    if revision.is_empty() || revision.len() > 512 {
        bail!("Enter a commit revision of at most 512 bytes");
    }
    Ok(repo
        .revparse_single(revision)?
        .peel_to_commit()?
        .id()
        .to_string())
}

pub fn snapshot(
    request: &ReviewRequest,
    baseline: Option<ReviewBaseline>,
) -> Result<ReviewSnapshot> {
    let path = Path::new(request.repo_path());
    let repo = Repository::open(path)?;
    let identity = review_worktree::identity(path)?;
    let current = checkout(&repo)?;
    let live_head = current.head.clone();
    let baseline_status =
        baseline_status(&repo, &current, &identity, baseline.as_ref())?.to_string();
    let routed;
    let mut stale_target = false;
    let request = if let ReviewRequest::FromQueue {
        repo_path,
        target,
        worktree,
    } = request
    {
        stale_target = target.branch != current.branch
            || target.head != live_head
            || target.identity != identity
            || target.baseline != baseline;
        let repo_path = repo_path.clone();
        routed = if *worktree {
            ReviewRequest::Worktree { repo_path }
        } else {
            ReviewRequest::SinceReviewed { repo_path }
        };
        &routed
    } else {
        request
    };
    let mut untracked_budget = 0;
    let (mode, base, selected_head, fingerprint, files) = match request {
        _ if stale_target => ("targetChanged", None, live_head.clone(), None, Vec::new()),
        ReviewRequest::Worktree { .. } => {
            let mut before = review_worktree::inventory(&repo)?;
            untracked_budget = before.remaining;
            let files = review_worktree::files(&repo, &mut before)?;
            if before.fingerprint != review_worktree::inventory(&repo)?.fingerprint {
                bail!("Working tree changed while reading. Refresh the review.");
            }
            (
                "worktree",
                live_head.clone(),
                live_head.clone(),
                Some(before.fingerprint),
                files,
            )
        }
        ReviewRequest::SinceReviewed { .. }
            if baseline_status != "ready"
                || baseline.as_ref().map(|b| &b.head) == live_head.as_ref() =>
        {
            // A first visit is a decision, not a HEAD-to-HEAD comparison.
            let base = baseline.as_ref().map(|b| b.head.clone());
            ("sinceReviewed", base, live_head.clone(), None, Vec::new())
        }
        _ => {
            let (mode, base, selected_head) = match request {
                ReviewRequest::Range { base, head, .. } => {
                    ("range", Some(resolve(&repo, base)?), resolve(&repo, head)?)
                }
                ReviewRequest::Latest { head, .. } => {
                    if live_head.as_ref() != Some(head) {
                        bail!("HEAD changed. Refresh and choose the latest commit again.");
                    }
                    let commit = repo.find_commit(git2::Oid::from_str(head)?)?;
                    // A missing parent in a shallow clone isn't an empty tree.
                    let base = if current.parent_count == 0 {
                        None
                    } else {
                        Some(commit.parent_id(0)?.to_string())
                    };
                    ("latest", base, head.clone())
                }
                ReviewRequest::SinceReviewed { .. } => (
                    "sinceReviewed",
                    Some(
                        baseline
                            .as_ref()
                            .context("Missing saved point")?
                            .head
                            .clone(),
                    ),
                    live_head.clone().context("Missing HEAD")?,
                ),
                ReviewRequest::Worktree { .. } | ReviewRequest::FromQueue { .. } => unreachable!(),
            };
            let diff = git_diff::tree_diff(&repo, base.as_deref(), &selected_head, 3, false)?;
            let files = git_diff::describe_diff(&repo, &diff)?
                .into_iter()
                .map(|file| ReviewFile::tracked("range", file))
                .collect::<Vec<_>>();
            if files.len() > 10_000 {
                bail!("Range exceeds the 10,000-file review limit");
            }
            (mode, base, Some(selected_head), None, files)
        }
    };
    if checkout(&repo)? != current || review_worktree::identity(path)? != identity {
        bail!("Repository changed while reading. Refresh the review.");
    }
    // Only a complete comparison from the saved point can acknowledge work.
    // A different range can replace that point only as a separate, explicit action.
    let at_head = selected_head.is_some()
        && selected_head == live_head
        && current.branch.starts_with("refs/heads/");
    let can_mark_reviewed = at_head
        && match mode {
            "sinceReviewed" => {
                baseline_status == "missing"
                    || (baseline_status == "ready" && base != selected_head)
            }
            "range" => {
                base != selected_head
                    && (baseline_status == "missing"
                        || (baseline_status == "ready"
                            && baseline.as_ref().map(|b| &b.head) == base.as_ref()))
            }
            _ => false,
        };
    // Re-cloning into the same path can keep the exact branch and HEAD.
    // Rebinding that identity must be explicit, including in a one-commit
    // repository that has no earlier revision to compare. A user-entered
    // empty range never offers a write.
    let same_baseline_head = baseline.as_ref().map(|b| &b.head) == selected_head.as_ref();
    let reconnect = baseline_status == "repository_changed" && same_baseline_head;
    let can_reset_baseline = at_head
        && baseline.is_some()
        && !can_mark_reviewed
        && ((mode == "range" && base != selected_head && (!same_baseline_head || reconnect))
            || (mode == "sinceReviewed" && reconnect));
    Ok(ReviewSnapshot {
        id: crate::control::parser::new_request_id(),
        repo_path: request.repo_path().into(),
        repo_name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        branch: current.branch,
        subject: current.subject,
        parent_count: current.parent_count,
        identity,
        mode: mode.into(),
        base,
        head: selected_head,
        live_head,
        baseline,
        baseline_status,
        fingerprint,
        created_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        files,
        can_mark_reviewed,
        can_reset_baseline,
        untracked_budget,
    })
}

pub fn validate(snapshot: &ReviewSnapshot) -> Result<Repository> {
    let path = Path::new(&snapshot.repo_path);
    let repo = Repository::open(path)?;
    let current = checkout(&repo)?;
    if review_worktree::identity(path)? != snapshot.identity
        || current.branch != snapshot.branch
        || current.head != snapshot.live_head
    {
        bail!("Repository or HEAD changed. Refresh the review.");
    }
    if let Some(expected) = &snapshot.fingerprint {
        if &review_worktree::inventory(&repo)?.fingerprint != expected {
            bail!("Working tree or index changed. Refresh the review.");
        }
    }
    Ok(repo)
}

pub fn prepare_untracked(snapshot: &ReviewSnapshot, file_id: &str) -> Result<ReviewFile> {
    let repo = validate(snapshot)?;
    let entry = snapshot.find_file(file_id)?;
    let (_, file) = review_worktree::pin(&repo, entry)?;
    let result = ReviewFile {
        file: file.clone(),
        untracked_state: None,
        ..entry.clone()
    };
    let after = validate(snapshot)?;
    review_worktree::pin(&after, entry)?;
    Ok(result)
}

pub fn validate_selection(snapshot: &ReviewSnapshot, ids: &[String]) -> Result<()> {
    let repo = validate(snapshot)?;
    review_worktree::verify_selection(Some(&repo), snapshot, ids)
}

/// The 32-patch limit applies to batch generation. File descriptions can
/// include any selection from this (already bounded) snapshot.
pub fn validate_context(snapshot: &ReviewSnapshot, ids: &[String]) -> Result<()> {
    if ids.len() > snapshot.files.len() {
        bail!("Selection exceeds the snapshot file count");
    }
    validate_selection(snapshot, ids)
}

pub fn patch(
    snapshot: &ReviewSnapshot,
    file_id: &str,
    context: u32,
) -> Result<git_diff::FilePatch> {
    let repo = validate(snapshot)?;
    let result = PatchReader::new(&repo, snapshot, context).read(file_id)?;
    if file_id.starts_with("untracked:") {
        validate_selection(snapshot, &[file_id.to_owned()])?;
    } else {
        validate(snapshot)?;
    }
    Ok(result)
}

/// One comparison per group for the lifetime of a validated request.
/// Never share a worktree diff across requests or retain patch bodies.
pub(crate) struct PatchReader<'r> {
    repo: &'r Repository,
    snapshot: &'r ReviewSnapshot,
    context: u32,
    diffs: std::collections::HashMap<&'r str, git2::Diff<'r>>,
}

impl<'r> PatchReader<'r> {
    pub fn new(repo: &'r Repository, snapshot: &'r ReviewSnapshot, context: u32) -> Self {
        Self {
            repo,
            snapshot,
            context,
            diffs: Default::default(),
        }
    }

    pub fn read(&mut self, file_id: &str) -> Result<git_diff::FilePatch> {
        let snapshot = self.snapshot;
        let file = snapshot.find_file(file_id)?;
        if file.group == "untracked" {
            let (content, info) = review_worktree::pin(self.repo, file)?;
            if info.is_binary {
                bail!("Binary content is listed as metadata in work review");
            }
            let diff = review_worktree::untracked_diff(self.repo, &info.path, self.context, true)?;
            let fp = snapshot
                .fingerprint
                .as_deref()
                .context("Missing worktree fingerprint")?;
            return git_diff::patch_for_path(
                &diff,
                &info.path,
                &format!("index@{fp}"),
                &format!("worktree@{fp}/blob@{content}"),
            );
        }
        if file.file.is_binary {
            bail!("Binary content is listed as metadata in work review");
        }
        let group = file.group.as_str();
        let head = snapshot.head.as_deref().unwrap_or("empty tree");
        let diff = match self.diffs.entry(group) {
            std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                // Resolve renames against the entire tree once, before literal path lookup.
                let diff = if snapshot.fingerprint.is_some() {
                    review_worktree::diff(self.repo, group, self.context, true)?
                } else {
                    git_diff::tree_diff(
                        self.repo,
                        snapshot.base.as_deref(),
                        snapshot.head.as_deref().context("Missing head")?,
                        self.context,
                        true,
                    )?
                };
                slot.insert(diff)
            }
        };
        let path = &file.file.path;
        match &snapshot.fingerprint {
            None => git_diff::patch_for_path(
                diff,
                path,
                snapshot.base.as_deref().unwrap_or("empty tree"),
                head,
            ),
            Some(fp) if group == "staged" => {
                git_diff::patch_for_path(diff, path, head, &format!("index@{fp}"))
            }
            Some(fp) => git_diff::patch_for_path(
                diff,
                path,
                &format!("index@{fp}"),
                &format!("worktree@{fp}"),
            ),
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewHistory {
    commits: Vec<HistoryItem>,
    truncated: bool,
}

#[derive(serde::Serialize)]
struct HistoryItem {
    hash: String,
    subject: String,
}

/// Commits can cancel each other out. Only inspect the intervening history
/// on request, keeping the normal queue and review paths independent of it.
pub fn history(snapshot: &ReviewSnapshot) -> Result<ReviewHistory> {
    if snapshot.mode != "sinceReviewed"
        || snapshot.baseline_status != "ready"
        || snapshot.base == snapshot.head
    {
        bail!("Open a review from the saved point first.");
    }
    let repo = validate(snapshot)?;
    let mut walk = repo.revwalk()?;
    walk.push(git2::Oid::from_str(
        snapshot.head.as_deref().context("Missing head")?,
    )?)?;
    walk.hide(git2::Oid::from_str(
        snapshot.base.as_deref().context("Missing baseline")?,
    )?)?;
    let mut commits = Vec::new();
    for id in walk.by_ref().take(100) {
        let commit = repo.find_commit(id?)?;
        commits.push(HistoryItem {
            hash: commit.id().to_string(),
            subject: commit
                .summary()
                .unwrap_or_default()
                .chars()
                .take(256)
                .collect(),
        });
    }
    let truncated = walk.next().transpose()?.is_some();
    validate(snapshot)?;
    Ok(ReviewHistory { commits, truncated })
}
