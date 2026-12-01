use std::{
    cell::RefCell,
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use futures::{
    channel::oneshot,
    future::{Either, select},
};
use gpui::{BackgroundExecutor, ExternalFileOffer, ForegroundExecutor, Task};
use http_client::Url;
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode, Window},
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};

use super::{XcbAtoms, xdnd_send_finished};

pub(super) type Pending = Rc<RefCell<Option<DirectSave>>>;

#[derive(Debug)]
pub(super) struct DirectSave {
    path: PathBuf,
    completion: oneshot::Sender<Result<Vec<PathBuf>>>,
}

impl DirectSave {
    pub(super) fn complete(self, success: bool) {
        let result = if success {
            Ok(vec![self.path])
        } else {
            Err(anyhow::anyhow!(
                "The source could not save the dropped file"
            ))
        };
        let _ = self.completion.send(result);
    }
}

fn basename(bytes: &[u8]) -> Result<&OsStr> {
    ensure!(!bytes.contains(&0), "Invalid Direct Save file name");
    let name = OsStr::from_bytes(bytes);
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(component)), None) if component == name => Ok(name),
        _ => anyhow::bail!("Invalid Direct Save file name"),
    }
}

fn request(
    connection: &XCBConnection,
    atoms: &XcbAtoms,
    source: Window,
    target: Window,
    staging: &Path,
) -> Result<PathBuf> {
    let reply = connection
        .get_property(false, source, atoms.XdndDirectSave0, AtomEnum::ANY, 0, 1024)?
        .reply()?;
    ensure!(
        reply.bytes_after == 0 && reply.format == 8,
        "Missing Direct Save file name"
    );
    let path = staging.join(basename(&reply.value)?);
    let url = Url::from_file_path(&path)
        .map_err(|_| anyhow::anyhow!("Invalid Direct Save destination"))?;
    connection
        .change_property8(
            PropMode::REPLACE,
            source,
            atoms.XdndDirectSave0,
            atoms.TEXT_PLAIN,
            url.as_str().as_bytes(),
        )?
        .check()?;
    connection
        .convert_selection(
            target,
            atoms.XdndSelection,
            atoms.XdndDirectSave0,
            atoms.XDND_DATA,
            x11rb::CURRENT_TIME,
        )?
        .check()
        .context("Unable to request the Direct Save file")?;
    connection.flush()?;
    Ok(path)
}

pub(super) fn offer(
    connection: Rc<XCBConnection>,
    atoms: XcbAtoms,
    source: Window,
    target: Window,
    pending: Pending,
    foreground: ForegroundExecutor,
    background: BackgroundExecutor,
) -> ExternalFileOffer {
    ExternalFileOffer::new(false, move |staging| {
        let path = match request(&connection, &atoms, source, target, &staging) {
            Ok(path) => path,
            Err(error) => return Task::ready(Err(error)),
        };
        let (completion, result) = oneshot::channel();
        *pending.borrow_mut() = Some(DirectSave { path, completion });
        foreground.spawn(async move {
            let timeout = background.timer(Duration::from_secs(30));
            futures::pin_mut!(timeout, result);
            match select(result, timeout).await {
                Either::Left((result, _)) => result.context("Direct Save ended before delivery")?,
                Either::Right(_) => {
                    if pending.borrow_mut().take().is_some() {
                        finish(&connection, &atoms, source, target, false);
                    }
                    anyhow::bail!("Direct Save timed out");
                }
            }
        })
    })
}

pub(super) fn finish(
    connection: &XCBConnection,
    atoms: &XcbAtoms,
    source: Window,
    target: Window,
    success: bool,
) {
    // The source wrote a staging copy. It must not adopt the temporary file as its document.
    let _ = connection.change_property8(
        PropMode::REPLACE,
        source,
        atoms.XdndDirectSave0,
        atoms.TEXT_PLAIN,
        &[],
    );
    let action = if success {
        atoms.XdndActionDirectSave
    } else {
        0
    };
    xdnd_send_finished(connection, atoms, target, source, action);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_save_requires_a_single_basename() {
        assert_eq!(basename(b"file.txt").unwrap(), OsStr::new("file.txt"));
        for name in [
            b"".as_slice(),
            b"..",
            b"../file",
            b"/file",
            b"file/",
            b"file\0",
        ] {
            assert!(basename(name).is_err());
        }
    }
}
