use std::{path::PathBuf, rc::Rc, sync::Arc};

use gpui::{App, AppContext as _, SvgRenderer, Task, WeakEntity, Window};
use gpui_base::input::{EditorHover, HoverImage};
use gpui_component::{
    input::{
        DefinitionProvider, EditorState, HoverDocumentation, HoverProvider, Rope, RopeExt as _,
    },
    text::CodeLanguages,
};
use lsp_types::{Hover, LocationLink, Range};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use url::Url;

use crate::{
    docs::{self, Destination},
    lsp::Document,
    repository::{Repository, canonical_local_file, resources::read_local_resource},
    resource_cache::ResourceCache,
};

use super::image_preview::{THUMBNAIL_SIZE, decode_preview, display_size};

#[derive(Clone)]
pub(super) struct MarkdownLinks {
    pub path: PathBuf,
    pub repository: Option<Arc<Repository>>,
    pub server: Option<Arc<Document>>,
    pub editor: WeakEntity<EditorState>,
}

impl MarkdownLinks {
    fn file_link(&self, text: &Rope, offset: usize) -> Option<LocationLink> {
        let (range, target) = docs::inline_link_at(&text.to_string(), offset)?;
        let Destination::Local { path, fragment } = docs::destination(&self.path, &target)? else {
            return None;
        };
        let mut uri = if path.is_absolute() {
            Url::from_file_path(path).ok()?
        } else {
            let repository = self.repository.as_ref()?;
            match &repository.ssh {
                Some(_) => {
                    let relative = crate::remote::RepoPath::from_local(&path).ok()?;
                    let target = crate::remote::SshTarget::parse(&repository.root)
                        .ok()
                        .flatten()?;
                    let root = target.path.to_str()?.trim_end_matches('/');
                    Url::parse(
                        &crate::remote::file_uri(&format!("{root}/{}", relative.as_str())).ok()?,
                    )
                    .ok()?
                }
                None => Url::from_file_path(repository.root.join(path)).ok()?,
            }
        };
        if let Some(fragment) = fragment {
            uri.set_fragment(Some(
                &utf8_percent_encode(&fragment, NON_ALPHANUMERIC).to_string(),
            ));
        }
        Some(LocationLink {
            origin_selection_range: Some(Range::new(
                text.offset_to_position(range.start),
                text.offset_to_position(range.end),
            )),
            target_uri: uri.as_str().parse().ok()?,
            target_range: Range::default(),
            target_selection_range: Range::default(),
        })
    }
}

impl DefinitionProvider for MarkdownLinks {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<LocationLink>>> {
        let links = self.clone();
        let server = self.server.clone().map(|server| {
            let version = server.synced_version();
            (server, version)
        });
        let editor = self.editor.clone();
        let text = text.clone();
        let local = {
            let text = text.clone();
            cx.background_spawn(async move { links.file_link(&text, offset) })
        };
        window.spawn(cx, async move |cx| {
            if let Some(link) = local.await {
                return Ok(vec![link]);
            }
            let Some((server, version)) = server else {
                return Ok(Vec::new());
            };
            if !cx.update(|_, cx| {
                editor
                    .upgrade()
                    .is_some_and(|editor| editor.read(cx).text() == &text)
            })? {
                return Ok(Vec::new());
            }
            Ok(server.editor_definitions(text, offset, Some(version)).await)
        })
    }
}

pub(super) struct MarkdownHover {
    pub path: PathBuf,
    pub repository: Option<Arc<Repository>>,
    pub documentation: Rc<dyn HoverProvider>,
}

impl HoverProvider for MarkdownHover {
    fn code_languages(&self) -> Option<CodeLanguages> {
        self.documentation.code_languages()
    }

    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Option<Hover>>> {
        self.documentation.hover(text, offset, window, cx)
    }

    fn hover_content(
        &self,
        text: &Rope,
        offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Option<EditorHover>>> {
        let path = self.path.clone();
        let repository = self.repository.clone();
        let text = text.clone();
        let source = text.clone();
        let renderer = cx.svg_renderer();
        let scale = window.scale_factor();
        let thumbnail = cx.background_spawn(async move {
            image_thumbnail(
                &path,
                repository.as_deref(),
                source,
                offset,
                renderer,
                scale,
            )
        });
        let documentation = self.documentation.clone();
        window.spawn(cx, async move |cx| {
            if let Some(image) = thumbnail.await {
                return Ok(Some(EditorHover::Image(image)));
            }
            let hover = cx.update(|window, cx| documentation.hover(&text, offset, window, cx))?;
            Ok(hover.await?.map(EditorHover::Documentation))
        })
    }

    fn enrich_hover(
        &self,
        hover: &Hover,
        offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<HoverDocumentation>> {
        self.documentation.enrich_hover(hover, offset, window, cx)
    }
}

fn image_thumbnail(
    source_path: &std::path::Path,
    repository: Option<&Repository>,
    text: Rope,
    offset: usize,
    renderer: SvgRenderer,
    scale: f32,
) -> Option<HoverImage> {
    let source = text.to_string();
    if !source.contains('[') {
        return None;
    }
    let (range, target) = docs::image_hover_link_at(&source, offset)?;
    let Destination::Local { path, .. } = docs::destination(source_path, &target)? else {
        return None;
    };
    crate::image_viewer::format(&path)?;
    let cache = ResourceCache::for_desktop();
    let bytes = if path.is_absolute() {
        let directory = source_path.parent()?.canonicalize().ok()?;
        let target = canonical_local_file(&path).ok()?;
        target.strip_prefix(directory).ok()?;
        read_local_resource(&target, true, cache.as_ref()).ok()?
    } else {
        repository?
            .read_workspace_image(&path, false, cache.as_ref())
            .ok()?
    };
    let image = decode_preview(
        &path,
        &bytes,
        renderer,
        (THUMBNAIL_SIZE.width.as_f32() * scale).ceil() as u32,
        (THUMBNAIL_SIZE.height.as_f32() * scale).ceil() as u32,
    )
    .ok()?
    .image;
    Some(HoverImage {
        size: display_size(&image, scale),
        image,
        range,
    })
}
