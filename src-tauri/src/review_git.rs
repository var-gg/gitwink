use crate::{git_diff, review_types::*, review_worktree};
use anyhow::{bail, Context, Result};
use git2::Repository;
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn head(repo: &Repository) -> Option<String> {
    repo.head()
        .ok()
        .and_then(|r| r.peel_to_commit().ok())
        .map(|c| c.id().to_string())
}
pub fn branch(repo: &Repository) -> String {
    repo.head()
        .ok()
        .filter(|r| r.is_branch())
        .and_then(|r| r.name().map(str::to_owned))
        .unwrap_or_else(|| {
            if repo.head_detached().unwrap_or(false) {
                "detached HEAD".into()
            } else {
                repo.find_reference("HEAD")
                    .ok()
                    .and_then(|r| r.symbolic_target().map(str::to_owned))
                    .unwrap_or_else(|| "HEAD".into())
            }
        })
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
    let live_head = head(&repo);
    let branch = branch(&repo);
    let baseline_status = match &baseline {
        None => "missing",
        Some(b) if b.identity != identity => "repository_changed",
        Some(b) if repo.find_commit(git2::Oid::from_str(&b.head)?).is_err() => "missing_commit",
        Some(b)
            if live_head.as_ref().is_none_or(|h| {
                h != &b.head
                    && !repo
                        .graph_descendant_of(
                            git2::Oid::from_str(h).unwrap(),
                            git2::Oid::from_str(&b.head).unwrap(),
                        )
                        .unwrap_or(false)
            }) =>
        {
            "diverged"
        }
        Some(_) => "ready",
    }
    .to_string();
    let mut untracked_budget = 0;
    let (mode, base, selected_head, fingerprint, files) = match request {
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
        _ => {
            let (base, selected_head) = match request {
                ReviewRequest::Range { base, head, .. } => {
                    (resolve(&repo, base)?, resolve(&repo, head)?)
                }
                _ => {
                    let h = live_head
                        .clone()
                        .context("No commits yet. Open current changes instead.")?;
                    let base = if baseline_status == "ready" {
                        baseline.as_ref().unwrap().head.clone()
                    } else {
                        h.clone()
                    };
                    (base, h)
                }
            };
            let diff = git_diff::tree_diff(&repo, Some(&base), &selected_head, 3, false)?;
            let files = git_diff::describe_diff(&repo, &diff)?
                .into_iter()
                .map(|file| ReviewFile::tracked("range", file))
                .collect::<Vec<_>>();
            if files.len() > 10_000 {
                bail!("Range exceeds the 10,000-file review limit");
            }
            (
                if matches!(request, ReviewRequest::Range { .. }) {
                    "range"
                } else {
                    "sinceReviewed"
                },
                Some(base),
                Some(selected_head),
                None,
                files,
            )
        }
    };
    if head(&repo) != live_head
        || self::branch(&repo) != branch
        || review_worktree::identity(path)? != identity
    {
        bail!("Repository changed while reading. Refresh the review.");
    }
    // Only a complete comparison from the saved point can acknowledge work.
    // A different range can replace that point only as a separate, explicit action.
    let at_head = selected_head.is_some() && selected_head == live_head;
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
        branch,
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
    if review_worktree::identity(path)? != snapshot.identity
        || branch(&repo) != snapshot.branch
        || head(&repo) != snapshot.live_head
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
