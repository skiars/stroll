use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::{Entry, Repository, git, resolve_file};

pub(crate) const COPY_CHUNK: usize = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct EntryVersion(String);

#[derive(Serialize, Deserialize)]
pub(crate) enum FileOperation {
    Create {
        directory: bool,
    },
    Rename {
        name: String,
        version: EntryVersion,
    },
    Delete {
        version: EntryVersion,
    },
    Transfer {
        destination: crate::remote::RepoPath,
        version: EntryVersion,
        move_entry: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum ImportEntry {
    Directory,
    File { executable: bool },
}

pub(crate) struct WorkspaceImport {
    destination: crate::remote::RepoPath,
    staging: tempfile::TempDir,
    overwrite: bool,
}

impl WorkspaceImport {
    pub(crate) fn new(root: &Path, destination: crate::remote::RepoPath) -> Result<Self> {
        Self::new_with_overwrite(root, destination, false)
    }

    pub(crate) fn new_with_overwrite(
        root: &Path,
        destination: crate::remote::RepoPath,
        overwrite: bool,
    ) -> Result<Self> {
        let target = operation_path(root, destination.as_path())?;
        if !overwrite {
            check_destination(&target)?;
        }
        let mut staging = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            staging.permissions(fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            destination,
            staging: staging.tempdir_in(target.parent().context(t!("storage.no_parent"))?)?,
            overwrite,
        })
    }

    fn path(&self, path: &Path) -> Result<PathBuf> {
        ensure!(
            path.starts_with("entry"),
            t!("workspace.tree_invalid_destination")
        );
        operation_path(self.staging.path(), path)
    }

    pub(crate) fn create(&self, path: &Path, entry: ImportEntry) -> Result<()> {
        let path = self.path(path)?;
        match entry {
            ImportEntry::Directory => fs::create_dir(path)?,
            ImportEntry::File { executable } => {
                let file = File::create_new(path)?;
                #[cfg(unix)]
                if executable {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mut permissions = file.metadata()?.permissions();
                    permissions.set_mode(permissions.mode() | 0o100);
                    file.set_permissions(permissions)?;
                }
                #[cfg(not(unix))]
                let _ = (file, executable);
            }
        }
        Ok(())
    }

    pub(crate) fn write(&self, path: &Path, offset: u64, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() <= COPY_CHUNK,
            "Invalid workspace import chunk size"
        );
        let path = self.path(path)?;
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file() && !is_link(&metadata) && metadata.len() == offset,
            t!("workspace.tree_entry_changed")
        );
        OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(bytes)?;
        Ok(())
    }

    pub(crate) fn publish(self, root: &Path) -> Result<()> {
        let target = operation_path(root, self.destination.as_path())?;
        let staged = self.staging.path().join("entry");
        if self.overwrite {
            replace_entry(&staged, &target)
        } else {
            check_destination(&target)?;
            rename_no_replace(&staged, &target)
        }
    }
}

fn entry_kind(path: &Path) -> Result<(fs::Metadata, EntryVersion)> {
    let metadata = path.symlink_metadata()?;
    let kind = metadata.file_type();
    ensure!(
        kind.is_file() || kind.is_dir() || kind.is_symlink(),
        t!("workspace.tree_unsupported")
    );
    let version = EntryVersion::from_metadata(&metadata);
    Ok((metadata, version))
}

impl EntryVersion {
    pub(super) fn from_metadata(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        #[cfg(not(unix))]
        let identity = metadata.created().ok();
        let kind = metadata.file_type();
        Self(format!(
            "{identity:?}/{kind:?}/{:?}/{}",
            metadata.modified().ok(),
            metadata.len()
        ))
    }
}

/// Compare against the filesystem host's clock, including the Unix change
/// time so a same-length rewrite with a preserved mtime still invalidates.
pub(crate) fn lsp_edit_target(
    root: &Path,
    path: &Path,
    before: std::time::SystemTime,
) -> Result<EntryVersion> {
    let path = resolve_file(root, path)?;
    let (metadata, version) = entry_kind(&path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "This action targets a non-editable file"
    );
    let modified = metadata.modified()?;
    #[cfg(unix)]
    let modified = {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.ctime() >= 0 {
            let changed = std::time::UNIX_EPOCH
                + std::time::Duration::new(metadata.ctime() as u64, metadata.ctime_nsec() as u32);
            modified.max(changed)
        } else {
            modified
        }
    };
    ensure!(
        modified < before,
        "This action is out of date. Request code actions again."
    );
    Ok(version)
}

fn validate_operation_path(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(name)
                if name.to_str().is_some_and(valid_name))),
        t!("workspace.tree_invalid_name")
    );
    Ok(())
}

fn resolve_operation_directory(path: &Path) -> Result<PathBuf> {
    let metadata = path.symlink_metadata()?;
    if is_link(&metadata) {
        let canonical = path.canonicalize()?;
        ensure!(
            canonical.is_dir() && !super::path_contains_git_dir(&canonical),
            t!("common.path_outside_repo")
        );
        Ok(canonical)
    } else {
        ensure!(metadata.is_dir(), t!("common.path_outside_repo"));
        Ok(path.to_owned())
    }
}

fn has_symlink_component(root: &Path, relative: &Path) -> bool {
    let mut current = root.to_owned();
    for part in relative.components() {
        current.push(part);
        if current
            .symlink_metadata()
            .is_ok_and(|metadata| is_link(&metadata))
        {
            return true;
        }
    }
    false
}

pub(crate) fn operation_path(root: &Path, path: &Path) -> Result<PathBuf> {
    validate_operation_path(path)?;
    let mut parent = root.to_owned();
    for part in path.parent().into_iter().flat_map(Path::components) {
        parent = resolve_operation_directory(&parent.join(part))?;
    }
    let name = path
        .file_name()
        .context(t!("workspace.tree_invalid_name"))?;
    Ok(parent.join(name))
}

fn create_entry(path: &Path, directory: bool) -> Result<()> {
    if directory {
        fs::create_dir(path)?;
    } else {
        File::create_new(path)?;
    }
    Ok(())
}

fn tree_destination_error(error: anyhow::Error) -> anyhow::Error {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::AlreadyExists)
    {
        anyhow::anyhow!(t!("workspace.tree_destination_exists"))
    } else {
        error
    }
}

fn create_with_parents(root: &Path, path: &Path, directory: bool) -> Result<()> {
    validate_operation_path(path)?;
    let mut parts = path.components().peekable();
    let mut parent = root.to_owned();
    while let Some(part) = parts.next() {
        let target = parent.join(part);
        if parts.peek().is_none() {
            return create_entry(&target, directory);
        }
        match target.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Publish the new branch only once its leaf exists.
                let staging = tempfile::tempdir_in(&parent)?;
                let branch = staging.path().join("entry");
                fs::create_dir(&branch)?;
                let mut staged = branch.clone();
                while let Some(part) = parts.next() {
                    staged.push(part);
                    create_entry(&staged, directory || parts.peek().is_some())?;
                }
                return rename_no_replace(&branch, &target);
            }
            metadata => {
                metadata?;
                parent = resolve_operation_directory(&target)?;
            }
        }
    }
    unreachable!("Validated creation paths contain at least one component")
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name != "."
        && name != ".."
        && !name.eq_ignore_ascii_case(".git")
        && !name.contains(['/', '\\', '\0'])
        && (!cfg!(windows)
            || (!name.contains([':', '<', '>', '"', '|', '?', '*']) && !name.ends_with(['.', ' '])))
        && matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
}

impl Repository {
    pub(crate) fn entry_version(&self, path: &Path) -> Result<EntryVersion> {
        if let Some(ssh) = &self.ssh {
            return ssh.call(crate::remote::Request::EntryVersion(
                crate::remote::RepoPath::from_local(path)?,
            ));
        }
        Ok(entry_kind(&operation_path(&self.root, path)?)?.1)
    }

    pub(crate) fn operate(&self, path: &Path, operation: FileOperation) -> Result<()> {
        if let Some(ssh) = &self.ssh {
            #[cfg(feature = "desktop")]
            if matches!(
                operation,
                FileOperation::Transfer {
                    overwrite: true,
                    ..
                }
            ) {
                ensure!(
                    ssh.supports_workspace_transfer_overwrite(),
                    t!("workspace.tree_overwrite_requires_helper")
                );
            }
            return ssh.call(crate::remote::Request::FileOperation(
                crate::remote::RepoPath::from_local(path)?,
                operation,
            ));
        }
        if let FileOperation::Create { directory } = operation {
            return create_with_parents(&self.root, path, directory)
                .map_err(tree_destination_error);
        }
        let target = operation_path(&self.root, path)?;
        match operation {
            FileOperation::Create { .. } => unreachable!(),
            FileOperation::Rename { name, version } => {
                ensure!(valid_name(&name), t!("workspace.tree_invalid_name"));
                ensure!(
                    entry_kind(&target)?.1 == version,
                    t!("workspace.tree_entry_changed")
                );
                let destination = target.with_file_name(name);
                if target != destination {
                    rename_no_replace(&target, &destination).map_err(tree_destination_error)?;
                }
            }
            FileOperation::Delete { version } => {
                let (metadata, current) = entry_kind(&target)?;
                ensure!(current == version, t!("workspace.tree_entry_changed"));
                if metadata.is_dir() && !is_link(&metadata) {
                    fs::remove_dir_all(target)?;
                } else {
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::FileTypeExt;
                        if metadata.file_type().is_symlink_dir() {
                            fs::remove_dir(target)?;
                            return Ok(());
                        }
                    }
                    fs::remove_file(target)?;
                }
            }
            FileOperation::Transfer {
                destination,
                version,
                move_entry,
                overwrite,
            } => {
                let destination = operation_path(&self.root, destination.as_path())?;
                transfer_entry(&target, &destination, &version, move_entry, overwrite)?;
            }
        }
        Ok(())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn entry_exists_for_transfer(&self, path: &Path) -> Result<Option<bool>> {
        if let Some(ssh) = &self.ssh {
            let parent = path.parent().unwrap_or(Path::new("")).to_owned();
            let listing: BTreeMap<PathBuf, Vec<Entry>> =
                ssh.call(crate::remote::Request::TreeDirectories(vec![
                    parent.clone(),
                ]))?;
            let found = listing
                .get(&parent)
                .and_then(|entries| entries.iter().find(|entry| entry.path == path))
                .map(|entry| entry.directory);
            return Ok(found);
        }
        let target = operation_path(&self.root, path)?;
        match target.symlink_metadata() {
            Ok(metadata) => Ok(Some(
                metadata.is_dir()
                    || (is_link(&metadata) && target.metadata().is_ok_and(|meta| meta.is_dir())),
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn import_entry(
        &self,
        source: &Path,
        destination: &Path,
        move_entry: bool,
        overwrite: bool,
    ) -> Result<Option<PathBuf>> {
        ensure!(source.is_absolute(), t!("common.path_outside_repo"));
        let parent = source
            .parent()
            .context(t!("storage.no_parent"))?
            .canonicalize()?;
        let name = source
            .file_name()
            .context(t!("workspace.tree_invalid_name"))?;
        let source = parent.join(name);
        if let Some(ssh) = &self.ssh {
            ensure!(
                ssh.supports_workspace_import(),
                t!("workspace.tree_import_requires_helper")
            );
            ensure!(!move_entry, t!("workspace.tree_import_copy_only"));
            if overwrite {
                ensure!(
                    ssh.supports_workspace_transfer_overwrite(),
                    t!("workspace.tree_overwrite_requires_helper")
                );
            }
            import_over_ssh(ssh, &source, destination, overwrite)?;
            return Ok(None);
        }
        let relative = source.strip_prefix(&self.root).ok();
        if let Some(relative) = relative {
            operation_path(&self.root, relative)?;
        }
        let destination = operation_path(&self.root, destination)?;
        let version = entry_kind(&source)?.1;
        transfer_entry(&source, &destination, &version, move_entry, overwrite)?;
        Ok(relative.map(Path::to_owned))
    }

    pub(crate) fn read_copy_chunk(
        &self,
        path: &Path,
        version: &EntryVersion,
        offset: u64,
    ) -> Result<Vec<u8>> {
        let entry_path = operation_path(&self.root, path)?;
        ensure!(
            &entry_kind(&entry_path)?.1 == version,
            t!("workspace.tree_entry_changed")
        );
        let resolved = resolve_file(&self.root, path)?;
        let target_version = entry_kind(&resolved)?.1;
        let mut file = File::open(&resolved)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut chunk = Vec::new();
        file.take(COPY_CHUNK as u64).read_to_end(&mut chunk)?;
        ensure!(
            &entry_kind(&entry_path)?.1 == version && entry_kind(&resolved)?.1 == target_version,
            t!("workspace.tree_entry_changed")
        );
        Ok(chunk)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn copy_to(&self, source: &Path, output: &mut impl Write) -> Result<()> {
        if let Some(ssh) = &self.ssh {
            if !ssh.supports_workspace_files() {
                return Ok(output.write_all(&self.bytes(source, false)?)?);
            }
            let version = self.entry_version(source)?;
            let path = crate::remote::RepoPath::from_local(source)?;
            let mut offset = 0;
            loop {
                let chunk: crate::remote::Bytes = ssh.call(
                    crate::remote::Request::ReadCopyChunk(path.clone(), version.clone(), offset),
                )?;
                output.write_all(&chunk.0)?;
                offset += chunk.0.len() as u64;
                if chunk.0.len() < COPY_CHUNK {
                    break;
                }
            }
        } else {
            let source = resolve_file(&self.root, source)?;
            let version = entry_kind(&source)?.1;
            std::io::copy(&mut File::open(&source)?, output)?;
            ensure!(
                entry_kind(&source)?.1 == version,
                t!("workspace.tree_entry_changed")
            );
        }
        Ok(())
    }
}

#[cfg(feature = "desktop")]
fn import_over_ssh(
    ssh: &crate::remote::SshSession,
    source: &Path,
    destination: &Path,
    overwrite: bool,
) -> Result<()> {
    use crate::remote::{Bytes, RepoPath, Request};

    let target = RepoPath::from_local(destination)?;
    let id = ssh.call(if overwrite {
        Request::BeginImportOverwrite(target)
    } else {
        Request::BeginImport(target)
    })?;
    let result = copy_tree(
        source,
        Path::new("entry"),
        &|path| {
            ssh.call(Request::ImportEntry(
                id,
                RepoPath::from_local(path)?,
                ImportEntry::Directory,
            ))
        },
        &|path, mut input, metadata| {
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt as _;
                metadata.permissions().mode() & 0o100 != 0
            };
            #[cfg(not(unix))]
            let executable = {
                let _ = metadata;
                false
            };
            let path = RepoPath::from_local(path)?;
            ssh.call::<()>(Request::ImportEntry(
                id,
                path.clone(),
                ImportEntry::File { executable },
            ))?;
            let mut offset = 0;
            let mut buffer = vec![0; COPY_CHUNK];
            loop {
                let size = input.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                ssh.call::<()>(Request::ImportChunk(
                    id,
                    path.clone(),
                    offset,
                    Bytes(buffer[..size].to_vec()),
                ))?;
                offset += size as u64;
            }
            ensure!(offset == metadata.len(), t!("workspace.tree_entry_changed"));
            Ok(())
        },
    );
    if result.is_err() {
        _ = ssh.call::<()>(Request::FinishImport(id, false));
        return result;
    }
    ssh.call(Request::FinishImport(id, true))
}

fn replace_entry(source: &Path, destination: &Path) -> Result<()> {
    match destination.symlink_metadata() {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return rename_no_replace(source, destination);
        }
        Err(error) => return Err(error.into()),
    }
    let parent = destination.parent().context(t!("storage.no_parent"))?;
    let backup = tempfile::tempdir_in(parent)?;
    let previous = backup.path().join("previous");
    rename_no_replace(destination, &previous)?;
    if let Err(error) = rename_no_replace(source, destination) {
        let _ = rename_no_replace(&previous, destination);
        return Err(error);
    }
    Ok(())
}

fn transfer_entry(
    source: &Path,
    destination: &Path,
    version: &EntryVersion,
    move_entry: bool,
    overwrite: bool,
) -> Result<()> {
    let (metadata, current) = entry_kind(source)?;
    ensure!(&current == version, t!("workspace.tree_entry_changed"));
    let real_dir = metadata.is_dir() && !is_link(&metadata);
    let destination_in_source = real_dir
        && (destination.starts_with(source)
            || source
                .canonicalize()
                .ok()
                .is_some_and(|canonical| destination.starts_with(&canonical)));
    ensure!(
        source != destination && !destination_in_source,
        t!("workspace.tree_invalid_destination")
    );
    if !overwrite {
        check_destination(destination)?;
    }
    if move_entry {
        return if overwrite {
            replace_entry(source, destination)
        } else {
            rename_no_replace(source, destination)
        };
    }

    let staging = tempfile::tempdir_in(destination.parent().context(t!("storage.no_parent"))?)?;
    let staged = staging.path().join("entry");
    copy_entry(source, &staged)?;
    ensure!(
        &entry_kind(source)?.1 == version,
        t!("workspace.tree_entry_changed")
    );
    if overwrite {
        replace_entry(&staged, destination)
    } else {
        rename_no_replace(&staged, destination)
    }
}

fn check_destination(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => anyhow::bail!(t!("workspace.tree_destination_exists")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn copy_entry(source: &Path, destination: &Path) -> Result<()> {
    copy_tree(
        source,
        destination,
        &|path| Ok(fs::create_dir(path)?),
        &|path, mut input, metadata| {
            let mut output = File::create_new(path)?;
            std::io::copy(&mut input, &mut output)?;
            output.set_permissions(metadata.permissions())?;
            Ok(())
        },
    )
}

fn copy_tree(
    source: &Path,
    destination: &Path,
    create_directory: &impl Fn(&Path) -> Result<()>,
    copy_file: &impl Fn(&Path, File, &fs::Metadata) -> Result<()>,
) -> Result<()> {
    let (metadata, version) = entry_kind(source)?;
    ensure!(!is_link(&metadata), t!("workspace.tree_unsupported"));
    if metadata.is_dir() {
        ensure!(
            source.canonicalize()? == source,
            t!("common.path_outside_repo")
        );
        create_directory(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let name = entry.file_name();
            ensure!(
                name.to_str().is_some_and(valid_name),
                t!("workspace.tree_invalid_name")
            );
            copy_tree(
                &entry.path(),
                &destination.join(name),
                create_directory,
                copy_file,
            )?;
        }
    } else {
        ensure!(metadata.is_file(), t!("workspace.tree_unsupported"));
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let input = options.open(source)?;
        ensure!(
            input.metadata()?.is_file(),
            t!("workspace.tree_unsupported")
        );
        copy_file(destination, input, &metadata)?;
    }
    ensure!(
        entry_kind(source)?.1 == version,
        t!("workspace.tree_entry_changed")
    );
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn rename_no_replace(source: &Path, destination: &Path) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) };
    if result == -1 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn rename_no_replace(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(source: *const u16, destination: *const u16) -> i32;
    }
    let source: Vec<_> = source.as_os_str().encode_wide().chain([0]).collect();
    let destination: Vec<_> = destination.as_os_str().encode_wide().chain([0]).collect();
    if unsafe { MoveFileW(source.as_ptr(), destination.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn rename_no_replace(_: &Path, _: &Path) -> Result<()> {
    anyhow::bail!(t!("workspace.tree_unsupported"))
}

pub(crate) fn check_ignored_paths(
    root: &Path,
    paths: &[PathBuf],
    include_tracked: bool,
) -> Result<BTreeSet<PathBuf>> {
    if paths.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut input = tempfile::tempfile()?;
    for path in paths {
        let path = path.to_str().context("Invalid workspace path encoding")?;
        input.write_all(b"./")?;
        input.write_all(path.replace(std::path::MAIN_SEPARATOR, "/").as_bytes())?;
        input.write_all(&[0])?;
    }
    input.rewind()?;
    let output = crate::process::background_in_shell("git")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .arg("check-ignore")
        .args(include_tracked.then_some("--no-index"))
        .args(["--stdin", "-z"])
        .env("LC_ALL", "C")
        .stdin(Stdio::from(input))
        .output()?;
    ensure!(
        output.status.success() || output.status.code() == Some(1),
        "git check-ignore failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|bytes| {
            std::str::from_utf8(bytes)
                .ok()
                .filter(|path| !path.is_empty())
                .map(|path| PathBuf::from(path.strip_prefix("./").unwrap_or(path)))
        })
        .collect())
}

fn ignored_paths(root: &Path, paths: &[PathBuf]) -> Result<BTreeSet<PathBuf>> {
    // A filesystem listing can include paths below an indexed Gitlink.
    let mut ignored = check_ignored_paths(root, paths, true)?;
    if !ignored.is_empty() {
        // Limit index output to candidates that match an ignore rule. Git includes
        // descendants of a directory pathspec, which keeps tracked ancestors visible.
        let candidates: Vec<_> = if ignored.len() <= 64 {
            ignored.iter().cloned().collect()
        } else {
            ignored
                .iter()
                .filter_map(|path| path.parent().map(Path::to_owned))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        let mut candidates = candidates.iter().peekable();
        while candidates.peek().is_some() {
            let mut args = vec!["--literal-pathspecs", "ls-files", "--cached", "-z", "--"];
            let mut bytes = 0;
            while let Some(path) = candidates.peek() {
                let path = path.to_str().unwrap();
                if bytes > 0 && bytes + path.len() > 8_000 {
                    break;
                }
                bytes += path.len() + 1;
                args.push(if path.is_empty() { "." } else { path });
                candidates.next();
            }
            let tracked = git(root, &args)?;
            for path in tracked
                .split(|byte| *byte == 0)
                .filter(|bytes| !bytes.is_empty())
                .filter_map(|bytes| std::str::from_utf8(bytes).ok())
            {
                for ancestor in Path::new(path).ancestors() {
                    ignored.remove(ancestor);
                }
            }
        }
    }
    Ok(ignored)
}

fn mark_ignored(root: &Path, listing: &mut BTreeMap<PathBuf, Vec<Entry>>) -> Result<()> {
    let mut paths = BTreeMap::<&Path, Vec<PathBuf>>::new();
    let mut scopes = BTreeMap::<&Path, &Path>::new();
    let mut symlink_dirs = Vec::<(&Path, Vec<PathBuf>)>::new();
    for (directory, children) in listing.iter() {
        if children.is_empty() {
            continue;
        }
        if !directory.as_os_str().is_empty() && has_symlink_component(root, directory) {
            let names = children
                .iter()
                .filter_map(|entry| entry.path.file_name().map(PathBuf::from))
                .collect();
            symlink_dirs.push((directory.as_path(), names));
            continue;
        }
        let scope = directory
            .ancestors()
            .take_while(|parent| !parent.as_os_str().is_empty())
            .find_map(|parent| {
                scopes
                    .get(parent)
                    .copied()
                    .or_else(|| root.join(parent).join(".git").exists().then_some(parent))
            })
            .unwrap_or(Path::new(""));
        scopes.insert(directory, scope);
        paths.entry(scope).or_default().extend(
            children
                .iter()
                .map(|entry| entry.path.strip_prefix(scope).unwrap().to_owned()),
        );
    }
    let mut ignored = BTreeSet::new();
    for (scope, paths) in paths {
        let matches = ignored_paths(&root.join(scope), &paths);
        let matches = if scope.as_os_str().is_empty() {
            matches?
        } else {
            // A stale or inaccessible nested .git entry can still have browsable files.
            matches.unwrap_or_default()
        };
        ignored.extend(matches.into_iter().map(|path| scope.join(path)));
    }
    for (directory, names) in symlink_dirs {
        if let Ok(canonical_dir) = root.join(directory).canonicalize()
            && !super::path_contains_git_dir(&canonical_dir)
        {
            let matches = ignored_paths(&canonical_dir, &names).unwrap_or_default();
            ignored.extend(matches.into_iter().map(|name| directory.join(name)));
        }
    }
    for entry in listing.values_mut().flatten() {
        entry.ignored = ignored.contains(&entry.path);
    }
    Ok(())
}

pub(crate) fn visit_tree_directory(
    root: &Path,
    parent: &Path,
    mut visit: impl FnMut(std::ffi::OsString, fs::FileType),
) -> Result<bool> {
    let directory = match fs::read_dir(root.join(parent)) {
        Ok(directory) => directory,
        Err(error)
            if !parent.as_os_str().is_empty()
                && matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::NotADirectory
                        | std::io::ErrorKind::PermissionDenied
                ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    for entry in directory.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_none_or(|name| name.eq_ignore_ascii_case(".git"))
        {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        visit(name, kind);
    }
    Ok(true)
}

fn read_tree_directory(root: &Path, parent: &Path) -> Result<Option<Vec<Entry>>> {
    let mut children = Vec::new();
    let readable = visit_tree_directory(root, parent, |name, kind| {
        if kind.is_symlink() {
            let full = root.join(parent).join(&name);
            let symlink_target = fs::read_link(&full)
                .ok()
                .map(|target| crate::paths::display(&target));
            let (directory, broken_symlink) = match full.canonicalize() {
                Ok(canonical) if !super::path_contains_git_dir(&canonical) => {
                    match fs::metadata(&canonical) {
                        Ok(meta) if meta.is_dir() => (true, false),
                        Ok(meta) if meta.is_file() => (false, false),
                        _ => (false, true),
                    }
                }
                _ => (false, true),
            };
            children.push(Entry {
                path: parent.join(name),
                directory,
                symlink: true,
                broken_symlink,
                symlink_target,
                ignored: false,
            });
        } else if kind.is_file() || kind.is_dir() {
            children.push(Entry {
                path: parent.join(name),
                directory: kind.is_dir(),
                symlink: false,
                broken_symlink: false,
                symlink_target: None,
                ignored: false,
            });
        }
    })?;
    children.sort_by(|a, b| (!a.directory, &a.path).cmp(&(!b.directory, &b.path)));
    Ok(readable.then_some(children))
}

pub(crate) fn fast_document_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let output = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "*.[mM][dD]",
            "*.[mM][dD][xX]",
            "*.[mM][dD][oO][wW][nN]",
            "*.[mM][kK][dD]",
            "*.[mM][aA][rR][kK][dD][oO][wW][nN]",
        ],
    )?;
    Ok(output
        .split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok())
        .map(Path::new)
        .filter(|path| {
            super::is_markdown(path)
                && operation_path(root, path).is_ok_and(|absolute| {
                    absolute
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_file())
                })
        })
        .map(Path::to_owned)
        .collect())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct DocumentBatch {
    pub paths: Vec<PathBuf>,
    pub done: bool,
}

pub(crate) struct DocumentScan {
    pending: Vec<PathBuf>,
}

impl Default for DocumentScan {
    fn default() -> Self {
        Self {
            pending: vec![PathBuf::new()],
        }
    }
}

impl DocumentScan {
    pub(crate) fn next(&mut self, root: &Path) -> Result<DocumentBatch> {
        let mut paths = Vec::new();
        for _ in 0..4096 {
            let Some(parent) = self.pending.pop() else {
                break;
            };
            visit_tree_directory(root, &parent, |name, kind| {
                if kind.is_dir() {
                    self.pending.push(parent.join(name));
                } else if kind.is_file() && super::is_markdown(Path::new(&name)) {
                    paths.push(parent.join(name));
                }
            })?;
            if paths.len() >= 512 {
                break;
            }
        }
        Ok(DocumentBatch {
            paths,
            done: self.pending.is_empty(),
        })
    }
}

pub(crate) fn scan_document_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let mut scan = DocumentScan::default();
    let mut paths = Vec::new();
    loop {
        let batch = scan.next(root)?;
        paths.extend(batch.paths);
        if batch.done {
            return Ok(paths);
        }
    }
}

pub(crate) fn scan_tree(root: &Path) -> Result<BTreeMap<PathBuf, Vec<Entry>>> {
    let mut listing = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(parent) = pending.pop() {
        if let Some(children) = read_tree_directory(root, &parent)? {
            pending.extend(
                children
                    .iter()
                    .filter(|entry| entry.directory && !entry.symlink)
                    .map(|entry| entry.path.clone()),
            );
            listing.insert(parent, children);
        }
    }
    mark_ignored(root, &mut listing)?;
    Ok(listing)
}

pub(crate) fn branch(root: &Path) -> String {
    git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .or_else(|_| git(root, &["rev-parse", "--short", "HEAD"]))
        .map(|bytes| String::from_utf8_lossy(&bytes).trim_end().to_owned())
        .unwrap_or_default()
}

pub(crate) fn scan_directories(
    root: &Path,
    directories: Vec<PathBuf>,
) -> Result<BTreeMap<PathBuf, Vec<Entry>>> {
    let mut listing = BTreeMap::new();
    for directory in directories {
        if !directory.as_os_str().is_empty() {
            let valid = validate_operation_path(&directory).is_ok() && {
                let mut current = root.to_owned();
                let mut ok = true;
                for part in directory.components() {
                    match resolve_operation_directory(&current.join(part)) {
                        Ok(next) => current = next,
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                ok
            };
            if !valid {
                continue;
            }
        }
        if let Some(children) = read_tree_directory(root, &directory)? {
            listing.insert(directory, children);
        }
    }
    mark_ignored(root, &mut listing)?;
    Ok(listing)
}

#[cfg(feature = "desktop")]
impl Repository {
    pub(crate) fn refresh_directories(
        &self,
        directories: BTreeSet<PathBuf>,
        invalidate: BTreeSet<PathBuf>,
        refresh_branch: bool,
    ) -> Result<Self> {
        if !self.lazy_tree {
            return self.complete_tree();
        }
        let mut snapshot = self.clone();
        if refresh_branch {
            snapshot.branch = if let Some(ssh) = &self.ssh {
                ssh.call(crate::remote::Request::TreeBranch)?
            } else {
                branch(&self.root)
            };
        }
        let mut updates = if directories.is_empty() {
            BTreeMap::new()
        } else if let Some(ssh) = &self.ssh {
            ssh.call(crate::remote::Request::TreeDirectories(
                directories.iter().cloned().collect(),
            ))?
        } else {
            scan_directories(&self.root, directories.iter().cloned().collect())?
        };

        for path in invalidate {
            snapshot
                .children
                .retain(|parent, _| !parent.starts_with(&path));
        }
        for directory in directories {
            let old = snapshot.children.remove(&directory).unwrap_or_default();
            let Some(entries) = updates.remove(&directory) else {
                snapshot
                    .children
                    .retain(|parent, _| !parent.starts_with(&directory));
                continue;
            };
            let current_dirs: BTreeSet<_> = entries
                .iter()
                .filter(|entry| entry.directory)
                .map(|entry| &entry.path)
                .collect();
            for entry in old
                .iter()
                .filter(|entry| entry.directory && !current_dirs.contains(&entry.path))
            {
                snapshot
                    .children
                    .retain(|parent, _| !parent.starts_with(&entry.path));
            }
            snapshot.children.insert(directory, entries);
        }
        Ok(snapshot)
    }
}

#[cfg(feature = "desktop")]
pub(crate) struct CopyTarget {
    path: PathBuf,
    existing: Option<(fs::Permissions, EntryVersion)>,
}

#[cfg(feature = "desktop")]
impl CopyTarget {
    pub(crate) fn prepare(destination: PathBuf, source: Option<&Path>) -> Result<Self> {
        let parent = destination.parent().context(t!("storage.no_parent"))?;
        let name = destination
            .file_name()
            .context(t!("workspace.tree_invalid_name"))?;
        let path = parent.canonicalize()?.join(name);
        if let Some(source) = source {
            ensure!(
                source != path && path.canonicalize().ok().as_deref() != Some(source),
                t!("workspace.tree_same_file")
            );
        }
        let existing = match entry_kind(&path) {
            Ok((metadata, version)) => {
                ensure!(
                    metadata.file_type().is_file(),
                    t!("storage.local_regular_file")
                );
                Some((metadata.permissions(), version))
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        Ok(Self { path, existing })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn exists(&self) -> bool {
        self.existing.is_some()
    }

    pub(crate) fn write(
        self,
        copy: impl FnOnce(&mut tempfile::NamedTempFile) -> Result<()>,
    ) -> Result<()> {
        let mut output = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        copy(&mut output)?;
        if let Some((permissions, version)) = self.existing {
            output.as_file().set_permissions(permissions)?;
            output.as_file().sync_all()?;
            ensure!(
                entry_kind(&self.path)?.1 == version,
                t!("workspace.tree_entry_changed")
            );
            output.persist(&self.path)?;
        } else {
            output.as_file().sync_all()?;
            output.persist_noclobber(&self.path)?;
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod transfer_tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn worktree_transfer_copies_and_moves_without_overwriting() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::create_dir_all(root.join("source/sub"))?;
        fs::create_dir(root.join("destination"))?;
        fs::write(root.join("source/sub/data.bin"), [0, 255])?;
        let repo = Repository::open(&root)?;
        let source = Path::new("source");
        let operation = |destination: &str, move_entry| -> Result<FileOperation> {
            Ok(FileOperation::Transfer {
                destination: crate::remote::RepoPath::from_local(destination.as_ref())?,
                version: repo.entry_version(source)?,
                move_entry,
                overwrite: false,
            })
        };
        assert!(
            repo.operate(source, operation("source/sub/self", false)?)
                .is_err()
        );
        repo.operate(source, operation("destination/copied", false)?)?;
        assert_eq!(
            fs::read(root.join("destination/copied/sub/data.bin"))?,
            [0, 255]
        );
        assert!(
            repo.operate(source, operation("destination/copied", true)?)
                .is_err()
        );
        assert!(root.join("source/sub/data.bin").is_file());

        let pending = operation("destination/moved", true)?;
        fs::write(root.join("source/updated"), "new content")?;
        assert!(repo.operate(source, pending).is_err());
        repo.operate(source, operation("destination/moved", true)?)?;
        assert!(!root.join("source").exists());
        assert!(root.join("destination/moved/updated").is_file());
        Ok(())
    }

    #[test]
    fn directory_copy_cleans_staging_if_an_entry_is_unsupported() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        fs::create_dir(root.join("source"))?;
        fs::create_dir(root.join("destination"))?;
        fs::write(root.join("source/file.txt"), "contents")?;
        std::os::unix::fs::symlink("/tmp", root.join("source/link"))?;
        let source = root.join("source");
        let destination = root.join("destination");
        let version = entry_kind(&source)?.1;
        assert!(
            transfer_entry(&source, &destination.join("copy"), &version, false, false).is_err()
        );
        assert_eq!(fs::read_dir(&destination)?.count(), 0);
        assert_eq!(fs::read(root.join("source/file.txt"))?, b"contents");
        Ok(())
    }

    #[test]
    fn overwrite_transfer_replaces_files_and_directories_and_rolls_back_on_error() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::create_dir_all(root.join("src_dir/nested"))?;
        fs::create_dir_all(root.join("dst_dir/stale"))?;
        fs::write(root.join("src_dir/nested/new.txt"), "new-dir-file")?;
        fs::write(root.join("dst_dir/stale/old.txt"), "old-dir-file")?;
        fs::write(root.join("new.txt"), "new-file")?;
        fs::write(root.join("existing.txt"), "old-file")?;

        let repo = Repository::open(&root)?;
        let file_version = repo.entry_version(Path::new("new.txt"))?;
        repo.operate(
            Path::new("new.txt"),
            FileOperation::Transfer {
                destination: crate::remote::RepoPath::from_local(Path::new("existing.txt"))?,
                version: file_version,
                move_entry: false,
                overwrite: true,
            },
        )?;
        assert_eq!(fs::read_to_string(root.join("existing.txt"))?, "new-file");
        assert_eq!(fs::read_to_string(root.join("new.txt"))?, "new-file");

        let dir_version = repo.entry_version(Path::new("src_dir"))?;
        repo.operate(
            Path::new("src_dir"),
            FileOperation::Transfer {
                destination: crate::remote::RepoPath::from_local(Path::new("dst_dir"))?,
                version: dir_version,
                move_entry: false,
                overwrite: true,
            },
        )?;
        assert!(root.join("dst_dir/nested/new.txt").is_file());
        assert!(!root.join("dst_dir/stale").exists());

        assert!(replace_entry(&root.join("does-not-exist"), &root.join("existing.txt")).is_err());
        assert_eq!(fs::read_to_string(root.join("existing.txt"))?, "new-file");
        Ok(())
    }

    #[test]
    fn symlink_tree_scanning_ignore_and_operations() -> Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let outside_dir = tempfile::tempdir()?;
        let ext_repo_dir = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let outside = outside_dir.path().canonicalize()?;
        let ext_repo = ext_repo_dir.path().canonicalize()?;

        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&ext_repo)
                .status()?
                .success()
        );
        fs::write(ext_repo.join(".gitignore"), "*.log\n")?;
        fs::write(ext_repo.join("kept.txt"), "ok")?;
        fs::write(ext_repo.join("drop.log"), "ignored")?;
        fs::create_dir(root.join("real_dir"))?;
        fs::write(root.join("real_dir/item.txt"), "inner")?;
        fs::write(outside.join("ext.txt"), "ext")?;

        symlink(root.join("real_dir/item.txt"), root.join("file_link.txt"))?;
        symlink(root.join("real_dir"), root.join("dir_link"))?;
        symlink(&outside, root.join("ext_link"))?;
        symlink(&ext_repo, root.join("ext_repo_link"))?;
        symlink(root.join("missing"), root.join("broken_link"))?;
        symlink(root.join(".git"), root.join("git_link"))?;
        symlink(root.join("real_dir"), root.join("real_dir/self_loop"))?;

        // Eager full scan terminates cleanly and does not traverse symlinked dirs.
        let full = scan_tree(&root)?;
        assert!(!full.contains_key(Path::new("dir_link")));
        assert!(!full.contains_key(Path::new("ext_link")));
        assert!(!full.contains_key(Path::new("real_dir/self_loop")));

        let top = &full[Path::new("")];
        let find = |name: &str| {
            top.iter()
                .find(|entry| entry.path == Path::new(name))
                .unwrap()
        };

        let file_link = find("file_link.txt");
        assert!(file_link.symlink && !file_link.directory && !file_link.broken_symlink);
        assert!(file_link.symlink_target.is_some());

        let dir_link = find("dir_link");
        assert!(dir_link.symlink && dir_link.directory && !dir_link.broken_symlink);

        let ext_link = find("ext_link");
        assert!(ext_link.symlink && ext_link.directory && !ext_link.broken_symlink);

        let broken_link = find("broken_link");
        assert!(broken_link.symlink && !broken_link.directory && broken_link.broken_symlink);

        let git_link = find("git_link");
        assert!(git_link.symlink && !git_link.directory && git_link.broken_symlink);

        // Lazy directory scan enters valid symlinked dirs and handles gitignore safely.
        let lazy = scan_directories(
            &root,
            vec![
                PathBuf::from("ext_link"),
                PathBuf::from("ext_repo_link"),
                PathBuf::from("git_link"),
                PathBuf::from("broken_link"),
            ],
        )?;
        assert!(!lazy.contains_key(Path::new("git_link")));
        assert!(!lazy.contains_key(Path::new("broken_link")));
        assert!(
            lazy[Path::new("ext_link")]
                .iter()
                .any(|entry| entry.path == Path::new("ext_link/ext.txt") && !entry.ignored)
        );
        let ext_repo_entries = &lazy[Path::new("ext_repo_link")];
        assert!(
            ext_repo_entries
                .iter()
                .any(|entry| entry.path == Path::new("ext_repo_link/kept.txt") && !entry.ignored)
        );
        assert!(
            ext_repo_entries
                .iter()
                .any(|entry| entry.path == Path::new("ext_repo_link/drop.log") && entry.ignored)
        );

        // File operations inside a symlinked directory modify the target dir.
        let repo = Repository::open(&root)?;
        repo.operate(
            Path::new("ext_link/created.txt"),
            FileOperation::Create { directory: false },
        )?;
        assert!(outside.join("created.txt").is_file());
        let created_ver = repo.entry_version(Path::new("ext_link/created.txt"))?;
        repo.operate(
            Path::new("ext_link/created.txt"),
            FileOperation::Rename {
                name: "renamed.txt".into(),
                version: created_ver,
            },
        )?;
        assert!(outside.join("renamed.txt").is_file());
        let renamed_ver = repo.entry_version(Path::new("ext_link/renamed.txt"))?;
        repo.operate(
            Path::new("ext_link/renamed.txt"),
            FileOperation::Delete {
                version: renamed_ver,
            },
        )?;
        assert!(!outside.join("renamed.txt").exists());

        // Deleting a symlinked directory removes only the symlink.
        let link_ver = repo.entry_version(Path::new("ext_link"))?;
        repo.operate(
            Path::new("ext_link"),
            FileOperation::Delete { version: link_ver },
        )?;
        assert!(!root.join("ext_link").symlink_metadata().is_ok());
        assert!(outside.join("ext.txt").is_file());
        Ok(())
    }
}
