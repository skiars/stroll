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
use gpui_base::text::PreparedMarkdown;
use gpui_component::{
    ActiveTheme as _,
    input::{render_link_hover, style_hover_preview},
    text::{MarkdownExtensions, TextViewState, markdown_ast::Node},
    tooltip::Tooltip,
};
use rust_i18n::t;

use crate::{
    doc_graphics::{GraphicDisplayMode, Graphics},
    language::resources::LanguageResources,
    repository::{
        Document, Repository, canonical_local_file, decode_markdown, resources::read_local_resource,
    },
    resource_cache::ResourceCache,
    workspace::{
        Workspace, first_line_of,
        image_preview::{THUMBNAIL_SIZE, decode_preview, display_size},
        language_for_source,
    },
};

use super::{
    Destination, destination, heading_index, headings, html_anchors, is_markdown, line_fragment,
    link_destination_for_repo,
    online_images::{DisplayedImages, DocumentImages},
    parse_markdown, prepared_markdown_extensions, single_line_fragment, visit,
};

const MARKDOWN_PREVIEW_BYTES: usize = 24 * 1024;
const MARKDOWN_PREVIEW_BLOCKS: usize = 36;
const CODE_PREVIEW_LINES: usize = 40;
const CODE_CONTEXT_LINES: usize = 3;
const CODE_PREVIEW_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub(crate) struct LinkPreviewSource {
    pub path: PathBuf,
    pub repository: Option<Arc<Repository>>,
    pub workspace: WeakEntity<Workspace>,
    pub editor_preview: bool,
    pub agent_link: bool,
}

pub(crate) enum LinkContent {
    Markdown {
        path: PathBuf,
        text: PreviewText,
    },
    Code {
        text: PreviewText,
        first_line: usize,
        target_line: Option<usize>,
    },
    Image(Arc<RenderImage>),
}

pub(crate) struct PreviewText {
    copy: String,
    markdown: PreparedMarkdown,
    extensions: MarkdownExtensions,
    graphics: Option<Arc<Graphics>>,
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
        if is_markdown(&path) && fragment.and_then(line_fragment).is_none() {
            let text = if path == self.path {
                current.to_owned()
            } else {
                decode_markdown(bytes()?)?
            };
            let (text, definitions) = markdown_excerpt(&text, fragment)?;
            let markup = format!("{text}\n\n{definitions}");
            let ast = parse_markdown(&markup)?;
            let (extensions, graphics) =
                prepared_markdown_extensions(&ast, &markup, GraphicDisplayMode::Hover);
            let markdown = PreparedMarkdown::from_mdast(markup.into(), ast, extensions.clone());
            return Ok(LinkContent::Markdown {
                path,
                text: PreviewText {
                    copy: text,
                    markdown,
                    extensions,
                    graphics: Some(graphics),
                },
            });
        }
        let text = if path == self.path {
            current.to_owned()
        } else {
            Document::decode(bytes()?)?.text
        };
        let rope = Rope::from_str(&text);
        let resources = LanguageResources::for_file(self.repository.as_deref(), &path);
        let language = resources
            .for_path(&path)
            .or_else(|| {
                path.extension()
                    .is_none()
                    .then(|| {
                        resources
                            .for_first_line(&first_line_of(&rope))
                            .map(|(_, syntax)| syntax)
                    })
                    .flatten()
            })
            .or_else(|| {
                (crate::workspace::language_for(&path) == "text")
                    .then(|| {
                        resources
                            .for_modeline_source(&rope)
                            .filter(|(id, _)| *id != "text")
                            .map(|(_, syntax)| syntax)
                    })
                    .flatten()
            })
            .unwrap_or_else(|| language_for_source(&path, &rope).into());
        let target_line = if let Some(fragment) = fragment {
            let line = match fragment.split_once(',') {
                Some((line, _)) => single_line_fragment(line),
                None => line_fragment(fragment),
            };
            Some(line.ok_or(PreviewError::FragmentMissing)? as usize)
        } else {
            None
        };
        let (text, first_line) =
            code_excerpt(&text, target_line.unwrap_or(0)).ok_or(if target_line.is_some() {
                PreviewError::FragmentMissing
            } else {
                PreviewError::Unavailable
            })?;
        let markup =
            crate::lsp::fenced_markdown(&language, text.strip_suffix('\n').unwrap_or(&text));
        let extensions = MarkdownExtensions::default();
        let ast = extensions
            .parse_mdast(&markup)
            .map_err(|_| PreviewError::Unavailable)?;
        let markdown = PreparedMarkdown::from_mdast(markup.into(), ast, extensions.clone());
        Ok(LinkContent::Code {
            text: PreviewText {
                copy: text,
                markdown,
                extensions,
                graphics: None,
            },
            first_line: first_line + 1,
            target_line: target_line.map(|line| line + 1),
        })
    }

    fn destination(&self, target: &str) -> Option<Destination> {
        link_destination_for_repo(&self.path, self.repository.as_deref(), target)
    }

    fn local_target(&self, path: &Path) -> Result<PathBuf, PreviewError> {
        canonical_local_file(path).map_err(PreviewError::from)
    }

    pub(crate) fn preview(
        &self,
        content: LinkContent,
        copy_inset: bool,
        window: &Window,
        cx: &mut App,
    ) -> HoverPreview {
        let mut images = None;
        let mut path = None;
        let mut code_lines = None;
        let preview_text = match content {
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
                first_line,
                target_line,
            } => {
                code_lines = Some((first_line, target_line));
                text
            }
            LinkContent::Markdown { path: target, text } => {
                let root = if target.is_absolute() {
                    target.parent().unwrap_or(&target).to_owned()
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
                text
            }
        };
        let PreviewText {
            copy,
            markdown,
            extensions,
            graphics,
        } = preview_text;
        let text = cx.new(|cx| TextViewState::from_prepared_markdown(markdown, cx));
        if let Some(graphics) = graphics {
            let text = text.downgrade();
            graphics.observe(move |_, cx| {
                _ = text.update(cx, TextViewState::invalidate_inline_layout);
            });
        }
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
                copy_inset,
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

    pub(crate) fn for_agent(
        repository: Option<Arc<Repository>>,
        workspace: WeakEntity<Workspace>,
    ) -> Self {
        Self {
            path: PathBuf::new(),
            repository,
            workspace,
            editor_preview: false,
            agent_link: true,
        }
    }

    pub(crate) fn tooltip(
        &self,
        target: &SharedString,
        current: SharedString,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<AnyView>> {
        let Some(Destination::Local { path, fragment }) = self.destination(target) else {
            return Task::ready(Some(address_tooltip(target.clone(), window, cx)));
        };
        self.spawn_local_tooltip(path, fragment, current, window, cx)
    }

    pub(crate) fn agent_link_tooltip_view(
        &self,
        target: &SharedString,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        if resolve_agent_destination(self.repository.as_deref(), target).is_none() {
            return address_tooltip(target.clone(), window, cx);
        }
        let task = self.agent_link_tooltip(target, window, cx);
        let label = target.clone();
        cx.new(|cx| {
            let task = cx.spawn(async move |this, cx| {
                let view = task.await;
                _ = this.update(cx, |this: &mut DeferredLinkTooltip, cx| {
                    this.loaded = view;
                    cx.notify();
                });
            });
            DeferredLinkTooltip {
                label,
                loaded: None,
                _task: task,
            }
        })
        .into()
    }

    pub(crate) fn agent_link_tooltip(
        &self,
        target: &SharedString,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<AnyView>> {
        let Some(Destination::Local { path, fragment }) =
            resolve_agent_destination(self.repository.as_deref(), target)
        else {
            return Task::ready(Some(address_tooltip(target.clone(), window, cx)));
        };
        self.spawn_local_tooltip(path, fragment, SharedString::default(), window, cx)
    }

    fn spawn_local_tooltip(
        &self,
        path: PathBuf,
        fragment: Option<String>,
        current: SharedString,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<AnyView>> {
        let mut label = path.to_string_lossy().into_owned();
        if let Some(fragment) = &fragment {
            label.push('#');
            label.push_str(fragment);
        }
        let source = self.clone();
        let svg = cx.svg_renderer();
        let scale = window.scale_factor();
        let load = cx.background_spawn(async move {
            let is_dir = if path.is_absolute() {
                path.is_dir()
            } else {
                source
                    .repository
                    .as_ref()
                    .is_some_and(|repo| repo.children.contains_key(&path))
            };
            if is_dir {
                return (path, Err(PreviewError::Unavailable), true);
            }
            let result = source.load_local(path.clone(), fragment.as_deref(), &current, svg, scale);
            let exists_non_text = matches!(result, Err(PreviewError::Unavailable))
                && if path.is_absolute() {
                    path.exists()
                } else {
                    source
                        .repository
                        .as_ref()
                        .is_some_and(|repo| repo.exists(&path))
                };
            (path, result, exists_non_text)
        });
        let source = self.clone();
        window.spawn(cx, async move |cx| {
            let (path, result, fallback_info) = load.await;
            cx.update(|window, cx| {
                let content = match result {
                    Ok(content) => Ok(source.preview(content, true, window, cx)),
                    Err(_) if fallback_info => Ok(HoverPreview {
                        body: crate::workspace::file_hover_card(&source.workspace, path, cx),
                        copy: None,
                        preferred_width: px(360.),
                    }),
                    Err(error) => Err(error),
                };
                cx.new(|_| LinkTooltip {
                    path_label: label.into(),
                    content,
                    scroll: ScrollHandle::new(),
                })
                .into()
            })
            .ok()
        })
    }

    pub(crate) fn snippet_tooltip(
        &self,
        path_label: SharedString,
        path: &Path,
        text: &str,
        first_line: usize,
        target_line: Option<usize>,
        language_override: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        let language: SharedString = match language_override {
            Some(lang) => lang.to_owned().into(),
            None => {
                let rope = Rope::from_str(text);
                let resources = LanguageResources::for_file(self.repository.as_deref(), path);
                resources
                    .for_path(path)
                    .unwrap_or_else(|| language_for_source(path, &rope).into())
                    .into()
            }
        };
        let body_text = text.strip_suffix('\n').unwrap_or(text);
        let markup = crate::lsp::fenced_markdown(&language, body_text);
        let extensions = MarkdownExtensions::default();
        let content = extensions
            .parse_mdast(&markup)
            .map_err(|_| PreviewError::Unavailable)
            .map(|ast| {
                let markdown = PreparedMarkdown::from_mdast(markup.into(), ast, extensions.clone());
                self.preview(
                    LinkContent::Code {
                        text: PreviewText {
                            copy: text.to_owned(),
                            markdown,
                            extensions,
                            graphics: None,
                        },
                        first_line,
                        target_line,
                    },
                    true,
                    window,
                    cx,
                )
            });
        cx.new(|_| LinkTooltip {
            path_label,
            content,
            scroll: ScrollHandle::new(),
        })
        .into()
    }

    pub(crate) fn image_tooltip(
        &self,
        path_label: SharedString,
        image: Arc<RenderImage>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        let preview = self.preview(LinkContent::Image(image), false, window, cx);
        cx.new(|_| LinkTooltip {
            path_label,
            content: Ok(preview),
            scroll: ScrollHandle::new(),
        })
        .into()
    }
}

fn address_tooltip(target: SharedString, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, _| {
        div()
            .debug_selector(|| "document-link-hover-address".into())
            .child(target.clone())
    })
    .build(window, cx)
}

pub(crate) fn split_path_and_line_spec(raw: &str) -> (&str, Option<u32>) {
    let has_drive = matches!(
        raw.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    );
    let path_start = if has_drive { 2 } else { 0 };
    if let Some((path, suffix)) = raw.rsplit_once(':')
        && path.len() > path_start
    {
        if let Some((start_str, end_str)) = suffix.split_once('-')
            && let (Ok(start), Ok(end)) = (start_str.parse::<u32>(), end_str.parse::<u32>())
            && start > 0
            && start <= end
        {
            return (path, Some(start));
        }
        if let Ok(num) = suffix.parse::<u32>()
            && num > 0
        {
            if let Some((inner_path, line_str)) = path.rsplit_once(':')
                && inner_path.len() > path_start
                && let Ok(line) = line_str.parse::<u32>()
                && line > 0
            {
                return (inner_path, Some(line));
            }
            return (path, Some(num));
        }
    }
    (raw, None)
}

fn normalize_agent_rel_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) if name != ".git" => normalized.push(name),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if normalized.pop() => {}
            _ => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

pub(crate) fn resolve_agent_destination(
    repository: Option<&Repository>,
    target: &str,
) -> Option<Destination> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("//") {
        return url::Url::parse(&format!("https:{trimmed}"))
            .ok()
            .map(Destination::External);
    }
    let has_drive = matches!(
        trimmed.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    );
    if !has_drive
        && let Ok(url) = url::Url::parse(trimmed)
        && (matches!(url.scheme(), "http" | "https" | "mailto" | "file")
            || trimmed.contains("://")
            || (!url.scheme().contains('.') && split_path_and_line_spec(trimmed).1.is_none()))
    {
        return match url.scheme() {
            "http" | "https" | "mailto" => Some(Destination::External(url)),
            "file" => {
                let Destination::Local {
                    mut path,
                    mut fragment,
                } = super::file_url_destination_for_repo(repository, trimmed)?
                else {
                    return None;
                };
                if fragment.is_none()
                    && let Some(raw) = path.to_str()
                    && let (stripped, Some(line)) = split_path_and_line_spec(raw)
                {
                    let candidate = PathBuf::from(stripped);
                    let exists = if candidate.is_absolute() {
                        candidate.exists()
                    } else {
                        repository.is_some_and(|repo| repo.exists(&candidate))
                    };
                    if exists {
                        path = candidate;
                        fragment = Some(format!("L{line}"));
                    }
                }
                Some(Destination::Local { path, fragment })
            }
            _ => None,
        };
    }

    let (raw_path, raw_fragment) = trimmed
        .split_once('#')
        .map_or((trimmed, None), |(p, f)| (p, Some(f)));
    let raw_path = raw_path.split_once('?').map_or(raw_path, |(p, _)| p);
    let mut fragment = raw_fragment
        .and_then(|value| {
            percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .ok()
        })
        .filter(|value| !value.is_empty())
        .map(|value| value.into_owned());
    let (path_part, line_1_based) = if fragment.is_none() {
        split_path_and_line_spec(raw_path)
    } else {
        (raw_path, None)
    };
    if fragment.is_none()
        && let Some(line) = line_1_based
    {
        fragment = Some(format!("L{line}"));
    }
    let decoded = percent_encoding::percent_decode_str(path_part)
        .decode_utf8()
        .ok()?;
    if decoded.is_empty() || decoded.contains('\0') {
        return None;
    }
    let target_path = Path::new(decoded.as_ref());
    let resolved = if target_path.is_absolute() {
        if let Some(repo) = repository
            && repo.ssh.is_none()
            && let Ok(rel) = repo.local_file_key(target_path)
        {
            rel
        } else if !target_path.exists()
            && let Some(rooted) = decoded.strip_prefix('/')
            && let Some(rel) = normalize_agent_rel_path(Path::new(rooted))
            && repository.is_some_and(|repo| repo.exists(&rel) || repo.children.contains_key(&rel))
        {
            rel
        } else {
            target_path.to_path_buf()
        }
    } else {
        normalize_agent_rel_path(target_path)?
    };
    Some(Destination::Local {
        path: resolved,
        fragment,
    })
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

struct DeferredLinkTooltip {
    label: SharedString,
    loaded: Option<AnyView>,
    _task: Task<()>,
}

impl Render for DeferredLinkTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        if let Some(view) = &self.loaded {
            return div().child(view.clone()).into_any_element();
        }
        div()
            .max_w(px(360.))
            .px(px(12.))
            .py(px(8.))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(self.label.clone())
            .into_any_element()
    }
}

struct LinkTooltip {
    path_label: SharedString,
    content: Result<HoverPreview, PreviewError>,
    scroll: ScrollHandle,
}

impl Render for LinkTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let path = div()
            .w_full()
            .min_w_0()
            .pl(px(12.))
            .pr(
                if matches!(&self.content, Ok(preview) if preview.copy.is_some()) {
                    px(36.)
                } else {
                    px(12.)
                },
            )
            .pt(px(8.))
            .text_color(cx.theme().muted_foreground)
            .whitespace_normal()
            .debug_selector(|| "document-link-hover-path".into())
            .child(self.path_label.clone());
        let content = self.content.as_ref().map_err(|error| {
            let (message, selector) = match error {
                PreviewError::FileMissing => (
                    t!("docs.link_preview_file_missing"),
                    "document-link-hover-file-missing",
                ),
                PreviewError::FragmentMissing => (
                    t!("docs.link_preview_fragment_missing"),
                    "document-link-hover-fragment-missing",
                ),
                PreviewError::Unavailable => (
                    t!("docs.link_preview_unavailable"),
                    "document-link-hover-unavailable",
                ),
            };
            div()
                .px(px(12.))
                .py(px(8.))
                .text_color(cx.theme().muted_foreground)
                .debug_selector(move || selector.into())
                .child(message)
                .into_any_element()
        });
        render_link_hover(content, path.into_any_element(), &self.scroll, window, cx)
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
    copy_inset: bool,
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
                    self.copy_inset,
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
                                if source.agent_link {
                                    workspace.open_agent_link_from(&path, &target, window, cx);
                                } else if source.editor_preview {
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
