use rust_i18n::t;

#[cfg(feature = "desktop")]
mod edit_history;
pub(crate) mod files;
pub(crate) mod markdown_title;
pub(crate) mod resources;
mod selection;
pub(crate) use selection::{Worktree, local_worktrees};
pub(crate) mod subrepos;
#[cfg(feature = "desktop")]
pub(crate) use subrepos::{SubRepoKind, SubRepository, resolve_subrepo_owner};
#[cfg(feature = "desktop")]
mod search_history;
#[cfg(feature = "desktop")]
mod session_state;
#[cfg(feature = "desktop")]
mod state;
pub(crate) mod worktree_identity;
#[cfg(feature = "desktop")]
mod worktree_state;
#[cfg(feature = "desktop")]
pub(crate) use edit_history::{DraftRelocation, SavedEditHistory};

pub(crate) use selection::{
    DirectoryEntry, DirectoryListing, common_dir, directory_name, is_repository_root,
    repository_root,
};
#[cfg(feature = "desktop")]
pub(crate) use selection::{RecentRepository, project_name, ssh_project_name};
#[cfg(feature = "desktop")]
pub(crate) use session_state::{AppSession, SavedWindow};
#[cfg(feature = "desktop")]
pub(crate) use worktree_state::WorktreeState;

use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};
#[cfg(feature = "desktop")]
use std::{collections::BTreeSet, io::BufWriter, sync::Arc};

#[cfg(feature = "desktop")]
use anyhow::bail;
use anyhow::{Context, Result, ensure};
#[cfg(feature = "desktop")]
use gpui_base::input::{InvalidUtf8, Rope, RopeBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

#[cfg(feature = "desktop")]
use crate::{
    remote::{Bytes, RepoPath, Request, SshSession, SshTarget},
    session::WorktreeSession,
    tabs::TabSession,
};

pub(crate) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd" | "mdx"
            )
        })
}

pub(crate) const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(feature = "desktop")]
pub(crate) const LARGE_FILE_MODE_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(feature = "desktop")]
pub(crate) const LONG_LINE_THRESHOLD_BYTES: usize = 20_000;
#[cfg(feature = "desktop")]
pub(crate) const MAX_EDITABLE_LOCAL_FILE_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;

#[cfg(not(feature = "desktop"))]
#[derive(Clone)]
pub(crate) enum NoSsh {}

#[cfg(not(feature = "desktop"))]
impl NoSsh {
    pub(crate) fn call<T>(&self, _: crate::remote::Request) -> Result<T> {
        match *self {}
    }
}

#[derive(Clone)]
pub struct Repository {
    #[cfg(feature = "desktop")]
    pub(crate) ssh: Option<SshSession>,
    #[cfg(not(feature = "desktop"))]
    pub(crate) ssh: Option<NoSsh>,
    #[cfg(feature = "desktop")]
    remote_identity: Option<String>,
    #[cfg(feature = "desktop")]
    remote_resource_read: bool,
    #[cfg(feature = "desktop")]
    remote_resource_chunks: bool,
    #[cfg(feature = "desktop")]
    pub(crate) remote_agent_config: Option<crate::agent::RemoteAgentConfig>,
    #[cfg(feature = "desktop")]
    pub(crate) worktree_state: Option<WorktreeState>,
    #[cfg(feature = "desktop")]
    language_resources:
        std::sync::Arc<std::sync::OnceLock<crate::language::resources::LanguageResources>>,
    #[cfg(feature = "desktop")]
    pub(crate) worktree_lsp:
        std::sync::Arc<std::sync::RwLock<std::sync::Arc<crate::language::worktree::WorktreeLsp>>>,
    pub root: PathBuf,
    pub name: String,
    pub branch: String,
    pub children: BTreeMap<PathBuf, Vec<Entry>>,
    pub(crate) common_dir: PathBuf,
    #[cfg(feature = "desktop")]
    pub(crate) lazy_tree: bool,
    #[cfg(feature = "desktop")]
    document_batches: std::sync::Arc<std::sync::OnceLock<bool>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub directory: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) symlink: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) broken_symlink: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) symlink_target: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ignored: bool,
}

impl Entry {
    pub(crate) fn is_openable_file(&self) -> bool {
        !self.directory && !self.broken_symlink
    }
}

pub(crate) fn path_contains_git_dir(path: &Path) -> bool {
    path.components()
        .any(|part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")))
}

impl Repository {
    #[cfg(feature = "desktop")]
    pub(crate) fn language_resources(&self) -> &crate::language::resources::LanguageResources {
        self.language_resources
            .get_or_init(|| crate::language::resources::LanguageResources::load(Some(self)))
    }

    pub fn open(path: &Path) -> Result<Self> {
        #[cfg(feature = "desktop")]
        if let Some(target) = SshTarget::parse(path)? {
            let path = target.path.clone();
            return Self::open_ssh(SshSession::connect(target)?, path);
        }
        Self::open_root(repository_root(path)?)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn open_ssh(ssh: SshSession, path: PathBuf) -> Result<Self> {
        let version = crate::remote::LAZY_TREE_VERSION;
        let lazy_tree = ssh
            .call::<u32>(Request::Hello(version))
            .is_ok_and(|reply| reply == version);
        let request = if lazy_tree {
            Request::OpenWorkspace(path)
        } else {
            Request::Open(path)
        };
        let info: RepositoryInfo = ssh.call(request)?;
        let remote_agent_config = match ssh.remote_agent_config() {
            Ok(config) => config,
            Err(error) => {
                eprintln!("Could not load remote agent configuration: {error:#}");
                None
            }
        };
        let root = ssh.target().locator(&info.root);
        let common_dir = ssh.target().locator(&info.common_dir);
        let remote_identity = Some(format!("{}\0{}", ssh.target().authority(), info.identity));
        Ok(Self {
            ssh: Some(ssh),
            remote_identity,
            #[cfg(feature = "desktop")]
            remote_resource_read: info.resource_read,
            #[cfg(feature = "desktop")]
            remote_resource_chunks: info.resource_chunks,
            #[cfg(feature = "desktop")]
            remote_agent_config,
            #[cfg(feature = "desktop")]
            worktree_state: None,
            #[cfg(feature = "desktop")]
            language_resources: Default::default(),
            #[cfg(feature = "desktop")]
            worktree_lsp: Default::default(),
            root,
            common_dir,
            name: info.name,
            branch: info.branch,
            children: info.children,
            lazy_tree,
            #[cfg(feature = "desktop")]
            document_batches: Default::default(),
        })
    }

    pub(crate) fn open_root(root: PathBuf) -> Result<Self> {
        let common_dir = selection::common_dir(&root)?;
        let name = directory_name(&root);
        let branch = files::branch(&root);
        let children = files::scan_directories(&root, vec![PathBuf::new()])?;
        Ok(Self {
            ssh: None,
            #[cfg(feature = "desktop")]
            remote_identity: None,
            #[cfg(feature = "desktop")]
            remote_resource_read: false,
            #[cfg(feature = "desktop")]
            remote_resource_chunks: false,
            #[cfg(feature = "desktop")]
            remote_agent_config: None,
            #[cfg(feature = "desktop")]
            worktree_state: None,
            #[cfg(feature = "desktop")]
            language_resources: Default::default(),
            #[cfg(feature = "desktop")]
            worktree_lsp: Default::default(),
            root,
            name,
            branch,
            children,
            common_dir,
            #[cfg(feature = "desktop")]
            lazy_tree: true,
            #[cfg(feature = "desktop")]
            document_batches: Default::default(),
        })
    }

    #[cfg(feature = "desktop")]
    fn file_tree(paths: Vec<PathBuf>) -> BTreeMap<PathBuf, Vec<Entry>> {
        let mut entries = BTreeMap::<PathBuf, BTreeSet<(bool, PathBuf)>>::new();
        for path in paths {
            let path = path.as_path();
            for (index, child) in path
                .ancestors()
                .take_while(|p| !p.as_os_str().is_empty())
                .enumerate()
            {
                entries
                    .entry(child.parent().unwrap_or(Path::new("")).to_owned())
                    .or_default()
                    .insert((index == 0, child.to_owned()));
            }
        }
        entries
            .into_iter()
            .map(|(path, entries)| {
                let entries = entries
                    .into_iter()
                    .map(|(file, path)| Entry {
                        path,
                        directory: !file,
                        symlink: false,
                        broken_symlink: false,
                        symlink_target: None,
                        ignored: false,
                    })
                    .collect();
                (path, entries)
            })
            .collect()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn supports_document_batches(&self) -> bool {
        *self.document_batches.get_or_init(|| {
            self.ssh.as_ref().is_none_or(|ssh| {
                let version = crate::remote::DOCUMENT_BATCH_VERSION;
                ssh.call::<u32>(Request::Hello(version))
                    .is_ok_and(|reply| reply == version)
            })
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn fast_document_paths(&self) -> Result<Vec<PathBuf>> {
        if let Some(ssh) = &self.ssh {
            ssh.call(Request::FastDocumentPaths)
        } else {
            files::fast_document_paths(&self.root)
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn document_paths(&self) -> Result<Option<Vec<PathBuf>>> {
        let Some(ssh) = &self.ssh else {
            return files::scan_document_paths(&self.root).map(Some);
        };
        let version = crate::remote::DOCUMENT_PATHS_VERSION;
        if ssh
            .call::<u32>(Request::Hello(version))
            .is_ok_and(|reply| reply == version)
        {
            return ssh.call(Request::DocumentPaths).map(Some);
        }
        Ok(None)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn complete_tree(&self) -> Result<Self> {
        let mut snapshot = self.clone();
        let Some(ssh) = &self.ssh else {
            snapshot.children = files::scan_tree(&self.root)?;
            snapshot.branch = files::branch(&self.root);
            return Ok(snapshot);
        };
        if ssh.supports_workspace_files() {
            (snapshot.children, snapshot.branch) = ssh.call(Request::TreeSnapshot)?;
        } else if ssh.supports_locator() {
            snapshot.children = Self::file_tree(ssh.call(Request::LocatorPaths)?);
            if let Some(tree) = self
                .worktrees()?
                .into_iter()
                .find(|tree| tree.root == self.root)
            {
                snapshot.branch = tree.reference;
            }
        } else {
            // Older helpers only return the file tree when opening a new connection.
            let fresh = Self::open(&self.root)?;
            ensure!(
                fresh.root == self.root && fresh.storage_key() == self.storage_key(),
                "The remote repository changed while refreshing"
            );
            snapshot.children = fresh.children;
            snapshot.branch = fresh.branch;
        }
        Ok(snapshot)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn git_backend(&self) -> crate::git::Backend {
        crate::git::Backend::new(self.root.clone(), self.ssh.clone())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn git_backend_for(&self, subrepo: Option<&Path>) -> Result<crate::git::Backend> {
        match subrepo {
            None => Ok(self.git_backend()),
            Some(rel) => crate::git::Backend::for_subrepo(&self.root, rel, self.ssh.clone()),
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn scan_subrepositories(&self) -> Result<Vec<SubRepository>> {
        if let Some(ssh) = &self.ssh {
            if !ssh.supports_subrepos() {
                return Ok(Vec::new());
            }
            return ssh.call(Request::ScanSubRepositories);
        }
        subrepos::scan_subrepositories(&self.root)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn allows_ai_hover(&self, path: &Path) -> bool {
        match &self.ssh {
            Some(ssh) => {
                ssh.supports_ai_context()
                    && RepoPath::from_local(path).ok().is_some_and(|path| {
                        ssh.call::<bool>(Request::AllowsHoverTranslation(path))
                            .unwrap_or(false)
                    })
            }
            None => crate::ai::context::allowed_hover_source(&self.root, path),
        }
    }

    pub(crate) fn resolve(&self, path: &Path) -> Result<PathBuf> {
        ensure!(self.ssh.is_none(), t!("storage.no_local_path"));
        resolve_file(&self.root, path)
    }

    /// Uses relative keys for the local worktree and absolute keys for standalone buffers.
    #[cfg(feature = "desktop")]
    pub(crate) fn local_file_key(&self, path: &Path) -> Result<PathBuf> {
        ensure!(path.is_absolute(), t!("storage.local_regular_file"));
        let target = canonical_local_file(path)?;
        ensure!(target.to_str().is_some(), t!("storage.local_path_encoding"));
        if self.ssh.is_none()
            && let Ok(relative) = target.strip_prefix(&self.root)
        {
            return Ok(relative.to_owned());
        }
        Ok(target)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn storage_key(&self) -> &[u8] {
        if let Some(state) = &self.worktree_state {
            return state.storage_key();
        }
        self.remote_identity
            .as_ref()
            .map_or(self.root.as_os_str().as_encoded_bytes(), |key| {
                key.as_bytes()
            })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn same_worktree(&self, other: &Self) -> bool {
        match (&self.worktree_state, &other.worktree_state) {
            (Some(left), Some(right)) => left.id == right.id,
            (None, None) => self.storage_key() == other.storage_key(),
            _ => false,
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn checkout_key(&self) -> &[u8] {
        self.worktree_state
            .as_ref()
            .map_or_else(|| self.storage_key(), |state| state.id.as_bytes())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn source_path(&self, uri: &str) -> Option<PathBuf> {
        let uri = url::Url::parse(uri).ok()?;
        if uri.scheme() != "file" {
            return None;
        }
        if let Some(target) = SshTarget::parse(&self.root).ok().flatten() {
            if uri.host().is_some() {
                return None;
            }
            let path = percent_encoding::percent_decode_str(uri.path())
                .decode_utf8()
                .ok()?;
            let root = target.path.to_str()?;
            let relative = path
                .strip_prefix(root.trim_end_matches('/'))?
                .strip_prefix('/')?;
            if relative
                .split('/')
                .any(|part| matches!(part, "" | "." | ".." | ".git") || part.contains('\\'))
            {
                return None;
            }
            return Some(PathBuf::from(relative));
        }
        let path = uri.to_file_path().ok()?;
        // Windows file URIs omit the extended-length prefix found in canonical paths.
        #[cfg(windows)]
        let path = path.canonicalize().ok()?;
        let relative = path.strip_prefix(&self.root).ok()?;
        (!relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(name) if name != ".git")))
        .then(|| relative.to_owned())
    }

    pub(crate) fn exists(&self, path: &Path) -> bool {
        #[cfg(feature = "desktop")]
        if let Some(ssh) = &self.ssh {
            return RepoPath::from_local(path)
                .and_then(|path| ssh.call::<bool>(Request::Exists(path)))
                .unwrap_or(false);
        }
        self.resolve(path).is_ok()
    }

    pub(crate) fn bytes(&self, path: &Path, asset: bool) -> Result<Vec<u8>> {
        #[cfg(feature = "desktop")]
        if let Some(ssh) = &self.ssh {
            return read_remote_bytes(ssh, path, asset);
        }
        if asset {
            read_asset(&self.root, path)
        } else {
            read_bytes(&self.resolve(path)?)
        }
    }

    pub(crate) fn bytes_if_present(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        #[cfg(feature = "desktop")]
        if let Some(ssh) = &self.ssh {
            let remote = RepoPath::from_local(path)?;
            if ssh.supports_workspace_files() {
                let bytes: Option<Bytes> = ssh.call(Request::ReadForSync(remote))?;
                return Ok(bytes.map(|bytes| bytes.0));
            }
            return match self.bytes(path, false) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(_) if !ssh.call::<bool>(Request::Exists(remote)).unwrap_or(true) => Ok(None),
                Err(error) => Err(error),
            };
        }
        match self.bytes(path, false) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(feature = "desktop")]
    pub fn read_markdown(&self, path: &Path) -> Result<String> {
        decode_markdown(self.bytes(path, false)?)
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn read_remote_bytes(ssh: &SshSession, path: &Path, asset: bool) -> Result<Vec<u8>> {
    Ok(ssh
        .call::<Bytes>(Request::Read(RepoPath::from_local(path)?, asset))?
        .0)
}

#[cfg(feature = "desktop")]
pub(crate) fn decode_markdown(bytes: Vec<u8>) -> Result<String> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .context(t!("storage.text_only"))?;
    ensure!(!text.contains('\0'), t!("storage.text_only"));
    Ok(text.to_owned())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RepositoryInfo {
    pub identity: String,
    #[serde(default)]
    pub resource_read: bool,
    #[serde(default)]
    pub resource_chunks: bool,
    pub root: PathBuf,
    pub common_dir: PathBuf,
    pub name: String,
    pub branch: String,
    pub children: BTreeMap<PathBuf, Vec<Entry>>,
}

impl From<Repository> for RepositoryInfo {
    fn from(repo: Repository) -> Self {
        let identity = format!(
            "{:?}",
            (
                env::var("SSH_CONNECTION")
                    .unwrap_or_default()
                    .split_whitespace()
                    .skip(2)
                    .collect::<Vec<_>>(),
                env::var("USER").unwrap_or_default(),
                std::fs::read_to_string("/etc/machine-id")
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                &repo.root,
            )
        );
        Self {
            identity,
            resource_read: true,
            resource_chunks: true,
            root: repo.root,
            common_dir: repo.common_dir,
            name: repo.name,
            branch: repo.branch,
            children: repo.children,
        }
    }
}

pub(crate) const FILE_KIND_BATCH: usize = 64;

pub(super) fn unicode_encoding(bytes: &[u8]) -> Option<FileReadIssue> {
    for (prefix, issue) in [
        (&b"\xff\xfe\0\0"[..], FileReadIssue::Utf32),
        (b"\0\0\xfe\xff", FileReadIssue::Utf32),
        (b"\xff\xfe", FileReadIssue::Utf16),
        (b"\xfe\xff", FileReadIssue::Utf16),
    ] {
        if bytes.starts_with(prefix) {
            return Some(issue);
        }
    }
    None
}

pub(super) fn has_binary_signature(bytes: &[u8]) -> bool {
    [
        b"\x7fELF".as_slice(),
        b"\0asm",
        b"PK\x03\x04",
        b"%PDF-",
        b"\x1f\x8b",
        b"!<arch>\n",
    ]
    .iter()
    .any(|magic| bytes.starts_with(magic))
}

fn has_dense_nuls(nul_count: u64, byte_count: u64) -> bool {
    // An occasional NUL can occur in UTF-8 logs. Dense NULs still indicate
    // binary data or an encoding such as UTF-16 without a BOM.
    nul_count > byte_count / 16
}

fn count_nuls(bytes: &[u8]) -> u64 {
    memchr::memchr_iter(0, bytes).count() as u64
}

fn count_invalid_utf8(bytes: &[u8]) -> u64 {
    bytes
        .utf8_chunks()
        .map(|chunk| chunk.invalid().len() as u64)
        .sum()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Utf8Mode {
    Strict,
    #[cfg(feature = "desktop")]
    Preview,
}

impl Utf8Mode {
    fn check_invalid_bytes(self, invalid: u64, total: u64) -> Result<()> {
        if invalid != 0 && (self == Self::Strict || invalid > total / 32) {
            return Err(FileReadIssue::UnsupportedEncoding.into());
        }
        Ok(())
    }
}

fn probe_binary_at(path: &Path) -> Result<bool> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), t!("storage.regular_file"));
    let mut bytes = Vec::new();
    file.take(4096).read_to_end(&mut bytes)?;
    Ok(unicode_encoding(&bytes).is_none()
        && (has_binary_signature(&bytes)
            || has_dense_nuls(count_nuls(&bytes), metadata.len().max(bytes.len() as u64))))
}

impl Repository {
    pub(crate) fn probe_binary_local(&self, path: &Path) -> bool {
        self.resolve(path)
            .and_then(|path| probe_binary_at(&path))
            .unwrap_or(false)
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn probe_binary_files(
    repo: Option<&Repository>,
    paths: &[PathBuf],
) -> Result<Vec<bool>> {
    if let Some(ssh) = repo.and_then(|repo| repo.ssh.as_ref())
        && paths.iter().all(|path| !path.is_absolute())
    {
        if !ssh.supports_file_kind() {
            return Ok(vec![false; paths.len()]);
        }
        let paths = paths
            .iter()
            .map(|path| crate::remote::RepoPath::from_local(path))
            .collect::<Result<Vec<_>>>()?;
        let matches: Vec<Option<crate::remote::BinaryMatch>> =
            ssh.call(crate::remote::Request::FileKinds(paths))?;
        return Ok(matches.into_iter().map(|result| result.is_some()).collect());
    }
    Ok(paths
        .iter()
        .map(|path| {
            if path.is_absolute() {
                resolve_local_file(path)
                    .and_then(|path| probe_binary_at(&path))
                    .unwrap_or(false)
            } else {
                repo.filter(|repo| repo.ssh.is_none())
                    .is_some_and(|repo| repo.probe_binary_local(path))
            }
        })
        .collect())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum FileReadIssue {
    Binary,
    UnsupportedEncoding,
    Utf16,
    Utf32,
    TooLarge(u64),
    PermissionDenied,
}

impl std::fmt::Display for FileReadIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(_) => formatter.write_str(&t!("storage.legacy_file_limit")),
            Self::PermissionDenied => formatter.write_str(&t!("file_details.permission")),
            _ => formatter.write_str(&t!("storage.text_only")),
        }
    }
}

impl std::error::Error for FileReadIssue {}

#[derive(Serialize, Deserialize)]
pub(crate) enum EditorRead {
    Missing,
    Bytes(crate::remote::Bytes),
    Unavailable(FileReadIssue),
}

impl Repository {
    pub(crate) fn read_editor_disk(&self, path: &Path) -> Result<EditorRead> {
        let result = self.resolve(path).and_then(|target| read_bytes(&target));
        match result {
            Ok(bytes) => Ok(EditorRead::Bytes(crate::remote::Bytes(bytes))),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == ErrorKind::NotFound) =>
            {
                Ok(EditorRead::Missing)
            }
            Err(error) => match error.downcast_ref::<FileReadIssue>() {
                Some(issue) => Ok(EditorRead::Unavailable(*issue)),
                None => Err(error),
            },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FileDetails {
    pub(crate) size: u64,
    pub(crate) modified: Option<std::time::SystemTime>,
}

#[cfg(feature = "desktop")]
pub(crate) fn file_details(repo: Option<&Repository>, path: &Path) -> Result<FileDetails> {
    if path.is_absolute() {
        return file_details_at(&resolve_local_file(path)?);
    }
    let repo = repo.context(t!("storage.no_local_path"))?;
    if let Some(ssh) = &repo.ssh {
        ensure!(
            ssh.supports_file_details(),
            "Remote file details unavailable"
        );
        return ssh.call(crate::remote::Request::FileDetails(
            crate::remote::RepoPath::from_local(path)?,
        ));
    }
    file_details_at(&repo.resolve(path)?)
}

pub(crate) fn file_details_at(path: &Path) -> Result<FileDetails> {
    let metadata = fs::metadata(path)?;
    ensure!(metadata.is_file(), t!("storage.regular_file"));
    Ok(FileDetails {
        size: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

pub(crate) fn resolve_file(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.as_os_str().is_empty()
            && path.components().all(|p| matches!(p, Component::Normal(_)))
            && !path_contains_git_dir(path),
        t!("common.path_outside_repo")
    );
    let target = root.join(path).canonicalize()?;
    ensure!(
        target.is_file() && !path_contains_git_dir(&target),
        t!("storage.regular_file")
    );
    Ok(target)
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn canonical_local_file(path: &Path) -> Result<PathBuf> {
    let target = path.canonicalize()?;
    ensure!(
        target.is_file() && target.components().all(|part| part.as_os_str() != ".git"),
        t!("storage.local_regular_file")
    );
    Ok(target)
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn resolve_local_file(path: &Path) -> Result<PathBuf> {
    let target = canonical_local_file(path)?;
    ensure!(target == path, t!("storage.local_regular_file"));
    Ok(target)
}

pub(crate) fn worktree_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let paths = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    Ok(paths
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| std::str::from_utf8(path).ok())
        .map(PathBuf::from)
        .filter(|path| root.join(path).symlink_metadata().is_ok())
        .collect())
}

pub(crate) fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = crate::process::background_in_shell("git");
    command
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(path)
        .args(args)
        .stdin(std::process::Stdio::null());
    crate::git::capture_repository(command)
}

#[derive(Clone)]
pub struct Document {
    pub text: String,
    pub saved_text: String,
    pub restored: bool,
    pub conflict: bool,
    // Tracks the on-disk representation after the editor text has been normalized.
    pub mixed_newlines: bool,
    #[cfg(feature = "desktop")]
    pub(crate) missing: bool,
    #[cfg(feature = "desktop")]
    pub(crate) disk_issue: Option<FileReadIssue>,
    #[cfg(feature = "desktop")]
    pub(crate) saved_invalid_utf8: Arc<Vec<InvalidUtf8>>,
    #[cfg(feature = "desktop")]
    draft_invalid_utf8: Option<Arc<Vec<InvalidUtf8>>>,
    #[cfg(feature = "desktop")]
    pub(crate) identity: Option<LocalFileIdentity>,
    #[cfg(feature = "desktop")]
    pub(crate) large_file: bool,
    #[cfg(feature = "desktop")]
    pub(crate) max_line_bytes: usize,
    #[cfg(feature = "desktop")]
    pub(crate) longest_row: usize,
    #[cfg(feature = "desktop")]
    pub(crate) initial_rope: Option<Rope>,
    #[cfg(any(feature = "desktop", test))]
    bom: bool,
    #[cfg(any(feature = "desktop", test))]
    crlf: bool,
    #[cfg(any(feature = "desktop", test))]
    baseline: [u8; 32],
    #[cfg(any(feature = "desktop", test))]
    recovered_baseline: Option<[u8; 32]>,
}

#[cfg(feature = "desktop")]
pub(crate) type LocalFileIdentity = (u64, u64, Option<std::time::SystemTime>);

impl Document {
    #[cfg(feature = "desktop")]
    pub(crate) fn untitled() -> Self {
        Self {
            text: String::new(),
            saved_text: String::new(),
            restored: false,
            conflict: false,
            mixed_newlines: false,
            missing: false,
            disk_issue: None,
            saved_invalid_utf8: Arc::default(),
            draft_invalid_utf8: None,
            identity: None,
            large_file: false,
            max_line_bytes: 0,
            longest_row: 0,
            initial_rope: None,
            bom: false,
            crlf: false,
            baseline: digest(b""),
            recovered_baseline: None,
        }
    }

    #[cfg(feature = "desktop")]
    pub fn open(repo: &Repository, path: &Path, store: &Store) -> Result<Self> {
        Self::open_with_mode(Some(repo), path, store, Utf8Mode::Strict)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn open_local(path: &Path, store: &Store) -> Result<Self> {
        Self::open_with_mode(None, path, store, Utf8Mode::Strict)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn open_editor(
        repo: Option<&Repository>,
        path: &Path,
        store: &Store,
    ) -> Result<Self> {
        Self::open_with_mode(repo, path, store, Utf8Mode::Preview)
    }

    #[cfg(feature = "desktop")]
    fn open_with_mode(
        repo: Option<&Repository>,
        path: &Path,
        store: &Store,
        mode: Utf8Mode,
    ) -> Result<Self> {
        let disk = Self::read_for_sync_with_mode(repo, path, mode)?;
        let skip_draft = disk.as_ref().is_some_and(|doc| doc.large_file);
        let draft = if skip_draft {
            None
        } else {
            store.editor_draft(repo, path)?
        };
        if mode == Utf8Mode::Strict
            && draft
                .as_ref()
                .is_some_and(|draft| !draft.invalid_utf8.is_empty())
        {
            return Err(FileReadIssue::UnsupportedEncoding.into());
        }
        Self::open_with_draft(disk, draft)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn recover_uneditable(
        repo: Option<&Repository>,
        path: &Path,
        store: &Store,
        issue: FileReadIssue,
    ) -> Result<Option<Self>> {
        let Some(draft) = store.editor_draft(repo, path)? else {
            return Ok(None);
        };
        let mut document = Self::open_with_draft(None, Some(draft))?;
        document.missing = false;
        document.disk_issue = Some(issue);
        Ok(Some(document))
    }

    #[cfg(feature = "desktop")]
    fn open_with_draft(disk: Option<Self>, draft: Option<Draft>) -> Result<Self> {
        if let Some(mut document) = disk {
            document.apply_draft(draft);
            return Ok(document);
        }
        let draft = draft.ok_or_else(|| std::io::Error::from(ErrorKind::NotFound))?;
        Ok(Self {
            text: draft.text,
            saved_text: String::new(),
            restored: true,
            conflict: false,
            mixed_newlines: false,
            missing: true,
            disk_issue: None,
            saved_invalid_utf8: Arc::default(),
            draft_invalid_utf8: Some(Arc::new(draft.invalid_utf8)),
            identity: None,
            large_file: false,
            max_line_bytes: 0,
            longest_row: 0,
            initial_rope: None,
            bom: draft.format & 1 != 0,
            crlf: draft.format & 2 != 0,
            baseline: draft.baseline,
            recovered_baseline: None,
        })
    }

    #[cfg(feature = "desktop")]
    fn apply_draft(&mut self, draft: Option<Draft>) {
        if self.large_file {
            return;
        }
        if let Some(draft) = draft.filter(|draft| {
            if draft.invalid_utf8 != *self.saved_invalid_utf8 {
                return true;
            }
            draft.text != self.saved_text
        }) {
            self.restored = true;
            self.conflict = draft.baseline != self.baseline;
            self.recovered_baseline = self.conflict.then_some(draft.baseline);
            if self.conflict && self.mixed_newlines {
                self.crlf = draft.format & 2 != 0;
            }
            self.text = draft.text;
            self.draft_invalid_utf8 = Some(Arc::new(draft.invalid_utf8));
            self.initial_rope = None;
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn read(repo: &Repository, path: &Path) -> Result<Self> {
        if path.is_absolute() {
            return Self::read_local(path);
        }
        if repo.ssh.is_none() {
            return Self::read_resolved(&repo.resolve(path)?, Utf8Mode::Strict);
        }
        Self::decode(repo.bytes(path, false)?)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn read_for_editor_sync(
        repo: Option<&Repository>,
        path: &Path,
    ) -> Result<Option<Self>> {
        Self::read_for_sync_with_mode(repo, path, Utf8Mode::Preview)
    }

    #[cfg(feature = "desktop")]
    fn read_for_sync_with_mode(
        repo: Option<&Repository>,
        path: &Path,
        mode: Utf8Mode,
    ) -> Result<Option<Self>> {
        if let Some(repo) = repo.filter(|repo| !path.is_absolute() && repo.ssh.is_some()) {
            if let Some(ssh) = &repo.ssh
                && ssh.supports_editor_read()
            {
                return match ssh.call(crate::remote::Request::ReadEditor(
                    crate::remote::RepoPath::from_local(path)?,
                ))? {
                    EditorRead::Missing => Ok(None),
                    EditorRead::Bytes(bytes) => Self::decode_with_mode(bytes.0, mode).map(Some),
                    EditorRead::Unavailable(issue) => Err(issue.into()),
                };
            }
            return match repo.bytes_if_present(path) {
                Ok(bytes) => bytes
                    .map(|bytes| Self::decode_with_mode(bytes, mode))
                    .transpose(),
                Err(error) => {
                    if let Ok(details) = file_details(Some(repo), path)
                        && details.size > MAX_FILE_BYTES
                    {
                        return Err(FileReadIssue::TooLarge(details.size).into());
                    }
                    Err(error)
                }
            };
        }
        let resolved = if let Some(repo) = repo.filter(|_| !path.is_absolute()) {
            repo.resolve(path)
        } else {
            resolve_local_file(path)
        };
        match resolved.and_then(|resolved| Self::read_resolved(&resolved, mode)) {
            Ok(document) => Ok(Some(document)),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn read_local(path: &Path) -> Result<Self> {
        Self::read_resolved(&resolve_local_file(path)?, Utf8Mode::Strict)
    }

    #[cfg(feature = "desktop")]
    fn read_resolved(path: &Path, mode: Utf8Mode) -> Result<Self> {
        read_resolved_streaming(path, mode)
    }

    pub(crate) fn decode(bytes: Vec<u8>) -> Result<Self> {
        Self::decode_with_mode(bytes, Utf8Mode::Strict)
    }

    fn decode_with_mode(bytes: Vec<u8>, mode: Utf8Mode) -> Result<Self> {
        if let Some(issue) = unicode_encoding(&bytes) {
            return Err(issue.into());
        }
        if has_binary_signature(&bytes) || has_dense_nuls(count_nuls(&bytes), bytes.len() as u64) {
            return Err(FileReadIssue::Binary.into());
        }
        let bom = bytes.starts_with(b"\xef\xbb\xbf");
        let body = if bom { &bytes[3..] } else { &bytes };
        let (disk, malformed) = match std::str::from_utf8(body) {
            Ok(text) => (std::borrow::Cow::Borrowed(text), false),
            Err(_) => {
                mode.check_invalid_bytes(count_invalid_utf8(body), bytes.len() as u64)?;
                (String::from_utf8_lossy(body), true)
            }
        };
        #[cfg(feature = "desktop")]
        let saved_invalid_utf8 = if malformed {
            let mut offset = 0;
            let mut markers = Vec::new();
            for chunk in body.utf8_chunks() {
                offset += chunk.valid().len() - chunk.valid().matches("\r\n").count();
                if !chunk.invalid().is_empty() {
                    markers.push(InvalidUtf8::new(offset, chunk.invalid()));
                    offset += '\u{fffd}'.len_utf8();
                }
            }
            Arc::new(markers)
        } else {
            Arc::default()
        };
        #[cfg(not(feature = "desktop"))]
        debug_assert!(!malformed);
        #[cfg(any(feature = "desktop", test))]
        let baseline = digest(&bytes);
        let mut endings = disk
            .match_indices('\n')
            .map(|(index, _)| index > 0 && disk.as_bytes()[index - 1] == b'\r');
        #[cfg(any(feature = "desktop", test))]
        let crlf = endings.next().unwrap_or(false);
        #[cfg(not(any(feature = "desktop", test)))]
        let crlf = endings.next().unwrap_or(false);
        let mut normalized = disk.replace("\r\n", "\n");
        let has_crlf = normalized.len() != disk.len();
        let has_lone_cr = normalized.contains('\r');
        let mixed_newlines = has_lone_cr || (has_crlf && endings.any(|ending| ending != crlf));
        if has_lone_cr {
            normalized = normalized.replace('\r', "\n");
        }
        #[cfg(feature = "desktop")]
        let (max_line_bytes, longest_row) = measure_longest_line_str(&normalized);
        #[cfg(feature = "desktop")]
        let large_file = bytes.len() as u64 > LARGE_FILE_MODE_BYTES
            || max_line_bytes > LONG_LINE_THRESHOLD_BYTES;
        #[cfg(feature = "desktop")]
        let (text, saved_text, initial_rope) = if large_file {
            (
                String::new(),
                String::new(),
                Some(Rope::from_str(&normalized)),
            )
        } else {
            let rope = Rope::from_str(&normalized);
            (normalized.clone(), normalized, Some(rope))
        };
        #[cfg(not(feature = "desktop"))]
        let (text, saved_text) = (normalized.clone(), normalized);
        Ok(Self {
            text,
            saved_text,
            restored: false,
            conflict: false,
            mixed_newlines,
            #[cfg(feature = "desktop")]
            missing: false,
            #[cfg(feature = "desktop")]
            disk_issue: None,
            #[cfg(feature = "desktop")]
            saved_invalid_utf8,
            #[cfg(feature = "desktop")]
            draft_invalid_utf8: None,
            #[cfg(feature = "desktop")]
            identity: None,
            #[cfg(feature = "desktop")]
            large_file,
            #[cfg(feature = "desktop")]
            max_line_bytes,
            #[cfg(feature = "desktop")]
            longest_row,
            #[cfg(feature = "desktop")]
            initial_rope,
            #[cfg(any(feature = "desktop", test))]
            bom,
            #[cfg(any(feature = "desktop", test))]
            crlf,
            #[cfg(any(feature = "desktop", test))]
            baseline,
            #[cfg(any(feature = "desktop", test))]
            recovered_baseline: None,
        })
    }

    #[cfg_attr(not(feature = "desktop"), allow(unused_mut))]
    pub(crate) fn into_text(mut self) -> String {
        if !self.text.is_empty() {
            return self.text;
        }
        #[cfg(feature = "desktop")]
        if let Some(rope) = self.initial_rope.take() {
            return rope.to_string();
        }
        self.text
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn into_rope(&mut self) -> Rope {
        if let Some(rope) = self.initial_rope.take() {
            rope
        } else {
            Rope::from(self.text.as_str())
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn matches_rope(&self, rope: &Rope) -> bool {
        self.matches_editor_buffer(rope, &[])
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn take_editor_invalid_utf8(&mut self) -> Arc<Vec<InvalidUtf8>> {
        self.draft_invalid_utf8
            .take()
            .unwrap_or_else(|| self.saved_invalid_utf8.clone())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn matches_editor_buffer(&self, rope: &Rope, invalid_utf8: &[InvalidUtf8]) -> bool {
        if self.saved_invalid_utf8.as_slice() != invalid_utf8 {
            return false;
        }
        if !self.large_file {
            rope == self.saved_text.as_str()
        } else {
            EncodedRope::new(rope, self.bom, self.crlf, invalid_utf8).digest() == self.baseline
        }
    }

    #[cfg(feature = "desktop")]
    pub fn persist_draft(
        &self,
        repo: &Repository,
        path: &Path,
        store: &Store,
        text: &str,
        dirty: bool,
    ) -> Result<()> {
        store.write_draft(repo, path, self.edit_baseline(), text, dirty)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn has_bom(&self) -> bool {
        self.bom
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn line_ending_label(&self) -> &'static str {
        if self.crlf { "CRLF" } else { "LF" }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn draft_baseline(&self) -> [u8; 32] {
        self.baseline
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn edit_baseline(&self) -> [u8; 32] {
        self.recovered_baseline.unwrap_or(self.baseline)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn matches_recovered_baseline(
        expected: [u8; 32],
        rope: &Rope,
        invalid_utf8: &[InvalidUtf8],
    ) -> bool {
        // A recovered draft only stores the original file hash. The current
        // disk version may use a different BOM or newline convention.
        [(false, false), (true, false), (false, true), (true, true)]
            .into_iter()
            .any(|(bom, crlf)| EncodedRope::new(rope, bom, crlf, invalid_utf8).digest() == expected)
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn encode_text(&self, text: &str) -> Vec<u8> {
        let mut encoded = Vec::new();
        if self.bom {
            encoded.extend_from_slice(b"\xef\xbb\xbf");
        }
        if self.crlf {
            encoded.extend_from_slice(text.replace('\n', "\r\n").as_bytes());
        } else {
            encoded.extend_from_slice(text.as_bytes());
        }
        encoded
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn encode_editor_buffer(
        &self,
        rope: &Rope,
        invalid_utf8: &[InvalidUtf8],
    ) -> Vec<u8> {
        EncodedRope::new(rope, self.bom, self.crlf, invalid_utf8).bytes()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn retain_buffer_line_ending(&mut self, buffer: &Self) {
        if self.mixed_newlines {
            self.crlf = buffer.crlf;
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn draft_format(&self) -> u8 {
        u8::from(self.bom) | (u8::from(self.crlf) << 1)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn renamed_sibling(
        &self,
        repo: Option<&Repository>,
        path: &Path,
    ) -> Option<PathBuf> {
        let identity = self.identity?;
        let absolute = if path.is_absolute() {
            path.to_owned()
        } else {
            let repo = repo.filter(|repo| repo.ssh.is_none())?;
            repo.root.join(path)
        };
        let parent = absolute.parent()?;
        let mut matches = fs::read_dir(parent).ok()?.filter_map(|entry| {
            let entry = entry.ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirEntryExt as _;
                if entry.ino() != identity.1 {
                    return None;
                }
            }
            let candidate = entry.path();
            (candidate != absolute
                && local_file_identity(&candidate) == Some(identity)
                && canonical_local_file(&candidate).ok().as_ref() == Some(&candidate))
            .then_some(candidate)
        });
        let target = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        if path.is_absolute() {
            Some(target)
        } else {
            Some(path.with_file_name(target.file_name()?))
        }
    }

    #[cfg(feature = "desktop")]
    pub fn save(
        &mut self,
        repo: &Repository,
        path: &Path,
        store: &Store,
        text: &str,
    ) -> Result<()> {
        self.save_to(repo, path, text)?;
        store.discard_draft(repo, path)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_to(&mut self, repo: &Repository, path: &Path, text: &str) -> Result<()> {
        self.save_target(Some(repo), path, text)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_target(
        &mut self,
        repo: Option<&Repository>,
        path: &Path,
        text: &str,
    ) -> Result<()> {
        self.check_plain_text_save()?;
        ensure!(!self.conflict, t!("storage.draft_conflict"));
        let encoded = self.encode_text(text);
        let new_baseline = digest(&encoded);
        let written = if path.is_absolute() {
            write_resolved(|| resolve_local_file(path), self.baseline, &encoded)
        } else {
            let repo = repo.context("A relative file path requires a repository")?;
            match &repo.ssh {
                Some(ssh) => ssh.call(Request::Save {
                    path: RepoPath::from_local(path)?,
                    baseline: self.baseline,
                    bytes: Bytes(encoded),
                }),
                None => write_checked(&repo.root, path, self.baseline, &encoded),
            }
        };
        self.finish_save(written, new_baseline, text, repo, path)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn recreate_target(
        &mut self,
        repo: Option<&Repository>,
        path: &Path,
        text: &str,
    ) -> Result<()> {
        self.check_plain_text_save()?;
        let encoded = self.encode_text(text);
        let new_baseline = digest(&encoded);
        let written = if path.is_absolute() {
            create_document_at(path, &encoded)
        } else {
            let repo = repo.context("A relative file path requires a repository")?;
            if let Some(ssh) = &repo.ssh {
                let version = crate::remote::RECREATE_DOCUMENT_VERSION;
                ensure!(
                    ssh.call::<u32>(Request::Hello(version))
                        .is_ok_and(|reply| reply == version),
                    t!("workspace.tree_requires_helper")
                );
                ssh.call(Request::RecreateDocument {
                    path: RepoPath::from_local(path)?,
                    bytes: Bytes(encoded),
                })
            } else {
                recreate_document(&repo.root, path, &encoded)
            }
        };
        self.finish_save(written, new_baseline, text, repo, path)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_rope_target(
        &mut self,
        repo: Option<&Repository>,
        path: &Path,
        rope: &Rope,
        invalid_utf8: &Arc<Vec<InvalidUtf8>>,
    ) -> Result<()> {
        ensure!(!self.conflict, t!("storage.draft_conflict"));
        let encoded = EncodedRope::new(rope, self.bom, self.crlf, invalid_utf8);
        let new_baseline = encoded.digest();
        let written = if path.is_absolute() {
            write_resolved_rope(
                || resolve_local_file(path),
                self.baseline,
                new_baseline,
                &encoded,
            )
        } else {
            let repo = repo.context("A relative file path requires a repository")?;
            match &repo.ssh {
                Some(ssh) => ssh.call(Request::Save {
                    path: RepoPath::from_local(path)?,
                    baseline: self.baseline,
                    bytes: Bytes(encoded.bytes()),
                }),
                None => write_resolved_rope(
                    || resolve_file(&repo.root, path),
                    self.baseline,
                    new_baseline,
                    &encoded,
                ),
            }
        };
        self.finish_save_rope(written, new_baseline, rope, repo, path)?;
        self.saved_invalid_utf8 = invalid_utf8.clone();
        Ok(())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn recreate_rope_target(
        &mut self,
        repo: Option<&Repository>,
        path: &Path,
        rope: &Rope,
        invalid_utf8: &Arc<Vec<InvalidUtf8>>,
    ) -> Result<()> {
        let encoded = EncodedRope::new(rope, self.bom, self.crlf, invalid_utf8);
        let new_baseline = encoded.digest();
        let written = if path.is_absolute() {
            create_document_at_rope(path, &encoded)
        } else {
            let repo = repo.context("A relative file path requires a repository")?;
            if let Some(ssh) = &repo.ssh {
                let version = crate::remote::RECREATE_DOCUMENT_VERSION;
                ensure!(
                    ssh.call::<u32>(Request::Hello(version))
                        .is_ok_and(|reply| reply == version),
                    t!("workspace.tree_requires_helper")
                );
                ssh.call(Request::RecreateDocument {
                    path: RepoPath::from_local(path)?,
                    bytes: Bytes(encoded.bytes()),
                })
            } else {
                recreate_document_rope(&repo.root, path, &encoded)
            }
        };
        self.finish_save_rope(written, new_baseline, rope, repo, path)?;
        self.saved_invalid_utf8 = invalid_utf8.clone();
        Ok(())
    }

    #[cfg(feature = "desktop")]
    fn check_plain_text_save(&self) -> Result<()> {
        if !self.saved_invalid_utf8.is_empty()
            || self
                .draft_invalid_utf8
                .as_ref()
                .is_some_and(|markers| !markers.is_empty())
        {
            return Err(FileReadIssue::UnsupportedEncoding.into());
        }
        Ok(())
    }

    #[cfg(feature = "desktop")]
    fn finish_save_rope(
        &mut self,
        written: Result<bool>,
        baseline: [u8; 32],
        rope: &Rope,
        repo: Option<&Repository>,
        path: &Path,
    ) -> Result<()> {
        match written {
            Ok(true) => {}
            Ok(false) => {
                self.conflict = true;
                bail!(t!("storage.changed_on_disk"));
            }
            Err(error) => return Err(error),
        }
        if self.large_file {
            self.saved_text.clear();
        } else {
            self.saved_text = rope.to_string();
        }
        self.baseline = baseline;
        self.conflict = false;
        self.mixed_newlines = false;
        self.missing = false;
        self.identity = if path.is_absolute() {
            local_file_identity(path)
        } else {
            repo.filter(|repo| repo.ssh.is_none())
                .and_then(|repo| local_file_identity(&repo.root.join(path)))
        };
        self.restored = false;
        self.recovered_baseline = None;
        Ok(())
    }

    #[cfg(feature = "desktop")]
    fn finish_save(
        &mut self,
        written: Result<bool>,
        baseline: [u8; 32],
        text: &str,
        repo: Option<&Repository>,
        path: &Path,
    ) -> Result<()> {
        match written {
            Ok(true) => {}
            Ok(false) => {
                self.conflict = true;
                bail!(t!("storage.changed_on_disk"));
            }
            Err(error) => return Err(error),
        }
        self.saved_text = text.to_owned();
        self.baseline = baseline;
        self.conflict = false;
        self.mixed_newlines = false;
        self.missing = false;
        self.identity = if path.is_absolute() {
            local_file_identity(path)
        } else {
            repo.filter(|repo| repo.ssh.is_none())
                .and_then(|repo| local_file_identity(&repo.root.join(path)))
        };
        self.restored = false;
        self.recovered_baseline = None;
        Ok(())
    }
}

#[cfg(feature = "desktop")]
fn measure_longest_line_str(text: &str) -> (usize, usize) {
    let mut max_len = 0usize;
    let mut longest_row = 0usize;
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut row = 0usize;
    for pos in memchr::memchr_iter(b'\n', bytes) {
        let len = pos - start;
        if len > max_len {
            max_len = len;
            longest_row = row;
        }
        start = pos + 1;
        row += 1;
    }
    let tail_len = bytes.len().saturating_sub(start);
    if tail_len > max_len {
        max_len = tail_len;
        longest_row = row;
    }
    (max_len, longest_row)
}

#[cfg(feature = "desktop")]
fn probe_local_header_prefix(prefix: &[u8], size: u64, mode: Utf8Mode) -> Result<()> {
    if let Some(issue) = unicode_encoding(prefix) {
        return Err(issue.into());
    }
    let paged = size > MAX_EDITABLE_LOCAL_FILE_BYTES;
    let prefix_len = prefix.len() as u64;
    let nul_sample_len = if paged {
        prefix_len
    } else {
        size.max(prefix_len)
    };
    if has_binary_signature(prefix) || has_dense_nuls(count_nuls(prefix), nul_sample_len) {
        return Err(FileReadIssue::Binary.into());
    }
    if paged {
        let body = prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix);
        if let Err(error) = std::str::from_utf8(body)
            && error.error_len().is_some()
        {
            mode.check_invalid_bytes(count_invalid_utf8(body), prefix_len)?;
        }
    }
    Ok(())
}

#[cfg(feature = "desktop")]
fn read_resolved_streaming(path: &Path, mode: Utf8Mode) -> Result<Document> {
    let mut file = open_document_file(path)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    let identity = file_identity(&metadata);

    let mut head_buf = Vec::with_capacity(8192);
    (&file).take(8192).read_to_end(&mut head_buf)?;
    probe_local_header_prefix(&head_buf, size, mode)?;
    if size > MAX_EDITABLE_LOCAL_FILE_BYTES {
        return Err(FileReadIssue::TooLarge(size).into());
    }

    struct StreamDecoder {
        hasher: Sha256,
        builder: RopeBuilder,
        mode: Utf8Mode,
        bom: bool,
        pending_cr: bool,
        first_ending_crlf: Option<bool>,
        mixed_newlines: bool,
        cur_line_bytes: usize,
        max_line_bytes: usize,
        longest_row: usize,
        cur_row: usize,
        total_bytes: u64,
        nul_count: u64,
        invalid_bytes: u64,
        normalized_line_start: usize,
        invalid_utf8: Vec<InvalidUtf8>,
    }

    impl StreamDecoder {
        fn new(mode: Utf8Mode) -> Self {
            Self {
                hasher: Sha256::new(),
                builder: RopeBuilder::new(),
                mode,
                bom: false,
                pending_cr: false,
                first_ending_crlf: None,
                mixed_newlines: false,
                cur_line_bytes: 0,
                max_line_bytes: 0,
                longest_row: 0,
                cur_row: 0,
                total_bytes: 0,
                nul_count: 0,
                invalid_bytes: 0,
                normalized_line_start: 0,
                invalid_utf8: Vec::new(),
            }
        }

        fn record_ending(&mut self, is_crlf: bool) {
            match self.first_ending_crlf {
                None => self.first_ending_crlf = Some(is_crlf),
                Some(first) if first != is_crlf => self.mixed_newlines = true,
                _ => {}
            }
        }

        fn close_line(&mut self) {
            if self.cur_line_bytes > self.max_line_bytes {
                self.max_line_bytes = self.cur_line_bytes;
                self.longest_row = self.cur_row;
            }
            self.normalized_line_start += self.cur_line_bytes + 1;
            self.cur_line_bytes = 0;
            self.cur_row += 1;
        }

        fn push_normalized(&mut self, mut s: &str) {
            if self.pending_cr {
                self.pending_cr = false;
                if let Some(rest) = s.strip_prefix('\n') {
                    self.record_ending(true);
                    self.builder.append("\n");
                    self.close_line();
                    s = rest;
                } else {
                    self.mixed_newlines = true;
                    self.builder.append("\n");
                    self.close_line();
                }
            }
            let bytes = s.as_bytes();
            let mut cursor = 0usize;
            while cursor < bytes.len() {
                let Some(rel) = memchr::memchr2(b'\r', b'\n', &bytes[cursor..]) else {
                    break;
                };
                let pos = cursor + rel;
                if pos > cursor {
                    let seg = &s[cursor..pos];
                    self.builder.append(seg);
                    self.cur_line_bytes += seg.len();
                }
                if bytes[pos] == b'\n' {
                    self.record_ending(false);
                    self.builder.append("\n");
                    self.close_line();
                    cursor = pos + 1;
                } else if pos + 1 < bytes.len() {
                    if bytes[pos + 1] == b'\n' {
                        self.record_ending(true);
                        self.builder.append("\n");
                        self.close_line();
                        cursor = pos + 2;
                    } else {
                        self.mixed_newlines = true;
                        self.builder.append("\n");
                        self.close_line();
                        cursor = pos + 1;
                    }
                } else {
                    self.pending_cr = true;
                    cursor = pos + 1;
                }
            }
            if cursor < s.len() {
                let tail = &s[cursor..];
                self.builder.append(tail);
                self.cur_line_bytes += tail.len();
            }
        }

        fn record_bytes(&mut self, bytes: &[u8]) {
            self.total_bytes += bytes.len() as u64;
            self.hasher.update(bytes);
        }

        fn push_invalid(&mut self, bytes: &[u8]) {
            let offset =
                self.normalized_line_start + self.cur_line_bytes + usize::from(self.pending_cr);
            self.invalid_utf8.push(InvalidUtf8::new(offset, bytes));
            self.push_normalized("\u{fffd}");
        }

        fn feed(&mut self, bytes: &[u8], size_hint: u64) -> Result<usize> {
            let total = self.total_bytes + bytes.len() as u64;
            if total > MAX_EDITABLE_LOCAL_FILE_BYTES {
                return Err(FileReadIssue::TooLarge(total.max(size_hint)).into());
            }
            self.nul_count += count_nuls(bytes);
            if has_dense_nuls(self.nul_count, total.max(size_hint)) {
                return Err(FileReadIssue::Binary.into());
            }
            let mut remaining = bytes;
            if self.total_bytes == 0 && remaining.starts_with(b"\xef\xbb\xbf") {
                self.bom = true;
                remaining = &remaining[3..];
            }
            while !remaining.is_empty() {
                match std::str::from_utf8(remaining) {
                    Ok(text) => {
                        self.push_normalized(text);
                        remaining = &[];
                    }
                    Err(error) => {
                        let (valid, rest) = remaining.split_at(error.valid_up_to());
                        if !valid.is_empty() {
                            self.push_normalized(std::str::from_utf8(valid).unwrap());
                        }
                        remaining = rest;
                        let Some(invalid_len) = error.error_len() else {
                            // A code point split across reads is validated with the next chunk.
                            break;
                        };
                        self.invalid_bytes += invalid_len as u64;
                        self.mode
                            .check_invalid_bytes(self.invalid_bytes, total.max(size_hint))?;
                        self.push_invalid(&rest[..invalid_len]);
                        remaining = &rest[invalid_len..];
                    }
                }
            }
            self.record_bytes(&bytes[..bytes.len() - remaining.len()]);
            Ok(remaining.len())
        }

        fn finish(mut self, tail: &[u8], identity: Option<LocalFileIdentity>) -> Result<Document> {
            self.record_bytes(tail);
            if has_dense_nuls(self.nul_count, self.total_bytes) {
                return Err(FileReadIssue::Binary.into());
            }
            self.invalid_bytes += tail.len() as u64;
            self.mode
                .check_invalid_bytes(self.invalid_bytes, self.total_bytes)?;
            if !tail.is_empty() {
                self.push_invalid(tail);
            }
            if self.pending_cr {
                self.pending_cr = false;
                self.mixed_newlines = true;
                self.builder.append("\n");
                self.close_line();
            }
            if self.cur_line_bytes > self.max_line_bytes {
                self.max_line_bytes = self.cur_line_bytes;
                self.longest_row = self.cur_row;
            }
            let rope = self.builder.finish();
            let large_file = self.total_bytes > LARGE_FILE_MODE_BYTES
                || self.max_line_bytes > LONG_LINE_THRESHOLD_BYTES;
            let (text, saved_text) = if large_file {
                (String::new(), String::new())
            } else {
                let text = rope.to_string();
                (text.clone(), text)
            };
            Ok(Document {
                text,
                saved_text,
                restored: false,
                conflict: false,
                mixed_newlines: self.mixed_newlines,
                missing: false,
                disk_issue: None,
                saved_invalid_utf8: Arc::new(self.invalid_utf8),
                draft_invalid_utf8: None,
                identity,
                large_file,
                max_line_bytes: self.max_line_bytes,
                longest_row: self.longest_row,
                initial_rope: Some(rope),
                bom: self.bom,
                crlf: self.first_ending_crlf.unwrap_or(false),
                baseline: self.hasher.finalize().into(),
                recovered_baseline: None,
            })
        }
    }

    let mut decoder = StreamDecoder::new(mode);
    let mut carry = decoder.feed(&head_buf, size)?;
    let mut buf = vec![0u8; 64 * 1024 + 3];
    buf[..carry].copy_from_slice(&head_buf[head_buf.len() - carry..]);
    loop {
        let n = file.read(&mut buf[carry..])?;
        if n == 0 {
            break;
        }
        let end = carry + n;
        carry = decoder.feed(&buf[..end], size)?;
        buf.copy_within(end - carry..end, 0);
    }

    decoder.finish(&buf[..carry], identity)
}

#[cfg(feature = "desktop")]
struct EncodedRope<'a> {
    rope: &'a Rope,
    invalid_utf8: &'a [InvalidUtf8],
    bom: bool,
    crlf: bool,
}

#[cfg(feature = "desktop")]
impl<'a> EncodedRope<'a> {
    fn new(rope: &'a Rope, bom: bool, crlf: bool, invalid_utf8: &'a [InvalidUtf8]) -> Self {
        Self {
            rope,
            invalid_utf8,
            bom,
            crlf,
        }
    }

    fn digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        self.write_with(|bytes| {
            hasher.update(bytes);
            Ok(())
        })
        .expect("hashing file bytes is infallible");
        hasher.finalize().into()
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.rope.len());
        self.write_with(|part| bytes.write_all(part))
            .expect("writing to a Vec is infallible");
        bytes
    }

    fn write_with(
        &self,
        mut write: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<u64> {
        let mut written = 0;
        let mut emit = |bytes: &[u8]| {
            write(bytes)?;
            written += bytes.len() as u64;
            Ok::<_, std::io::Error>(())
        };
        if self.bom {
            emit(b"\xef\xbb\xbf")?;
        }
        let mut markers = self.invalid_utf8.iter().peekable();
        let mut offset = 0;
        for chunk in self.rope.chunks() {
            let mut start = 0;
            let end = offset + chunk.len();
            while let Some(marker) = markers.next_if(|marker| marker.offset() < end) {
                let at = marker.offset() - offset;
                self.write_text(&chunk.as_bytes()[start..at], &mut emit)?;
                emit(marker.bytes())?;
                start = at + '\u{fffd}'.len_utf8();
                debug_assert_eq!(&chunk.as_bytes()[at..start], "\u{fffd}".as_bytes());
            }
            self.write_text(&chunk.as_bytes()[start..], &mut emit)?;
            offset = end;
        }
        debug_assert!(markers.next().is_none());
        Ok(written)
    }

    fn write_text(
        &self,
        bytes: &[u8],
        emit: &mut impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut start = 0;
        if self.crlf {
            for pos in memchr::memchr_iter(b'\n', bytes) {
                emit(&bytes[start..pos])?;
                emit(b"\r\n")?;
                start = pos + 1;
            }
        }
        emit(&bytes[start..])
    }
}

#[cfg(feature = "desktop")]
fn stream_file_digest(path: &Path) -> Result<[u8; 32]> {
    let mut file = open_document_file(path)?;
    let size = file.metadata()?.len();
    if size > MAX_EDITABLE_LOCAL_FILE_BYTES {
        return Err(FileReadIssue::TooLarge(size).into());
    }
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_EDITABLE_LOCAL_FILE_BYTES {
            return Err(FileReadIssue::TooLarge(total.max(size)).into());
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

#[cfg(feature = "desktop")]
fn recreate_document_rope(root: &Path, path: &Path, encoded: &EncodedRope<'_>) -> Result<bool> {
    ensure!(
        root.canonicalize()? == root
            && !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && !path_contains_git_dir(path),
        t!("common.path_outside_repo")
    );
    create_document_at_rope(&root.join(path), encoded)
}

#[cfg(feature = "desktop")]
fn create_document_at_rope(target: &Path, encoded: &EncodedRope<'_>) -> Result<bool> {
    ensure!(
        target.is_absolute() && !path_contains_git_dir(target),
        t!("storage.local_regular_file")
    );
    let name = target
        .file_name()
        .context(t!("storage.local_regular_file"))?;
    let parent = target.parent().context(t!("storage.no_parent"))?;
    let parent = ensure_document_parent(parent)?;
    let mut staged = NamedTempFile::new_in(&parent)?;
    {
        let mut writer = BufWriter::new(staged.as_file_mut());
        let written = encoded.write_with(|bytes| writer.write_all(bytes))?;
        writer.flush()?;
        ensure!(
            written <= MAX_EDITABLE_LOCAL_FILE_BYTES,
            t!("storage.file_limit")
        );
    }
    staged.as_file().sync_all()?;
    ensure!(
        parent.canonicalize()? == parent && !path_contains_git_dir(&parent),
        t!("storage.local_regular_file")
    );
    match staged.persist_noclobber(parent.join(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.error.into()),
    }
}

#[cfg(feature = "desktop")]
fn write_resolved_rope(
    resolve: impl Fn() -> Result<PathBuf>,
    expected: [u8; 32],
    new_baseline: [u8; 32],
    encoded: &EncodedRope<'_>,
) -> Result<bool> {
    let target = resolve()?;
    let current = stream_file_digest(&target)?;
    if current == new_baseline {
        return Ok(true);
    }
    if current != expected {
        return Ok(false);
    }
    let mut temp = NamedTempFile::new_in(target.parent().context(t!("storage.no_parent"))?)?;
    temp.as_file()
        .set_permissions(fs::metadata(&target)?.permissions())?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        let written = encoded.write_with(|bytes| writer.write_all(bytes))?;
        writer.flush()?;
        ensure!(
            written <= MAX_EDITABLE_LOCAL_FILE_BYTES,
            t!("storage.file_limit")
        );
    }
    temp.as_file().sync_all()?;
    if stream_file_digest(&resolve()?)? != expected {
        return Ok(false);
    }
    temp.persist(&target)?;
    Ok(true)
}

pub(crate) fn recreate_document(root: &Path, path: &Path, bytes: &[u8]) -> Result<bool> {
    ensure!(
        root.canonicalize()? == root
            && !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && !path_contains_git_dir(path),
        t!("common.path_outside_repo")
    );
    create_document_at(&root.join(path), bytes)
}

fn create_document_at(target: &Path, bytes: &[u8]) -> Result<bool> {
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        t!("storage.file_limit")
    );
    ensure!(
        target.is_absolute() && !path_contains_git_dir(target),
        t!("storage.local_regular_file")
    );
    let name = target
        .file_name()
        .context(t!("storage.local_regular_file"))?;
    let parent = target.parent().context(t!("storage.no_parent"))?;
    let parent = ensure_document_parent(parent)?;
    let mut staged = NamedTempFile::new_in(&parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    ensure!(
        parent.canonicalize()? == parent && !path_contains_git_dir(&parent),
        t!("storage.local_regular_file")
    );
    match staged.persist_noclobber(parent.join(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.error.into()),
    }
}

fn ensure_document_parent(path: &Path) -> Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let parent = ensure_document_parent(path.parent().context(t!("storage.no_parent"))?)?;
            let name = path.file_name().context(t!("storage.local_regular_file"))?;
            let target = parent.join(name);
            match fs::create_dir(&target) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            let canonical = target.canonicalize()?;
            ensure!(
                canonical.is_dir() && !path_contains_git_dir(&canonical),
                t!("storage.local_regular_file")
            );
            return Ok(canonical);
        }
        Err(error) => return Err(error.into()),
    }
    let canonical = path.canonicalize()?;
    ensure!(
        canonical.is_dir() && !path_contains_git_dir(&canonical),
        t!("storage.local_regular_file")
    );
    Ok(canonical)
}

pub(crate) fn write_checked(
    root: &Path,
    path: &Path,
    expected: [u8; 32],
    bytes: &[u8],
) -> Result<bool> {
    write_resolved(|| resolve_file(root, path), expected, bytes)
}

fn write_resolved(
    resolve: impl Fn() -> Result<PathBuf>,
    expected: [u8; 32],
    bytes: &[u8],
) -> Result<bool> {
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        t!("storage.file_limit")
    );
    let target = resolve()?;
    let current = digest(&read_bytes(&target)?);
    if current == digest(bytes) {
        return Ok(true);
    }
    if current != expected {
        return Ok(false);
    }
    let mut temp = NamedTempFile::new_in(target.parent().context(t!("storage.no_parent"))?)?;
    temp.as_file()
        .set_permissions(fs::metadata(&target)?.permissions())?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if digest(&read_bytes(&resolve()?)?) != expected {
        return Ok(false);
    }
    temp.persist(&target)?;
    Ok(true)
}

fn resolve_asset(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && !path_contains_git_dir(path),
        t!("storage.invalid_image_path")
    );
    let target = root.join(path).canonicalize()?;
    ensure!(
        target.is_file() && !path_contains_git_dir(&target),
        t!("storage.image_outside_repo")
    );
    Ok(target)
}

fn read_asset(root: &Path, path: &Path) -> Result<Vec<u8>> {
    let target = resolve_asset(root, path)?;
    let limit = MAX_ASSET_BYTES;
    let mut bytes = Vec::new();
    File::open(target)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, t!("storage.image_limit"));
    Ok(bytes)
}

fn open_document_file(path: &Path) -> Result<File> {
    match File::open(path) {
        Err(error)
            if error.kind() == ErrorKind::PermissionDenied
                && path.metadata().is_ok_and(|metadata| metadata.is_file()) =>
        {
            Err(FileReadIssue::PermissionDenied.into())
        }
        result => Ok(result?),
    }
}

fn read_bytes(path: &Path) -> Result<Vec<u8>> {
    read_document_bytes(open_document_file(path)?)
}

pub(crate) fn read_document_bytes(file: File) -> Result<Vec<u8>> {
    let size = file.metadata()?.len();
    if size > MAX_FILE_BYTES {
        return Err(FileReadIssue::TooLarge(size).into());
    }
    let mut bytes = Vec::new();
    (&file).take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FileReadIssue::TooLarge(file.metadata()?.len().max(bytes.len() as u64)).into());
    }
    Ok(bytes)
}

pub(crate) fn searchable_snapshot(
    file: File,
    size: u64,
    cancelled: &impl Fn() -> bool,
) -> Result<Option<memmap2::Mmap>> {
    let mut source = file.take(size);
    let mut header = Vec::with_capacity(8192);
    (&mut source).take(8192).read_to_end(&mut header)?;
    if let Some(issue) = unicode_encoding(&header) {
        return Err(issue.into());
    }
    if has_binary_signature(&header) {
        return Err(FileReadIssue::Binary.into());
    }
    let body = header.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&header);
    let bom_len = (header.len() - body.len()) as u64;
    let mut source = body.chain(source);
    let mut snapshot = tempfile::tempfile()?;
    let mut buffer = vec![0; 64 * 1024 + 4];
    let mut carry = 0;
    let mut total = bom_len;
    let mut nuls = 0;
    loop {
        if cancelled() {
            return Ok(None);
        }
        let n = match source.read(&mut buffer[carry..]) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            result => result?,
        };
        total += n as u64;
        nuls += count_nuls(&buffer[carry..carry + n]);
        if has_dense_nuls(nuls, if n == 0 { total } else { size }) {
            return Err(FileReadIssue::Binary.into());
        }
        let end = carry + n;
        let text = match std::str::from_utf8(&buffer[..end]) {
            Ok(text) => text,
            Err(error) if n != 0 && error.error_len().is_none() => {
                std::str::from_utf8(&buffer[..error.valid_up_to()])?
            }
            Err(_) => return Err(FileReadIssue::UnsupportedEncoding.into()),
        };
        // Keep a trailing CR until the next read determines whether it starts a CRLF.
        let text = if n != 0 {
            text.strip_suffix('\r').unwrap_or(text)
        } else {
            text
        };
        if text.contains('\r') {
            snapshot.write_all(text.replace("\r\n", "\n").replace('\r', "\n").as_bytes())?;
        } else {
            snapshot.write_all(text.as_bytes())?;
        }
        if n == 0 {
            break;
        }
        let len = text.len();
        carry = end - len;
        buffer.copy_within(len..end, 0);
    }
    if total == bom_len || cancelled() {
        return Ok(None);
    }
    // SAFETY: The mapping covers an unnamed temporary file written exclusively above.
    // No handles used to change its contents or truncate it are retained after mapping.
    Ok(Some(unsafe { memmap2::MmapOptions::new().map(&snapshot)? }))
}

#[cfg(feature = "desktop")]
pub(crate) fn local_file_identity(path: &Path) -> Option<LocalFileIdentity> {
    file_identity(&path.symlink_metadata().ok()?)
}

#[cfg(feature = "desktop")]
fn file_identity(metadata: &fs::Metadata) -> Option<LocalFileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        (metadata.is_file() && metadata.nlink() == 1)
            .then(|| (metadata.dev(), metadata.ino(), metadata.created().ok()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Remembers window geometry per top-level window mode.
#[cfg(feature = "desktop")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WindowSlot {
    Document,
    Editor,
    Repository,
}

/// Persisted window placement in logical pixels.
#[cfg(feature = "desktop")]
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub(crate) struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

#[cfg(feature = "desktop")]
pub struct Store {
    root: PathBuf,
    ai: std::sync::OnceLock<crate::ai::Service>,
    agent_session_index: std::sync::OnceLock<crate::agent::session_index::AgentSessionIndex>,
    state: std::sync::Mutex<Option<rusqlite::Connection>>,
    search_histories: std::sync::Mutex<search_history::SearchHistories>,
}

#[cfg(feature = "desktop")]
pub(crate) struct Draft {
    baseline: [u8; 32],
    text: String,
    format: u8,
    invalid_utf8: Vec<InvalidUtf8>,
}

#[cfg(feature = "desktop")]
#[derive(Deserialize, Serialize)]
pub struct Location {
    pub root: PathBuf,
    pub file: Option<PathBuf>,
}

#[cfg(feature = "desktop")]
impl Store {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn ai(&self, config: &crate::config::ConfigFile) -> crate::ai::Service {
        self.ai
            .get_or_init(|| {
                crate::ai::Service::new(
                    config.current().ai.clone(),
                    self.root.join("translations.sqlite3"),
                    config.path().ok(),
                )
            })
            .clone()
    }

    pub(crate) fn agent_session_index(&self) -> crate::agent::session_index::AgentSessionIndex {
        self.agent_session_index
            .get_or_init(|| {
                crate::agent::session_index::AgentSessionIndex::new(
                    self.root.join("agent_sessions.sqlite3"),
                )
            })
            .clone()
    }

    pub fn default_root() -> Result<PathBuf> {
        env::var_os("STROLL_GPUI_DATA")
            .map(PathBuf::from)
            .or_else(|| env::var_os("XDG_STATE_HOME").map(|p| PathBuf::from(p).join("stroll")))
            .or_else(|| {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .or_else(dirs::home_dir)
                    .map(|home| home.join(".local/state/stroll"))
            })
            .context(t!("storage.no_state_directory"))
    }

    pub fn from_environment() -> Result<Self> {
        Self::new(Self::default_root()?)
    }

    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            ai: Default::default(),
            agent_session_index: Default::default(),
            state: Default::default(),
            search_histories: Default::default(),
        })
    }

    fn draft(&self, repo: &Repository, path: &Path) -> Result<Option<Draft>> {
        self.editor_draft(Some(repo), path)
    }

    pub fn tabs(&self, repo: &Repository) -> Result<TabSession> {
        Ok(self.session(repo)?.tabs)
    }

    pub(crate) fn session(&self, repo: &Repository) -> Result<WorktreeSession> {
        let mut session = self.read_worktree_session(repo)?;
        self.restore_session_tabs(repo, &mut session)?;
        Ok(session)
    }

    pub(crate) fn session_for_open(
        &self,
        repo: &Repository,
    ) -> Result<(WorktreeSession, WorktreeSession)> {
        let baseline = self.read_worktree_session(repo)?;
        let mut session = baseline.clone();
        self.restore_session_tabs(repo, &mut session)?;
        Ok((baseline, session))
    }

    pub(crate) fn restore_session_tabs(
        &self,
        repo: &Repository,
        session: &mut WorktreeSession,
    ) -> Result<()> {
        let remote_files = if let Some(ssh) = &repo.ssh
            && repo.lazy_tree
        {
            let paths: Vec<_> = session
                .tabs
                .paths()
                .iter()
                .filter(|path| !path.is_absolute())
                .collect();
            let openable = if paths.is_empty() {
                Vec::new()
            } else {
                let request = paths
                    .iter()
                    .map(|path| path.to_str().map(str::to_owned))
                    .collect();
                ssh.call::<Vec<bool>>(Request::Openable(request))?
            };
            Some(
                paths
                    .into_iter()
                    .zip(openable)
                    .filter_map(|(path, exists)| exists.then(|| path.clone()))
                    .collect::<BTreeSet<_>>(),
            )
        } else {
            None
        };
        session.tabs.restore(|path| {
            if let Some(files) = &remote_files
                && !path.is_absolute()
            {
                files.contains(path) || self.has_draft(repo, path)
            } else {
                self.session_file_exists(repo, path)
            }
        });
        session
            .editor_previews
            .retain(|path, _| session.tabs.index(path).is_some());
        Ok(())
    }

    pub(crate) fn session_file_exists(&self, repo: &Repository, path: &Path) -> bool {
        if path.is_absolute() {
            resolve_local_file(path).is_ok() || self.has_draft(repo, path)
        } else if repo.ssh.is_some() {
            repo.children
                .get(path.parent().unwrap_or(Path::new("")))
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| !entry.directory && entry.path == path)
                })
                || self.has_draft(repo, path)
        } else {
            repo.exists(path) || self.has_draft(repo, path)
        }
    }

    pub(crate) fn write_draft(
        &self,
        repo: &Repository,
        path: &Path,
        baseline: [u8; 32],
        text: &str,
        dirty: bool,
    ) -> Result<()> {
        self.update_editor_draft(Some(repo), path, Some(baseline), dirty.then_some(text))
    }

    pub(crate) fn has_draft(&self, repo: &Repository, path: &Path) -> bool {
        self.draft(repo, path).is_ok_and(|draft| draft.is_some())
    }

    pub(crate) fn discard_draft(&self, repo: &Repository, path: &Path) -> Result<()> {
        self.update_editor_draft(Some(repo), path, None, None)
    }

    pub(crate) fn discard_local_editor_draft(&self, path: &Path) -> Result<()> {
        self.update_editor_draft(None, path, None, None)
    }
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context(t!("storage.missing_state_directory"))?;
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn document_newlines_normalize_without_losing_the_disk_baseline() -> Result<()> {
    for (raw, expected, encoded, mixed) in [
        ("", "", "", false),
        ("one\ntwo", "one\ntwo", "one\ntwo", false),
        ("one\r\ntwo", "one\ntwo", "one\r\ntwo", false),
        ("one\ntwo\r\n", "one\ntwo\n", "one\ntwo\n", true),
        (
            "\u{feff}一\r\ntwo\n",
            "一\ntwo\n",
            "\u{feff}一\r\ntwo\r\n",
            true,
        ),
        (
            "\rfirst\r\nlast\r",
            "\nfirst\nlast\n",
            "\r\nfirst\r\nlast\r\n",
            true,
        ),
        ("one\rtwo\r", "one\ntwo\n", "one\ntwo\n", true),
    ] {
        let bytes = raw.as_bytes();
        let document = Document::decode(bytes.to_vec())?;
        assert_eq!(document.saved_text, expected, "{raw:?}");
        assert_eq!(document.text, expected, "{raw:?}");
        assert_eq!(document.mixed_newlines, mixed, "{raw:?}");
        assert_eq!(document.edit_baseline(), digest(bytes), "{raw:?}");
        assert_eq!(
            document.encode_text(&document.text),
            encoded.as_bytes(),
            "{raw:?}"
        );
    }
    Ok(())
}

#[cfg(all(test, feature = "desktop"))]
#[test]
fn streaming_and_buffered_editors_agree_on_utf8_with_invalid_bytes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("log.txt");
    let mut bytes = b"Log line\r\n".repeat(819);
    // Split both a valid code point and a malformed sequence at the header boundary.
    for continuation in [b"\xb8\xad".as_slice(), b"!"] {
        bytes.truncate(8190);
        bytes.extend_from_slice(b"\0\xe4");
        bytes.extend_from_slice(continuation);
        bytes.extend_from_slice(b"\r\nSecond line\xff\r\nLast line\xe4\xb8");
        fs::write(&path, &bytes)?;

        let buffered = Document::decode_with_mode(bytes.clone(), Utf8Mode::Preview)?;
        let mut streamed = read_resolved_streaming(&path, Utf8Mode::Preview)?;
        assert!(!streamed.saved_invalid_utf8.is_empty());
        assert_eq!(streamed.saved_invalid_utf8, buffered.saved_invalid_utf8);
        assert_eq!(
            streamed.text,
            String::from_utf8_lossy(&bytes).replace("\r\n", "\n")
        );
        assert_eq!(streamed.text, buffered.text);
        assert_eq!(streamed.draft_baseline(), buffered.draft_baseline());
        assert!(!streamed.mixed_newlines);
        assert!(streamed.save_target(None, &path, "edited").is_err());
        let rope = streamed.into_rope();
        assert_eq!(
            streamed.encode_editor_buffer(&rope, &streamed.saved_invalid_utf8),
            bytes
        );
        assert_eq!(fs::read(&path)?, bytes);
    }
    Ok(())
}

#[cfg(test)]
mod document_recreation_tests {
    use super::*;

    #[test]
    fn recreation_creates_missing_parents_and_reserves_the_name_without_clobbering() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let path = Path::new("deleted/directory/file.txt");
        assert!(recreate_document(&root, path, b"first\n")?);
        assert!(!recreate_document(&root, path, b"other\n")?);
        assert_eq!(fs::read(root.join(path))?, b"first\n");
        assert!(recreate_document(&root, Path::new("../outside"), b"no").is_err());
        assert!(recreate_document(&root, Path::new(".git/new-file"), b"no").is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recreation_follows_valid_symlinked_parents_rejects_git_and_preserves_dangling_symlinks()
    -> Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        fs::create_dir(root.join("real"))?;
        fs::create_dir(root.join(".git"))?;
        symlink(root.join("real"), root.join("linked"))?;
        symlink(root.join(".git"), root.join("git_link"))?;
        symlink(root.join("absent"), root.join("target.txt"))?;
        assert!(recreate_document(
            &root,
            Path::new("linked/file.txt"),
            b"ok\n"
        )?);
        assert_eq!(fs::read(root.join("real/file.txt"))?, b"ok\n");
        assert!(recreate_document(&root, Path::new("git_link/config"), b"no").is_err());
        assert!(!recreate_document(&root, Path::new("target.txt"), b"no")?);
        assert!(!root.join("absent").exists());
        assert!(root.join("target.txt").is_symlink());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn resolve_and_save_follow_valid_symlinks_and_preserve_link_entries() -> Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let outside_dir = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let outside = outside_dir.path().canonicalize()?;
        fs::create_dir_all(root.join(".git"))?;
        fs::write(root.join(".git/config"), "[core]\n")?;
        fs::write(root.join("inner.txt"), "inner\n")?;
        fs::write(outside.join("ext.txt"), "ext\n")?;
        fs::write(outside.join("img.png"), "png")?;
        symlink(root.join("inner.txt"), root.join("link_inner.txt"))?;
        symlink(outside.join("ext.txt"), root.join("link_ext.txt"))?;
        symlink(&outside, root.join("link_dir"))?;
        symlink(root.join("missing.txt"), root.join("broken.txt"))?;
        symlink(root.join("loop_a"), root.join("loop_b"))?;
        symlink(root.join("loop_b"), root.join("loop_a"))?;
        symlink(root.join(".git/config"), root.join("git_cfg_link"))?;
        symlink(root.join(".git"), root.join("git_dir_link"))?;

        assert_eq!(
            resolve_file(&root, Path::new("link_inner.txt"))?,
            root.join("inner.txt")
        );
        assert_eq!(
            resolve_file(&root, Path::new("link_ext.txt"))?,
            outside.join("ext.txt")
        );
        assert_eq!(
            resolve_file(&root, Path::new("link_dir/ext.txt"))?,
            outside.join("ext.txt")
        );
        assert_eq!(
            resolve_asset(&root, Path::new("link_dir/img.png"))?,
            outside.join("img.png")
        );
        assert!(resolve_file(&root, Path::new("broken.txt")).is_err());
        assert!(resolve_file(&root, Path::new("loop_a")).is_err());
        assert!(resolve_file(&root, Path::new("git_cfg_link")).is_err());
        assert!(resolve_file(&root, Path::new("git_dir_link/config")).is_err());
        assert!(resolve_asset(&root, Path::new("git_cfg_link")).is_err());

        let expected = digest(b"ext\n");
        assert!(write_checked(
            &root,
            Path::new("link_ext.txt"),
            expected,
            b"updated\n"
        )?);
        assert!(root.join("link_ext.txt").is_symlink());
        assert_eq!(fs::read_to_string(outside.join("ext.txt"))?, "updated\n");

        #[cfg(feature = "desktop")]
        {
            let rope = Rope::from_str("rope-updated\n");
            let invalid = Arc::default();
            let encoded = EncodedRope::new(&rope, false, false, &invalid);
            assert!(write_resolved_rope(
                || resolve_file(&root, Path::new("link_dir/ext.txt")),
                digest(b"updated\n"),
                encoded.digest(),
                &encoded,
            )?);
            assert!(root.join("link_dir").is_symlink());
            assert_eq!(
                fs::read_to_string(outside.join("ext.txt"))?,
                "rope-updated\n"
            );
        }
        Ok(())
    }
}
