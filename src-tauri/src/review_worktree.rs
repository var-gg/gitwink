//! Read-only worktree inventory. Tracked content is captured at snapshot time.
//! Untracked entries start as metadata and are pinned only on explicit access.
use crate::{
    git_diff::{self, ChangedFile},
    review_types::{ReviewFile, ReviewSnapshot},
};
use anyhow::{bail, Context, Result};
use git2::{Diff, DiffOptions, ObjectType, Oid, Repository, StatusOptions};
use std::{collections::BTreeSet, fs, path::Path};

const MAX_FINGERPRINT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_FILES: usize = 10_000;

pub struct Inventory {
    pub fingerprint: String,
    pub remaining: u64,
    untracked: Vec<ReviewFile>,
}

// Index stat cache, extensions, padding and checksums can change on a read-only
// 'git status'. Compare path bytes, blob, mode, stage and persisted Git flags.
fn logical_index(repo: &Repository) -> Result<Oid> {
    let mut index = repo.index()?;
    index.read(true)?;
    if index.has_conflicts() {
        bail!("The index contains conflicts. Resolve them before opening a worktree review.");
    }
    let mut bytes = Vec::new();
    for entry in index.iter() {
        bytes.extend_from_slice(&(entry.path.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&entry.path);
        bytes.extend_from_slice(entry.id.as_bytes());
        bytes.extend_from_slice(&entry.mode.to_le_bytes());
        bytes.extend_from_slice(
            &(entry.flags & (0x3000 | git2::IndexEntryFlag::VALID.bits())).to_le_bytes(),
        );
        let persisted = git2::IndexEntryExtendedFlag::INTENT_TO_ADD
            | git2::IndexEntryExtendedFlag::SKIP_WORKTREE;
        bytes.extend_from_slice(&(entry.flags_extended & persisted.bits()).to_le_bytes());
    }
    Ok(Oid::hash_object(ObjectType::Blob, &bytes)?)
}

fn permissions(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        u32::from(meta.permissions().readonly())
    }
}

fn content_id(path: &Path, meta: &fs::Metadata) -> Result<String> {
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        return Ok(
            Oid::hash_object(ObjectType::Blob, target.as_os_str().as_encoded_bytes())?.to_string(),
        );
    }
    if meta.is_file() {
        return Ok(Oid::hash_file(ObjectType::Blob, path)?.to_string());
    }
    // Submodule contents aren't part of a parent repository review.
    let head = Repository::open(path)
        .ok()
        .and_then(|r| r.head().ok()?.target());
    Ok(format!("directory:{head:?}"))
}

pub fn inventory(repo: &Repository) -> Result<Inventory> {
    let root = repo.workdir().context("A working tree is required")?;
    let mut parts = vec![logical_index(repo)?.to_string()];
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .update_index(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    if statuses.len() > MAX_FILES {
        bail!("Current changes exceed the 10,000-file review limit");
    }
    let mut paths = BTreeSet::new();
    let mut pending = BTreeSet::new();
    for entry in statuses.iter() {
        parts.push(format!("status:{}", entry.status().bits()));
        if entry.status().contains(git2::Status::WT_NEW) {
            let path = entry
                .index_to_workdir()
                .and_then(|d| d.new_file().path())
                .context("Missing untracked file path")?
                .to_owned();
            pending.insert(path.clone());
            paths.insert(path);
            continue;
        }
        for delta in [entry.head_to_index(), entry.index_to_workdir()]
            .into_iter()
            .flatten()
        {
            for file in [delta.old_file(), delta.new_file()] {
                if let Some(path) = file.path() {
                    paths.insert(path.to_path_buf());
                }
            }
        }
    }
    let mut remaining = MAX_FINGERPRINT_BYTES;
    let mut untracked = Vec::new();
    for path in paths {
        let full = root.join(&path);
        let name = path.to_string_lossy().into_owned();
        parts.push(name.clone());
        match fs::symlink_metadata(&full) {
            Ok(meta) if pending.contains(&path) => {
                parts.push(format!(
                    "pending:{}:{}:{:?}:{:?}",
                    meta.len(),
                    permissions(&meta),
                    meta.modified().ok(),
                    meta.file_type()
                ));
                let binary = meta.is_dir() || git_diff::classify_binary(&name, false);
                untracked.push(ReviewFile::untracked(ChangedFile {
                    path: name,
                    old_path: None,
                    status: "new".into(),
                    insertions: 0,
                    deletions: 0,
                    is_binary: binary,
                    old_size: None,
                    new_size: Some(meta.len()),
                }));
            }
            Ok(meta) => {
                if meta.is_file() {
                    remaining = remaining
                        .checked_sub(meta.len())
                        .context("Current changes exceed the 256 MiB review snapshot limit")?;
                }
                parts.push(format!(
                    "{}:{}:{}",
                    meta.len(),
                    permissions(&meta),
                    content_id(&full, &meta)?
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => parts.push("absent".into()),
            Err(e) => return Err(e.into()),
        }
    }
    for entry in &mut untracked {
        if entry.file.new_size.unwrap_or(0) > remaining {
            entry.untracked_state = Some("size_limit");
        }
    }
    let fingerprint = Oid::hash_object(ObjectType::Blob, &serde_json::to_vec(&parts)?)?.to_string();
    Ok(Inventory {
        fingerprint,
        remaining,
        untracked,
    })
}

pub fn diff<'a>(
    repo: &'a Repository,
    group: &str,
    context: u32,
    force_text: bool,
) -> Result<Diff<'a>> {
    let index = repo.index()?;
    if index.has_conflicts() {
        bail!("The index contains conflicts. Resolve them before opening a worktree review.");
    }
    let mut opts = DiffOptions::new();
    opts.context_lines(context.min(25))
        .include_typechange(true)
        .force_text(force_text);
    if group == "staged" {
        let tree = repo.head().ok().and_then(|head| head.peel_to_tree().ok());
        let mut diff = repo.diff_tree_to_index(tree.as_ref(), Some(&index), Some(&mut opts))?;
        diff.find_similar(Some(git2::DiffFindOptions::new().renames(true)))?;
        Ok(diff)
    } else {
        // Untracked files have their own literal-path comparison on demand.
        Ok(repo.diff_index_to_workdir(Some(&index), Some(&mut opts))?)
    }
}

pub fn files(repo: &Repository, inventory: &mut Inventory) -> Result<Vec<ReviewFile>> {
    let mut result = Vec::new();
    for group in ["staged", "unstaged"] {
        let diff = diff(repo, group, 3, false)?;
        for file in git_diff::describe_diff(repo, &diff)? {
            result.push(ReviewFile::tracked(group, file));
        }
    }
    result.append(&mut inventory.untracked);
    if result.len() > MAX_FILES {
        bail!("Current changes exceed the 10,000-file review limit");
    }
    Ok(result)
}

pub fn untracked_diff<'a>(
    repo: &'a Repository,
    path: &str,
    context: u32,
    force_text: bool,
) -> Result<Diff<'a>> {
    let mut opts = DiffOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true)
        .disable_pathspec_match(true)
        .pathspec(path)
        .context_lines(context.min(25))
        .force_text(force_text);
    let diff = repo.diff_index_to_workdir(None, Some(&mut opts))?;
    let delta = diff
        .get_delta(0)
        .context("Untracked file unavailable. Refresh the review.")?;
    if diff.deltas().len() != 1
        || delta.status() != git2::Delta::Untracked
        || delta.new_file().path() != Some(Path::new(path))
    {
        bail!("Untracked path changed. Refresh the review.");
    }
    Ok(diff)
}

/// Pins only metadata and the content ID. The snapshot is shared across IPC
/// calls, so opening a file and later copying it must observe the same bytes.
pub fn pin<'a>(repo: &Repository, entry: &'a ReviewFile) -> Result<&'a (String, ChangedFile)> {
    let pin = entry.pin.as_ref().context("Expected an untracked file")?;
    if entry.untracked_state == Some("size_limit") {
        bail!("Untracked file exceeds the remaining 256 MiB review budget");
    }
    let path = repo
        .workdir()
        .context("No worktree")?
        .join(&entry.file.path);
    let meta = fs::symlink_metadata(&path)?;
    if Some(meta.len()) != entry.file.new_size || (!meta.is_file() && !meta.is_symlink()) {
        bail!("Untracked file changed. Refresh the review.");
    }
    let id = content_id(&path, &meta)?;
    if pin.get().is_none() {
        let diff = untracked_diff(repo, &entry.file.path, 3, false)?;
        let file = git_diff::describe_diff(repo, &diff)?
            .pop()
            .context("Untracked file disappeared")?;
        // Another request can win the race. Compare its result below.
        let _ = pin.set((id.clone(), file));
    }
    let fixed = pin.get().context("Could not pin untracked file")?;
    if fixed.0 != id {
        bail!("Untracked content changed. Refresh the review.");
    }
    Ok(fixed)
}

/// The aggregate bound applies to the selected payload, not unrelated files.
pub fn verify_selection(
    repo: Option<&Repository>,
    snapshot: &ReviewSnapshot,
    ids: &[String],
) -> Result<()> {
    let mut left = snapshot.untracked_budget;
    let mut selected: BTreeSet<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|s| s.starts_with("untracked:"))
        .collect();
    if selected.is_empty() {
        return Ok(());
    }
    let mut to_check = Vec::new();
    for entry in &snapshot.files {
        if !selected.remove(entry.id.as_str()) {
            continue;
        }
        if entry.untracked_state == Some("size_limit") {
            bail!("Untracked file exceeds the remaining 256 MiB review budget");
        }
        // A known binary/directory was never opened as text. Its only
        // exposed data is already protected by the inventory fingerprint.
        if entry.file.is_binary {
            continue;
        }
        left = left
            .checked_sub(entry.file.new_size.unwrap_or(0))
            .context("Selection exceeds the 256 MiB review snapshot limit")?;
        to_check.push(entry);
    }
    if !selected.is_empty() {
        bail!("File is not in this snapshot");
    }
    if let Some(repo) = repo {
        for entry in to_check {
            pin(repo, entry)?;
        }
    }
    Ok(())
}

pub fn identity(path: &Path) -> Result<String> {
    crate::git::repo_storage_identity(path)
}
