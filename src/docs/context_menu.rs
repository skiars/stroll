use std::path::Path;

use gpui::{App, ClipboardItem, Pixels, Point, SharedString, WeakEntity, Window};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit_assets::IconName;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rust_i18n::t;

use crate::doc_graphics::{DiagramContextMenuRequest, populate_diagram_menu, svg_copy_menu_items};
use crate::image_viewer::PreviewCopy;

use super::{
    Destination, DocReader, Heading, PreparedDocument, destination, is_markdown, line_fragment,
    link_destination_for_repo, online_images, single_line_fragment,
};

#[derive(Default)]
pub(super) struct Target {
    pub(super) link: Option<SharedString>,
    pub(super) image: Option<SharedString>,
    pub(super) heading_source: Option<usize>,
    pub(super) diagram: Option<DiagramContextMenuRequest>,
}

impl Target {
    pub(super) fn is_empty(&self) -> bool {
        self.link.is_none()
            && self.image.is_none()
            && self.heading_source.is_none()
            && self.diagram.is_none()
    }
}

pub(super) fn show(
    reader: WeakEntity<DocReader>,
    target: Target,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let selected = gpui_base::TextSelection::selected_text(window, cx);
    let has_selection = !selected.trim().is_empty();
    let is_specific = !target.is_empty();
    if is_specific {
        _ = reader.update(cx, |doc, _| {
            doc.context_menu_target_seq = doc.context_menu_target_seq.wrapping_add(1);
        });
    } else if !has_selection {
        return;
    }
    let expected_seq = if !is_specific {
        reader
            .read_with(cx, |doc, _| doc.context_menu_target_seq)
            .ok()
    } else {
        None
    };
    window.defer(cx, move |window, cx| {
        _ = reader.update(cx, |doc, cx| {
            if let Some(seq) = expected_seq
                && doc.context_menu_target_seq != seq
            {
                return;
            }
            let repo = doc
                .workspace
                .read_with(cx, |ws, _| ws.document_repository())
                .ok()
                .flatten();
            let menu = PopupMenu::build(window, cx, |mut menu, _, cx| {
                if !is_specific {
                    menu = menu.item(copy_item(t!("menu.copy"), IconName::Copy, selected.clone()));
                    let text = doc.text.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("menu.select_all"))
                            .icon(IconName::SquareDashed)
                            .on_click(move |_, window, cx| {
                                text.update(cx, |text, cx| {
                                    text.focus_handle().clone().focus(window, cx);
                                    text.select_all(cx);
                                });
                            }),
                    );
                    return menu;
                }
                if let Some(diagram) = target.diagram {
                    let preview_fn = doc.document.graphics.diagram_preview();
                    menu = populate_diagram_menu(menu, diagram, preview_fn);
                }
                if let Some(ref link) = target.link {
                    menu = doc.link_menu(menu, link.clone(), repo.as_deref(), &reader);
                }
                if let Some(image) = target.image {
                    let items = doc.image_menu_items(image, &reader, cx);
                    if !items.is_empty() && !menu.is_empty() {
                        menu = menu.separator();
                    }
                    for item in items {
                        menu = menu.item(item);
                    }
                }
                if let Some(heading) = target.heading_source.and_then(|offset| {
                    let headings = &doc.document.headings;
                    let index = headings
                        .binary_search_by_key(&offset, |heading| heading.source.start)
                        .ok()?;
                    headings.get(index)
                }) {
                    if !menu.is_empty() {
                        menu = menu.separator();
                    }
                    menu = doc.heading_menu(menu, heading);
                }
                if let Some(link) = target.link
                    && let Some(Destination::Local {
                        path: target_path, ..
                    }) = link_destination_for_repo(&doc.path, repo.as_deref(), &link)
                    && !doc.standalone
                    && repo.is_some()
                {
                    let workspace = doc.workspace.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t!("agent.add_to_agent"))
                            .icon(IconName::Bot)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.attach_path_to_agent(&target_path, true, window, cx);
                                });
                            }),
                    );
                }
                if has_selection {
                    if !menu.is_empty() {
                        menu = menu.separator();
                    }
                    menu = menu.item(copy_item(t!("menu.copy"), IconName::Copy, selected.clone()));
                }
                menu
            });
            if !menu.read(cx).is_empty() {
                PopupMenu::show_at(menu, position, window, cx);
            }
        });
    });
}

impl DocReader {
    fn heading_menu(&self, menu: PopupMenu, heading: &Heading) -> PopupMenu {
        let anchor = heading_anchor(&self.document, heading);
        let address = chapter_address(&self.path, &anchor);
        let label = escape_markdown_label(&heading.plain_title);
        let mut menu = menu
            .item(copy_item(
                t!("docs.copy_heading"),
                IconName::Type,
                heading.plain_title.clone(),
            ))
            .separator()
            .item(copy_item(
                t!("docs.copy_heading_anchor"),
                IconName::Hash,
                anchor.clone(),
            ));
        if let Some(address) = &address {
            menu = menu.item(copy_item(
                t!("docs.copy_heading_address"),
                IconName::Link2,
                address.clone(),
            ));
        }
        menu = menu.item(copy_item(
            t!("docs.copy_heading_markdown_link"),
            IconName::Code,
            format!("[{label}]({anchor})"),
        ));
        if let Some(address) = address {
            menu = menu.item(copy_item(
                t!("docs.copy_heading_cross_file_markdown_link"),
                IconName::FileCode,
                format!("[{label}]({address})"),
            ));
        }
        menu
    }

    pub(crate) fn images(&self) -> online_images::DocumentImages {
        online_images::DocumentImages {
            root: self.root.clone(),
            document: self.path.clone(),
            remote: self.document.remote.clone(),
            allow_embedded: self.standalone,
            confined: false,
            display: self.displayed_images.clone(),
        }
    }

    pub(super) fn preview_image(&self, uri: &SharedString, window: &mut Window, cx: &mut App) {
        let images = self.images();
        let Some(source) = images.preview_source(uri, cx) else {
            return;
        };
        let copy = images.svg_copy_source(uri, cx).map(|svg| PreviewCopy {
            svg,
            mermaid_source: None,
        });
        let title = if online_images::is_data_url(uri) {
            t!("image.embedded").into_owned().into()
        } else {
            uri.clone()
        };
        _ = self.workspace.update(cx, |workspace, cx| {
            workspace.open_image_preview(source, title, copy, window, cx)
        });
    }

    fn link_menu(
        &self,
        mut menu: PopupMenu,
        link: SharedString,
        repository: Option<&crate::repository::Repository>,
        reader: &WeakEntity<Self>,
    ) -> PopupMenu {
        let open = match link_destination_for_repo(&self.path, repository, &link) {
            Some(Destination::Local { path, fragment }) => {
                let (label, icon) = if path == self.path && fragment.is_some() {
                    (t!("docs.jump_to_section"), IconName::CornerDownRight)
                } else if self.editor_preview {
                    (t!("docs.open_in_workspace"), IconName::FileInput)
                } else if self.standalone && path != self.path {
                    (t!("docs.open_in_window"), IconName::AppWindow)
                } else if is_markdown(&path)
                    && fragment.as_deref().and_then(line_fragment).is_none()
                {
                    (t!("docs.open_in_reader"), IconName::BookOpen)
                } else {
                    (t!("docs.open_in_workspace"), IconName::FileInput)
                };
                Some(self.open_local_item(label, icon, link.clone(), reader))
            }
            Some(Destination::External(url)) => {
                let label = if url.scheme() == "mailto" {
                    t!("terminal.open_link")
                } else {
                    t!("docs.open_in_browser")
                };
                Some(PopupMenuItem::link(label, url.as_str()))
            }
            None => None,
        };
        if let Some(open) = open {
            menu = menu.item(open);
        }
        menu.item(copy_item(t!("terminal.copy_link"), IconName::Copy, link))
    }

    fn image_menu_items(
        &self,
        image: SharedString,
        reader: &WeakEntity<Self>,
        cx: &App,
    ) -> Vec<PopupMenuItem> {
        let mut items = Vec::new();
        let images = self.images();
        if images.can_preview(&image) {
            let reader = reader.clone();
            let uri = image.clone();
            items.push(
                PopupMenuItem::new(t!("docs.preview_image"))
                    .icon(IconName::Eye)
                    .on_click(move |_, window, cx| {
                        let reader = reader.clone();
                        let uri = uri.clone();
                        // Let the menu restore focus before the preview saves it.
                        window.defer(cx, move |window, cx| {
                            _ = reader.update(cx, |doc, cx| doc.preview_image(&uri, window, cx));
                        });
                    }),
            );
        }
        if let Some(svg) = images.svg_copy_source(&image, cx) {
            items.extend(svg_copy_menu_items(svg));
        }
        if online_images::is_data_url(&image) {
            return items;
        }
        let label = match destination(&self.path, &image) {
            Some(Destination::Local { path, .. }) => {
                if !self.standalone && crate::image_viewer::is_image(&path) {
                    items.push(self.open_local_item(
                        t!("docs.open_in_workspace"),
                        IconName::FileInput,
                        image.clone(),
                        reader,
                    ));
                }
                t!("docs.copy_image_path")
            }
            destination => {
                if let Some(Destination::External(url)) = destination
                    && matches!(url.scheme(), "http" | "https")
                {
                    items.push(PopupMenuItem::link(
                        t!("docs.open_in_browser"),
                        url.as_str(),
                    ));
                }
                t!("docs.copy_image_address")
            }
        };
        items.push(copy_item(label, IconName::Copy, image));
        items
    }

    fn open_local_item(
        &self,
        label: impl Into<SharedString>,
        icon: IconName,
        link: SharedString,
        reader: &WeakEntity<Self>,
    ) -> PopupMenuItem {
        let item = PopupMenuItem::new(label).icon(icon);
        if self.editor_preview {
            let reader = reader.clone();
            item.on_click(move |_, window, cx| {
                _ = reader.update(cx, |reader, cx| {
                    reader.follow_preview_link(&link, window, cx);
                });
            })
        } else {
            let workspace = self.workspace.clone();
            let path = self.path.clone();
            item.on_click(move |_, window, cx| {
                _ = workspace.update(cx, |workspace, cx| {
                    workspace.follow_document_link(&path, &link, window, cx);
                });
            })
        }
    }
}

fn heading_anchor(document: &PreparedDocument, heading: &Heading) -> String {
    let slug = &heading.slug;
    let mut fragment = slug.clone();
    // The reader accepts md- as a heading prefix. It also resolves explicit
    // HTML IDs before headings, and workspace links accept numeric line targets.
    if slug.starts_with("md-")
        || single_line_fragment(slug).is_some()
        || document.html_anchors.contains_key(slug.as_str())
    {
        fragment = format!("md-{slug}");
        while document.html_anchors.contains_key(fragment.as_str()) {
            fragment.push('-');
        }
    }
    format!("#{fragment}")
}

fn chapter_address(path: &Path, anchor: &str) -> Option<String> {
    const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let mut address = if path.is_absolute() {
        format!(
            "./{}",
            utf8_percent_encode(path.file_name()?.to_str()?, PATH_SEGMENT)
        )
    } else {
        path.iter()
            .map(|name| Some(utf8_percent_encode(name.to_str()?, PATH_SEGMENT).to_string()))
            .collect::<Option<Vec<_>>>()?
            .join("/")
    };
    address.push_str(anchor);
    Some(address)
}

fn escape_markdown_label(title: &str) -> String {
    let mut label = String::new();
    for ch in title.chars() {
        if matches!(
            ch,
            '\\' | '[' | ']' | '!' | '*' | '_' | '~' | '`' | '<' | '>' | '&' | '$'
        ) {
            label.push('\\');
        }
        label.push(ch);
    }
    label
}

fn copy_item(
    label: impl Into<SharedString>,
    icon: IconName,
    target: impl Into<SharedString>,
) -> PopupMenuItem {
    let target = target.into();
    PopupMenuItem::new(label)
        .icon(icon)
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(target.to_string()));
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::fragment_source_offset;

    #[test]
    fn heading_context_menu_links_resolve_to_the_intended_heading() {
        let source = "<a id=\"install\"></a>\n\n<a id=\"md-install\"></a>\n\n\
                      ## Install\n\n## L42\n\n## md-Start\n\n## Install\n";
        let document = PreparedDocument::new(source.into()).unwrap();
        let path = Path::new("docs/setup (new)#.md");
        for (heading, expected) in
            document
                .headings
                .iter()
                .zip(["#md-install-", "#md-l42", "#md-md-start", "#install-1"])
        {
            let anchor = heading_anchor(&document, heading);
            assert_eq!(anchor, expected);
            let address = chapter_address(path, &anchor).unwrap();
            assert_eq!(address, format!("docs/setup%20%28new%29%23.md{anchor}"));
            let Some(Destination::Local {
                path: linked_path,
                fragment: Some(fragment),
            }) = destination(Path::new("README.md"), &address)
            else {
                panic!("invalid chapter address: {address}");
            };
            assert_eq!(linked_path, path);
            assert_eq!(
                fragment_source_offset(source, &fragment),
                Some(heading.source.start)
            );
        }
        assert_eq!(
            chapter_address(&std::env::temp_dir().join("setup (new).md"), "#安装").as_deref(),
            Some("./setup%20%28new%29.md#安装")
        );
        assert_eq!(
            escape_markdown_label("Use [x] & `y`"),
            r"Use \[x\] \& \`y\`"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn heading_context_menu_copies_from_outline_and_body(app: &mut gpui::TestAppContext) {
        use crate::workspace::finish_scroll_navigation as frame;
        use gpui::{AppContext as _, Modifiers, MouseButton, VisualTestContext, px, size};
        use std::path::PathBuf;

        app.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
        });
        let mut reader = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut doc = DocReader::new(
                    PathBuf::new(),
                    "docs/setup (new).md".into(),
                    PreparedDocument::new(
                        "## 安装 **CLI**\n\nIntroduction.\n\n## 安装 **CLI**\n\nLast line.".into(),
                    )
                    .unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                );
                doc.set_outline_layout(px(200.), Some(true), false);
                doc.set_typography(
                    crate::config::Docs {
                        heading_numbers: true,
                        ..Default::default()
                    },
                    cx,
                );
                doc
            });
            reader = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.simulate_resize(size(px(1000.), px(640.)));
        frame(visual);

        let copy = |visual: &mut VisualTestContext, position, keys, expected: &str| {
            visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
            frame(visual);
            assert!(
                visual.debug_bounds("popup-menu-surface").is_some(),
                "no heading menu at {position:?} for {expected}"
            );
            visual.simulate_keystrokes(keys);
            frame(visual);
            assert!(visual.debug_bounds("popup-menu-surface").is_none());
            assert_eq!(
                visual.read_from_clipboard().and_then(|item| item.text()),
                Some(expected.to_owned())
            );
        };
        let outline = visual.debug_bounds("document-heading-1").unwrap().center();
        let body = visual
            .debug_bounds("document-heading-number-0")
            .unwrap()
            .center();
        let state = visual.update(|window, cx| {
            let text = reader.read(cx).text.clone();
            text.update(cx, |text, cx| {
                text.focus_handle().clone().focus(window, cx);
                text.select_all(cx);
            });
            (
                text.read(cx).selected_source_range().unwrap(),
                text.read(cx).list_state().logical_scroll_top(),
            )
        });
        frame(visual);
        copy(visual, body, "down enter", "安装 CLI");
        assert_eq!(
            visual.update(|_, cx| {
                let text = reader.read(cx).text.read(cx);
                (
                    text.selected_source_range().unwrap(),
                    text.list_state().logical_scroll_top(),
                )
            }),
            state
        );
        for (keys, expected) in [
            ("down down enter", "#安装-cli-1"),
            (
                "down down down enter",
                "docs/setup%20%28new%29.md#安装-cli-1",
            ),
            ("down down down down enter", "[安装 CLI](#安装-cli-1)"),
            (
                "down down down down down enter",
                "[安装 CLI](docs/setup%20%28new%29.md#安装-cli-1)",
            ),
        ] {
            copy(visual, outline, keys, expected);
        }

        // Right-clicking plain text with no selection should not open a menu.
        visual.update(|window, cx| {
            gpui_base::TextSelection::clear(window, cx);
        });
        frame(visual);
        let plain_pos = gpui::point(px(300.), px(200.));
        visual.simulate_mouse_down(plain_pos, MouseButton::Right, Modifiers::none());
        visual.simulate_mouse_up(plain_pos, MouseButton::Right, Modifiers::none());
        frame(visual);
        assert!(visual.debug_bounds("popup-menu-surface").is_none());

        // Select all in document body and right-click plain text to copy.
        visual.update(|window, cx| {
            let text = reader.read(cx).text.clone();
            text.update(cx, |text, cx| {
                text.focus_handle().clone().focus(window, cx);
                text.select_all(cx);
            });
            cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        });
        frame(visual);
        visual.simulate_mouse_down(plain_pos, MouseButton::Right, Modifiers::none());
        visual.simulate_mouse_up(plain_pos, MouseButton::Right, Modifiers::none());
        frame(visual);
        assert!(
            visual.debug_bounds("popup-menu-surface").is_some(),
            "expected selection context menu in document body"
        );
        visual.simulate_keystrokes("down enter");
        frame(visual);
        let copied = visual
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert!(
            copied.contains("Introduction.") && copied.contains("Last line."),
            "unexpected copied selection: {copied:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn mermaid_context_menu_copies_png_svg_and_source(app: &mut gpui::TestAppContext) {
        use crate::workspace::finish_scroll_navigation as frame;
        use gpui::{
            AppContext as _, ClipboardEntry, ImageFormat, Modifiers, MouseButton,
            VisualTestContext, px, size,
        };
        use std::{
            path::PathBuf,
            time::{Duration, Instant},
        };

        app.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
            crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
        });
        let mermaid_src = "flowchart LR\nA[Start] --> B[Finish]";
        let source = format!("```mermaid\n{mermaid_src}\n```\n");
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                DocReader::new(
                    PathBuf::new(),
                    "diagram.md".into(),
                    PreparedDocument::new(source).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            });
            gpui_component::Root::new(view, window, cx)
        });
        let visual: &mut VisualTestContext = visual;
        visual.simulate_resize(size(px(900.), px(640.)));
        let deadline = Instant::now() + Duration::from_secs(5);
        let diagram_pos = loop {
            frame(visual);
            if let Some(bounds) = visual.debug_bounds("document-mermaid-image") {
                break bounds.center();
            }
            assert!(Instant::now() < deadline, "Timed out rendering mermaid");
            std::thread::sleep(Duration::from_millis(10));
        };

        let open_menu = |visual: &mut VisualTestContext| {
            visual.simulate_mouse_down(diagram_pos, MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(diagram_pos, MouseButton::Right, Modifiers::none());
            frame(visual);
            assert!(
                visual.debug_bounds("popup-menu-surface").is_some(),
                "expected mermaid context menu"
            );
        };

        // Menu order without preview_fn: Copy as PNG, Copy as SVG, Copy code.
        open_menu(visual);
        visual.simulate_keystrokes("down enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        let png_bytes = loop {
            frame(visual);
            if let Some(bytes) = visual.read_from_clipboard().and_then(|item| {
                item.entries().iter().find_map(|entry| match entry {
                    ClipboardEntry::Image(img) if img.format == ImageFormat::Png => {
                        Some(img.bytes.clone())
                    }
                    _ => None,
                })
            }) {
                break bytes;
            }
            assert!(
                Instant::now() < deadline,
                "Timed out copying mermaid as PNG"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let decoded = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 255, 255, 255]);

        open_menu(visual);
        visual.simulate_keystrokes("down down enter");
        frame(visual);
        let svg_item = visual.read_from_clipboard().expect("SVG clipboard item");
        assert!(svg_item.entries().iter().any(|entry| matches!(
            entry,
            ClipboardEntry::Image(img)
                if img.format == ImageFormat::Svg
                    && std::str::from_utf8(&img.bytes).is_ok_and(|s| s.contains("<svg"))
        )));
        assert!(svg_item.text().is_some_and(|text| text.contains("<svg")));

        open_menu(visual);
        visual.simulate_keystrokes("down down down enter");
        frame(visual);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some(mermaid_src.to_owned())
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn inline_svg_context_menu_copies_png_and_svg(app: &mut gpui::TestAppContext) {
        use crate::workspace::finish_scroll_navigation as frame;
        use gpui::{
            AppContext as _, ClipboardEntry, ImageFormat, Modifiers, MouseButton,
            VisualTestContext, px, size,
        };
        use std::{
            path::PathBuf,
            time::{Duration, Instant},
        };

        app.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
        });
        let source = "<div>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"60\" height=\"40\"><rect x=\"20\" y=\"10\" width=\"20\" height=\"20\" fill=\"#4f6bed\"/></svg>\n</div>\n";
        let mut reader = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                DocReader::new(
                    PathBuf::new(),
                    "inline.md".into(),
                    PreparedDocument::new(source.into()).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        let visual: &mut VisualTestContext = visual;
        visual.simulate_resize(size(px(800.), px(480.)));
        frame(visual);
        let svg_pos = visual.update(|_, cx| reader.read(cx).block_bounds(0, cx).center());

        let open_menu = |visual: &mut VisualTestContext| {
            visual.simulate_mouse_down(svg_pos, MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(svg_pos, MouseButton::Right, Modifiers::none());
            frame(visual);
            assert!(
                visual.debug_bounds("popup-menu-surface").is_some(),
                "expected inline SVG context menu"
            );
        };

        // Menu order: Preview Image, Copy as PNG, Copy as SVG.
        open_menu(visual);
        visual.simulate_keystrokes("down down down enter");
        frame(visual);
        let svg_item = visual.read_from_clipboard().expect("SVG clipboard item");
        assert!(svg_item.entries().iter().any(|entry| matches!(
            entry,
            ClipboardEntry::Image(img)
                if img.format == ImageFormat::Svg
                    && std::str::from_utf8(&img.bytes).is_ok_and(|s| s.contains("<svg"))
        )));
        let copied_svg = svg_item.text().expect("SVG text entry");
        assert!(
            copied_svg.contains("<svg") && copied_svg.contains("#4f6bed"),
            "unexpected copied svg: {copied_svg:?}"
        );

        open_menu(visual);
        visual.simulate_keystrokes("down down enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        let png_bytes = loop {
            frame(visual);
            if let Some(bytes) = visual.read_from_clipboard().and_then(|item| {
                item.entries().iter().find_map(|entry| match entry {
                    ClipboardEntry::Image(img) if img.format == ImageFormat::Png => {
                        Some(img.bytes.clone())
                    }
                    _ => None,
                })
            }) {
                break bytes;
            }
            assert!(
                Instant::now() < deadline,
                "Timed out copying inline SVG as PNG"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let decoded = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0[3], 0, "svg: {copied_svg:?}");
        assert_eq!(
            decoded
                .get_pixel(decoded.width() / 2, decoded.height() / 2)
                .0,
            [0x4f, 0x6b, 0xed, 255],
            "dims: {:?}, svg: {copied_svg:?}",
            decoded.dimensions()
        );
    }
}
