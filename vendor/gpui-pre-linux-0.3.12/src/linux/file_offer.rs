use std::{
    cell::Cell,
    future::Future,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result, ensure};
use gpui::{BackgroundExecutor, ExternalFileOffer, ForegroundExecutor};

pub(crate) const PORTAL_FILES: &str = "application/vnd.portal.filetransfer";
pub(crate) const ARK_SERVICE: &str = "application/x-kde-ark-dndextract-service";
pub(crate) const ARK_PATH: &str = "application/x-kde-ark-dndextract-path";

pub(crate) fn finish_after_receive(
    offer: ExternalFileOffer,
    executor: ForegroundExecutor,
    finish: impl FnOnce(bool) + 'static,
) -> (ExternalFileOffer, Rc<Cell<bool>>) {
    let started = Rc::new(Cell::new(false));
    let accepted = started.clone();
    let offer = ExternalFileOffer::new(offer.receives_into_destination(), move |directory| {
        accepted.set(true);
        let result = offer.receive(directory);
        executor.spawn(async move {
            let result = result.await;
            finish(result.is_ok());
            result
        })
    });
    (offer, started)
}

fn offer_string(bytes: &[u8]) -> Result<&str> {
    ensure!(bytes.len() <= 4096, "File offer metadata is too large");
    Ok(std::str::from_utf8(bytes)?.trim_end_matches('\0'))
}

pub(crate) fn portal_offer(
    executor: BackgroundExecutor,
    key: impl Future<Output = Result<Vec<u8>>> + Send + 'static,
) -> ExternalFileOffer {
    ExternalFileOffer::new(false, move |_| {
        executor.spawn(async move {
            let key = key.await?;
            let key = offer_string(&key)?;
            ensure!(!key.is_empty(), "Missing file transfer key");
            let files = ashpd::documents::file_transfer::FileTransfer::new()
                .await?
                .retrieve_files(key, Default::default())
                .await?;
            let paths = files.into_iter().map(PathBuf::from).collect::<Vec<_>>();
            ensure!(
                !paths.is_empty() && paths.iter().all(|path| path.is_absolute()),
                "Invalid portal file list"
            );
            Ok(paths)
        })
    })
}

pub(crate) fn ark_offer(
    executor: BackgroundExecutor,
    endpoint: impl Future<Output = Result<(Vec<u8>, Vec<u8>)>> + Send + 'static,
) -> ExternalFileOffer {
    ExternalFileOffer::new(true, move |directory| {
        executor.spawn(async move {
            let (service, object) = endpoint.await?;
            let (service, object) = ark_endpoint(&service, &object)?;
            let directory = ark_destination(&directory)?;
            ashpd::zbus::Connection::session()
                .await?
                .call_method(
                    Some(service),
                    object,
                    Some("org.kde.ark.DndExtract"),
                    "extractSelectedFilesTo",
                    &(directory,),
                )
                .await?;
            Ok(Vec::new())
        })
    })
}

fn ark_destination(directory: &Path) -> Result<&str> {
    ensure!(
        directory.is_absolute(),
        "Ark requires an absolute extraction directory"
    );
    // Ark's extractor expects a local path, as supplied by KIO.
    directory
        .to_str()
        .context("Ark extraction directory is not valid UTF-8")
}

fn ark_endpoint<'a>(service: &'a [u8], object: &'a [u8]) -> Result<(&'a str, &'a str)> {
    let service = offer_string(service)?;
    let object = offer_string(object)?;
    let unique = ashpd::zbus::names::UniqueName::try_from(service)?;
    ensure!(unique.as_str().starts_with(':'), "Invalid Ark service");
    ensure!(
        object
            .strip_prefix("/DndExtract/")
            .is_some_and(|id| { !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) }),
        "Invalid Ark extraction object"
    );
    Ok((service, object))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_ark_extraction_endpoints() {
        assert!(ark_endpoint(b":1.29", b"/DndExtract/1").is_ok());
        assert!(ark_endpoint(b"org.kde.ark", b"/DndExtract/1").is_err());
        assert!(ark_endpoint(b":1.29", b"/DndExtract/1/2").is_err());
    }
    #[test]
    fn ark_destination_uses_a_literal_absolute_path() {
        use std::os::unix::ffi::OsStrExt as _;

        let path = "/tmp/worktree/中文 #100%";
        assert_eq!(ark_destination(Path::new(path)).unwrap(), path);
        assert!(ark_destination(Path::new("relative")).is_err());
        assert!(ark_destination(Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff"))).is_err());
    }
}
