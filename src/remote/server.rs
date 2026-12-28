use std::{
    collections::HashMap,
    io::{self, BufReader, BufWriter},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, to_value};

use super::{Bytes, Call, Request, TerminalEvent, VERSION, WireReply, read_frame, write_frame};
use crate::{
    git,
    language::{
        LanguageServer,
        tools::Tools,
        worktree::{WorktreeLsp, WorktreeServer},
    },
    locator::{
        self, FileQuery, FileSearch, PathCache, ProbeCache, Results, TextHit, TextSearch,
        TitleCache,
    },
    pty,
    repository::{
        Repository, RepositoryInfo, files::WorkspaceImport, recreate_document, write_checked,
    },
};

#[derive(Default)]
struct Server {
    repository: RwLock<Option<Arc<Repository>>>,
    mutations: Mutex<()>,
    imports: Mutex<HashMap<u64, WorkspaceImport>>,
    next_import: AtomicU64,
    documents: Mutex<Option<(u64, crate::repository::files::DocumentScan)>>,
    locator_paths: PathCache,
    locator_titles: Arc<TitleCache>,
    locator_probe: Arc<ProbeCache>,
    locator: Mutex<ActiveSearch>,
    watch: Mutex<Option<git::watch::RepoWatcher>>,
    watch_replies: Option<mpsc::SyncSender<WireReply>>,
    review_commit: Mutex<Option<(PathBuf, Arc<git::Changes>)>>,
    terminals: Mutex<HashMap<u64, Terminal>>,
    next_terminal: AtomicU64,
    lsp_snapshot: Mutex<Option<LspSnapshot>>,
    #[cfg(target_os = "linux")]
    lsp_memory: Mutex<HashMap<u64, tempfile::TempDir>>,
    #[cfg(target_os = "linux")]
    next_lsp_memory: AtomicU64,
}

#[derive(Default)]
struct ActiveSearch {
    id: u64,
    cancelled: bool,
    continuation: Option<SearchContinuation>,
}

enum SearchContinuation {
    Text(TextSearch),
    Files {
        search: FileSearch,
        pending_tier2: Option<(u64, FileQuery)>,
    },
}

#[cfg(target_os = "linux")]
const LSP_MEMORY_PREFIX: &str = "stroll-lsp-memory-";

#[cfg(target_os = "linux")]
fn publish_lsp_process(directory: &Path) -> Result<()> {
    use std::{io::Write as _, os::unix::fs::MetadataExt as _};

    let metadata = directory.symlink_metadata()?;
    // SAFETY: geteuid only reads the effective user ID.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        directory.parent() == Some(std::env::temp_dir().canonicalize()?.as_path())
            && directory
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(LSP_MEMORY_PREFIX))
            && metadata.is_dir()
            && metadata.uid() == uid
            && metadata.mode() & 0o077 == 0,
        "Invalid language server memory registration"
    );
    let process = crate::process_memory::ProcessIdentity::current()
        .context("The language server process could not be identified")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&serde_json::to_vec(&process)?)?;
    file.persist_noclobber(directory.join("pid"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_lsp_process_identity(directory: &Path) -> Option<crate::process_memory::ProcessIdentity> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};

    let mut file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join("pid"))
        .ok()?
        .take(256);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[derive(Deserialize, Serialize)]
struct LspSnapshotFile {
    root: PathBuf,
    config: WorktreeLsp,
}

struct LspSnapshot {
    path: tempfile::TempPath,
    config: WorktreeLsp,
}

impl LspSnapshot {
    fn publish(
        current: &mut Option<Self>,
        root: &Path,
        config: WorktreeLsp,
    ) -> Result<WorktreeLsp> {
        if current
            .as_ref()
            .is_none_or(|snapshot| snapshot.config != config)
        {
            let bytes = serde_json::to_vec(&LspSnapshotFile {
                root: root.to_owned(),
                config: config.clone(),
            })?;
            // Reuse the same private pathname across saves. A launch can only
            // use a configuration the bound helper has already validated.
            if let Some(snapshot) = current.as_mut() {
                crate::repository::atomic_write(&snapshot.path, &bytes)?;
                snapshot.config = config;
            } else {
                use std::io::Write as _;
                let directory = std::env::temp_dir().canonicalize()?;
                let mut file = tempfile::Builder::new()
                    .prefix("stroll-lsp-")
                    .tempfile_in(directory)?;
                file.write_all(&bytes)?;
                *current = Some(Self {
                    path: file.into_temp_path(),
                    config,
                });
            }
        }
        let snapshot = current
            .as_ref()
            .expect("published language server configuration");
        Ok(snapshot.config.clone().for_remote(&snapshot.path))
    }

    fn read(path: &Path) -> Result<LspSnapshotFile> {
        ensure!(
            path.parent() == Some(std::env::temp_dir().canonicalize()?.as_path())
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("stroll-lsp-")),
            "Invalid worktree language server snapshot"
        );
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options
            .open(path)
            .context("Could not open the worktree language server snapshot")?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= 2 * 1024 * 1024,
            "Invalid worktree language server snapshot"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            // SAFETY: geteuid reads the current process identity and takes no arguments.
            let uid = unsafe { libc::geteuid() };
            ensure!(
                metadata.uid() == uid && metadata.mode() & 0o077 == 0,
                "Invalid worktree language server snapshot permissions"
            );
        }
        Ok(serde_json::from_reader(file)?)
    }
}

struct Terminal {
    process: pty::Process,
    commands: mpsc::Sender<pty::Command>,
    events: async_channel::Receiver<pty::Event>,
    directory: Option<TerminalDirectory>,
}

struct TerminalDirectory {
    next_sample: Instant,
    last: Option<PathBuf>,
}

impl Server {
    fn begin_search(&self, id: u64) -> Result<()> {
        let mut current = self.locator.lock().unwrap();
        ensure!(id > current.id, "The workspace search was superseded");
        *current = ActiveSearch {
            id,
            ..Default::default()
        };
        Ok(())
    }

    fn search_cancelled(&self, id: u64) -> bool {
        let current = self.locator.lock().unwrap();
        current.id != id || current.cancelled
    }

    fn text_page(
        &self,
        repo: &Repository,
        id: u64,
        mut search: TextSearch,
    ) -> Result<Results<TextHit>> {
        let result = search.next_page(repo, || self.search_cancelled(id))?;
        let mut current = self.locator.lock().unwrap();
        if result.truncated && current.id == id && !current.cancelled {
            current.continuation = Some(SearchContinuation::Text(search));
        }
        Ok(result)
    }

    fn file_page(
        &self,
        repo: &Repository,
        id: u64,
        mut search: FileSearch,
        pending_tier2: Option<(u64, FileQuery)>,
    ) -> Result<locator::FileSearchPage> {
        let mut page = search.next_page(repo, || self.search_cancelled(id))?;
        if pending_tier2.is_some() {
            page.indexing = true;
        }
        let mut current = self.locator.lock().unwrap();
        if page.indexing && current.id == id && !current.cancelled {
            current.continuation = Some(SearchContinuation::Files {
                search,
                pending_tier2,
            });
        }
        Ok(page)
    }

    fn request(&self, request: Request) -> Result<Value> {
        match request {
            Request::Hello(version) => {
                if cfg!(target_os = "linux")
                    && matches!(
                        version,
                        super::LSP_MEMORY_VERSION | super::LSP_MEMORY_GUARD_VERSION
                    )
                {
                    return value(version);
                }
                ensure!(
                    matches!(
                        version,
                        VERSION
                            | super::BROWSE_VERSION
                            | super::GIT_EDIT_VERSION
                            | super::LOCATOR_VERSION
                            | super::BATCH_VERSION
                            | super::REVIEW_VERSION
                            | super::WATCH_VERSION
                            | super::WORKSPACE_FILES_VERSION
                            | super::LSP_EDITS_VERSION
                            | super::GIT_OPERATIONS_VERSION
                            | super::GIT_HISTORY_VERSION
                            | super::BLAME_VERSION
                            | super::RESTORE_HISTORY_TEXT_VERSION
                            | super::AI_CONTEXT_VERSION
                            | super::EXTERNAL_LSP_VERSION
                            | super::LAZY_TREE_VERSION
                            | super::DOCUMENT_PATHS_VERSION
                            | super::DOCUMENT_BATCH_VERSION
                            | super::REVISION_COMPARISON_VERSION
                            | super::WORKSPACE_TRANSFER_VERSION
                            | super::WORKTREE_LSP_VERSION
                            | super::IMAGE_DIFF_VERSION
                            | super::IMAGE_DIFF_RESOURCE_VERSION
                            | super::HISTORY_EDIT_VERSION
                            | super::TERMINAL_DIRECTORY_VERSION
                            | super::WORKSPACE_IMPORT_VERSION
                            | super::WORKTREE_IDENTITY_VERSION
                            | super::WORKSPACE_LOCATOR_VERSION
                            | super::LOCATOR_GLOB_VERSION
                            | super::GIT_MANAGEMENT_VERSION
                            | super::WORKTREE_REMOVAL_VERSION
                            | super::PUSH_REVIEW_VERSION
                            | super::PUSH_BRANCHES_VERSION
                            | super::WORKTREE_REMOVAL_PREVIEW_VERSION
                            | super::RECREATE_DOCUMENT_VERSION
                            | super::SOURCE_HISTORY_VERSION
                            | super::FILE_DETAILS_VERSION
                            | super::READ_EDITOR_VERSION
                            | super::FILE_KIND_VERSION
                            | super::MARKDOWN_TITLES_VERSION
                            | super::WORKSPACE_TRANSFER_OVERWRITE_VERSION
                            | super::LOCATOR_DIRECTORY_VERSION
                            | super::BRANCH_OPERATIONS_VERSION
                            | super::UNTRACKED_STATS_VERSION
                            | super::LSP_LANGUAGE_OVERRIDE_VERSION
                            | super::TERMINAL_TITLE_VERSION
                            | super::WORKTREE_TRACKING_VERSION
                            | super::TERMINAL_EXIT_STATUS_VERSION
                            | super::REMOTE_LANGUAGE_PACKS_VERSION
                            | super::BRANCH_START_AND_UPSTREAM_VERSION
                            | super::CONFLICT_EDITOR_VERSION
                            | super::GIT_PUSH_AND_BRANCH_TOOLS_VERSION
                            | super::GIT_TAGS_AND_STASH_VERSION
                            | super::GIT_REFLOG_AND_HISTORY_TOOLS_VERSION
                            | super::AGENT_VERSION
                            | super::REMOTE_AGENT_CONFIG_VERSION
                            | super::SUBREPOS_VERSION
                            | super::SYMLINK_TREE_VERSION
                    ),
                    "SSH workspace protocol version mismatch. Update the remote helper."
                );
                return value(version);
            }
            Request::LocateWorktree {
                ref root,
                ref common,
                ref id,
            } => {
                return value(crate::repository::worktree_identity::locate(
                    root, common, id,
                )?);
            }
            Request::RemoteAgentConfig => {
                return value(read_remote_config()?);
            }
            Request::Browse { path, base } => {
                let directory = browse_path(&path, base.as_deref())?;
                return value(crate::repository::DirectoryListing::read(
                    directory.canonicalize()?,
                )?);
            }
            Request::Complete { path, base } => {
                let (parent, prefix) =
                    path.rsplit_once('/')
                        .map_or(("", path.as_str()), |(parent, prefix)| {
                            if parent.is_empty() {
                                ("/", prefix)
                            } else {
                                (parent, prefix)
                            }
                        });
                let parent = browse_path(parent, base.as_deref())?;
                return value(crate::repository::DirectoryEntry::complete(
                    &parent, prefix,
                )?);
            }
            Request::WatchRepository => {
                let repo = self
                    .repository
                    .read()
                    .unwrap()
                    .clone()
                    .context("Open a repository first")?;
                let mut watcher = self.watch.lock().unwrap();
                if watcher.is_none() {
                    let replies = self
                        .watch_replies
                        .clone()
                        .context("Repository watch is unavailable")?;
                    let watch = git::watch::RepoWatcher::open(&repo.root, &repo.common_dir)?;
                    let events = watch.events.clone();
                    let root = repo.root.clone();
                    thread::spawn(move || {
                        while events.wake.recv_blocking().is_ok() {
                            thread::sleep(git::watch::DEBOUNCE);
                            let mut changes = events.take();
                            changes.classify_ignored_paths(&root);
                            if !changes.is_empty()
                                && replies
                                    .send(WireReply {
                                        id: 0,
                                        result: value(changes).map_err(|error| error.to_string()),
                                    })
                                    .is_err()
                            {
                                return;
                            }
                        }
                        _ = replies.send(WireReply {
                            id: 0,
                            result: Err("Repository watch ended".into()),
                        });
                    });
                    *watcher = Some(watch);
                }
                return value(());
            }
            Request::Open(ref path) | Request::OpenWorkspace(ref path) => {
                let mut current = self.repository.write().unwrap();
                ensure!(
                    current.is_none(),
                    "This SSH connection is already bound to a workspace"
                );
                let mut repo = Repository::open_root(crate::repository::repository_root(path)?)?;
                if matches!(request, Request::Open(_)) {
                    // Older clients need a complete tree in the open response.
                    repo.children = crate::repository::files::scan_tree(&repo.root)?;
                }
                let info = RepositoryInfo::from(repo.clone());
                *current = Some(Arc::new(repo));
                return value(info);
            }
            _ => {}
        }
        let repo = self
            .repository
            .read()
            .unwrap()
            .clone()
            .context("Open a repository first")?;
        let root = &repo.root;
        let session = git::session_for(root);
        match request {
            Request::Hello(_)
            | Request::WatchRepository
            | Request::Open(_)
            | Request::OpenWorkspace(_)
            | Request::Browse { .. }
            | Request::Complete { .. }
            | Request::LocateWorktree { .. }
            | Request::RemoteAgentConfig => unreachable!(),
            Request::TreeDirectories(paths) => {
                value(crate::repository::files::scan_directories(root, paths)?)
            }
            Request::FastDocumentPaths => {
                value(crate::repository::files::fast_document_paths(root)?)
            }
            Request::DocumentBatch(generation) => {
                let mut scan = self.documents.lock().unwrap();
                if scan
                    .as_ref()
                    .is_none_or(|(current, _)| *current < generation)
                {
                    *scan = Some((generation, Default::default()));
                }
                let (active, cursor) = scan.as_mut().unwrap();
                ensure!(*active == generation, "The document scan was superseded");
                value(cursor.next(root)?)
            }
            Request::DocumentPaths => value(crate::repository::files::scan_document_paths(root)?),
            Request::TreeBranch => value(crate::repository::files::branch(root)),
            Request::TreeSnapshot => value((
                crate::repository::files::scan_tree(root)?,
                crate::repository::files::branch(root),
            )),
            Request::ScanSubRepositories => {
                value(crate::repository::subrepos::scan_subrepositories(root)?)
            }
            Request::InSubRepo { rel_path, request } => {
                ensure!(
                    !matches!(*request, Request::InSubRepo { .. }),
                    "Nested subrepository forwarding is not allowed"
                );
                let sub_root = crate::repository::files::operation_path(root, rel_path.as_path())?;
                let canonical_root = root.canonicalize()?;
                let canonical_sub = sub_root.canonicalize()?;
                ensure!(
                    canonical_sub.starts_with(&canonical_root)
                        && canonical_sub != canonical_root
                        && crate::repository::is_repository_root(&canonical_sub),
                    "Invalid subrepository path"
                );
                self.handle_git_request(&canonical_sub, true, *request)
            }
            Request::WorktreeStatus
            | Request::Worktrees
            | Request::History
            | Request::Commits(..)
            | Request::Commit(_)
            | Request::SearchRevisions(_)
            | Request::Changes(_)
            | Request::ReviewFiles(_)
            | Request::ReviewStats(..)
            | Request::UntrackedStats(..)
            | Request::Patch(..)
            | Request::Snapshot(..)
            | Request::ImageDiffSide(..)
            | Request::ImageDiffResource(..)
            | Request::Stage(..)
            | Request::FileChanges(..)
            | Request::FileChangesBatch(_)
            | Request::FileVersions(_)
            | Request::SourceHistory(..)
            | Request::BlameBaseline(..)
            | Request::Blame(..)
            | Request::FileVersion(_)
            | Request::LayerSnapshot(..)
            | Request::EditFile(_)
            | Request::CommitState
            | Request::StagedCommitContext(_)
            | Request::CreateCommit(..)
            | Request::StageOperation(..)
            | Request::StageWithHistory(..)
            | Request::EditOperation(_)
            | Request::EditWithHistory(_)
            | Request::OperationHistory
            | Request::GitManagement
            | Request::PreviewWorktreeRemoval(..)
            | Request::CompareUpstream(..)
            | Request::PushOptions(_)
            | Request::PushBranches(_)
            | Request::PreviewPush(_)
            | Request::ManageGit(_)
            | Request::RestoreHistoryText(..)
            | Request::UndoOperation(_)
            | Request::ReplayGitHistory(..)
            | Request::CanCherryPick(..)
            | Request::HistoryEditPlan(..)
            | Request::HistoryResetPlan(..)
            | Request::HistoryAmendMessage(..)
            | Request::HistoryRewriteRecord(..)
            | Request::HistoryEditProgress
            | Request::RecoverHistoryBackup
            | Request::EditHistory(..)
            | Request::ConflictSession
            | Request::ConflictFileData(_)
            | Request::ResolveConflictFile(..)
            | Request::ConflictOperation(_)
            | Request::StashList
            | Request::StashSave(_)
            | Request::StashApply { .. }
            | Request::StashDrop { .. }
            | Request::RestoreFileFromRevision { .. }
            | Request::Reflog { .. }
            | Request::HistoryReflogResetPlan(..)
            | Request::ExportPatch(_)
            | Request::PreviewApplyPatch { .. }
            | Request::ApplyPatch { .. } => self.handle_git_request(root, false, request),
            Request::LspEditTime => value(std::time::SystemTime::now()),
            Request::LspEditTarget(path, before) => value(
                crate::repository::files::lsp_edit_target(root, path.as_path(), before)?,
            ),
            #[cfg(target_os = "linux")]
            Request::RegisterLspMemory => {
                use std::os::unix::fs::PermissionsExt as _;

                let mut processes = self.lsp_memory.lock().unwrap();
                ensure!(
                    processes.len() < 128,
                    "Too many language server memory registrations"
                );
                let directory = tempfile::Builder::new()
                    .prefix(LSP_MEMORY_PREFIX)
                    .permissions(std::fs::Permissions::from_mode(0o700))
                    .tempdir_in(std::env::temp_dir().canonicalize()?)?;
                let id = self.next_lsp_memory.fetch_add(1, Ordering::Relaxed);
                let path = directory.path().to_owned();
                processes.insert(id, directory);
                value((id, path))
            }
            #[cfg(target_os = "linux")]
            Request::LspMemory(id) => {
                let processes = self.lsp_memory.lock().unwrap();
                let memory = processes
                    .get(&id)
                    .and_then(|directory| read_lsp_process_identity(directory.path()))
                    .and_then(|process| process.sample());
                value(memory)
            }
            #[cfg(target_os = "linux")]
            Request::LspMemorySnapshot => {
                let processes = self.lsp_memory.lock().unwrap();
                let sampled = processes
                    .iter()
                    .filter_map(|(&id, directory)| {
                        let process = read_lsp_process_identity(directory.path())?;
                        let memory = process.sample()?;
                        Some((id, memory))
                    })
                    .collect();
                value(super::RemoteMemorySnapshot {
                    host: crate::process_memory::host_memory(),
                    processes: sampled,
                })
            }
            #[cfg(target_os = "linux")]
            Request::KillLspMemory(id) => {
                let processes = self.lsp_memory.lock().unwrap();
                if let Some(process) = processes
                    .get(&id)
                    .and_then(|directory| read_lsp_process_identity(directory.path()))
                {
                    process.kill_tree();
                }
                value(())
            }
            #[cfg(target_os = "linux")]
            Request::ReleaseLspMemory(id) => {
                self.lsp_memory.lock().unwrap().remove(&id);
                value(())
            }
            #[cfg(not(target_os = "linux"))]
            Request::RegisterLspMemory
            | Request::LspMemory(_)
            | Request::ReleaseLspMemory(_)
            | Request::LspMemorySnapshot
            | Request::KillLspMemory(_) => {
                anyhow::bail!("Language server memory sampling is unavailable")
            }
            Request::EntryVersion(path) => value(repo.entry_version(path.as_path())?),
            Request::FileOperation(path, operation) => {
                let _guard = self.mutations.lock().unwrap();
                repo.operate(path.as_path(), operation)?;
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles
                    .invalidate(|candidate| candidate.starts_with(path.as_path()));
                session.invalidate();
                value(())
            }
            Request::ReadCopyChunk(path, version, offset) => value(Bytes(repo.read_copy_chunk(
                path.as_path(),
                &version,
                offset,
            )?)),
            Request::BeginImport(destination) => {
                let mut imports = self.imports.lock().unwrap();
                ensure!(imports.len() < 8, "Too many active workspace imports");
                let upload = WorkspaceImport::new(root, destination)?;
                let id = self.next_import.fetch_add(1, Ordering::Relaxed);
                imports.insert(id, upload);
                value(id)
            }
            Request::BeginImportOverwrite(destination) => {
                let mut imports = self.imports.lock().unwrap();
                ensure!(imports.len() < 8, "Too many active workspace imports");
                let upload = WorkspaceImport::new_with_overwrite(root, destination, true)?;
                let id = self.next_import.fetch_add(1, Ordering::Relaxed);
                imports.insert(id, upload);
                value(id)
            }
            Request::ImportEntry(id, path, entry) => {
                let imports = self.imports.lock().unwrap();
                let upload = imports.get(&id).context("The workspace import is closed")?;
                value(upload.create(path.as_path(), entry)?)
            }
            Request::ImportChunk(id, path, offset, bytes) => {
                let imports = self.imports.lock().unwrap();
                let upload = imports.get(&id).context("The workspace import is closed")?;
                value(upload.write(path.as_path(), offset, &bytes.0)?)
            }
            Request::FinishImport(id, publish) => {
                let _guard = self.mutations.lock().unwrap();
                let upload = self.imports.lock().unwrap().remove(&id);
                if publish {
                    upload
                        .context("The workspace import is closed")?
                        .publish(root)?;
                    self.locator_paths.mark_stale();
                    self.locator_probe.clear();
                    session.invalidate();
                }
                value(())
            }
            Request::Openable(paths) => value(git::openable(root, &paths)),
            Request::LocatorPaths => value(crate::repository::worktree_paths(root)?),
            Request::Locator(query) => value(locator::search_visible_text(&repo, &query)?),
            Request::SearchWorkspaceFiles {
                id,
                revision,
                query,
            } => {
                self.begin_search(id)?;
                let cancelled = || self.search_cancelled(id);
                let paths = self.locator_paths.load(&repo, revision, &cancelled)?;
                value(locator::search_files(&paths, &query, cancelled)?)
            }
            Request::SearchWorkspaceFilesWithTitles {
                id,
                revision,
                query,
            } => {
                self.begin_search(id)?;
                let cancelled = || self.search_cancelled(id);
                let watch_active = self.watch.lock().unwrap().is_some();
                let snapshot = self.locator_paths.snapshot_fast(revision, watch_active);
                if snapshot.needs_tier1 {
                    self.locator_probe.clear();
                }
                let (paths, incomplete_or_capped) = match snapshot.catalog {
                    Some(catalog) => (catalog, !snapshot.complete || snapshot.capped),
                    None => (
                        self.locator_paths
                            .ensure_tier1(&repo, revision, &cancelled)?,
                        true,
                    ),
                };
                let pending_tier2 = snapshot.needs_tier2.then(|| (revision, query.clone()));
                let search = FileSearch::new(
                    paths,
                    query,
                    self.locator_titles.clone(),
                    revision,
                    cancelled,
                )?
                .with_probe(Some(self.locator_probe.clone()), incomplete_or_capped);
                value(self.file_page(&repo, id, search, pending_tier2)?)
            }
            Request::ContinueWorkspaceFileSearch(id) => {
                let (search, pending_tier2) = {
                    let mut current = self.locator.lock().unwrap();
                    ensure!(
                        current.id == id && !current.cancelled,
                        "The workspace search was superseded"
                    );
                    match current.continuation.take() {
                        Some(SearchContinuation::Files {
                            search,
                            pending_tier2,
                        }) => (search, pending_tier2),
                        _ => anyhow::bail!("The workspace search has finished"),
                    }
                };
                let search = if let Some((revision, query)) = pending_tier2 {
                    let cancelled = || self.search_cancelled(id);
                    let watch_active = self.watch.lock().unwrap().is_some();
                    let merged = self
                        .locator_paths
                        .build_tier2(&repo, revision, &cancelled)?;
                    let snapshot = self.locator_paths.snapshot_fast(revision, watch_active);
                    FileSearch::new(
                        merged,
                        query,
                        self.locator_titles.clone(),
                        revision,
                        cancelled,
                    )?
                    .with_probe(Some(self.locator_probe.clone()), snapshot.capped)
                } else {
                    search
                };
                value(self.file_page(&repo, id, search, None)?)
            }
            Request::SearchWorkspaceText {
                id,
                revision,
                query,
                file_type,
            } => {
                self.begin_search(id)?;
                let cancelled = || self.search_cancelled(id);
                let paths = self.locator_paths.load(&repo, revision, &cancelled)?;
                let search = TextSearch::new(paths, &query, file_type, cancelled)?;
                value(self.text_page(&repo, id, search)?)
            }
            Request::ContinueWorkspaceSearch(id) => {
                let search = {
                    let mut current = self.locator.lock().unwrap();
                    ensure!(
                        current.id == id && !current.cancelled,
                        "The workspace search was superseded"
                    );
                    match current.continuation.take() {
                        Some(SearchContinuation::Text(search)) => search,
                        _ => anyhow::bail!("The workspace search has finished"),
                    }
                };
                value(self.text_page(&repo, id, search)?)
            }
            Request::CancelWorkspaceSearch(id) => {
                let mut current = self.locator.lock().unwrap();
                if current.id <= id {
                    *current = ActiveSearch {
                        id,
                        cancelled: true,
                        continuation: None,
                    };
                }
                value(())
            }
            Request::FileDetails(path) => value(crate::repository::file_details_at(
                &repo.resolve(path.as_path())?,
            )?),
            Request::ReadEditor(path) => value(repo.read_editor_disk(path.as_path())?),
            Request::FileKinds(paths) => {
                ensure!(
                    paths.len() <= crate::repository::FILE_KIND_BATCH,
                    "Too many file kinds requested"
                );
                value(
                    paths
                        .iter()
                        .map(|path| {
                            repo.probe_binary_local(path.as_path())
                                .then_some(super::BinaryMatch::Binary)
                        })
                        .collect::<Vec<_>>(),
                )
            }
            Request::MarkdownTitles(paths) => {
                ensure!(
                    paths.len() <= crate::repository::markdown_title::MARKDOWN_TITLE_BATCH,
                    "Too many markdown titles requested"
                );
                value(
                    paths
                        .iter()
                        .map(|path| repo.probe_markdown_title_local(path.as_path()))
                        .collect::<Vec<_>>(),
                )
            }
            Request::ReadForSync(path) => value(repo.bytes_if_present(path.as_path())?.map(Bytes)),
            Request::Read(path, asset) => value(Bytes(repo.bytes(path.as_path(), asset)?)),
            Request::ReadResource {
                path,
                asset,
                version,
            } => value(repo.read_resource(path.as_path(), asset, version.as_ref())?),
            Request::ReadResourceChunk {
                path,
                asset,
                offset,
                version,
            } => {
                value(repo.read_resource_chunk(path.as_path(), asset, offset, version.as_ref())?)
            }
            Request::CheckResources(checks) => value(repo.check_resources(checks)?),
            Request::Save {
                path,
                baseline,
                bytes,
            } => {
                let _guard = self.mutations.lock().unwrap();
                let saved = write_checked(root, path.as_path(), baseline, &bytes.0)?;
                self.locator_titles
                    .invalidate(|candidate| candidate == path.as_path());
                value(saved)
            }
            Request::RecreateDocument { path, bytes } => {
                let _guard = self.mutations.lock().unwrap();
                let recreated = recreate_document(root, path.as_path(), &bytes.0)?;
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles
                    .invalidate(|candidate| candidate == path.as_path());
                value(recreated)
            }
            Request::WorktreeIdentity => value(crate::repository::worktree_identity::identity(
                root,
                &repo.common_dir,
            )?),
            Request::WorktreeMarker(admin, id) => value(
                crate::repository::worktree_identity::has_marker(&repo.common_dir, &admin, &id)?,
            ),
            Request::Exists(path) => value(repo.exists(path.as_path())),
            Request::AllowsHoverTranslation(path) => value(
                crate::ai::context::allowed_hover_source(root, path.as_path()),
            ),
            Request::TerminalOpen(size)
            | Request::TerminalOpenAt(size, _)
            | Request::TerminalOpenWithTitle(size, _) => {
                let mut terminals = self.terminals.lock().unwrap();
                ensure!(terminals.len() < 32, "Remote terminal limit reached");
                let report_title = matches!(request, Request::TerminalOpenWithTitle(..));
                let (start, directory) = if let Request::TerminalOpenAt(_, start)
                | Request::TerminalOpenWithTitle(_, start) = request
                {
                    let start = start.map(|path| root.join(path));
                    let directory = TerminalDirectory {
                        next_sample: Instant::now(),
                        last: None,
                    };
                    (start, Some(directory))
                } else {
                    (None, None)
                };
                let (commands, requests) = mpsc::channel();
                let (output, events) = async_channel::bounded(16);
                let process = pty::Process::start(
                    pty::shell(),
                    pty::ShellMode::Login { report_title },
                    root,
                    start.as_deref(),
                    size,
                    requests,
                    output,
                )?;
                let id = self.next_terminal.fetch_add(1, Ordering::Relaxed);
                terminals.insert(
                    id,
                    Terminal {
                        process,
                        commands,
                        events,
                        directory,
                    },
                );
                value(id)
            }
            Request::TerminalInput(id, bytes) => {
                self.terminal_command(id, pty::Command::Input(bytes.0))
            }
            Request::TerminalResize(id, size) => {
                self.terminal_command(id, pty::Command::Resize(size))
            }
            Request::TerminalClose(id) => {
                let terminal = self.terminals.lock().unwrap().remove(&id);
                drop(terminal);
                value(())
            }
            Request::TerminalPoll(id) | Request::TerminalPollWithExitStatus(id) => {
                let reports_exit_status = matches!(request, Request::TerminalPollWithExitStatus(_));
                let mut terminals = self.terminals.lock().unwrap();
                let terminal = terminals
                    .get_mut(&id)
                    .context("The remote terminal is closed")?;
                let mut events = Vec::new();
                let mut exited = false;
                for _ in 0..16 {
                    let Ok(event) = terminal.events.try_recv() else {
                        break;
                    };
                    events.push(match event {
                        pty::Event::Output(bytes) => TerminalEvent::Output(Bytes(bytes)),
                        pty::Event::Title(title) => TerminalEvent::Title(title),
                        #[cfg(feature = "desktop")]
                        pty::Event::DirectoryChanged => continue,
                        pty::Event::Exit(status) => {
                            exited = true;
                            match status {
                                pty::ExitStatus::Aborted(code) if reports_exit_status => {
                                    TerminalEvent::Aborted(code)
                                }
                                pty::ExitStatus::Exited(code) | pty::ExitStatus::Aborted(code) => {
                                    TerminalEvent::Exit(code)
                                }
                            }
                        }
                        pty::Event::Error(error) => {
                            exited = true;
                            TerminalEvent::Error(error)
                        }
                    });
                }
                if exited {
                    terminals.remove(&id);
                } else if let Some(directory) = &mut terminal.directory
                    && Instant::now() >= directory.next_sample
                {
                    directory.next_sample = Instant::now() + Duration::from_millis(500);
                    if let Some(path) = terminal
                        .process
                        .working_directory()
                        .filter(|path| path.is_absolute() && path.to_str().is_some())
                        && directory.last.as_ref() != Some(&path)
                    {
                        directory.last = Some(path.clone());
                        events.push(TerminalEvent::Directory(path));
                    }
                }
                value(events)
            }
            Request::WorktreeLspConfig => {
                let mut snapshot = self.lsp_snapshot.lock().unwrap();
                let config = worktree_lsp(root)?;
                value(LspSnapshot::publish(&mut snapshot, root, config)?)
            }
            Request::RemoteLanguagePacks => value(crate::language::packs::load_installed()),
            Request::WorktreeLspRoot(roots, file) => {
                roots.validate()?;
                crate::repository::resolve_file(root, file.as_path())?;
                value(roots.resolve(root, file.as_path()))
            }
            Request::ExternalLspRoot(id, file) => {
                crate::repository::resolve_file(root, file.as_path())?;
                value(external_server(&id)?.project_root(root, file.as_path()))
            }
            request
            @ (Request::RemoteLspProject(..) | Request::RemoteLspProjectForLanguage(..)) => {
                use super::RemoteLspProject;
                use crate::language::{BuiltinProject, external};
                let (file, mut excluded, worktree_ids, language) = match request {
                    Request::RemoteLspProject(file, excluded, worktree_ids) => {
                        (file, excluded, worktree_ids, None)
                    }
                    Request::RemoteLspProjectForLanguage(
                        file,
                        excluded,
                        worktree_ids,
                        language,
                    ) => (file, excluded, worktree_ids, Some(language)),
                    _ => unreachable!(),
                };
                crate::repository::resolve_file(root, file.as_path())?;
                let entries = match external::load() {
                    Ok(entries) => entries,
                    Err(error) => {
                        eprintln!("Could not load external language servers: {error:#}");
                        Vec::new()
                    }
                };
                excluded.extend(LanguageServer::ALL.into_iter().filter(|server| {
                    entries
                        .iter()
                        .any(|entry| entry.disabled && entry.id == server.id())
                }));
                if let Some((mut server, language_id)) =
                    external::select(entries, file.as_path(), language.as_deref(), |id| {
                        worktree_ids.iter().any(|entry| entry == id)
                    })
                {
                    let root = server.project_root(root, file.as_path());
                    server.server.omit_host_launch_fields();
                    return value(Some(RemoteLspProject::External {
                        server: Box::new(server),
                        root,
                        language_id,
                    }));
                }
                value(
                    BuiltinProject::resolve(root, file.as_path(), &excluded, language.as_deref())
                        .map(RemoteLspProject::Builtin),
                )
            }
            Request::LspSetupStatus(options) => {
                let root = lsp_root(&options)?;
                ensure!(
                    root == repo.root,
                    "The language server is for another worktree"
                );
                let environment = lsp_environment(&options.project)?;
                let Some(server) = managed_server(&options, &root, environment.as_ref())? else {
                    return value(None::<super::LspSetupStatus>);
                };
                let home = lsp_home(environment.as_ref())?;
                let account = lsp_account(&home, environment.as_ref());
                value(Some(super::LspSetupStatus {
                    account,
                    installed: Tools::new(home)?
                        .lookup(server.bundle().unwrap(), environment.as_ref())?,
                }))
            }
            Request::ProbeAgents(profiles) => {
                let environment = lsp_environment(&repo.root).ok().flatten();
                let probes =
                    crate::agent::discovery::probe_profiles(&profiles, environment.as_ref());
                value(super::Reply::AgentProbes(probes))
            }
            Request::ListAgentSessions(worktree_roots) => {
                let known_roots: std::collections::HashSet<PathBuf> = repo
                    .worktrees()?
                    .into_iter()
                    .map(|worktree| worktree.root)
                    .collect();
                let mut validated = Vec::with_capacity(worktree_roots.len());
                for (worktree_root, name, is_main) in worktree_roots {
                    let canonical = worktree_root
                        .canonicalize()
                        .unwrap_or_else(|_| worktree_root.clone());
                    ensure!(
                        canonical == repo.root || known_roots.contains(&canonical),
                        "Invalid worktree directory for agent session discovery"
                    );
                    validated.push((canonical, name, is_main));
                }
                let environment = lsp_environment(&repo.root).ok().flatten();
                let sessions =
                    crate::agent::discovery::list_pi_sessions(&validated, environment.as_ref());
                value(super::Reply::AgentSessions(sessions))
            }
        }
    }

    fn handle_git_request(&self, root: &Path, is_subrepo: bool, request: Request) -> Result<Value> {
        let session = git::session_for(root);
        match request {
            Request::WorktreeStatus => value(session.call(|state| Ok(state.status()?.clone()))?),
            Request::Worktrees => value(crate::repository::local_worktrees(root)?),
            Request::History => value(git::history(root)?),
            Request::Commits(oid, query, offset) => {
                value(git::commits(root, &oid, &query, offset)?)
            }
            Request::Commit(oid) => value(git::commit(root, &oid)?),
            Request::SearchRevisions(query) => value(git::search_revisions(root, &query)?),
            Request::Changes(comparison) => {
                let detail = Arc::new(session.call(|state| git::changes(state, comparison))?);
                self.remember_commit(root, &detail);
                value(detail)
            }
            Request::ReviewFiles(comparison) => {
                value(session.call(|state| self.patch_files(root, state, comparison))?)
            }
            Request::ReviewStats(comparison, base) => {
                value(session.call(|state| git::review_stats(state, comparison, &base))?)
            }
            Request::UntrackedStats(comparison, base, files) => value(
                session
                    .call(|state| git::untracked_review_stats(state, comparison, &base, &files))?,
            ),
            Request::Patch(comparison, path, context, whitespace) => {
                ensure!(context <= 100_000, "Invalid number of diff context lines");
                value(session.call(|state| {
                    let detail = self.patch_files(root, state, comparison)?;
                    let file = detail
                        .files
                        .iter()
                        .find(|file| file.path == path)
                        .context("Changes are out of date. Refresh the workspace.")?;
                    git::raw_patch(state, &detail, file, context, whitespace)
                })?)
            }
            Request::Snapshot(comparison, path, side) => value(session.call(|state| {
                let detail = self.patch_files(root, state, comparison)?;
                let file = detail
                    .files
                    .iter()
                    .find(|file| file.path == path)
                    .context("Changes are out of date. Refresh the workspace.")?;
                git::snapshot(state, &detail, file, side)
            })?),
            request @ (Request::ImageDiffSide(..) | Request::ImageDiffResource(..)) => {
                let (comparison, base, path, side, expected) = match request {
                    Request::ImageDiffSide(comparison, base, path, side) => {
                        (comparison, base, path, side, None)
                    }
                    Request::ImageDiffResource(comparison, base, path, side, expected) => {
                        (comparison, base, path, side, Some(expected))
                    }
                    _ => unreachable!(),
                };
                session.call(|state| {
                    let detail = self.patch_files(root, state, comparison)?;
                    ensure!(
                        detail.base == base,
                        "Changes are out of date. Refresh the workspace."
                    );
                    let file = detail
                        .files
                        .iter()
                        .find(|file| file.path == path)
                        .context("Changes are out of date. Refresh the workspace.")?;
                    match expected {
                        Some(expected) => value(git::image_diff_resource(
                            state,
                            &detail,
                            file,
                            side,
                            expected.as_ref(),
                        )?),
                        None => value(git::image_diff_side(state, &detail, file, side)?),
                    }
                })
            }
            Request::Stage(expected, paths, staged) => {
                let _guard = self.mutations.lock().unwrap();
                git::stage(root, &expected, &paths, staged)?;
                session.invalidate();
                value(())
            }
            Request::FileChanges(path, options) => {
                value(session.call(|state| git::file_changes(state, &path, options))?)
            }
            Request::FileChangesBatch(requests) => {
                value(session.call(|state| git::file_changes_batch(state, &requests))?)
            }
            Request::FileVersions(paths) => value(session.call(|state| {
                Ok(paths
                    .iter()
                    .map(|path| git::file_version(state, path).ok())
                    .collect::<Vec<_>>())
            })?),
            Request::SourceHistory(target, offset) => {
                value(session.call(|state| git::source_history(state.root(), &target, offset))?)
            }
            Request::BlameBaseline(path, head) => {
                value(session.call(|state| git::blame_baseline(state, &path, &head))?)
            }
            Request::Blame(path, head, first, last) => {
                value(session.call(|state| git::blame_lines(state, &path, &head, first, last))?)
            }
            Request::FileVersion(path) => {
                value(session.call(|state| git::file_version(state, &path))?)
            }
            Request::LayerSnapshot(path, layer, side) => {
                value(session.call(|state| git::layer_snapshot(state, &path, layer, side))?)
            }
            Request::EditFile(edit) => {
                let _guard = self.mutations.lock().unwrap();
                git::edit_file(&session.open_state()?, &edit)?;
                session.invalidate();
                value(())
            }
            Request::CommitState => value(git::commit_state(root)?),
            Request::StagedCommitContext(expected) => {
                value(git::staged_commit_context(root, &expected)?)
            }
            Request::CreateCommit(expected, message) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::create_commit(root, &expected, &message);
                session.invalidate();
                value(result?)
            }
            Request::StageOperation(ref expected, ref paths, staged)
            | Request::StageWithHistory(ref expected, ref paths, staged) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::stage_operation(root, expected, paths, staged);
                session.invalidate();
                let operation = result?;
                if matches!(request, Request::StageWithHistory(..)) {
                    value(operation)
                } else {
                    value(())
                }
            }
            Request::EditOperation(ref edit) | Request::EditWithHistory(ref edit) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::edit_operation(root, edit);
                session.invalidate();
                let operation = result?;
                if matches!(request, Request::EditWithHistory(..)) {
                    value(operation)
                } else {
                    value(())
                }
            }
            Request::OperationHistory => value(git::operation_history(root)?),
            Request::GitManagement => value(git::git_management(root)?),
            Request::PreviewWorktreeRemoval(path, reference) => {
                value(git::preview_worktree_removal(root, &path, &reference)?)
            }
            Request::CompareUpstream(source, upstream) => {
                value(git::compare_upstream(root, &source, &upstream)?)
            }
            Request::PushOptions(source) => value(git::push_options(root, &source)?),
            Request::PushBranches(remote) => value(git::push_branches(root, &remote)?),
            Request::PreviewPush(request) => value(git::preview_push(root, request)?),
            Request::ManageGit(operation) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::manage_git(root, operation);
                session.invalidate();
                value(result?)
            }
            Request::RestoreHistoryText(id, undo) => {
                value(git::restore_history_text(root, id, undo)?)
            }
            Request::UndoOperation(id) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::undo_operation(root, id);
                session.invalidate();
                value(result?)
            }
            Request::ReplayGitHistory(id, undo) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::replay_operation(root, id, undo);
                session.invalidate();
                value(result?)
            }
            Request::CanCherryPick(tip, targets) => {
                value(git::can_cherry_pick(root, &tip, &targets)?)
            }
            Request::HistoryEditPlan(tip, targets) => {
                value(git::prepare_history_plan(root, tip, &targets)?)
            }
            Request::HistoryResetPlan(tip, target) => {
                value(git::prepare_history_reset(root, tip, &target)?)
            }
            Request::HistoryAmendMessage(tip, expected) => {
                value(git::amend_message(root, &tip, &expected)?)
            }
            Request::HistoryRewriteRecord(branch, oid) => {
                value(git::rewrite_record(root, &branch, &oid))
            }
            Request::HistoryEditProgress => {
                let _guard = self.mutations.lock().unwrap();
                value(git::history_edit_progress(root))
            }
            Request::RecoverHistoryBackup => {
                let _guard = self.mutations.lock().unwrap();
                value(git::recover_backup(root)?)
            }
            Request::EditHistory(edit, confirmed) => {
                let _guard = self.mutations.lock().unwrap();
                value(git::run_history_edit(root, edit, confirmed)?)
            }
            Request::ConflictSession => value(session.call(git::conflict_session)?),
            Request::ConflictFileData(path) => {
                value(session.call(|state| git::conflict_file_data(state, &path))?)
            }
            Request::ResolveConflictFile(path, expected, resolution) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::resolve_conflict_file(root, &path, &expected, resolution);
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles
                    .invalidate(|candidate| is_subrepo || candidate == Path::new(&path));
                session.invalidate();
                value(result?)
            }
            Request::ConflictOperation(action) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::run_conflict_operation(root, action);
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles.invalidate(|_| true);
                session.invalidate();
                value(result?)
            }
            Request::StashList => value(git::stash_list(root)?),
            Request::StashSave(request) => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::stash_save(root, request);
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles.invalidate(|_| true);
                session.invalidate();
                value(result?)
            }
            Request::StashApply { selector, oid, pop } => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::stash_apply(root, &selector, &oid, pop);
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles.invalidate(|_| true);
                session.invalidate();
                value(result?)
            }
            Request::StashDrop { selector, oid } => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::stash_drop(root, &selector, &oid);
                session.invalidate();
                value(result?)
            }
            Request::RestoreFileFromRevision {
                revision,
                source_path,
                target_path,
            } => {
                let _guard = self.mutations.lock().unwrap();
                let result =
                    git::restore_file_from_revision(root, &revision, &source_path, &target_path);
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles
                    .invalidate(|candidate| is_subrepo || candidate == Path::new(&target_path));
                session.invalidate();
                value(result?)
            }
            Request::Reflog {
                reference,
                query,
                offset,
            } => value(git::reflog(root, &reference, &query, offset)?),
            Request::HistoryReflogResetPlan(tip, target) => {
                value(git::prepare_reflog_reset(root, tip, &target)?)
            }
            Request::ExportPatch(source) => value(git::export_patch(root, &source)?),
            Request::PreviewApplyPatch { patch, three_way } => {
                value(git::preview_apply_patch(root, &patch, three_way)?)
            }
            Request::ApplyPatch { patch, three_way } => {
                let _guard = self.mutations.lock().unwrap();
                let result = git::apply_patch(root, &patch, three_way);
                self.locator_paths.mark_stale();
                self.locator_probe.clear();
                self.locator_titles.invalidate(|_| true);
                session.invalidate();
                value(result?)
            }
            _ => anyhow::bail!("Unsupported Git request for subrepository"),
        }
    }

    fn patch_files(
        &self,
        root: &Path,
        state: &git::RepoState,
        comparison: git::Comparison,
    ) -> Result<Arc<git::Changes>> {
        if comparison.commit_target().is_some()
            && let Some((cached_root, detail)) = self.review_commit.lock().unwrap().as_ref()
            && cached_root == root
            && detail.comparison == comparison
        {
            return Ok(detail.clone());
        }
        let detail = Arc::new(git::review_files(state, comparison)?);
        self.remember_commit(root, &detail);
        Ok(detail)
    }

    fn remember_commit(&self, root: &Path, detail: &Arc<git::Changes>) {
        if detail.comparison.commit_target().is_some() {
            *self.review_commit.lock().unwrap() = Some((root.to_owned(), detail.clone()));
        }
    }

    fn terminal_command(&self, id: u64, command: pty::Command) -> Result<Value> {
        self.terminals
            .lock()
            .unwrap()
            .get(&id)
            .context("The remote terminal is closed")?
            .commands
            .send(command)
            .context("The remote terminal has exited")?;
        value(())
    }
}

fn value(value: impl Serialize) -> Result<Value> {
    Ok(to_value(value)?)
}

const MAX_REMOTE_CONFIG_BYTES: usize = 1024 * 1024;

fn read_remote_config() -> Result<Option<Bytes>> {
    use std::io::Read as _;

    let Some(path) = std::env::var_os("STROLL_CONFIG")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::config_dir().map(|dir| dir.join("stroll/config.toml")))
    else {
        return Ok(None);
    };
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("Could not read remote configuration {}", path.display())
            });
        }
    };
    ensure!(
        file.metadata()?.is_file(),
        "Remote configuration path is not a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_REMOTE_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_REMOTE_CONFIG_BYTES,
        "Remote configuration file exceeds size limit"
    );
    Ok(Some(Bytes(bytes)))
}

fn browse_path(path: &str, base: Option<&str>) -> Result<std::path::PathBuf> {
    use std::path::Path;
    ensure!(!path.contains('\0'), "Invalid remote path");
    if path.starts_with('/') {
        return Ok(path.into());
    }
    let home = dirs::home_dir().context("Could not locate the remote home directory")?;
    if path == "~" {
        return Ok(home);
    }
    if let Some(relative) = path.strip_prefix("~/") {
        return Ok(home.join(relative.trim_start_matches('/')));
    }
    let base = base
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .unwrap_or(&home);
    Ok(base.join(path))
}

pub fn serve() -> Result<()> {
    let mut output = BufWriter::new(io::stdout().lock());
    let (results, replies) = mpsc::sync_channel::<WireReply>(16);
    let server = Arc::new(Server {
        watch_replies: Some(results.clone()),
        ..Default::default()
    });
    let (jobs, queue) = mpsc::sync_channel::<Call>(16);
    let (terminals, terminal_queue) = mpsc::sync_channel::<Call>(16);
    serve_queue(&server, &results, queue, 4);
    serve_queue(&server, &results, terminal_queue, 1);
    drop(server);
    thread::spawn(move || {
        let mut input = BufReader::new(io::stdin().lock());
        while let Ok(Some(call)) = read_frame::<Call>(&mut input) {
            let queue = match call.request {
                Request::TerminalOpen(_)
                | Request::TerminalOpenAt(..)
                | Request::TerminalOpenWithTitle(..)
                | Request::TerminalInput(..)
                | Request::TerminalResize(..)
                | Request::TerminalPoll(_)
                | Request::TerminalPollWithExitStatus(_)
                | Request::TerminalClose(_) => &terminals,
                _ => &jobs,
            };
            if queue.send(call).is_err() {
                break;
            }
        }
    });
    drop(results);
    for mut reply in replies {
        if let Err(error) = write_frame(&mut output, &reply) {
            if error.downcast_ref::<io::Error>().is_some() {
                return Err(error);
            }
            reply.result = Err(format!("{error:#}"));
            write_frame(&mut output, &reply)?;
        }
    }
    Ok(())
}

fn serve_queue(
    server: &Arc<Server>,
    results: &mpsc::SyncSender<WireReply>,
    queue: mpsc::Receiver<Call>,
    workers: usize,
) {
    let queue = Arc::new(Mutex::new(queue));
    for _ in 0..workers {
        let queue = queue.clone();
        let server = server.clone();
        let results = results.clone();
        thread::spawn(move || {
            loop {
                let job = queue.lock().unwrap().recv();
                let Ok(Call { id, request }) = job else { break };
                let result = server
                    .request(request)
                    .map_err(|error| format!("{error:#}"));
                if results.send(WireReply { id, result }).is_err() {
                    break;
                }
            }
        });
    }
}

fn external_server(id: &str) -> Result<crate::language::external::ExternalLsp> {
    crate::language::external::load()?
        .into_iter()
        .find(|server| !server.disabled && server.id == id)
        .with_context(|| format!("Unknown external language server {id:?}"))
}

fn worktree_lsp(root: &std::path::Path) -> Result<crate::language::worktree::WorktreeLsp> {
    let environment = std::cell::OnceCell::new();
    crate::language::worktree::WorktreeLsp::load(root, |server| {
        #[cfg(unix)]
        let variables = environment
            .get_or_init(|| login_environment(root).ok())
            .as_ref();
        #[cfg(not(unix))]
        let variables = environment
            .get_or_init(|| None::<HashMap<std::ffi::OsString, std::ffi::OsString>>)
            .as_ref();
        let executable = server
            .executable_variable()
            .and_then(|name| lsp_variable(name, variables));
        match executable {
            Some(executable) => (server.environment_command(executable), false),
            None => (server.default_command(), true),
        }
    })
}

type LspEnvironment = HashMap<std::ffi::OsString, std::ffi::OsString>;

fn lsp_environment(project: &Path) -> Result<Option<LspEnvironment>> {
    #[cfg(unix)]
    return login_environment(project).map(Some);
    #[cfg(not(unix))]
    {
        let _ = project;
        Ok(None)
    }
}

fn lsp_variable(name: &str, environment: Option<&LspEnvironment>) -> Option<std::ffi::OsString> {
    match environment {
        Some(environment) => environment.get(std::ffi::OsStr::new(name)).cloned(),
        None => std::env::var_os(name),
    }
}

fn lsp_home(environment: Option<&LspEnvironment>) -> Result<PathBuf> {
    lsp_variable("STROLL_HOME", environment)
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".stroll")))
        .context("Could not determine the remote Stroll directory")
}

fn lsp_account(home: &Path, environment: Option<&LspEnvironment>) -> String {
    let account = lsp_variable(if cfg!(windows) { "USERNAME" } else { "USER" }, environment)
        .unwrap_or_default();
    format!("{}:{}", account.to_string_lossy(), home.display())
}

fn decode_launch(options: &str) -> Result<super::LspLaunch> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(options)?)?)
}

fn lsp_root(options: &super::LspLaunch) -> Result<PathBuf> {
    let root = crate::repository::repository_root(&options.repository)?;
    let relative = options.project.strip_prefix(&root)?;
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(name) if name != ".git")),
        "Invalid language server directory"
    );
    ensure!(
        options.project.canonicalize()? == options.project && options.project.is_dir(),
        "Invalid language server directory"
    );
    Ok(root)
}

fn snapshot_server(
    root: &Path,
    id: &str,
    fingerprint: &str,
    snapshot: &Path,
) -> Result<WorktreeServer> {
    let snapshot = LspSnapshot::read(snapshot)?;
    ensure!(
        snapshot.root == root,
        "The language server snapshot is for another worktree"
    );
    let server = snapshot
        .config
        .entry(id)
        .filter(|server| server.enabled())
        .with_context(|| format!("Unknown worktree language server {id:?}"))?;
    ensure!(
        server.fingerprint == fingerprint,
        "The worktree language server configuration changed before launch"
    );
    Ok(server.clone())
}

fn managed_server(
    options: &super::LspLaunch,
    root: &Path,
    environment: Option<&LspEnvironment>,
) -> Result<Option<LanguageServer>> {
    Ok(match &options.server {
        super::LspTarget::Builtin(server) => server
            .bundle()
            .filter(|_| {
                server
                    .executable_variable()
                    .and_then(|name| lsp_variable(name, environment))
                    .is_none()
            })
            .map(|_| *server),
        super::LspTarget::Worktree {
            id,
            fingerprint,
            snapshot,
        } => snapshot_server(root, id, fingerprint, snapshot)?.managed,
        super::LspTarget::External { .. } => None,
    })
}

pub fn serve_lsp_setup(options: &str) -> Result<()> {
    let mut output = BufWriter::new(io::stdout().lock());
    let installed = (|| {
        let options = decode_launch(options)?;
        let root = lsp_root(&options)?;
        let environment = lsp_environment(&options.project)?;
        let server = managed_server(&options, &root, environment.as_ref())?
            .context("The selected language server does not use managed tools")?;
        let tools = Tools::new(lsp_home(environment.as_ref())?)?;
        tools.install(server.bundle().unwrap(), environment.as_ref(), |progress| {
            let _ = write_frame(&mut output, &super::LspSetupEvent::Progress(progress));
        })
    })();
    let event = match installed {
        Ok(installed) => super::LspSetupEvent::Installed(installed),
        Err(error) => super::LspSetupEvent::Failed(format!("{error:#}")),
    };
    write_frame(&mut output, &event)
}

pub fn serve_lsp(options: &str) -> Result<()> {
    let options = decode_launch(options)?;
    let root = lsp_root(&options)?;
    let environment = lsp_environment(&options.project)?;
    let tools = options
        .managed
        .as_ref()
        .map(|_| Tools::new(lsp_home(environment.as_ref())?))
        .transpose()?;
    let installed = tools.as_ref().zip(options.managed.as_ref());
    let mut command = match options.server {
        super::LspTarget::Worktree {
            id,
            fingerprint,
            snapshot,
        } => snapshot_server(&root, &id, &fingerprint, &snapshot)?.command(
            &options.project,
            environment.as_ref(),
            installed,
        )?,
        super::LspTarget::External { id } => {
            let server = external_server(&id)?;
            let mut command = server.command();
            command.current_dir(&options.project);
            crate::process::apply_environment(
                command,
                environment.as_ref(),
                Some(&server.server.env),
            )
        }
        super::LspTarget::Builtin(server) => {
            let mut command = if let Some(executable) = server
                .executable_variable()
                .and_then(|name| lsp_variable(name, environment.as_ref()))
            {
                server.environment_command(executable)
            } else if let Some((tools, installed)) = installed {
                tools.command(server, installed, None, environment.as_ref())?
            } else {
                ensure!(
                    server.bundle().is_none(),
                    "Managed language tools have not been installed"
                );
                server.default_command_for_root(&options.project)
            };
            command.current_dir(&options.project);
            let command = crate::process::apply_environment(command, environment.as_ref(), None);
            #[cfg(target_os = "linux")]
            let mut command = command;
            #[cfg(target_os = "linux")]
            if server == LanguageServer::Rust
                && !environment
                    .as_ref()
                    .is_some_and(|env| env.contains_key(std::ffi::OsStr::new("MALLOC_ARENA_MAX")))
                && std::env::var_os("MALLOC_ARENA_MAX").is_none()
            {
                command.env("MALLOC_ARENA_MAX", "2");
            }
            command
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        // Isolate the remote LSP into its own process group so KillLspMemory reaps the entire tree.
        unsafe {
            libc::setpgid(0, 0);
        }
        #[cfg(target_os = "linux")]
        {
            unsafe {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            }
            let _ = std::fs::write("/proc/self/oom_score_adj", b"700");
        }
        #[cfg(target_os = "linux")]
        if let Some(path) = &options.memory {
            // Memory reporting is optional and must not prevent the language server from starting.
            let _ = publish_lsp_process(path);
        }
        let error = command.exec();
        Err(error).with_context(|| {
            format!(
                "Could not start {} in the remote login shell environment",
                command.get_program().to_string_lossy()
            )
        })
    }
    #[cfg(not(unix))]
    {
        ensure!(
            command.status()?.success(),
            "The language server exited unsuccessfully"
        );
        Ok(())
    }
}

fn decode_agent_launch(options: &str) -> Result<crate::agent::AgentLaunch> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(options)?)?)
}

fn validate_agent_launch(launch: &crate::agent::AgentLaunch) -> Result<PathBuf> {
    let root = crate::repository::repository_root(&launch.repository)?;
    let cwd = launch
        .cwd
        .canonicalize()
        .context("Invalid agent working directory")?;
    ensure!(
        cwd == launch.cwd && cwd.is_dir(),
        "Invalid agent working directory"
    );

    let inside_root = cwd.strip_prefix(&root).is_ok_and(|relative| {
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(name) if name != ".git"))
    });
    if !inside_root {
        let cwd_root = crate::repository::repository_root(&cwd)?;
        ensure!(
            crate::repository::common_dir(&root)? == crate::repository::common_dir(&cwd_root)?,
            "Agent working directory does not belong to the repository"
        );
    }

    let command = launch.profile.command.trim();
    ensure!(
        !command.is_empty() && !command.contains(char::is_control),
        "Invalid agent command"
    );
    ensure!(
        launch.profile.args.iter().all(|arg| !arg.contains('\0')),
        "Invalid agent arguments"
    );
    ensure!(
        launch.profile.env.iter().all(|(key, value)| {
            !key.is_empty()
                && !key.contains(['=', '\0'])
                && !key.contains(char::is_control)
                && !value.contains('\0')
        }),
        "Invalid agent environment variables"
    );
    if let Some(session_path) = &launch.session_path {
        ensure!(
            !session_path.as_os_str().is_empty() && !session_path.to_string_lossy().contains('\0'),
            "Invalid agent session path"
        );
    }

    Ok(cwd)
}

pub fn serve_agent(options: &str) -> Result<()> {
    let launch = decode_agent_launch(options)?;
    let cwd = validate_agent_launch(&launch)?;
    let environment = lsp_environment(&cwd)?;

    let program = crate::agent::discovery::resolve_executable(
        &launch.profile.command,
        environment.as_ref(),
        &launch.profile.env,
    )
    .unwrap_or_else(|| PathBuf::from(&launch.profile.command));

    let launch_args = crate::agent::launch_args(&launch);
    let mut command = std::process::Command::new(program);
    command.args(&launch_args);
    command.current_dir(&cwd);
    if let Some(environment) = &environment {
        command.env_clear().envs(environment);
    }
    command.envs(&launch.profile.env);

    super::agent_proxy::run_stdio_proxy(
        command,
        launch.profile.protocol,
        &launch_args,
        &launch.profile.env,
    )
}

#[cfg(unix)]
fn login_environment(
    directory: &std::path::Path,
) -> Result<HashMap<std::ffi::OsString, std::ffi::OsString>> {
    let shell = std::env::var_os("SHELL")
        .context("The SSH session did not provide the remote account's default shell")?;
    // Load interactive startup files and keep their output off the protocol stream.
    let output = crate::process::login_shell(&shell, directory, "-ilc")
        .output()
        .context("Could not start the remote account's default login shell")?;
    ensure!(
        output.status.success(),
        "Could not read the remote login shell environment: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    crate::process::parse_login_environment(&output.stdout)
        .context("Could not read the remote login shell environment")
}
