#[cfg(feature = "desktop")]
use std::path::Path;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::{git::Mode, tabs::TabSession};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceView {
    #[default]
    Editor,
    Docs,
    Git,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditorPreviewMode {
    #[default]
    Source,
    Split,
    Full,
}

#[cfg(feature = "desktop")]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct LocatorLayout {
    pub size: Option<(f32, f32)>,
    pub split: Option<f32>,
}

#[cfg(feature = "desktop")]
#[derive(Clone, Copy)]
pub(crate) enum LocatorLayoutChange {
    Size(Option<(f32, f32)>),
    Split(Option<f32>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RightInspectorLayout {
    #[default]
    Stacked,
    Tabbed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RightInspectorTab {
    LeanInfoView,
    #[default]
    Agent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AgentProfilePreferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_id: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config_options: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AgentComposerDraft {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AgentDraftAttachment>,
}

impl AgentComposerDraft {
    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty() && self.attachments.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum AgentDraftAttachment {
    File {
        path: String,
    },
    Selection {
        path: String,
        start_line: u32,
        end_line: u32,
        text: String,
    },
    LeanGoal {
        path: String,
        line: u32,
        state_text: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct WorktreeSession {
    pub view: Option<WorkspaceView>,
    pub tabs: TabSession,
    pub files: BTreeMap<PathBuf, FilePosition>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub file_wraps: BTreeMap<PathBuf, bool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub editor_previews: BTreeMap<PathBuf, EditorPreviewMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_markdown_split: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_svg_split: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lean_infoview_open: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lean_infoview_split: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_open: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_lean_layout: Option<RightInspectorLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_lean_split: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_lean_active_tab: Option<RightInspectorTab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_profile: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_session_titles: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub agent_starred_sessions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_last_sessions: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_new_session_draft: Option<AgentComposerDraft>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_session_drafts: BTreeMap<String, AgentComposerDraft>,
    pub source_history: SourceHistory,
    pub document: Option<PathBuf>,
    pub documents: BTreeMap<PathBuf, DocumentPosition>,
    // None indicates that the document list has not been opened.
    pub open_documents: Option<Vec<OpenDocument>>,
    pub git: Option<GitSession>,
    pub panels: PanelPreferences,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub editor_tree_expanded: BTreeSet<PathBuf>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub docs_tree_expanded: BTreeSet<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalSession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_draft: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub worktree_lsp_trusted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TerminalSession {
    pub open: bool,
    pub active: Option<u32>,
    pub tabs: Vec<TerminalTab>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TerminalTab {
    pub number: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub scrollback: Arc<str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PanelPreferences {
    pub editor_tree: bool,
    pub docs_tree: bool,
    pub git_history: bool,
    pub git_tree: bool,
    pub editor_tree_width: f32,
    pub docs_tree_width: f32,
    pub docs_tree_titles: bool,
    pub doc_outline_width: f32,
    pub doc_outline_visible: Option<bool>,
    pub git_history_width: f32,
    pub git_tree_width: f32,
}

impl Default for PanelPreferences {
    fn default() -> Self {
        Self {
            editor_tree: true,
            docs_tree: true,
            git_history: true,
            git_tree: true,
            editor_tree_width: 240.,
            docs_tree_width: 240.,
            docs_tree_titles: false,
            doc_outline_width: 195.,
            doc_outline_visible: None,
            git_history_width: 300.,
            git_tree_width: 280.,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct OpenDocument {
    pub path: PathBuf,
    pub title: Option<String>,
}

#[cfg(feature = "desktop")]
impl WorktreeSession {
    pub fn select_document(&mut self, path: &Path) {
        self.remember_document(path);
        self.document = Some(path.to_owned());
    }

    pub(crate) fn remember_document(&mut self, path: &Path) -> &mut OpenDocument {
        let documents = self.open_documents.get_or_insert_with(|| {
            self.document
                .iter()
                .cloned()
                .map(|path| OpenDocument { path, title: None })
                .collect()
        });
        let index = documents.iter().position(|document| document.path == path);
        let index = index.unwrap_or_else(|| {
            documents.push(OpenDocument {
                path: path.to_owned(),
                title: None,
            });
            documents.len() - 1
        });
        &mut documents[index]
    }

    pub fn close_document(&mut self, path: &Path) -> Option<usize> {
        let documents = self.open_documents.as_mut()?;
        let index = documents
            .iter()
            .position(|document| document.path == path)?;
        documents.remove(index);
        if self.document.as_deref() == Some(path) {
            self.document = documents
                .get(index)
                .or_else(|| documents.last())
                .map(|document| document.path.clone());
        }
        Some(index)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SourceHistory {
    pub entries: VecDeque<SourceLocation>,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SourceLocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub position: Option<FilePosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<DocumentLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_preview: Option<EditorPreviewLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitHistoryPane>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GitHistoryPane {
    Review,
    History,
    ChangedFiles,
    Modified,
    Original,
    Snapshot,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct EditorPreviewLocation {
    pub mode: EditorPreviewMode,
    pub document: DocumentLocation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct DocumentLocation {
    pub position: Option<DocumentPosition>,
    pub fragment: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct FilePosition {
    pub selection_start: (u32, u32),
    pub selection_end: (u32, u32),
    pub reversed: bool,
    pub top: (u32, u32),
    pub inset: f32,
    pub horizontal: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct DocumentPosition {
    pub source_offset: Option<usize>,
    pub block: usize,
    pub inset: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<DocumentLinePosition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct DocumentLinePosition {
    pub source_offset: usize,
    pub viewport_inset: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GitSession {
    pub reference: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_branches: Vec<String>,
    pub query: String,
    pub selection: Option<GitSelection>,
    pub history: Option<HistoryPosition>,
    pub diff: Option<DiffPosition>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub worktree_directories: Arc<BTreeSet<String>>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub worktree_collapsed_files: Arc<BTreeSet<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GitSelection {
    Commit(String, Option<String>),
    Stash(String),
    #[cfg(feature = "desktop")]
    #[serde(skip)]
    CommitRange {
        base: Option<String>,
        newest: String,
        focused: String,
        count: usize,
    },
    Worktree(Mode),
    Compare {
        base: Option<String>,
        target: Option<String>,
        previous: Box<GitSelection>,
    },
}

#[cfg(feature = "desktop")]
impl GitSelection {
    pub(crate) fn target_commit(&self) -> Option<&str> {
        match self {
            Self::Commit(oid, _) | Self::Stash(oid) => Some(oid),
            Self::CommitRange { newest, .. } => Some(newest),
            Self::Compare { target, .. } => target.as_deref(),
            Self::Worktree(_) => None,
        }
    }

    pub(crate) fn focused_commit(&self) -> Option<&str> {
        match self {
            Self::CommitRange { focused, .. } => Some(focused),
            _ => self.target_commit(),
        }
    }

    pub(crate) fn without_commit_range(self) -> Self {
        match self {
            Self::CommitRange { focused, .. } => Self::Commit(focused, None),
            Self::Compare {
                base,
                target,
                previous,
            } => Self::Compare {
                base,
                target,
                previous: Box::new(previous.without_commit_range()),
            },
            selection => selection,
        }
    }

    pub(crate) fn includes_worktree(&self) -> bool {
        self.target_commit().is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct HistoryPosition {
    // None identifies the worktree row at the top of the commit list.
    pub oid: Option<String>,
    pub inset: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct DiffPosition {
    pub path: String,
    pub line: Option<(bool, usize)>,
    pub inset: f32,
    pub horizontal: f32,
}

#[cfg(feature = "desktop")]
#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct StandaloneSession {
    pub view: Option<WorkspaceView>,
    pub panels: PanelPreferences,
    pub file_position: Option<FilePosition>,
    pub document_position: Option<DocumentPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_wrap: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_preview: Option<EditorPreviewMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_markdown_split: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_svg_split: Option<f32>,
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::PathBuf};

    use super::{
        AgentProfilePreferences, RightInspectorLayout, RightInspectorTab, WorktreeSession,
    };

    #[test]
    fn worktree_session_lean_infoview_fields_are_optional_and_backward_compatible() {
        let legacy: WorktreeSession = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.lean_infoview_open, None);
        assert_eq!(legacy.lean_infoview_split, None);

        let serialized = serde_json::to_string(&legacy).unwrap();
        assert!(!serialized.contains("lean_infoview_open"));
        assert!(!serialized.contains("lean_infoview_split"));

        let session = WorktreeSession {
            lean_infoview_open: Some(false),
            lean_infoview_split: Some(0.55),
            ..Default::default()
        };
        let json = serde_json::to_string(&session).unwrap();
        let restored: WorktreeSession = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.lean_infoview_open, Some(false));
        assert_eq!(restored.lean_infoview_split, Some(0.55));
    }

    #[test]
    fn worktree_session_agent_fields_are_optional_and_backward_compatible() {
        let legacy_json = r#"{
            "view": "editor",
            "lean_infoview_open": true,
            "worktree_lsp_trusted": false
        }"#;
        let legacy: WorktreeSession = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.agent_open, None);
        assert_eq!(legacy.agent_width, None);
        assert_eq!(legacy.agent_expanded, None);
        assert_eq!(legacy.agent_lean_layout, None);
        assert_eq!(legacy.agent_lean_split, None);
        assert_eq!(legacy.agent_lean_active_tab, None);
        assert_eq!(legacy.agent_session_path, None);
        assert_eq!(legacy.agent_profile, None);
        assert!(legacy.agent_session_titles.is_empty());
        assert!(legacy.agent_starred_sessions.is_empty());
        assert!(legacy.agent_last_sessions.is_empty());

        let serialized = serde_json::to_string(&legacy).unwrap();
        for key in [
            "agent_open",
            "agent_width",
            "agent_expanded",
            "agent_lean_layout",
            "agent_lean_split",
            "agent_lean_active_tab",
            "agent_session_path",
            "agent_profile",
            "agent_session_titles",
            "agent_starred_sessions",
            "agent_last_sessions",
        ] {
            assert!(!serialized.contains(key), "unexpected key {key}");
        }

        let session = WorktreeSession {
            agent_open: Some(true),
            agent_width: Some(410.0),
            agent_expanded: Some(true),
            agent_lean_layout: Some(RightInspectorLayout::Tabbed),
            agent_lean_split: Some(0.45),
            agent_lean_active_tab: Some(RightInspectorTab::LeanInfoView),
            agent_session_path: Some(PathBuf::from("/tmp/session.jsonl")),
            agent_profile: Some("pi".into()),
            agent_session_titles: BTreeMap::from([("acp-session-1".into(), "Saved Title".into())]),
            agent_starred_sessions: std::collections::BTreeSet::from(["acp-session-1".into()]),
            agent_last_sessions: BTreeMap::from([("pi".into(), PathBuf::from("/tmp/last.jsonl"))]),
            ..Default::default()
        };
        let json = serde_json::to_string(&session).unwrap();
        let restored: WorktreeSession = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, session);
    }

    #[test]
    fn agent_profile_preferences_are_optional_and_round_trip() {
        let empty: AgentProfilePreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, AgentProfilePreferences::default());
        assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");

        let prefs = AgentProfilePreferences {
            model_provider: Some("anthropic".into()),
            model_id: Some("claude-sonnet-4".into()),
            thinking_level: Some("high".into()),
            mode_id: Some("code".into()),
            config_options: BTreeMap::from([("reasoning".into(), "enabled".into())]),
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let restored: AgentProfilePreferences = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, prefs);
    }
}
