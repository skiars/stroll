use std::{path::PathBuf, rc::Rc, sync::Arc};

use gpui::{App, AppContext as _, Task, WeakEntity, Window};
use gpui_base::input::EditorHover;
use gpui_component::{
    input::{
        DefinitionProvider, EditorState, HoverDocumentation, HoverProvider, Rope, RopeExt as _,
    },
    text::CodeLanguages,
};
use lsp_types::{Hover, LocationLink, Range};

use crate::{
    docs::{self, link_preview::LinkPreviewSource},
    lsp::Document,
    repository::Repository,
};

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
        let uri = docs::local_document_uri(&self.path, self.repository.as_deref(), &target)?;
        Some(LocationLink {
            origin_selection_range: Some(Range::new(
                text.offset_to_position(range.start),
                text.offset_to_position(range.end),
            )),
            target_uri: uri,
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
    pub links: LinkPreviewSource,
    pub documentation: Rc<dyn HoverProvider>,
}

impl HoverProvider for MarkdownHover {
    fn code_languages(&self) -> Option<CodeLanguages> {
        self.documentation.code_languages().or_else(|| {
            crate::language::resources::LanguageResources::for_file(
                self.links.repository.as_deref(),
                &self.links.path,
            )
            .code_languages()
        })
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
        let links = self.links.clone();
        let text = text.clone();
        let source = text.clone();
        let renderer = cx.svg_renderer();
        let scale = window.scale_factor();
        let load = cx.background_spawn({
            let links = links.clone();
            async move {
                let source = source.to_string();
                if !source.contains('[') {
                    return None;
                }
                let (range, target) = docs::preview_link_at(&source, offset)?;
                Some((range, links.load(&target, &source, renderer, scale)?))
            }
        });
        let documentation = self.documentation.clone();
        window.spawn(cx, async move |cx| {
            if let Some((range, content)) = load.await {
                let preview = cx.update(|window, cx| links.preview(content, false, window, cx))?;
                return Ok(Some(EditorHover::Preview(range, preview)));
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
