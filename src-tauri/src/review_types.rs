use crate::git_diff::ChangedFile;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ReviewRequest {
    SinceReviewed {
        repo_path: String,
    },
    Latest {
        repo_path: String,
        head: String,
    },
    Range {
        repo_path: String,
        base: String,
        head: String,
    },
    Worktree {
        repo_path: String,
    },
    FromQueue {
        repo_path: String,
        target: ReviewTarget,
        worktree: bool,
    },
}
impl ReviewRequest {
    pub fn repo_path(&self) -> &str {
        match self {
            Self::SinceReviewed { repo_path }
            | Self::Latest { repo_path, .. }
            | Self::FromQueue { repo_path, .. }
            | Self::Range { repo_path, .. }
            | Self::Worktree { repo_path } => repo_path,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewBaseline {
    pub identity: String,
    pub head: String,
}

/// A row describes the checkout the user actually chose. It's never proof
/// that a later snapshot is safe to acknowledge.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTarget {
    pub identity: String,
    pub branch: String,
    pub head: Option<String>,
    pub baseline: Option<ReviewBaseline>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    pub id: String,
    pub group: String,
    #[serde(flatten)]
    pub file: ChangedFile,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untracked_state: Option<&'static str>,
    #[serde(skip)]
    pub pin: Option<Arc<OnceLock<(String, ChangedFile)>>>,
}

impl ReviewFile {
    pub fn tracked(group: &str, file: ChangedFile) -> Self {
        Self {
            id: format!("{group}:{}", file.path),
            group: group.into(),
            file,
            untracked_state: None,
            pin: None,
        }
    }
    pub fn untracked(file: ChangedFile) -> Self {
        let mut entry = Self::tracked("untracked", file);
        if !entry.file.is_binary {
            entry.untracked_state = Some("deferred");
        }
        entry.pin = Some(Arc::default());
        entry
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSnapshot {
    pub id: String,
    pub repo_path: String,
    pub repo_name: String,
    pub branch: String,
    pub identity: String,
    pub mode: String,
    pub base: Option<String>,
    pub head: Option<String>,
    pub live_head: Option<String>,
    pub subject: String,
    pub parent_count: usize,
    pub baseline: Option<ReviewBaseline>,
    pub baseline_status: String,
    pub fingerprint: Option<String>,
    pub created_at: u64,
    pub files: Vec<ReviewFile>,
    pub can_mark_reviewed: bool,
    pub can_reset_baseline: bool,
    #[serde(skip)]
    pub untracked_budget: u64,
}

impl ReviewSnapshot {
    pub fn find_file(&self, id: &str) -> anyhow::Result<&ReviewFile> {
        self.files
            .iter()
            .find(|f| f.id == id)
            .ok_or_else(|| anyhow::anyhow!("File is not in this snapshot"))
    }
}
