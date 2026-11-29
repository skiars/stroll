use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    AnyView, App, AppContext as _, ClickEvent, Context, Entity, ImageSource,
    InteractiveElement as _, IntoElement as _, MouseButton, ObjectFit, ParentElement as _, Render,
    RenderImage, ScrollHandle, SharedString, Size, Styled as _, StyledImage as _, SvgRenderer,
    Task, WeakEntity, Window, div, img, prelude::FluentBuilder as _, px,
};
use gpui_base::input::{HoverPreview, Rope};
use gpui_component::{
    ActiveTheme as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{render_link_hover, style_hover_preview},
    text::{MarkdownExtensions, TextViewState, markdown_ast::Node},
    tooltip::Tooltip,
};
use rust_i18n::t;

use crate::{
    language::resources::LanguageResources,
    repository::{
        Document, Repository, canonical_local_file, decode_markdown, resources::read_local_resource,
    },
    resource_cache::ResourceCache,
    workspace::{
        Workspace, action_button,
        image_preview::{THUMBNAIL_SIZE, decode_preview, display_size},
        language_for_source,
    },
};

use super::{
    Destination, destination, heading_index, headings, hover_markdown_extensions, html_anchors,
    is_markdown, line_fragment,
    online_images::{DisplayedImages, DocumentImages},
    parse_markdown, visit,
};

const MARKDOWN_PREVIEW_BYTES: usize = 24 * 1024;
const MARKDOWN_PREVIEW_BLOCKS: usize = 36;
const CODE_PREVIEW_LINES: usize = 40;
const CODE_CONTEXT_LINES: usize = 3;
const CODE_PREVIEW_BYTES: usize = 16 * 1024;

type OpenLink = dyn Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync;

#[derive(Clone)]
pub(crate) struct LinkPreviewSource {
    pub path: PathBuf,
    pub repository: Option<Arc<Repository>>,
    pub workspace: WeakEntity<Workspace>,
    pub editor_preview: bool,
}

pub(crate) enum LinkContent {
    Markdown {
        path: PathBuf,
        text: String,
        definitions: String,
    },
    Code {
        text: String,
        language: SharedString,
        first_line: usize,
        target_line: Option<usize>,
    },
    Image(Arc<RenderImage>),
}

enum PreviewError {
    FileMissing,
    FragmentMissing,
    Unavailable,
}

impl From<anyhow::Error> for PreviewError {
    fn from(error: anyhow::Error) -> Self {
        if error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        }) {
            Self::FileMissing
        } else {
            Self::Unavailable
        }
    }
}

impl LinkPreviewSource {
    pub(crate) fn load(
        &self,
        target: &str,
        current: &str,
        renderer: SvgRenderer,
        scale: f32,
    ) -> Option<LinkContent> {
        let Destination::Local { path, fragment } = self.destination(target)? else {
            return None;
        };
        self.load_local(path, fragment.as_deref(), current, renderer, scale)
            .ok()
    }

    fn load_local(
        &self,
        path: PathBuf,
        fragment: Option<&str>,
        current: &str,
        renderer: SvgRenderer,
        scale: f32,
    ) -> Result<LinkContent, PreviewError> {
        let cache = ResourceCache::for_desktop();
        if crate::image_viewer::format(&path).is_some() {
            let bytes = if path.is_absolute() {
                read_local_resource(&self.local_target(&path)?, true, cache.as_ref())?
            } else {
                self.repository
                    .as_ref()
                    .ok_or(PreviewError::Unavailable)?
                    .read_workspace_image(&path, false, cache.as_ref())?
            };
            let image = decode_preview(
                &path,
                &bytes,
                renderer,
                (THUMBNAIL_SIZE.width.as_f32() * scale).ceil() as u32,
                (THUMBNAIL_SIZE.height.as_f32() * scale).ceil() as u32,
            )?
            .image;
            return Ok(LinkContent::Image(image));
        }
        let bytes = || -> Result<Vec<u8>, PreviewError> {
            Ok(if path.is_absolute() {
                read_local_resource(&self.local_target(&path)?, false, cache.as_ref())
            } else {
                let repository = self.repository.as_ref().ok_or(PreviewError::Unavailable)?;
                if let Some(remote) = repository.remote_resources() {
                    remote.read(&path, false, cache.as_ref())
                } else {
                    let target = repository.resolve(&path)?;
                    read_local_resource(&target, false, cache.as_ref())
                }
            }?)
        };
        if is_markdown(&path) {
            let text = if path == self.path {
                current.to_owned()
            } else {
                decode_markdown(bytes()?)?
            };
            let (text, definitions) = markdown_excerpt(&text, fragment)?;
            return Ok(LinkContent::Markdown {
                path,
                text,
                definitions,
            });
        }
        let text = if path == self.path {
            current.to_owned()
        } else {
            Document::decode(bytes()?)?.text
        };
        let resources = LanguageResources::for_file(self.repository.as_deref(), &path);
        let language = resources
            .for_path(&path)
            .unwrap_or_else(|| language_for_source(&path, &Rope::from_str(&text)).into());
        let target_line = if let Some(fragment) = fragment {
            Some(
                line_fragment(fragment.split_once(',').map_or(fragment, |(line, _)| line))
                    .ok_or(PreviewError::FragmentMissing)? as usize,
            )
        } else {
            None
        };
        let (text, first_line) =
            code_excerpt(&text, target_line.unwrap_or(0)).ok_or(if target_line.is_some() {
                PreviewError::FragmentMissing
            } else {
                PreviewError::Unavailable
            })?;
        Ok(LinkContent::Code {
            text,
            language,
            first_line: first_line + 1,
            target_line: target_line.map(|line| line + 1),
        })
    }

    fn destination(&self, target: &str) -> Option<Destination> {
        let Ok(uri) = url::Url::parse(target) else {
            return destination(&self.path, target);
        };
        if uri.scheme() != "file" {
            return destination(&self.path, target);
        }
        let path = self
            .repository
            .as_ref()
            .filter(|_| !self.path.is_absolute())
            .and_then(|repository| repository.source_path(target))
            .or_else(|| uri.to_file_path().ok())?;
        let fragment = uri
            .fragment()
            .and_then(|fragment| {
                percent_encoding::percent_decode_str(fragment)
                    .decode_utf8()
                    .ok()
            })
            .filter(|fragment| !fragment.is_empty())
            .map(|fragment| fragment.into_owned());
        Some(Destination::Local { path, fragment })
    }

    fn local_target(&self, path: &Path) -> Result<PathBuf, PreviewError> {
        let root = self
            .path
            .parent()
            .ok_or(PreviewError::Unavailable)?
            .canonicalize()
            .map_err(anyhow::Error::from)?;
        let target = canonical_local_file(path)?;
        target
            .strip_prefix(root)
            .map_err(|_| PreviewError::Unavailable)?;
        Ok(target)
    }

    pub(crate) fn preview(
        &self,
        content: LinkContent,
        window: &Window,
        cx: &mut App,
    ) -> HoverPreview {
        let mut images = None;
        let mut path = None;
        let mut code_lines = None;
        let (markup, copy) = match content {
            LinkContent::Image(image) => {
                let size = display_size(&image, window.scale_factor());
                let body = cx.new(|cx| {
                    cx.on_release(|body: &mut ImageBody, cx| {
                        let image = body.image.clone();
                        cx.defer(move |cx| cx.drop_image(image, None));
                    })
                    .detach();
                    ImageBody { image, size }
                });
                return HoverPreview {
                    body: body.into(),
                    copy: None,
                    preferred_width: size.width + px(26.),
                };
            }
            LinkContent::Code {
                text,
                language,
                first_line,
                target_line,
            } => {
                code_lines = Some((first_line, target_line));
                let markup = crate::lsp::fenced_markdown(
                    &language,
                    text.strip_suffix('\n').unwrap_or(&text),
                );
                (markup, text)
            }
            LinkContent::Markdown {
                path: target,
                text,
                definitions,
            } => {
                let root = if target.is_absolute() {
                    self.path.parent().unwrap_or(&self.path).to_owned()
                } else {
                    self.repository
                        .as_ref()
                        .map(|repo| repo.root.clone())
                        .unwrap_or_default()
                };
                images = Some(DocumentImages {
                    root,
                    document: target.clone(),
                    remote: self
                        .repository
                        .as_ref()
                        .filter(|_| !target.is_absolute())
                        .and_then(|repo| repo.remote_resources()),
                    allow_embedded: false,
                    confined: true,
                    display: DisplayedImages::new(cx),
                });
                path = Some(target);
                (format!("{text}\n\n{definitions}"), text)
            }
        };
        let mut extensions = MarkdownExtensions::default();
        let text = cx.new(|cx| {
            extensions = if code_lines.is_some() {
                Default::default()
            } else {
                hover_markdown_extensions(&markup, cx.weak_entity())
            };
            TextViewState::markdown_with_extensions(&markup, extensions.clone(), cx)
        });
        let code_languages = LanguageResources::for_file(
            self.repository.as_deref(),
            path.as_deref().unwrap_or(&self.path),
        )
        .code_languages();
        let code_font = crate::workspace::ui_code_font(cx);
        let body = cx.new(|cx| {
            if let Some(images) = &images {
                let text = text.downgrade();
                cx.observe(&images.display, move |_: &mut TextBody, _, cx| {
                    _ = text.update(cx, TextViewState::invalidate_inline_layout);
                })
                .detach();
            }
            TextBody {
                text,
                extensions,
                code_lines,
                code_languages,
                code_font,
                images,
                path,
                source: self.clone(),
            }
        });
        HoverPreview {
            body: body.into(),
            copy: Some(copy.into()),
            preferred_width: px(480.),
        }
    }

    pub(super) fn tooltip(
        &self,
        target: &SharedString,
        current: SharedString,
        open: Arc<OpenLink>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        let Some(Destination::Local { path, fragment }) = destination(&self.path, target) else {
            let target = target.clone();
            return Tooltip::element(move |_, _| {
                div()
                    .debug_selector(|| "document-link-hover-address".into())
                    .child(target.clone())
            })
            .build(window, cx);
        };
        let name = if path.is_absolute() {
            path.file_name().map(Path::new).unwrap_or(&path)
        } else {
            &path
        };
        let mut title = name.to_string_lossy().into_owned();
        if let Some(fragment) = &fragment {
            title.push('#');
            title.push_str(fragment);
        }
        let source = self.clone();
        let svg = cx.svg_renderer();
        let scale = window.scale_factor();
        let load = cx.background_spawn(async move {
            source.load_local(path, fragment.as_deref(), &current, svg, scale)
        });
        cx.new(|cx| {
            let source = self.clone();
            let task = cx.spawn_in(window, async move |this, cx| {
                let result = load.await;
                _ = this.update_in(cx, |this: &mut LinkTooltip, window, cx| {
                    this.state = Some(result.map(|content| source.preview(content, window, cx)));
                    cx.notify();
                });
            });
            LinkTooltip {
                target: target.clone(),
                title: title.into(),
                open,
                state: None,
                scroll: ScrollHandle::new(),
                _task: task,
            }
        })
        .into()
    }
}

fn code_excerpt(source: &str, target: usize) -> Option<(String, usize)> {
    let mut preceding = std::collections::VecDeque::with_capacity(CODE_CONTEXT_LINES + 1);
    preceding.push_back((0, 0));
    for (line, (offset, _)) in source.match_indices('\n').take(target).enumerate() {
        if preceding.len() > CODE_CONTEXT_LINES {
            preceding.pop_front();
        }
        preceding.push_back((line + 1, offset + 1));
    }
    let (line, target_start) = *preceding.back()?;
    if line != target || target_start == source.len() {
        return None;
    }
    let (first, start) = preceding
        .into_iter()
        .find(|(_, start)| target_start - start <= CODE_PREVIEW_BYTES / 2)?;
    let body = &source[start..];
    let line_limit = body
        .match_indices('\n')
        .nth(CODE_PREVIEW_LINES - 1)
        .map_or(body.len(), |(offset, _)| offset + 1);
    let len = body.floor_char_boundary(line_limit.min(CODE_PREVIEW_BYTES));
    Some((body[..len].to_owned(), first))
}

fn markdown_excerpt(
    source: &str,
    fragment: Option<&str>,
) -> Result<(String, String), PreviewError> {
    let ast = parse_markdown(source)?;
    let headings = headings(&ast);
    let (start, end) = if let Some(fragment) = fragment {
        if let Some(&start) = html_anchors(&ast, source).get(fragment) {
            let end = headings
                .iter()
                .find(|heading| heading.source.start > start)
                .map_or(source.len(), |heading| heading.source.start);
            (start, end)
        } else {
            let index = heading_index(&headings, fragment).ok_or(PreviewError::FragmentMissing)?;
            let heading = &headings[index];
            let end = headings[index + 1..]
                .iter()
                .find(|next| next.depth <= heading.depth)
                .map_or(source.len(), |next| next.source.start);
            (heading.source.start, end)
        }
    } else {
        (0, source.len())
    };
    let limit = end.min(start + MARKDOWN_PREVIEW_BYTES);
    let excerpt_end = ast
        .children()
        .ok_or(PreviewError::Unavailable)?
        .iter()
        .filter_map(|node| node.position())
        .filter(|span| span.end.offset > start && span.end.offset <= limit)
        .take(MARKDOWN_PREVIEW_BLOCKS)
        .last()
        .map_or(limit, |span| span.end.offset);
    let excerpt = &source[start..source.floor_char_boundary(excerpt_end)];
    if excerpt.trim().is_empty() {
        return Err(PreviewError::Unavailable);
    }
    let mut wanted = std::collections::HashSet::new();
    visit(&ast, &mut |node| {
        if node
            .position()
            .is_some_and(|span| span.start.offset >= start && span.end.offset <= excerpt_end)
        {
            match node {
                Node::ImageReference(image) => {
                    wanted.insert(image.identifier.clone());
                }
                Node::LinkReference(link) => {
                    wanted.insert(link.identifier.clone());
                }
                _ => {}
            }
        }
    });
    let mut definitions = String::new();
    visit(&ast, &mut |node| {
        if let Node::Definition(definition) = node
            && let Some(span) = &definition.position
            && wanted.remove(&definition.identifier)
            && (span.start.offset < start || span.end.offset > excerpt_end)
            && definitions.len() + span.end.offset - span.start.offset <= MARKDOWN_PREVIEW_BYTES
        {
            definitions.push_str(&source[span.start.offset..span.end.offset]);
            definitions.push_str("\n\n");
        }
    });
    Ok((excerpt.to_owned(), definitions))
}

struct LinkTooltip {
    target: SharedString,
    title: SharedString,
    open: Arc<OpenLink>,
    state: Option<Result<HoverPreview, PreviewError>>,
    scroll: ScrollHandle,
    _task: Task<()>,
}

impl Render for LinkTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let open = self.open.clone();
        let target = self.target.clone();
        let header = h_flex()
            .w_full()
            .h_full()
            .min_w_0()
            .gap(px(8.))
            .px(px(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(px(12.5))
            .debug_selector(|| "document-link-hover-header".into())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .debug_selector(|| "document-link-hover-open".into())
                    .child(
                        action_button("open-link-preview")
                            .ghost()
                            .small()
                            .label(t!("docs.link_preview_open"))
                            .on_click(move |event, window, cx| open(&target, event, window, cx)),
                    ),
            );
        let content = match &self.state {
            Some(Ok(preview)) => Ok(preview),
            state => {
                let (message, selector) =
                    match state.as_ref().and_then(|result| result.as_ref().err()) {
                        None => (
                            t!("docs.link_preview_loading"),
                            "document-link-hover-loading",
                        ),
                        Some(PreviewError::FileMissing) => (
                            t!("docs.link_preview_file_missing"),
                            "document-link-hover-file-missing",
                        ),
                        Some(PreviewError::FragmentMissing) => (
                            t!("docs.link_preview_fragment_missing"),
                            "document-link-hover-fragment-missing",
                        ),
                        Some(PreviewError::Unavailable) => (
                            t!("docs.link_preview_unavailable"),
                            "document-link-hover-unavailable",
                        ),
                    };
                Err(div()
                    .px(px(12.))
                    .py(px(8.))
                    .text_color(cx.theme().muted_foreground)
                    .debug_selector(move || selector.into())
                    .child(message)
                    .into_any_element())
            }
        };
        render_link_hover(content, header.into_any_element(), &self.scroll, window, cx)
    }
}

struct ImageBody {
    image: Arc<RenderImage>,
    size: Size<gpui::Pixels>,
}

impl Render for ImageBody {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        let width = (window.viewport_size().width - px(58.)).max(px(1.));
        let height = (window.viewport_size().height * 0.5 - px(18.)).max(px(1.));
        let fit = (width / self.size.width)
            .min(height / self.size.height)
            .min(1.);
        div().w_full().px(px(12.)).py(px(8.)).child(
            img(self.image.clone())
                .w(self.size.width * fit)
                .max_w_full()
                .h(self.size.height * fit)
                .object_fit(ObjectFit::Contain)
                .debug_selector(|| "editor-hover-image".into()),
        )
    }
}

struct TextBody {
    text: Entity<TextViewState>,
    extensions: MarkdownExtensions,
    code_lines: Option<(usize, Option<usize>)>,
    code_languages: Option<gpui_component::text::CodeLanguages>,
    code_font: SharedString,
    images: Option<DocumentImages>,
    path: Option<PathBuf>,
    source: LinkPreviewSource,
}

impl Render for TextBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        div()
            .w_full()
            .min_w_0()
            .px(px(12.))
            .py(px(8.))
            .debug_selector(|| "hover-markdown".into())
            .child(
                style_hover_preview(
                    &self.text,
                    self.code_font.clone(),
                    self.code_lines,
                    true,
                    cx,
                )
                .code_languages(self.code_languages.clone())
                .markdown_extensions(self.extensions.clone())
                .when_some(self.images.clone(), |view, images| {
                    view.image_source_with_block(move |url, block| {
                        if matches!(
                            destination(&images.document, url),
                            Some(Destination::Local { .. })
                        ) && let Some(source) = images.source(url, block)
                        {
                            return source;
                        }
                        ImageSource::Custom(Arc::new(|_, _| None))
                    })
                })
                .when_some(self.path.clone(), |view, path| {
                    let source = self.source.clone();
                    view.on_link_click(move |target, event, window, cx| {
                        if matches!(event, ClickEvent::Mouse(click)
                            if !matches!(click.up.button, MouseButton::Left | MouseButton::Middle))
                        {
                            return;
                        }
                        let target = target.clone();
                        let path = path.clone();
                        let source = source.clone();
                        window.defer(cx, move |window, cx| {
                            _ = source.workspace.update(cx, |workspace, cx| {
                                if source.editor_preview {
                                    workspace.follow_editor_preview_link(
                                        &source.path,
                                        &path,
                                        &target,
                                        window,
                                        cx,
                                    );
                                } else {
                                    workspace.follow_document_link(&path, &target, window, cx);
                                }
                            });
                        });
                    })
                }),
            )
    }
}
