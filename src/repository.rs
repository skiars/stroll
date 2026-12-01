use rust_i18n::t;

mod edit_history;
pub(crate) mod files;
pub(crate) mod markdown_title;
pub(crate) mod resources;
mod selection;
pub(crate) use selection::{Worktree, local_worktrees};
mod session_state;
mod state;
pub(crate) mod worktree_identity;
#[cfg(feature = "desktop")]
mod worktree_state;
#[cfg(feature = "desktop")]
pub(crate) use edit_history::{DraftRelocation, SavedEditHistory};

pub(crate) use selection::{DirectoryEntry, DirectoryListing, directory_name, repository_root};
#[cfg(feature = "desktop")]
pub(crate) use selection::{RecentRepository, project_name, ssh_project_name};
#[cfg(feature = "desktop")]
pub(crate) use session_state::{AppSession, SavedWindow};
#[cfg(feature = "desktop")]
pub(crate) use worktree_state::WorktreeState;

#[cfg(feature = "desktop")]
use std::io::BufWriter;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
#[cfg(feature = "desktop")]
use gpui_base::input::{Rope, RopeBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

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

#[derive(Clone)]
pub struct Repository {
    pub(crate) ssh: Option<SshSession>,
    remote_identity: Option<String>,
    #[cfg(feature = "desktop")]
    remote_resource_read: bool,
    #[cfg(feature = "desktop")]
    remote_resource_chunks: bool,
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
    pub(crate) ignored: bool,
}

impl Repository {
    #[cfg(feature = "desktop")]
    pub(crate) fn language_resources(&self) -> &crate::language::resources::LanguageResources {
        self.language_resources
            .get_or_init(|| crate::language::resources::LanguageResources::load(Some(self)))
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(target) = SshTarget::parse(path)? {
            let path = target.path.clone();
            return Self::open_ssh(SshSession::connect(target)?, path);
        }
        Self::open_root(repository_root(path)?)
    }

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
            remote_identity: None,
            #[cfg(feature = "desktop")]
            remote_resource_read: false,
            #[cfg(feature = "desktop")]
            remote_resource_chunks: false,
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

    pub(crate) fn storage_key(&self) -> &[u8] {
        #[cfg(feature = "desktop")]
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
        match &self.ssh {
            Some(ssh) => RepoPath::from_local(path)
                .and_then(|path| ssh.call::<bool>(Request::Exists(path)))
                .unwrap_or(false),
            None => self.resolve(path).is_ok(),
        }
    }

    pub(crate) fn bytes(&self, path: &Path, asset: bool) -> Result<Vec<u8>> {
        match &self.ssh {
            Some(ssh) => read_remote_bytes(ssh, path, asset),
            None if asset => read_asset(&self.root, path),
            None => read_bytes(&self.resolve(path)?),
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

    pub fn read_markdown(&self, path: &Path) -> Result<String> {
        decode_markdown(self.bytes(path, false)?)
    }
}

pub(crate) fn read_remote_bytes(ssh: &SshSession, path: &Path, asset: bool) -> Result<Vec<u8>> {
    Ok(ssh
        .call::<Bytes>(Request::Read(RepoPath::from_local(path)?, asset))?
        .0)
}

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

pub(super) fn has_binary_prefix(bytes: &[u8]) -> bool {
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
        || bytes.contains(&0)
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
    ensure!(file.metadata()?.is_file(), t!("storage.regular_file"));
    let mut bytes = Vec::new();
    file.take(4096).read_to_end(&mut bytes)?;
    Ok(unicode_encoding(&bytes).is_none() && has_binary_prefix(&bytes))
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
            && path
                .components()
                .all(|p| matches!(p, Component::Normal(name) if name != ".git")),
        t!("common.path_outside_repo")
    );
    let target = root.join(path);
    ensure!(
        target.canonicalize()? == target && target.is_file(),
        t!("storage.regular_file")
    );
    Ok(target)
}

pub(crate) fn canonical_local_file(path: &Path) -> Result<PathBuf> {
    let target = path.canonicalize()?;
    ensure!(
        target.is_file() && target.components().all(|part| part.as_os_str() != ".git"),
        t!("storage.local_regular_file")
    );
    Ok(target)
}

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
    let mut command = crate::process::background("git");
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
    pub(crate) missing: bool,
    #[cfg(feature = "desktop")]
    pub(crate) disk_issue: Option<FileReadIssue>,
    pub(crate) identity: Option<LocalFileIdentity>,
    #[cfg(feature = "desktop")]
    pub(crate) large_file: bool,
    #[cfg(feature = "desktop")]
    pub(crate) max_line_bytes: usize,
    #[cfg(feature = "desktop")]
    pub(crate) longest_row: usize,
    #[cfg(feature = "desktop")]
    pub(crate) initial_rope: Option<Rope>,
    bom: bool,
    crlf: bool,
    baseline: [u8; 32],
    recovered_baseline: Option<[u8; 32]>,
}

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

    pub fn open(repo: &Repository, path: &Path, store: &Store) -> Result<Self> {
        let disk = Self::read_for_sync(Some(repo), path)?;
        #[cfg(feature = "desktop")]
        let draft = if disk.as_ref().is_some_and(|doc| doc.large_file) {
            None
        } else {
            store.draft(repo, path)?
        };
        #[cfg(not(feature = "desktop"))]
        let draft = store.draft(repo, path)?;
        Self::open_with_draft(disk, draft)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn open_local(path: &Path, store: &Store) -> Result<Self> {
        let disk = Self::read_for_sync(None, path)?;
        let draft = if disk.as_ref().is_some_and(|doc| doc.large_file) {
            None
        } else {
            store.editor_draft(None, path)?
        };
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
            #[cfg(feature = "desktop")]
            disk_issue: None,
            identity: None,
            #[cfg(feature = "desktop")]
            large_file: false,
            #[cfg(feature = "desktop")]
            max_line_bytes: 0,
            #[cfg(feature = "desktop")]
            longest_row: 0,
            #[cfg(feature = "desktop")]
            initial_rope: None,
            bom: draft.format & 1 != 0,
            crlf: draft.format & 2 != 0,
            baseline: draft.baseline,
            recovered_baseline: None,
        })
    }

    fn apply_draft(&mut self, draft: Option<Draft>) {
        #[cfg(feature = "desktop")]
        if self.large_file {
            return;
        }
        if let Some(draft) = draft.filter(|draft| draft.text != self.saved_text) {
            self.restored = true;
            self.conflict = draft.baseline != self.baseline;
            self.recovered_baseline = self.conflict.then_some(draft.baseline);
            if self.conflict && self.mixed_newlines {
                self.crlf = draft.format & 2 != 0;
            }
            self.text = draft.text;
            #[cfg(feature = "desktop")]
            {
                self.initial_rope = None;
            }
        }
    }

    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn read(repo: &Repository, path: &Path) -> Result<Self> {
        if path.is_absolute() {
            return Self::read_local(path);
        }
        if repo.ssh.is_none() {
            return Self::read_resolved(&repo.resolve(path)?);
        }
        Self::decode(repo.bytes(path, false)?)
    }

    pub(crate) fn read_for_sync(repo: Option<&Repository>, path: &Path) -> Result<Option<Self>> {
        if let Some(repo) = repo.filter(|repo| !path.is_absolute() && repo.ssh.is_some()) {
            #[cfg(feature = "desktop")]
            if let Some(ssh) = &repo.ssh
                && ssh.supports_editor_read()
            {
                return match ssh.call(crate::remote::Request::ReadEditor(
                    crate::remote::RepoPath::from_local(path)?,
                ))? {
                    EditorRead::Missing => Ok(None),
                    EditorRead::Bytes(bytes) => Self::decode(bytes.0).map(Some),
                    EditorRead::Unavailable(issue) => Err(issue.into()),
                };
            }
            return match repo.bytes_if_present(path) {
                Ok(bytes) => bytes.map(Self::decode).transpose(),
                Err(error) => {
                    #[cfg(feature = "desktop")]
                    if let Ok(details) = file_details(Some(repo), path)
                        && details.size > MAX_FILE_BYTES
                    {
                        return Err(FileReadIssue::TooLarge(details.size).into());
                    }
                    Err(error)
                }
            };
        }
        match repo.map_or_else(|| Self::read_local(path), |repo| Self::read(repo, path)) {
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

    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn read_local(path: &Path) -> Result<Self> {
        Self::read_resolved(&resolve_local_file(path)?)
    }

    fn read_resolved(path: &Path) -> Result<Self> {
        #[cfg(feature = "desktop")]
        {
            read_resolved_streaming(path)
        }
        #[cfg(not(feature = "desktop"))]
        {
            let file = open_document_file(path)?;
            let identity = file_identity(&file.metadata()?);
            let mut document = Self::decode(read_document_bytes(file)?)?;
            document.identity = identity;
            Ok(document)
        }
    }

    pub(crate) fn decode(bytes: Vec<u8>) -> Result<Self> {
        if let Some(issue) = unicode_encoding(&bytes) {
            return Err(issue.into());
        }
        if has_binary_prefix(&bytes) {
            return Err(FileReadIssue::Binary.into());
        }
        let bom = bytes.starts_with(b"\xef\xbb\xbf");
        let disk = std::str::from_utf8(if bom { &bytes[3..] } else { &bytes });
        let disk = match disk {
            Ok(disk) => disk,
            _ => return Err(FileReadIssue::UnsupportedEncoding.into()),
        };
        let baseline = digest(&bytes);
        let mut endings = disk
            .match_indices('\n')
            .map(|(index, _)| index > 0 && disk.as_bytes()[index - 1] == b'\r');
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
            missing: false,
            #[cfg(feature = "desktop")]
            disk_issue: None,
            identity: None,
            #[cfg(feature = "desktop")]
            large_file,
            #[cfg(feature = "desktop")]
            max_line_bytes,
            #[cfg(feature = "desktop")]
            longest_row,
            #[cfg(feature = "desktop")]
            initial_rope,
            bom,
            crlf,
            baseline,
            recovered_baseline: None,
        })
    }

    #[cfg_attr(not(feature = "desktop"), allow(dead_code, unused_mut))]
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
        if !self.large_file {
            rope == self.saved_text.as_str()
        } else {
            rope_encoded_digest(rope, self.bom, self.crlf) == self.baseline
        }
    }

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

    pub(crate) fn edit_baseline(&self) -> [u8; 32] {
        self.recovered_baseline.unwrap_or(self.baseline)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn matches_recovered_baseline(expected: [u8; 32], text: &str) -> bool {
        // A recovered draft only stores the original file hash. The current
        // disk version may use a different BOM or newline convention.
        let crlf = text.replace('\n', "\r\n");
        [text, crlf.as_str()].into_iter().any(|text| {
            digest(text.as_bytes()) == expected
                || digest(format!("\u{feff}{text}").as_bytes()) == expected
        })
    }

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

    pub(crate) fn save_to(&mut self, repo: &Repository, path: &Path, text: &str) -> Result<()> {
        self.save_target(Some(repo), path, text)
    }

    pub(crate) fn save_target(
        &mut self,
        repo: Option<&Repository>,
        path: &Path,
        text: &str,
    ) -> Result<()> {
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
    ) -> Result<()> {
        ensure!(!self.conflict, t!("storage.draft_conflict"));
        let new_baseline = rope_encoded_digest(rope, self.bom, self.crlf);
        let written = if path.is_absolute() {
            write_resolved_rope(
                || resolve_local_file(path),
                self.baseline,
                new_baseline,
                rope,
                self.bom,
                self.crlf,
            )
        } else {
            let repo = repo.context("A relative file path requires a repository")?;
            match &repo.ssh {
                Some(ssh) => {
                    let encoded = self.encode_text(&rope.to_string());
                    ssh.call(Request::Save {
                        path: RepoPath::from_local(path)?,
                        baseline: self.baseline,
                        bytes: Bytes(encoded),
                    })
                }
                None => write_resolved_rope(
                    || resolve_file(&repo.root, path),
                    self.baseline,
                    new_baseline,
                    rope,
                    self.bom,
                    self.crlf,
                ),
            }
        };
        self.finish_save_rope(written, new_baseline, rope, repo, path)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn recreate_rope_target(
        &mut self,
        repo: Option<&Repository>,
        path: &Path,
        rope: &Rope,
    ) -> Result<()> {
        let new_baseline = rope_encoded_digest(rope, self.bom, self.crlf);
        let written = if path.is_absolute() {
            create_document_at_rope(path, rope, self.bom, self.crlf)
        } else {
            let repo = repo.context("A relative file path requires a repository")?;
            if let Some(ssh) = &repo.ssh {
                let encoded = self.encode_text(&rope.to_string());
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
                recreate_document_rope(&repo.root, path, rope, self.bom, self.crlf)
            }
        };
        self.finish_save_rope(written, new_baseline, rope, repo, path)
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
fn probe_local_header_prefix(prefix: &[u8]) -> Result<()> {
    if let Some(issue) = unicode_encoding(prefix) {
        return Err(issue.into());
    }
    if has_binary_prefix(prefix) {
        return Err(FileReadIssue::Binary.into());
    }
    let body = prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix);
    match std::str::from_utf8(body) {
        Ok(_) => Ok(()),
        Err(err) if err.error_len().is_none() => Ok(()),
        Err(_) => Err(FileReadIssue::UnsupportedEncoding.into()),
    }
}

#[cfg(feature = "desktop")]
fn read_resolved_streaming(path: &Path) -> Result<Document> {
    let mut file = open_document_file(path)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    let identity = file_identity(&metadata);

    let mut head_buf = Vec::with_capacity(8192);
    (&file).take(8192).read_to_end(&mut head_buf)?;
    probe_local_header_prefix(&head_buf)?;
    if size > MAX_EDITABLE_LOCAL_FILE_BYTES {
        return Err(FileReadIssue::TooLarge(size).into());
    }

    struct StreamDecoder {
        hasher: Sha256,
        builder: RopeBuilder,
        bom: bool,
        first_chunk: bool,
        pending_cr: bool,
        first_ending_crlf: Option<bool>,
        mixed_newlines: bool,
        carry: [u8; 4],
        carry_len: usize,
        cur_line_bytes: usize,
        max_line_bytes: usize,
        longest_row: usize,
        cur_row: usize,
        total_bytes: u64,
    }

    impl StreamDecoder {
        fn new() -> Self {
            Self {
                hasher: Sha256::new(),
                builder: RopeBuilder::new(),
                bom: false,
                first_chunk: true,
                pending_cr: false,
                first_ending_crlf: None,
                mixed_newlines: false,
                carry: [0; 4],
                carry_len: 0,
                cur_line_bytes: 0,
                max_line_bytes: 0,
                longest_row: 0,
                cur_row: 0,
                total_bytes: 0,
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

        fn feed(&mut self, chunk: &[u8], size_hint: u64) -> Result<()> {
            if chunk.is_empty() {
                return Ok(());
            }
            self.total_bytes += chunk.len() as u64;
            if self.total_bytes > MAX_EDITABLE_LOCAL_FILE_BYTES {
                return Err(FileReadIssue::TooLarge(self.total_bytes.max(size_hint)).into());
            }
            if memchr::memchr(0, chunk).is_some() {
                return Err(FileReadIssue::Binary.into());
            }
            self.hasher.update(chunk);

            let mut slice = chunk;
            if self.first_chunk {
                self.first_chunk = false;
                if slice.starts_with(b"\xef\xbb\xbf") {
                    self.bom = true;
                    slice = &slice[3..];
                }
            }

            if self.carry_len > 0 {
                let first_width = match self.carry[0] {
                    0..=0x7f => 1,
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => return Err(FileReadIssue::UnsupportedEncoding.into()),
                };
                let needed = first_width - self.carry_len;
                if slice.len() < needed {
                    self.carry[self.carry_len..self.carry_len + slice.len()].copy_from_slice(slice);
                    self.carry_len += slice.len();
                    return Ok(());
                }
                self.carry[self.carry_len..first_width].copy_from_slice(&slice[..needed]);
                let completed = std::str::from_utf8(&self.carry[..first_width])
                    .map_err(|_| anyhow::Error::from(FileReadIssue::UnsupportedEncoding))?;
                let mut completed_buf = [0u8; 4];
                completed_buf[..first_width].copy_from_slice(completed.as_bytes());
                let completed_str = std::str::from_utf8(&completed_buf[..first_width]).unwrap();
                self.push_normalized(completed_str);
                self.carry_len = 0;
                slice = &slice[needed..];
            }

            if !slice.is_empty() {
                let valid = match std::str::from_utf8(slice) {
                    Ok(s) => s,
                    Err(err) if err.error_len().is_none() => {
                        let v = err.valid_up_to();
                        let rem = &slice[v..];
                        self.carry[..rem.len()].copy_from_slice(rem);
                        self.carry_len = rem.len();
                        std::str::from_utf8(&slice[..v]).unwrap()
                    }
                    Err(_) => return Err(FileReadIssue::UnsupportedEncoding.into()),
                };
                self.push_normalized(valid);
            }
            Ok(())
        }

        fn finish(mut self) -> Result<(Rope, [u8; 32], bool, bool, bool, usize, usize, u64)> {
            if self.carry_len > 0 {
                return Err(FileReadIssue::UnsupportedEncoding.into());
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
            let baseline: [u8; 32] = self.hasher.finalize().into();
            let crlf = self.first_ending_crlf.unwrap_or(false);
            Ok((
                rope,
                baseline,
                self.bom,
                crlf,
                self.mixed_newlines,
                self.max_line_bytes,
                self.longest_row,
                self.total_bytes,
            ))
        }
    }

    let mut decoder = StreamDecoder::new();
    decoder.feed(&head_buf, size)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        decoder.feed(&buf[..n], size)?;
    }

    let (rope, baseline, bom, crlf, mixed_newlines, max_line_bytes, longest_row, total_bytes) =
        decoder.finish()?;
    let large_file =
        total_bytes > LARGE_FILE_MODE_BYTES || max_line_bytes > LONG_LINE_THRESHOLD_BYTES;
    let (text, saved_text) = if large_file {
        (String::new(), String::new())
    } else {
        let s = rope.to_string();
        (s.clone(), s)
    };
    Ok(Document {
        text,
        saved_text,
        restored: false,
        conflict: false,
        mixed_newlines,
        missing: false,
        disk_issue: None,
        identity,
        large_file,
        max_line_bytes,
        longest_row,
        initial_rope: Some(rope),
        bom,
        crlf,
        baseline,
        recovered_baseline: None,
    })
}

#[cfg(feature = "desktop")]
fn rope_encoded_digest(rope: &Rope, bom: bool, crlf: bool) -> [u8; 32] {
    let mut hasher = Sha256::new();
    if bom {
        hasher.update(b"\xef\xbb\xbf");
    }
    for chunk in rope.chunks() {
        if !crlf {
            hasher.update(chunk.as_bytes());
        } else {
            let bytes = chunk.as_bytes();
            let mut cursor = 0usize;
            for pos in memchr::memchr_iter(b'\n', bytes) {
                if pos > cursor {
                    hasher.update(&bytes[cursor..pos]);
                }
                hasher.update(b"\r\n");
                cursor = pos + 1;
            }
            if cursor < bytes.len() {
                hasher.update(&bytes[cursor..]);
            }
        }
    }
    hasher.finalize().into()
}

#[cfg(feature = "desktop")]
fn write_rope_to_writer<W: Write>(
    rope: &Rope,
    bom: bool,
    crlf: bool,
    writer: &mut W,
) -> std::io::Result<u64> {
    let mut written = 0u64;
    if bom {
        writer.write_all(b"\xef\xbb\xbf")?;
        written += 3;
    }
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        if !crlf {
            writer.write_all(bytes)?;
            written += bytes.len() as u64;
        } else {
            let mut cursor = 0usize;
            for pos in memchr::memchr_iter(b'\n', bytes) {
                if pos > cursor {
                    writer.write_all(&bytes[cursor..pos])?;
                    written += (pos - cursor) as u64;
                }
                writer.write_all(b"\r\n")?;
                written += 2;
                cursor = pos + 1;
            }
            if cursor < bytes.len() {
                writer.write_all(&bytes[cursor..])?;
                written += (bytes.len() - cursor) as u64;
            }
        }
    }
    Ok(written)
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
fn recreate_document_rope(
    root: &Path,
    path: &Path,
    rope: &Rope,
    bom: bool,
    crlf: bool,
) -> Result<bool> {
    ensure!(
        root.canonicalize()? == root
            && !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(name) if name != ".git")),
        t!("common.path_outside_repo")
    );
    create_document_at_rope(&root.join(path), rope, bom, crlf)
}

#[cfg(feature = "desktop")]
fn create_document_at_rope(target: &Path, rope: &Rope, bom: bool, crlf: bool) -> Result<bool> {
    ensure!(
        rope.len() as u64 <= MAX_EDITABLE_LOCAL_FILE_BYTES,
        t!("storage.file_limit")
    );
    ensure!(
        target.is_absolute() && target.components().all(|part| part.as_os_str() != ".git"),
        t!("storage.local_regular_file")
    );
    let parent = target.parent().context(t!("storage.no_parent"))?;
    ensure_document_parent(parent)?;
    let mut staged = NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(staged.as_file_mut());
        let written = write_rope_to_writer(rope, bom, crlf, &mut writer)?;
        writer.flush()?;
        ensure!(
            written <= MAX_EDITABLE_LOCAL_FILE_BYTES,
            t!("storage.file_limit")
        );
    }
    staged.as_file().sync_all()?;
    ensure!(
        parent.canonicalize()? == parent,
        t!("storage.local_regular_file")
    );
    match staged.persist_noclobber(target) {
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
    rope: &Rope,
    bom: bool,
    crlf: bool,
) -> Result<bool> {
    ensure!(
        rope.len() as u64 <= MAX_EDITABLE_LOCAL_FILE_BYTES,
        t!("storage.file_limit")
    );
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
        let written = write_rope_to_writer(rope, bom, crlf, &mut writer)?;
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
                .all(|part| matches!(part, Component::Normal(name) if name != ".git")),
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
        target.is_absolute() && target.components().all(|part| part.as_os_str() != ".git"),
        t!("storage.local_regular_file")
    );
    let parent = target.parent().context(t!("storage.no_parent"))?;
    ensure_document_parent(parent)?;
    let mut staged = NamedTempFile::new_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    ensure!(
        parent.canonicalize()? == parent,
        t!("storage.local_regular_file")
    );
    match staged.persist_noclobber(target) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.error.into()),
    }
}

fn ensure_document_parent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            ensure_document_parent(path.parent().context(t!("storage.no_parent"))?)?;
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    }
    ensure!(
        path.canonicalize()? == path && path.is_dir(),
        t!("storage.local_regular_file")
    );
    Ok(())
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
        path.components()
            .all(|part| matches!(part, Component::Normal(name) if name != ".git")),
        t!("storage.invalid_image_path")
    );
    let target = root.join(path).canonicalize()?;
    ensure!(
        target.is_file()
            && target
                .strip_prefix(root)?
                .components()
                .all(|part| part.as_os_str() != ".git"),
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

fn read_document_bytes(file: File) -> Result<Vec<u8>> {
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

pub(crate) fn local_file_identity(path: &Path) -> Option<LocalFileIdentity> {
    file_identity(&path.symlink_metadata().ok()?)
}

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

pub struct Store {
    root: PathBuf,
    #[cfg(feature = "desktop")]
    ai: std::sync::OnceLock<crate::ai::Service>,
    state: std::sync::Mutex<Option<rusqlite::Connection>>,
}

pub(crate) struct Draft {
    baseline: [u8; 32],
    text: String,
    format: u8,
}

#[derive(Deserialize, Serialize)]
pub struct Location {
    pub root: PathBuf,
    pub file: Option<PathBuf>,
}

impl Store {
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(feature = "desktop")]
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

    pub fn from_environment() -> Result<Self> {
        let root = env::var_os("STROLL_GPUI_DATA")
            .map(PathBuf::from)
            .or_else(|| env::var_os("XDG_STATE_HOME").map(|p| PathBuf::from(p).join("stroll")))
            .or_else(|| {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .or_else(dirs::home_dir)
                    .map(|home| home.join(".local/state/stroll"))
            })
            .context(t!("storage.no_state_directory"))?;
        Self::new(root)
    }

    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            #[cfg(feature = "desktop")]
            ai: Default::default(),
            state: Default::default(),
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

    #[cfg(feature = "desktop")]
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

    #[cfg(feature = "desktop")]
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
    fn recreation_rejects_symlinked_parents_and_preserves_dangling_symlinks() -> Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        fs::create_dir(root.join("real"))?;
        symlink(root.join("real"), root.join("linked"))?;
        symlink(root.join("absent"), root.join("target.txt"))?;
        assert!(recreate_document(&root, Path::new("linked/file.txt"), b"no").is_err());
        assert!(!recreate_document(&root, Path::new("target.txt"), b"no")?);
        assert!(!root.join("real/file.txt").exists() && !root.join("absent").exists());
        assert!(root.join("target.txt").is_symlink());
        Ok(())
    }
}
