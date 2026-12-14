use crate::repository::{
    FileDetails, FileReadIssue, MAX_FILE_BYTES, file_details, probe_binary_files,
    resolve_local_file,
};

use super::*;

#[derive(Clone)]
pub(super) struct LargeFileTarget {
    pub(super) resolved_path: PathBuf,
    pub(super) size: u64,
    pub(super) readonly: bool,
}

pub(super) enum EditorLoad {
    Text(FileBuffer, Option<ServerProject>),
    LargePaged(LargeFileTarget),
    Details(FileInformation),
    Image(image_tab::ImageData),
}

#[derive(Clone)]
pub(super) struct FileInformation {
    pub(super) issue: FileReadIssue,
    pub(super) metadata: Option<FileDetails>,
    format: Option<file_icons::KnownFormat>,
}

impl EditorLoad {
    pub(super) fn read(repo: Option<&Repository>, path: &Path, store: &Store) -> Result<Self> {
        let document = Document::open_editor(repo, path, store);
        let document = match document {
            Ok(document) => document,
            Err(error) => {
                let Some(&issue) = error.downcast_ref::<FileReadIssue>() else {
                    return Err(error);
                };
                let is_local = path.is_absolute() || repo.is_some_and(|r| r.ssh.is_none());
                if is_local && matches!(issue, FileReadIssue::TooLarge(_)) {
                    let resolved = if path.is_absolute() {
                        resolve_local_file(path)?
                    } else {
                        repo.unwrap().resolve(path)?
                    };
                    let meta = fs::metadata(&resolved)?;
                    return Ok(Self::LargePaged(LargeFileTarget {
                        resolved_path: resolved,
                        size: meta.len(),
                        readonly: meta.permissions().readonly(),
                    }));
                }
                match Document::recover_uneditable(repo, path, store, issue)? {
                    Some(draft) => draft,
                    None => {
                        let format = match issue {
                            FileReadIssue::Binary => Some(file_icons::KnownFormat::Binary),
                            FileReadIssue::TooLarge(_) => {
                                probe_binary_files(repo, &[path.to_owned()])
                                    .is_ok_and(|matches| matches.first() == Some(&true))
                                    .then_some(file_icons::KnownFormat::Binary)
                            }
                            FileReadIssue::Utf16 | FileReadIssue::Utf32 => {
                                Some(file_icons::KnownFormat::Text)
                            }
                            _ => None,
                        };
                        return Ok(Self::Details(FileInformation {
                            issue,
                            metadata: file_details(repo, path).ok(),
                            format,
                        }));
                    }
                }
            }
        };
        let buffer = FileBuffer::new(document);
        let (buffer, project) = if buffer.document.large_file {
            (buffer, None)
        } else {
            match repo {
                Some(repo) => buffer.with_project(repo, path),
                None => {
                    let language = initial_shebang_lsp_language(None, path, &buffer.text);
                    (
                        buffer,
                        ServerProject::for_local_file(path, language.as_deref()),
                    )
                }
            }
        };
        Ok(Self::Text(buffer, project))
    }
}

pub(super) fn reason(issue: FileReadIssue) -> SharedString {
    match issue {
        FileReadIssue::Binary => t!("file_details.binary"),
        FileReadIssue::UnsupportedEncoding => t!("file_details.unsupported"),
        FileReadIssue::Utf16 => t!("file_details.encoding", encoding = "UTF-16"),
        FileReadIssue::Utf32 => t!("file_details.encoding", encoding = "UTF-32"),
        FileReadIssue::TooLarge(_) => t!(
            "file_details.too_large",
            limit = MAX_FILE_BYTES / (1024 * 1024)
        ),
        FileReadIssue::PermissionDenied => t!("file_details.permission"),
    }
    .into()
}

pub(super) fn encoding(issue: FileReadIssue) -> Option<&'static str> {
    match issue {
        FileReadIssue::Utf16 => Some("UTF-16"),
        FileReadIssue::Utf32 => Some("UTF-32"),
        _ => None,
    }
}

impl Workspace {
    pub(super) fn install_editor_load(
        &mut self,
        path: &Path,
        load: EditorLoad,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match load {
            EditorLoad::Text(buffer, project) => {
                if !self.files.contains_key(path) && !self.large_files.contains_key(path) {
                    self.install_file(path, buffer, project, window, cx);
                }
            }
            EditorLoad::LargePaged(target) => {
                if !self.files.contains_key(path) && !self.large_files.contains_key(path) {
                    self.install_large_file(path, target, window, cx);
                }
            }
            EditorLoad::Details(details)
                if !self.files.contains_key(path) && !self.large_files.contains_key(path) =>
            {
                let formats = Rc::make_mut(&mut self.file_formats);
                if let Some(format) = details.format {
                    formats.insert(path.to_owned(), format);
                } else {
                    formats.remove(path);
                }
                self.file_information.insert(path.to_owned(), details);
            }
            EditorLoad::Details(_) => {}
            EditorLoad::Image(data) => {
                self.file_information.remove(path);
                self.install_loaded_image_tab(path, data, window);
            }
        }
    }

    pub(super) fn active_file_information(&self) -> Option<(&Path, &FileInformation)> {
        let path = self.tabs.active()?;
        Some((path, self.file_information.get(path)?))
    }

    pub(super) fn file_information_content(
        &self,
        path: &Path,
        details: &FileInformation,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let full_path = self
            .repository
            .as_ref()
            .map_or_else(|| path.to_owned(), |repo| repo.root.join(path));
        let display = paths::display(&full_path);
        let local = path.is_absolute()
            || self
                .repository
                .as_ref()
                .is_none_or(|repo| repo.ssh.is_none());
        let size = match details.issue {
            FileReadIssue::TooLarge(size) => {
                Some(size.max(details.metadata.as_ref().map_or(0, |m| m.size)))
            }
            _ => details.metadata.as_ref().map(|metadata| metadata.size),
        };
        let kind = details
            .format
            .and_then(file_icons::KnownFormat::binary_label);
        let modified = details
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.modified);
        let row = |label: SharedString, value: SharedString| {
            h_flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .w(px(110.))
                        .flex_shrink_0()
                        .text_color(colors.muted)
                        .child(label),
                )
                .child(div().min_w_0().flex_1().child(value))
        };
        let retry_path = path.to_owned();
        let manager = self.system_files.clone();
        div()
            .id("editor-file-information")
            .debug_selector(|| "editor-file-information".into())
            .track_focus(&self.file_information_focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .max_w(px(680.))
                    .mx_auto()
                    .p_6()
                    .gap_4()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(file_type_icon(
                                self.repository.as_deref(),
                                &self.config.file_associations,
                                path,
                                self.file_formats.get(path).copied(),
                                colors,
                                22.,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .font_semibold()
                                    .text_lg()
                                    .child(file_name(path).to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "editor-file-information-reason".into())
                            .text_color(colors.muted)
                            .child(reason(details.issue)),
                    )
                    .child(
                        v_flex()
                            .border_t_1()
                            .border_color(colors.border)
                            .pt_3()
                            .gap_2()
                            .child(row(t!("hover.path").into(), display.clone().into()))
                            .when_some(kind, |list, kind| {
                                list.child(row(t!("hover.file_type").into(), kind))
                            })
                            .when_some(size, |list, size| {
                                list.child(row(
                                    t!("hover.size").into(),
                                    format_binary_size(size).into(),
                                ))
                            })
                            .when_some(modified, |list, modified| {
                                list.child(row(
                                    t!("hover.modified").into(),
                                    hover_info::modified_label(modified).into(),
                                ))
                            })
                            .when_some(encoding(details.issue), |list, encoding| {
                                list.child(row(t!("hover.encoding").into(), encoding.into()))
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                quiet_button("details-copy-path")
                                    .small()
                                    .icon(IconName::Copy)
                                    .label(t!("tabs.copy_absolute_path"))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            display.clone(),
                                        ))
                                    }),
                            )
                            .when(local && manager.can_reveal(), |actions| {
                                actions.child(
                                    quiet_button("details-reveal")
                                        .small()
                                        .icon(IconName::FolderOpen)
                                        .label(manager.manager_label(false))
                                        .on_click(move |_, window, cx| {
                                            manager.clone().open(
                                                full_path.clone(),
                                                true,
                                                window,
                                                cx,
                                            )
                                        }),
                                )
                            })
                            .child(
                                quiet_button("details-retry")
                                    .small()
                                    .label(t!("file_details.retry"))
                                    .disabled(self.loading_file.is_some())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_file(
                                            retry_path.clone(),
                                            this.tabs.is_preview(&retry_path),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::FileReadIssue::{Binary, TooLarge, UnsupportedEncoding, Utf16};

    #[::core::prelude::v1::test]
    fn editor_load_keeps_drafts_and_distinguishes_content_failures() -> Result<()> {
        use std::io::Write as _;

        let temp = tempfile::tempdir()?;
        let store = Store::new(temp.path().join("state"))?;
        let root = temp.path().canonicalize()?;
        let binary = root.join("program");
        let encoded = root.join("encoded.txt");
        let unknown = root.join("unknown");
        let large_binary = root.join("large-binary.bin");
        let huge_paged = root.join("huge-paged.log");
        fs::write(&binary, b"\x7fELF\0sample")?;
        fs::write(&encoded, b"\xff\xfeA\0")?;
        fs::write(&unknown, b"\xffABC")?;
        {
            let mut f = fs::File::create(&large_binary)?;
            f.write_all(b"\x7fELF\0binary")?;
            f.set_len(crate::repository::MAX_EDITABLE_LOCAL_FILE_BYTES + 1)?;
        }
        {
            let mut f = fs::File::create(&huge_paged)?;
            f.write_all(&b"log line\n".repeat(1024))?;
            f.set_len(crate::repository::MAX_EDITABLE_LOCAL_FILE_BYTES + 1)?;
        }
        for (path, expected) in [
            (&binary, Binary),
            (&encoded, Utf16),
            (&unknown, UnsupportedEncoding),
            (&large_binary, Binary),
        ] {
            let EditorLoad::Details(details) = EditorLoad::read(None, path, &store)? else {
                panic!("expected file details for {}", path.display());
            };
            assert_eq!(details.issue, expected);
            assert_eq!(details.metadata.unwrap().size, path.metadata()?.len());
        }
        let EditorLoad::LargePaged(paged) = EditorLoad::read(None, &huge_paged, &store)? else {
            panic!("expected Tier 3 paged viewer for >128 MiB local text");
        };
        assert_eq!(
            paged.size,
            crate::repository::MAX_EDITABLE_LOCAL_FILE_BYTES + 1
        );
        assert!(EditorLoad::read(None, &root.join("missing"), &store).is_err());
        store.update_editor_draft(None, &binary, Some([1; 32]), Some("unsaved draft"))?;
        let EditorLoad::Text(buffer, _) = EditorLoad::read(None, &binary, &store)? else {
            panic!("expected the recovered draft");
        };
        assert_eq!(buffer.document.text, "unsaved draft");
        assert_eq!(buffer.document.disk_issue, Some(Binary));
        assert!(!buffer.document.missing);
        assert!(reason(TooLarge(MAX_FILE_BYTES + 1)).contains("MiB"));
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn format_binary_size_ignores_locale_and_formats_two_decimals() {
        assert_eq!(super::super::format_binary_size(512), "512 B");
        assert_eq!(super::super::format_binary_size(1536), "1.50 KiB");
        assert_eq!(
            super::super::format_binary_size(2 * 1024 * 1024 + 256 * 1024),
            "2.25 MiB"
        );
        assert_eq!(
            super::super::format_binary_size(3 * 1024 * 1024 * 1024 + 512 * 1024 * 1024),
            "3.50 GiB"
        );
        assert_eq!(
            super::super::format_binary_size(2 * 1024_u64.pow(4) + 256 * 1024_u64.pow(3)),
            "2.25 TiB"
        );
    }
}
