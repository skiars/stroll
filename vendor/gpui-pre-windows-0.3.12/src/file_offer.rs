use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use gpui::{ExternalFileOffer, Task};
use windows::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY,
    System::{Com::*, DataExchange::RegisterClipboardFormatW, Ole::*},
    UI::Shell::*,
};

use crate::clipboard::LockedGlobal;

struct Medium(STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn format(id: u32, index: i32, medium: u32) -> FORMATETC {
    FORMATETC {
        cfFormat: id as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index,
        tymed: medium,
    }
}

pub(crate) fn virtual_file_offer(data: &IDataObject) -> Option<ExternalFileOffer> {
    let descriptor_id = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) };
    let contents_id = unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) };
    let descriptors = format(descriptor_id, -1, TYMED_HGLOBAL.0 as u32);
    if descriptor_id == 0 || contents_id == 0 || unsafe { data.QueryGetData(&descriptors) }.is_err()
    {
        return None;
    }
    let data = data.clone();
    Some(ExternalFileOffer::try_new(false, move |staging| {
        // The source can wait for IDropTarget::Drop to return before releasing its storage.
        let paths = receive_files(&data, &descriptors, contents_id, &staging)?;
        Ok(Task::ready(Ok(paths)))
    }))
}

fn relative_name(name: &[u16]) -> Result<PathBuf> {
    let end = name
        .iter()
        .position(|unit| *unit == 0)
        .context("Unterminated file name")?;
    let name = String::from_utf16(&name[..end])?;
    let mut result = PathBuf::new();
    for part in name.split(['\\', '/']) {
        let device = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
            device.strip_prefix(prefix).is_some_and(|number| {
                matches!(
                    number,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
        ensure!(
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part
                    .chars()
                    .any(|ch| ch.is_control() || "<>:\"|?*".contains(ch))
                && !matches!(
                    device.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !numbered_device,
            "Invalid virtual file name"
        );
        result.push(part);
    }
    Ok(result)
}

fn copy_virtual_stream(
    stream: &IStream,
    mut file: impl Write,
    expected_length: Option<u64>,
) -> Result<()> {
    // GetData can return a stream with its cursor at the end of the transferred data.
    // Some providers return a rewound stream, in which case the descriptor or EOF bounds it.
    let mut position = 0;
    unsafe {
        stream.Seek(0, STREAM_SEEK_CUR, Some(&mut position))?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
    }
    if position > 0 {
        ensure!(
            expected_length.is_none_or(|length| length == position),
            "Stream length differs from the virtual file descriptor"
        );
    }
    let mut remaining = expected_length.or((position > 0).then_some(position));
    let mut buffer = [0; 64 * 1024];
    while remaining != Some(0) {
        let requested = remaining.unwrap_or(u64::MAX).min(buffer.len() as u64) as u32;
        let mut read = 0;
        unsafe { stream.Read(buffer.as_mut_ptr().cast(), requested, Some(&mut read)) }.ok()?;
        ensure!(read <= requested, "Invalid stream read length");
        if read == 0 {
            ensure!(remaining.is_none(), "Truncated virtual file stream");
            break;
        }
        file.write_all(&buffer[..read as usize])?;
        if let Some(remaining) = &mut remaining {
            *remaining -= u64::from(read);
        }
    }
    Ok(())
}

fn receive_files(
    data: &IDataObject,
    descriptors: &FORMATETC,
    contents_id: u32,
    staging: &Path,
) -> Result<Vec<PathBuf>> {
    let medium = Medium(unsafe { data.GetData(descriptors)? });
    ensure!(
        medium.0.tymed == TYMED_HGLOBAL.0 as u32,
        "Invalid file descriptors"
    );
    let global =
        LockedGlobal::lock(unsafe { medium.0.u.hGlobal }).context("Missing file descriptors")?;
    let bytes = global.as_bytes();
    let count =
        u32::from_ne_bytes(bytes.first_chunk().copied().context("Missing file count")?) as usize;
    let descriptors = bytes[4..].chunks_exact(size_of::<FILEDESCRIPTORW>());
    ensure!(
        count != 0 && count <= descriptors.len() && count <= i32::MAX as usize,
        "Invalid file count"
    );

    for (index, bytes) in descriptors.take(count).enumerate() {
        // The OLE layout is packed, and the byte slice need not be aligned.
        let descriptor = unsafe { bytes.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() };
        let name = descriptor.cFileName;
        let path = staging.join(relative_name(&name)?);
        if descriptor.dwFlags & FD_ATTRIBUTES.0 as u32 != 0
            && descriptor.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
        {
            fs::create_dir_all(&path)?;
            continue;
        }

        fs::create_dir_all(path.parent().context("Missing file parent")?)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let contents = format(
            contents_id,
            index as i32,
            (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32,
        );
        let medium = Medium(unsafe { data.GetData(&contents)? });
        let expected_length = (descriptor.dwFlags & FD_FILESIZE.0 as u32 != 0).then(|| {
            (u64::from(descriptor.nFileSizeHigh) << 32) | u64::from(descriptor.nFileSizeLow)
        });
        match medium.0.tymed as i32 {
            value if value == TYMED_ISTREAM.0 => {
                let stream =
                    unsafe { (&*medium.0.u.pstm).as_ref() }.context("Missing file stream")?;
                copy_virtual_stream(stream, &mut file, expected_length)?;
            }
            value if value == TYMED_HGLOBAL.0 => {
                let handle = unsafe { medium.0.u.hGlobal };
                let global = LockedGlobal::lock(handle).context("Missing file contents")?;
                let bytes = global.as_bytes();
                let length = expected_length
                    .map(usize::try_from)
                    .transpose()?
                    .unwrap_or(bytes.len());
                file.write_all(
                    bytes
                        .get(..length)
                        .context("Truncated virtual file contents")?,
                )?;
            }
            _ => anyhow::bail!("Unsupported virtual file storage"),
        }
    }
    fs::read_dir(staging)?
        .map(|entry| Ok(entry?.path()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_stream_copies_from_zero_to_the_returned_position() -> Result<()> {
        let stream = unsafe { SHCreateMemStream(Some(b"payload trailing")) }.unwrap();
        unsafe { stream.Seek(7, STREAM_SEEK_SET, None)? };
        let mut output = Vec::new();
        copy_virtual_stream(&stream, &mut output, Some(7))?;
        assert_eq!(output, b"payload");
        Ok(())
    }

    #[test]
    fn virtual_stream_rejects_a_truncated_rewound_payload() {
        let stream = unsafe { SHCreateMemStream(Some(b"payload")) }.unwrap();
        assert!(copy_virtual_stream(&stream, Vec::new(), Some(8)).is_err());
    }

    #[test]
    fn virtual_file_names_stay_inside_staging() {
        let wide = |name: &str| name.encode_utf16().chain([0]).collect::<Vec<_>>();
        assert_eq!(
            relative_name(&wide("folder\\note.txt")).unwrap(),
            PathBuf::from("folder\\note.txt")
        );
        for name in [
            "..\\outside",
            "C:\\outside",
            "\\\\host\\share",
            "file:stream",
            "NUL.txt",
            "name.",
        ] {
            assert!(relative_name(&wide(name)).is_err(), "{name}");
        }
    }
}
