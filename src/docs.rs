use rust_i18n::t;

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
#[cfg(test)]
use core::prelude::v1::test;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_base::{
    CheckboxIndicator, CheckboxIndicatorColors, CheckboxState, text::PreparedMarkdown,
};
use gpui_component::{
    ActiveTheme, Colorize as _, Selectable as _, StyledExt, h_flex,
    input::{DocumentFind, Escape, SelectAll},
    scroll::ScrollbarViewport as _,
    text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, RangeHighlight, TextView, TextViewState, TextViewStyle, markdown_ast::Node,
    },
    v_flex,
};
use gpui_kit_assets::IconName;
use percent_encoding::percent_decode_str;
use url::Url;

use crate::{
    ai::{DocumentTranslations, document_prose_keys},
    doc_graphics::{
        self, DiagramContextMenuFn, DiagramPreviewFn, GraphicDisplayMode, GraphicKind, Graphics,
    },
    paths,
    repository::{
        Entry, Repository, decode_markdown,
        resources::{RemoteResources, read_local_resource},
    },
    resource_cache::ResourceCache,
    session::{DocumentLinePosition, DocumentLocation, DocumentPosition},
    workspace::{
        Palette, PaneDrag, Workspace, compact_icon_button, icon_button, pane_scrollbar,
        panel_resize, scroll_row_with_context, scroll_viewport_background,
    },
};

mod context_menu;
mod heading_numbers;
mod latex_delimiters;
pub(crate) mod link_preview;
mod markdown_alerts;
pub(crate) mod online_images;
mod table_math;

pub(crate) use markdown_alerts::quote_prose;

pub fn is_markdown(path: &Path) -> bool {
    crate::repository::is_markdown(path)
}

pub(crate) fn is_root_readme(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| parent.as_os_str().is_empty())
        && path
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("readme"))
}

#[derive(Default)]
pub struct DocumentTree {
    pub children: HashMap<PathBuf, Vec<Entry>>,
    pub initial: Option<PathBuf>,
    pub fast_paths: Option<Arc<HashSet<PathBuf>>>,
}

impl DocumentTree {
    pub fn from_repo(repo: &Repository) -> Self {
        let mut parents = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut fast = HashSet::new();
        for entry in repo
            .children
            .values()
            .flatten()
            .filter(|entry| entry.is_openable_file() && is_markdown(&entry.path))
        {
            if !entry.ignored {
                fast.insert(entry.path.clone());
            }
            paths.insert(entry.path.clone());
            parents.extend(
                entry
                    .path
                    .ancestors()
                    .skip(1)
                    .filter(|path| !path.as_os_str().is_empty())
                    .map(Path::to_owned),
            );
        }
        let children = repo
            .children
            .iter()
            .filter_map(|(path, children)| {
                let selected: Vec<_> = children
                    .iter()
                    .filter(|entry| {
                        if entry.directory {
                            parents.contains(&entry.path)
                        } else {
                            paths.contains(&entry.path)
                        }
                    })
                    .cloned()
                    .collect();
                (!selected.is_empty()).then(|| (path.clone(), selected))
            })
            .collect();
        let initial = paths
            .iter()
            .find(|path| {
                path.parent()
                    .is_some_and(|parent| parent.as_os_str().is_empty())
                    && path
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.eq_ignore_ascii_case("readme"))
            })
            .or_else(|| paths.first())
            .cloned();
        Self {
            children,
            initial,
            fast_paths: Some(Arc::new(fast)),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_paths(paths: Vec<PathBuf>) -> Self {
        Self::from_paths_with_fast(paths, None)
    }

    pub(crate) fn from_fast_paths(paths: Vec<PathBuf>) -> Self {
        let fast = Arc::new(paths.iter().cloned().collect());
        Self::from_paths_with_fast(paths, Some(fast))
    }

    pub(crate) fn from_paths_with_fast(
        paths: Vec<PathBuf>,
        fast_paths: Option<Arc<HashSet<PathBuf>>>,
    ) -> Self {
        let paths: BTreeSet<_> = paths.into_iter().collect();
        let initial = paths
            .iter()
            .find(|path| is_root_readme(path))
            .or_else(|| paths.first())
            .cloned();
        let mut children = HashMap::<PathBuf, Vec<Entry>>::new();
        let mut directories = BTreeSet::new();
        for path in paths {
            for parent in path
                .ancestors()
                .skip(1)
                .take_while(|path| !path.as_os_str().is_empty())
            {
                if !directories.insert(parent.to_owned()) {
                    break;
                }
                children
                    .entry(parent.parent().unwrap().to_owned())
                    .or_default()
                    .push(Entry {
                        path: parent.to_owned(),
                        directory: true,
                        symlink: false,
                        broken_symlink: false,
                        symlink_target: None,
                        ignored: false,
                    });
            }
            children
                .entry(path.parent().unwrap().to_owned())
                .or_default()
                .push(Entry {
                    path,
                    directory: false,
                    symlink: false,
                    broken_symlink: false,
                    symlink_target: None,
                    ignored: false,
                });
        }
        for entries in children.values_mut() {
            entries.sort_by(|a, b| (!a.directory, &a.path).cmp(&(!b.directory, &b.path)));
        }
        Self {
            children,
            initial,
            fast_paths,
        }
    }

    pub(crate) fn to_locator_catalog(&self) -> crate::locator::Catalog {
        use crate::locator::{Candidate, Priority};

        let mut dir_priorities: HashMap<PathBuf, Priority> = HashMap::new();
        let mut candidates = Vec::new();
        for entry in self.children.values().flatten() {
            if entry.directory {
                continue;
            }
            let priority = if self
                .fast_paths
                .as_ref()
                .is_none_or(|fast| fast.contains(&entry.path))
            {
                Priority::Visible
            } else {
                Priority::Other
            };
            for ancestor in entry.path.ancestors().skip(1) {
                if ancestor.as_os_str().is_empty() {
                    break;
                }
                dir_priorities
                    .entry(ancestor.to_owned())
                    .and_modify(|existing| *existing = (*existing).min(priority))
                    .or_insert(priority);
            }
            candidates.push(Candidate::new(priority, entry.path.clone(), false, false));
        }
        for (path, priority) in dir_priorities {
            candidates.push(Candidate::new(priority, path, true, true));
        }
        candidates.sort_unstable_by(|a, b| {
            (a.priority, a.directory, &a.path).cmp(&(b.priority, b.directory, &b.path))
        });
        candidates.into()
    }
}

struct Heading {
    title: SharedString,
    plain_title: SharedString,
    number: Option<SharedString>,
    slug: String,
    depth: u8,
    source: Range<usize>,
}

impl Heading {
    fn outline_label(&self, heading_numbers: bool) -> SharedString {
        if heading_numbers && let Some(number) = &self.number {
            return format!("{number} {}", self.title).into();
        }
        self.title.clone()
    }
}

pub struct PreparedDocument {
    source: SharedString,
    prepared_markdown: Option<PreparedMarkdown>,
    frontmatter_title: Option<SharedString>,
    headings: Vec<Heading>,
    editor_scroll_spans: Vec<Range<usize>>,
    prose_keys: Arc<HashMap<usize, String>>,
    html_anchors: HashMap<SharedString, usize>,
    extensions: MarkdownExtensions,
    numbered_extensions: Option<MarkdownExtensions>,
    graphics: Arc<Graphics>,
    remote: Option<RemoteResources>,
}

#[derive(Clone, Copy)]
pub(crate) struct EditorScrollAnchor {
    pub(crate) source: usize,
    pub(crate) span: (usize, usize),
    block: usize,
    line: Option<usize>,
}

impl PreparedDocument {
    pub(crate) fn from_editor(source: String, remote: Option<RemoteResources>) -> Result<Self> {
        let mut document = Self::prepare(source, true)?;
        document.remote = remote;
        Ok(document)
    }

    pub(crate) fn from_source(source: String, remote: Option<RemoteResources>) -> Result<Self> {
        let mut document = Self::new(source)?;
        document.remote = remote;
        Ok(document)
    }

    pub(crate) fn has_fragment(&self, fragment: &str) -> bool {
        self.html_anchors.contains_key(fragment)
            || heading_index(&self.headings, fragment).is_some()
    }

    pub(crate) fn title(&self) -> Option<&str> {
        self.frontmatter_title.as_deref().or_else(|| {
            self.headings
                .first()
                .map(|heading| heading.title.trim())
                .filter(|title| !title.is_empty())
        })
    }

    pub fn new(source: String) -> Result<Self> {
        Self::prepare(source, false)
    }

    fn prepare(source: String, editor_preview: bool) -> Result<Self> {
        let frontmatter_title =
            crate::repository::markdown_title::extract_frontmatter_title(&source).map(Into::into);
        let ast = parse_markdown(&source)?;
        let mut headings = headings(&ast);
        heading_numbers::assign(&ast, &mut headings);
        let editor_scroll_spans = if editor_preview {
            ast.children()
                .into_iter()
                .flatten()
                .filter(|node| {
                    matches!(node, Node::Heading(_) | Node::Paragraph(_))
                        && scrollable_inline_text(node)
                })
                .filter_map(|node| {
                    node.position()
                        .map(|span| span.start.offset..span.end.offset)
                })
                .collect()
        } else {
            Vec::new()
        };
        let (extensions, graphics) =
            prepared_markdown_extensions(&ast, &source, GraphicDisplayMode::Document);
        let numbers: HashMap<_, _> = headings
            .iter()
            .filter_map(|heading| Some((heading.source.start, heading.number.clone()?)))
            .collect();
        let numbered_extensions = (!numbers.is_empty()).then(|| {
            extensions.clone().heading_prefix(move |offset, _, _| {
                Some(
                    div()
                        .debug_selector(move || format!("document-heading-number-{offset}"))
                        .child(numbers.get(&offset)?.clone()),
                )
            })
        });
        let html_anchors = html_anchors(&ast, &source);
        let prose_keys = Arc::new(document_prose_keys(&ast, &source));
        let source: SharedString = source.into();
        let prepared_markdown =
            PreparedMarkdown::from_mdast(source.clone(), ast, extensions.clone());
        Ok(Self {
            source,
            prepared_markdown: Some(prepared_markdown),
            frontmatter_title,
            headings,
            prose_keys,
            editor_scroll_spans,
            html_anchors,
            extensions,
            numbered_extensions,
            graphics,
            remote: None,
        })
    }

    fn text_view(&mut self, cx: &mut Context<TextViewState>) -> TextViewState {
        let markdown = self
            .prepared_markdown
            .take()
            .expect("a prepared document is opened once");
        TextViewState::from_prepared_markdown(markdown, cx)
    }
}

fn prepared_markdown_extensions(
    ast: &Node,
    source: &str,
    mode: GraphicDisplayMode,
) -> (MarkdownExtensions, Arc<Graphics>) {
    let mut graphics = Graphics::default();
    let mut task_cells = HashMap::new();
    visit(ast, &mut |node| {
        for kind in [
            GraphicKind::Diagram,
            GraphicKind::DisplayMath,
            GraphicKind::InlineMath,
        ] {
            if let Some(source) = kind.source(node)
                && let Some(position) = node.position()
            {
                graphics.prepare(kind, source, position.start.offset);
            }
        }
        if let Node::Table(table) = node {
            collect_task_cells(table, source, &mut task_cells);
        }
    });
    let graphics = Arc::new(graphics);
    let extensions = markdown_alerts::register(doc_graphics::extensions(graphics.clone(), mode))
        .blockquote_left_rule(markdown_alerts::RAIL_WIDTH)
        .plugin(TaskTable(task_cells));
    (extensions, graphics)
}

pub(crate) fn needs_rich_markdown_extensions(source: &str) -> bool {
    if source.contains('$') || source.contains("\\[") || source.contains("\\(") {
        return true;
    }
    if source.contains("```") && source.contains("mermaid") || source.contains("~~~") {
        return true;
    }
    if source.contains("[!NOTE]")
        || source.contains("[!TIP]")
        || source.contains("[!IMPORTANT]")
        || source.contains("[!WARNING]")
        || source.contains("[!CAUTION]")
    {
        return true;
    }
    (source.contains("[ ]") || source.contains("[x]") || source.contains("[X]"))
        && source.contains('|')
}

fn rich_hover_markdown_parts(
    source: &str,
    text: WeakEntity<TextViewState>,
) -> Option<(Node, MarkdownExtensions)> {
    if !needs_rich_markdown_extensions(source) {
        return None;
    }
    let ast = parse_markdown(source).ok()?;
    let (extensions, graphics) =
        prepared_markdown_extensions(&ast, source, GraphicDisplayMode::Hover);
    graphics.observe(move |_, cx| {
        _ = text.update(cx, |text, cx| text.invalidate_inline_layout(cx));
    });
    Some((ast, extensions))
}

pub(crate) fn hover_markdown_extensions(
    source: &str,
    text: WeakEntity<TextViewState>,
) -> MarkdownExtensions {
    rich_hover_markdown_parts(source, text)
        .map(|(_, extensions)| extensions)
        .unwrap_or_default()
}

pub(crate) fn update_panel_text_view(
    state: &mut TextViewState,
    source: impl Into<SharedString>,
    on_graphics_ready: impl Fn(&mut App) + Send + Sync + 'static,
    on_diagram_preview: Option<Arc<DiagramPreviewFn>>,
    on_diagram_context_menu: Option<Arc<DiagramContextMenuFn>>,
    cx: &mut Context<TextViewState>,
) -> MarkdownExtensions {
    let source = source.into();
    if needs_rich_markdown_extensions(source.as_ref())
        && let Ok(ast) = parse_panel_markdown(source.as_ref())
    {
        let (extensions, graphics) =
            prepared_markdown_extensions(&ast, source.as_ref(), GraphicDisplayMode::Panel);
        if let Some(preview) = on_diagram_preview {
            graphics.set_diagram_preview(preview);
        }
        if let Some(handler) = on_diagram_context_menu {
            graphics.set_diagram_context_menu(handler);
        }
        let text = cx.weak_entity();
        graphics.observe(move |_, cx| {
            _ = text.update(cx, |text, cx| text.invalidate_inline_layout(cx));
            on_graphics_ready(cx);
        });
        let prepared = PreparedMarkdown::from_mdast(source, ast, extensions.clone());
        state.set_prepared_markdown(prepared, cx);
        return extensions;
    }
    state.set_markdown_extensions(Arc::default(), cx);
    state.set_text(source.as_ref(), cx);
    MarkdownExtensions::default()
}

pub(crate) fn build_panel_text_view(
    source: impl Into<SharedString>,
    on_graphics_ready: impl Fn(&mut App) + Send + Sync + 'static,
    on_diagram_preview: Option<Arc<DiagramPreviewFn>>,
    on_diagram_context_menu: Option<Arc<DiagramContextMenuFn>>,
    cx: &mut Context<TextViewState>,
) -> (TextViewState, MarkdownExtensions) {
    let source = source.into();
    if needs_rich_markdown_extensions(source.as_ref())
        && let Ok(ast) = parse_panel_markdown(source.as_ref())
    {
        let (extensions, graphics) =
            prepared_markdown_extensions(&ast, source.as_ref(), GraphicDisplayMode::Panel);
        if let Some(preview) = on_diagram_preview {
            graphics.set_diagram_preview(preview);
        }
        if let Some(handler) = on_diagram_context_menu {
            graphics.set_diagram_context_menu(handler);
        }
        let text = cx.weak_entity();
        graphics.observe(move |_, cx| {
            _ = text.update(cx, |text, cx| text.invalidate_inline_layout(cx));
            on_graphics_ready(cx);
        });
        let prepared = PreparedMarkdown::from_mdast(source, ast, extensions.clone());
        return (
            TextViewState::from_prepared_markdown(prepared, cx),
            extensions,
        );
    }
    (
        TextViewState::markdown(source.as_ref(), cx),
        MarkdownExtensions::default(),
    )
}

fn parse_panel_markdown(source: &str) -> Result<Node> {
    let parser = markdown_alerts::parser();
    let root = parser
        .parse_mdast(source)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    if let Some(recovered) = latex_delimiters::recover(source, &root, parser) {
        return Ok(recovered);
    }
    Ok(table_math::recover_body_rows(source, root, parser))
}

// Only follow text whose display order comes directly from its source.
// In particular, a paragraph containing an image or formula can reflow after paint.
fn scrollable_inline_text(node: &Node) -> bool {
    match node {
        Node::Text(_) | Node::InlineCode(_) | Node::Break(_) => true,
        Node::Heading(_)
        | Node::Paragraph(_)
        | Node::Emphasis(_)
        | Node::Strong(_)
        | Node::Delete(_)
        | Node::Link(_)
        | Node::LinkReference(_) => node
            .children()
            .is_some_and(|children| children.iter().all(scrollable_inline_text)),
        _ => false,
    }
}

pub(crate) fn parse_markdown(source: &str) -> Result<Node> {
    let parser = markdown_alerts::parser();
    let root = parser
        .parse_mdast(source)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(table_math::recover_body_rows(source, root, parser))
}

fn headings(ast: &Node) -> Vec<Heading> {
    let mut headings = Vec::new();
    let mut used = BTreeSet::new();
    visit(ast, &mut |node| {
        let Node::Heading(heading) = node else { return };
        let Some(position) = &heading.position else {
            return;
        };
        let title: String = heading.children.iter().map(ToString::to_string).collect();
        let base = slug(&title);
        let base = if base.is_empty() {
            format!("section-{}", headings.len() + 1)
        } else {
            base
        };
        let mut slug = base.clone();
        let mut suffix = 1;
        while !used.insert(slug.clone()) {
            slug = format!("{base}-{suffix}");
            suffix += 1;
        }
        let plain_title = plain_heading_title(node);
        let title: SharedString = title.into();
        headings.push(Heading {
            plain_title: if plain_title == title.as_str() {
                title.clone()
            } else {
                plain_title.into()
            },
            title,
            number: None,
            slug,
            depth: heading.depth,
            source: position.start.offset..position.end.offset,
        });
    });
    headings
}

fn plain_heading_title(heading: &Node) -> String {
    let mut text = String::new();
    visit(heading, &mut |node| match node {
        Node::Text(node) => text.push_str(&node.value),
        Node::InlineCode(node) => text.push_str(&node.value),
        Node::InlineMath(node) => text.push_str(&node.value),
        Node::Image(node) => text.push_str(&node.alt),
        Node::ImageReference(node) => text.push_str(&node.alt),
        Node::Break(_) => text.push(' '),
        _ => {}
    });
    text.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}

fn heading_index(headings: &[Heading], fragment: &str) -> Option<usize> {
    let fragment = fragment.strip_prefix("md-").unwrap_or(fragment);
    headings
        .iter()
        .position(|heading| heading.slug == fragment)
        .or_else(|| {
            let normalized = slug(fragment);
            headings
                .iter()
                .position(|heading| heading.slug == normalized)
        })
}

fn html_anchors(ast: &Node, source: &str) -> HashMap<SharedString, usize> {
    let mut anchors = HashMap::new();
    visit(ast, &mut |node| {
        if let Node::Html(html) = node
            && let Some(position) = &html.position
        {
            let ids = gpui_base::text::html_ids(&html.value);
            if ids.is_empty() {
                return;
            }
            let raw = &source[position.start.offset..position.end.offset];
            let mut starts = vec![position.start.offset];
            starts.extend(
                raw.match_indices(['\n', '\r'])
                    .filter_map(|(offset, ending)| {
                        let next = offset + 1;
                        (ending != "\r" || !raw[next..].starts_with('\n'))
                            .then_some(position.start.offset + next)
                    }),
            );
            for (id, line) in ids {
                let offset = starts
                    .get(line - 1)
                    .copied()
                    .unwrap_or(position.start.offset);
                anchors.entry(id).or_insert(offset);
            }
        }
    });
    anchors
}

pub(crate) fn fragment_source_offset(source: &str, fragment: &str) -> Option<usize> {
    let ast = parse_markdown(source).ok()?;
    if let Some(&offset) = html_anchors(&ast, source).get(fragment) {
        return Some(offset);
    }
    let headings = headings(&ast);
    Some(headings[heading_index(&headings, fragment)?].source.start)
}

pub(crate) fn inline_link_at(source: &str, offset: usize) -> Option<(Range<usize>, String)> {
    let ast = parse_markdown(source).ok()?;
    let mut result = None;
    visit(&ast, &mut |node| {
        if let Node::Link(link) = node
            && let Some(position) = &link.position
        {
            let range = position.start.offset..position.end.offset;
            if range.contains(&offset) {
                result = Some((range, link.url.clone()));
            }
        }
    });
    result
}

pub(crate) fn preview_link_at(source: &str, offset: usize) -> Option<(Range<usize>, String)> {
    let ast = parse_markdown(source).ok()?;
    let mut candidate = None;
    let mut definitions = HashMap::new();
    visit(&ast, &mut |node| {
        let (position, target) = match node {
            Node::Definition(definition) => {
                definitions
                    .entry(definition.identifier.as_str())
                    .or_insert(definition.url.as_str());
                return;
            }
            Node::Image(image) => (image.position.as_ref(), Ok(image.url.as_str())),
            Node::Link(link) => (link.position.as_ref(), Ok(link.url.as_str())),
            Node::ImageReference(image) => {
                (image.position.as_ref(), Err(image.identifier.as_str()))
            }
            Node::LinkReference(link) => (link.position.as_ref(), Err(link.identifier.as_str())),
            _ => return,
        };
        if let Some(position) = position {
            let range = position.start.offset..position.end.offset;
            if range.contains(&offset) {
                candidate = Some((range, target));
            }
        }
    });
    let (range, target) = candidate?;
    let target = target.or_else(|identifier| definitions.get(identifier).copied().ok_or(()));
    Some((range, target.ok()?.to_owned()))
}

fn collect_task_cells(
    table: &markdown::mdast::Table,
    source: &str,
    tasks: &mut HashMap<usize, bool>,
) {
    for row in table.children.iter().skip(1) {
        let Some(Node::TableCell(cell)) = row.children().and_then(|cells| cells.first()) else {
            continue;
        };
        let [Node::Text(text)] = cell.children.as_slice() else {
            continue;
        };
        if let Some(position) = &text.position
            && let Some(raw) = source.get(position.start.offset..position.end.offset)
        {
            match raw {
                "[ ]" => {
                    tasks.insert(position.start.offset, false);
                }
                "[x]" | "[X]" => {
                    tasks.insert(position.start.offset, true);
                }
                _ => {}
            }
        }
    }
}

struct TaskTable(HashMap<usize, bool>);

impl MarkdownPlugin for TaskTable {
    fn name(&self) -> &str {
        "table-task"
    }

    fn parse(&self, node: &Node, context: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::Text(text) = node else { return None };
        let start = text.position.as_ref()?.start.offset + context.offset();
        let checked = *self.0.get(&start)?;
        Some(
            MarkdownNode::new("table-task", checked)
                .text(text.value.clone())
                .markdown(text.value.clone())
                .accessibility_label(if checked {
                    t!("docs.checked")
                } else {
                    t!("docs.unchecked")
                }),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let checked = node.data::<bool>().copied().unwrap_or(false);
        let state = if checked {
            CheckboxState::Checked
        } else {
            CheckboxState::Unchecked
        };
        let theme = cx.theme();
        let colors = CheckboxIndicatorColors {
            border: theme.muted_foreground,
            accent: theme.accent,
            mark: theme.button_primary_foreground,
        };
        let size = context.font_size();
        let baseline = CheckboxIndicator::text_baseline(window, &context.text_style().font(), size);
        Some(
            InlineElement::new(CheckboxIndicator::web(
                size,
                state,
                colors,
                false,
                if checked { 1. } else { 0. },
                None,
            ))
            .with_baseline(baseline),
        )
    }
}

fn visit<'a>(node: &'a Node, f: &mut impl FnMut(&'a Node)) {
    f(node);
    if let Some(children) = node.children() {
        for child in children {
            visit(child, f);
        }
    }
}

fn slug(value: &str) -> String {
    let mut output = String::new();
    for ch in value.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || ch == '_' {
            output.push(ch);
        } else if (ch.is_whitespace() || ch == '-') && !output.is_empty() && !output.ends_with('-')
        {
            output.push('-');
        }
    }
    output.trim_end_matches('-').to_owned()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Destination {
    Local {
        path: PathBuf,
        fragment: Option<String>,
    },
    External(Url),
}

pub(crate) fn has_windows_drive(raw: &str) -> bool {
    matches!(
        raw.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    )
}

pub(crate) fn split_path_and_line_spec(raw: &str) -> (&str, Option<u32>) {
    let path_start = if has_windows_drive(raw) { 2 } else { 0 };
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

fn valid_local_path_components(path: &Path) -> Option<PathBuf> {
    if path.to_str()?.chars().any(char::is_control) {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::Normal(name) if name != ".git" => normalized.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                }
            }
            _ => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

fn expand_tilde_path(decoded: &str) -> Option<PathBuf> {
    let rest = if decoded == "~" {
        ""
    } else if let Some(rest) = decoded.strip_prefix("~/") {
        rest
    } else if let Some(rest) = decoded.strip_prefix("~\\") {
        rest
    } else {
        return None;
    };
    let mut path = dirs::home_dir()?;
    if rest.is_empty() {
        return Some(path);
    }
    for component in Path::new(rest).components() {
        match component {
            Component::Normal(name) if name != ".git" => path.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if path.file_name().is_some() {
                    path.pop();
                }
            }
            _ => return None,
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

fn normalize_relative_path(base: PathBuf, relative: &str) -> Option<PathBuf> {
    let mut path = base;
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(name) if name != ".git" => path.push(name),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    Some(path)
}

fn is_url_like(raw: &str) -> bool {
    if has_windows_drive(raw) {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https" | "mailto" | "file")
        || raw.contains("://")
        || (!url.scheme().contains('.') && split_path_and_line_spec(raw).1.is_none())
}

fn resolve_local_candidate(
    current: &Path,
    repository: Option<&Repository>,
    decoded: &str,
    allow_local_abs_fallback: bool,
) -> Option<PathBuf> {
    let allow_local = repository.is_none_or(|repo| repo.ssh.is_none());
    if decoded.chars().any(char::is_control) {
        return None;
    }
    if decoded == "~" || decoded.starts_with("~/") || decoded.starts_with("~\\") {
        return allow_local
            .then(|| expand_tilde_path(decoded))
            .flatten()
            .and_then(|path| valid_local_path_components(&path));
    }
    if has_windows_drive(decoded) {
        return allow_local
            .then(|| valid_local_path_components(Path::new(decoded)))
            .flatten();
    }
    if decoded.contains('\\') {
        return None;
    }
    if decoded.is_empty() {
        return Some(current.to_owned());
    }
    if let Some(rooted) = decoded.strip_prefix('/') {
        if current.is_absolute() {
            return allow_local
                .then(|| valid_local_path_components(Path::new(decoded)))
                .flatten();
        }
        let repo_relative = normalize_relative_path(PathBuf::new(), rooted);
        if let Some(repo) = repository {
            if let Some(rel) = &repo_relative
                && (repo.exists(rel) || repo.children.contains_key(rel))
            {
                return Some(rel.clone());
            }
            if repo.ssh.is_none()
                && let Some(abs) = valid_local_path_components(Path::new(decoded))
                && abs.exists()
            {
                return Some(abs);
            }
            return repo_relative;
        }
        if allow_local_abs_fallback
            && let Some(abs) = valid_local_path_components(Path::new(decoded))
            && abs.exists()
        {
            return Some(abs);
        }
        return repo_relative;
    }
    let parent = current.parent()?;
    if current.is_absolute() {
        valid_local_path_components(&parent.join(decoded))
    } else {
        normalize_relative_path(parent.to_owned(), decoded)
    }
}

fn candidate_exists(repository: Option<&Repository>, path: &Path) -> bool {
    if path.is_absolute() {
        repository.is_none_or(|repo| repo.ssh.is_none()) && path.exists()
    } else {
        repository.is_some_and(|repo| repo.exists(path) || repo.children.contains_key(path))
    }
}

fn destination_inner(
    current: &Path,
    repository: Option<&Repository>,
    target: &str,
    allow_local_abs_fallback: bool,
) -> Option<Destination> {
    if target.starts_with("//") {
        return Url::parse(&format!("https:{target}"))
            .ok()
            .map(Destination::External);
    }
    if is_url_like(target) {
        let url = Url::parse(target).ok()?;
        return matches!(url.scheme(), "http" | "https" | "mailto")
            .then_some(Destination::External(url));
    }
    let (raw_path, raw_fragment) = target
        .split_once('#')
        .map_or((target, None), |(path, fragment)| (path, Some(fragment)));
    let raw_path = raw_path.split_once('?').map_or(raw_path, |(path, _)| path);
    let mut fragment = raw_fragment
        .and_then(|value| percent_decode_str(value).decode_utf8().ok())
        .filter(|value| !value.is_empty())
        .map(|value| value.into_owned());
    let decoded_full = percent_decode_str(raw_path).decode_utf8().ok()?;
    let mut path = resolve_local_candidate(
        current,
        repository,
        decoded_full.as_ref(),
        allow_local_abs_fallback,
    )?;
    if fragment.is_none()
        && let (stripped, Some(line)) = split_path_and_line_spec(raw_path)
        && let Ok(decoded_stripped) = percent_decode_str(stripped).decode_utf8()
        && let Some(candidate) = resolve_local_candidate(
            current,
            repository,
            decoded_stripped.as_ref(),
            allow_local_abs_fallback,
        )
        && !candidate_exists(repository, &path)
        && candidate_exists(repository, &candidate)
    {
        path = candidate;
        fragment = Some(format!("L{line}"));
    }
    Some(Destination::Local { path, fragment })
}

pub fn destination(current: &Path, target: &str) -> Option<Destination> {
    destination_inner(current, None, target, false)
}

fn decode_url_fragment(uri: &Url) -> Option<String> {
    uri.fragment()
        .and_then(|value| percent_decode_str(value).decode_utf8().ok())
        .filter(|value| !value.is_empty())
        .map(|value| value.into_owned())
}

fn valid_local_file_url_path(uri: &Url) -> Option<PathBuf> {
    let path = uri.to_file_path().ok()?;
    if path.to_str()?.chars().any(char::is_control)
        || path
            .components()
            .any(|component| component.as_os_str() == ".git")
    {
        return None;
    }
    Some(path)
}

fn apply_file_url_line_spec(
    repository: Option<&Repository>,
    mut path: PathBuf,
    mut fragment: Option<String>,
) -> (PathBuf, Option<String>) {
    if fragment.is_none()
        && let Some(raw) = path.to_str()
        && let (stripped, Some(line)) = split_path_and_line_spec(raw)
    {
        let candidate = PathBuf::from(stripped);
        if !candidate_exists(repository, &path) && candidate_exists(repository, &candidate) {
            path = candidate;
            fragment = Some(format!("L{line}"));
        }
    }
    (path, fragment)
}

pub fn file_url_destination(target: &str) -> Option<Destination> {
    let trimmed = target.trim();
    let uri = Url::parse(trimmed).ok()?;
    if uri.scheme() != "file" || uri.has_host() {
        return None;
    }
    let path = valid_local_file_url_path(&uri)?;
    let (path, fragment) = apply_file_url_line_spec(None, path, decode_url_fragment(&uri));
    Some(Destination::Local { path, fragment })
}

pub(crate) fn file_url_destination_for_repo(
    repository: Option<&Repository>,
    target: &str,
) -> Option<Destination> {
    let trimmed = target.trim();
    let uri = Url::parse(trimmed).ok()?;
    if uri.scheme() != "file" || uri.has_host() {
        return None;
    }
    let path = repository
        .and_then(|repo| repo.source_path(trimmed))
        .or_else(|| valid_local_file_url_path(&uri))?;
    let (path, fragment) = apply_file_url_line_spec(repository, path, decode_url_fragment(&uri));
    Some(Destination::Local { path, fragment })
}

pub fn link_destination(current: &Path, target: &str) -> Option<Destination> {
    file_url_destination(target).or_else(|| destination_inner(current, None, target, true))
}

pub(crate) fn link_destination_for_repo(
    current: &Path,
    repository: Option<&Repository>,
    target: &str,
) -> Option<Destination> {
    file_url_destination_for_repo(repository, target)
        .or_else(|| destination_inner(current, repository, target, true))
}

pub(crate) fn local_document_uri(
    from: &Path,
    repository: Option<&Repository>,
    target: &str,
) -> Option<lsp_types::Uri> {
    let Destination::Local { path, fragment } =
        link_destination_for_repo(from, repository, target)?
    else {
        return None;
    };
    let mut uri = if path.is_absolute() {
        Url::from_file_path(path).ok()?
    } else {
        let repository = repository?;
        match &repository.ssh {
            Some(_) => {
                let relative = crate::remote::RepoPath::from_local(&path).ok()?;
                let target = crate::remote::SshTarget::parse(&repository.root)
                    .ok()
                    .flatten()?;
                let root = target.path.to_str()?.trim_end_matches('/');
                Url::parse(&crate::remote::file_uri(&format!("{root}/{}", relative.as_str())).ok()?)
                    .ok()?
            }
            None => Url::from_file_path(repository.root.join(path)).ok()?,
        }
    };
    if let Some(fragment) = fragment {
        uri.set_fragment(Some(
            &percent_encoding::utf8_percent_encode(&fragment, percent_encoding::NON_ALPHANUMERIC)
                .to_string(),
        ));
    }
    uri.as_str().parse().ok()
}

pub(crate) fn line_fragment(fragment: &str) -> Option<u32> {
    let Some((start, end)) = fragment.split_once('-') else {
        return single_line_fragment(fragment);
    };
    if !start.starts_with(['L', 'l']) {
        return None;
    }
    let start = fragment_line_number(start)?;
    let end = fragment_line_number(end)?;
    (start <= end).then_some(start.checked_sub(1)?)
}

pub(crate) fn single_line_fragment(fragment: &str) -> Option<u32> {
    fragment_line_number(fragment).map(|line| line.saturating_sub(1))
}

fn fragment_line_number(fragment: &str) -> Option<u32> {
    fragment
        .strip_prefix(['L', 'l'])
        .unwrap_or(fragment)
        .parse::<u32>()
        .ok()
}

enum DocumentFragment {
    Heading(usize),
    HtmlId(String),
}

pub struct DocReader {
    typography: crate::config::Docs,
    root: PathBuf,
    pub path: PathBuf,
    document: PreparedDocument,
    displayed_images: Entity<online_images::DisplayedImages>,
    image_thumbnails: Entity<ImageThumbnails>,
    image_subscription: Subscription,
    text: Entity<TextViewState>,
    translation: Option<Arc<DocumentTranslations>>,
    search: Entity<DocumentFind>,
    vim_find_origin: Option<(String, ListOffset)>,
    workspace: WeakEntity<Workspace>,
    _subscriptions: [Subscription; 2],
    show_outline: Option<bool>,
    outline_width: Pixels,
    standalone: bool,
    editor_preview: bool,
    outline_was_visible: bool,
    outline_scroll: ScrollHandle,
    selected_heading: Option<usize>,
    body_position: Option<ListOffset>,
    fragment_jump_block: Option<usize>,
    pending_fragment: Option<(DocumentFragment, bool)>,
    pending_source_location: Option<(Range<usize>, bool)>,
    history_source_offset: Option<usize>,
    history_fragment: Option<String>,
    pending_position: Option<DocumentPosition>,
    restoring_line: bool,
    navigate_saved_position: bool,
    context_menu_target_seq: usize,
}

impl DocReader {
    pub(crate) fn document_title(&self) -> Option<&str> {
        self.document.title()
    }

    pub(crate) fn source_text(&self) -> SharedString {
        self.document.source.clone()
    }

    pub(crate) fn set_translation(
        &mut self,
        translation: Option<Arc<DocumentTranslations>>,
        cx: &mut Context<Self>,
    ) {
        if match (&self.translation, &translation) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        } {
            return;
        }
        self.translation = translation;
        self.text
            .update(cx, TextViewState::invalidate_inline_layout);
        cx.notify();
    }

    pub(crate) fn toolbar_actions(
        &self,
        reader: &Entity<Self>,
        translation: Div,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let show_outline = self.outline_visible(window);
        let path = self.path.clone();
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .child(
                icon_button("document-find", IconName::Search, t!("docs.search"))
                    .debug_selector(|| "document-find".into())
                    .selected(self.search.read(cx).is_open())
                    .toggled(self.search.read(cx).is_open())
                    .on_click({
                        let reader = reader.clone();
                        move |_, window, cx| {
                            reader.update(cx, |doc, cx| doc.toggle_find(window, cx));
                        }
                    }),
            )
            .child(translation)
            .child(
                icon_button("document-source", IconName::Pencil, t!("docs.open_source")).on_click(
                    {
                        let workspace = self.workspace.clone();
                        move |_, window, cx| {
                            _ = workspace.update(cx, |workspace, cx| {
                                workspace.open_document_source(path.clone(), window, cx);
                            });
                        }
                    },
                ),
            )
            .child(
                icon_button(
                    "document-outline-toggle",
                    IconName::List,
                    t!("docs.document_outline"),
                )
                .selected(show_outline)
                .toggled(show_outline)
                .on_click({
                    let reader = reader.clone();
                    move |_, _, cx| {
                        reader.update(cx, |doc, cx| {
                            doc.show_outline = Some(!show_outline);
                            _ = doc.workspace.update(cx, |workspace, _| {
                                workspace.outline_visibility = doc.show_outline;
                            });
                            cx.notify();
                        });
                    }
                }),
            )
    }

    fn outline_visible(&self, window: &Window) -> bool {
        self.show_outline
            .unwrap_or(self.standalone || window.viewport_size().width >= px(1000.))
            && !self.document.headings.is_empty()
    }

    fn set_outline_width(
        &mut self,
        width: Pixels,
        available: Pixels,
        cx: &mut Context<Self>,
    ) -> Pixels {
        let maximum = available * 0.45;
        self.outline_width = width.clamp(px(120.).min(maximum), maximum);
        cx.notify();
        self.outline_width
    }

    pub(crate) fn move_outline_divider(
        &mut self,
        delta: Pixels,
        available: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Pixels> {
        if !self.outline_visible(window) {
            return None;
        }
        let current = self.outline_width.min(available * 0.45);
        Some(self.set_outline_width(current - delta, available, cx))
    }

    pub(crate) fn set_outline_layout(
        &mut self,
        width: Pixels,
        visible: Option<bool>,
        standalone: bool,
    ) {
        self.outline_width = width;
        self.show_outline = visible;
        self.standalone = standalone;
    }

    pub(crate) fn set_editor_preview(&mut self, standalone: bool) {
        self.editor_preview = true;
        self.standalone = standalone;
        self.show_outline = Some(false);
    }

    #[cfg(test)]
    pub(crate) fn document_parsed(&self, cx: &App) -> bool {
        self.text.read(cx).rendered_text().source() == self.document.source.as_ref()
    }

    pub(crate) fn editor_scroll_anchor(
        &self,
        offset: usize,
        cx: &App,
    ) -> Option<EditorScrollAnchor> {
        let spans = &self.document.editor_scroll_spans;
        let span = spans.get(spans.partition_point(|span| span.end <= offset))?;
        let source = self.document.source.as_str();
        if offset < span.start
            && !source
                .get(offset..span.start)?
                .bytes()
                .all(|byte| matches!(byte, b' ' | b'\t'))
        {
            return None;
        }
        if self.pending_position.is_some()
            || self.pending_fragment.is_some()
            || self.pending_source_location.is_some()
        {
            return None;
        }
        let text = self.text.read(cx);
        let list = text.list_state();
        if list.viewport_bounds().size.height <= px(0.) {
            return None;
        }
        let block = text.block_for_source_offset(span.start)?;
        if text.source_offset_for_block(block)? != span.start {
            return None;
        }
        if offset <= span.start
            || self
                .document
                .headings
                .iter()
                .any(|heading| heading.source == *span)
        {
            return Some(EditorScrollAnchor {
                source: span.start,
                span: (span.start, span.end),
                block,
                line: None,
            });
        }

        let tail = source.get(offset..span.end)?;
        let end = tail.find('\n').unwrap_or(tail.len()) + offset;
        let range = text.rendered_text().range_for_source(offset..end)?;
        Some(EditorScrollAnchor {
            source: offset,
            span: (span.start, span.end),
            block,
            line: Some(range.start),
        })
    }

    pub(crate) fn editor_scroll_is_navigating(&self, cx: &App) -> bool {
        let text = self.text.read(cx);
        text.has_pending_reveal() || text.list_state().is_navigating()
    }

    pub(crate) fn editor_scroll_delta(
        &self,
        anchor: EditorScrollAnchor,
        fraction: f32,
        cx: &App,
    ) -> Option<Pixels> {
        let text = self.text.read(cx);
        let list = text.list_state();
        let bounds = list.bounds_for_item(anchor.block)?;
        let viewport = list.viewport_bounds();
        if !bounds.intersects(&viewport)
            || bounds.size.height <= px(0.)
            || bounds.size.height > viewport.size.height
        {
            return None;
        }
        Some(bounds.top() - viewport.top() + bounds.size.height * fraction)
    }

    pub(crate) fn apply_editor_scroll_delta(&self, delta: Pixels, cx: &mut Context<Self>) {
        let list = self.text.read(cx).list_state();
        let position = -list.scroll_px_offset_for_scrollbar().y;
        let remaining = (list.max_offset_for_scrollbar().y - position).max(px(0.));
        let delta = delta.clamp(-position.max(px(0.)), remaining);
        if delta.abs() > px(0.01) {
            list.scroll_by(delta);
            cx.notify();
        }
    }

    pub(crate) fn retarget_editor_scroll_delta(
        &self,
        delta: Pixels,
        cx: &mut Context<Self>,
    ) -> bool {
        let text = self.text.read(cx);
        let list = text.list_state();
        if text.has_pending_reveal() {
            return false;
        }
        let destination = list.navigation_scroll_top();
        let Some(bounds) = list.bounds_for_item(destination.item_ix) else {
            return false;
        };
        let target = delta - list.scroll_px_offset_for_scrollbar().y;
        if target < px(0.) || target > list.max_offset_for_scrollbar().y {
            return false;
        }
        let previous = bounds.top() - list.viewport_bounds().top() + destination.offset_in_item;
        let change = delta - previous;
        if change.abs() > px(0.5) {
            list.navigate_by(change);
            cx.notify();
        }
        true
    }

    pub(crate) fn apply_editor_scroll_anchor(
        &self,
        anchor: EditorScrollAnchor,
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        self.text.update(cx, |text, cx| {
            let line = if animate && anchor.line.is_none() {
                text.rendered_text()
                    .range_for_source(anchor.span.0..anchor.span.1)
                    .map(|range| range.start)
            } else {
                anchor.line
            };
            if let Some(line) = line {
                _ = text.scroll_to_range(line..line, Some(px(0.)), animate, cx);
            } else {
                let position = ListOffset {
                    item_ix: anchor.block,
                    offset_in_item: px(0.),
                };
                if text.has_pending_reveal() || text.list_state().logical_scroll_top() != position {
                    text.cancel_scroll_navigation();
                    text.scroll_to_block(position, animate);
                    cx.notify();
                }
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn editor_scroll_pixels(&self, cx: &App) -> Pixels {
        -self
            .text
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y
    }

    #[cfg(test)]
    pub(crate) fn editor_scroll_destination(&self, cx: &App) -> Option<usize> {
        let text = self.text.read(cx);
        let list = text.list_state();
        list.is_navigating()
            .then(|| text.source_offset_for_block(list.navigation_scroll_top().item_ix))
            .flatten()
    }

    pub(crate) fn cancel_editor_scroll_navigation(&self, cx: &mut Context<Self>) {
        self.text
            .update(cx, |text, _| text.cancel_scroll_navigation());
    }

    pub(crate) fn cancel_editor_scroll_follow(&mut self, cx: &mut Context<Self>) {
        self.restore_position(None);
        self.cancel_editor_scroll_navigation(cx);
    }

    pub(crate) fn inherit_document(
        &mut self,
        previous: &Entity<Self>,
        remap: impl Fn(usize) -> (usize, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = previous.read(cx);
        let text = self.text.read(cx);
        let position = previous
            .session_position(cx)
            .or(previous.pending_position)
            .map(|mut position| {
                if let Some(offset) = position.source_offset {
                    let (offset, deleted) = remap(offset);
                    position.source_offset = Some(offset);
                    if deleted {
                        let preceding = text.block_for_source_offset(offset);
                        let next = preceding.map_or(0, |block| block + 1);
                        if preceding
                            .is_none_or(|block| text.source_offset_for_block(block) != Some(offset))
                            && let Some(start) = (next..text.list_state().item_count())
                                .find_map(|block| text.source_offset_for_block(block))
                        {
                            position.source_offset = Some(start);
                        }
                        position.inset = 0.;
                    }
                }
                position.line = position.line.and_then(|mut line| {
                    let (offset, deleted) = remap(line.source_offset);
                    line.source_offset = offset;
                    (!deleted).then_some(line)
                });
                position
            });
        let focused = previous.text.read(cx).focus_handle().is_focused(window);
        let display = previous.displayed_images.clone();
        self.image_thumbnails = previous.image_thumbnails.clone();
        self.document
            .graphics
            .reuse_ready(&previous.document.graphics, |offset| {
                let (offset, deleted) = remap(offset);
                (!deleted).then_some(offset)
            });
        display.update(cx, |display, _| display.clear_block_tracking());
        self.image_subscription = cx.observe(&display, Self::refresh_image_layout);
        self.displayed_images = display;

        if let Some(position) = position {
            // Seed the initial layout at the old block before restoring the exact line.
            self.text.update(cx, |text, _| {
                let item_ix = position
                    .source_offset
                    .and_then(|offset| text.block_for_source_offset(offset))
                    .unwrap_or(position.block);
                text.scroll_to_block(
                    ListOffset {
                        item_ix,
                        offset_in_item: px(position.inset),
                    },
                    false,
                );
            });
            self.restore_position(Some(position));
        }
        if focused {
            self.focus_content(window, cx);
        }
    }

    fn follow_preview_link(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Destination::Local {
            path,
            fragment: Some(fragment),
        }) = link_destination(&self.path, target)
            && path == self.path
        {
            if !self.jump_to_fragment_with_motion(&fragment, true, cx) {
                _ = self.workspace.update(cx, |workspace, cx| {
                    workspace.preview_fragment_missing(&fragment, window, cx);
                });
            }
            return;
        }
        let workspace = self.workspace.clone();
        let path = self.path.clone();
        let target = target.to_owned();
        window.defer(cx, move |window, cx| {
            _ = workspace.update(cx, |workspace, cx| {
                workspace.follow_editor_preview_link(&path, &path, &target, window, cx);
            });
        });
    }

    pub(crate) fn refresh_language(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }

    pub fn new(
        root: PathBuf,
        path: PathBuf,
        mut document: PreparedDocument,
        fragment: Option<String>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = cx.new(|cx| {
            document
                .text_view(cx)
                .scrollable(true)
                .scrollable_content_width(px(860.), rems(1.25))
                .adaptive_markdown_tables()
                .track_viewport_line()
        });
        text.read(cx).list_state().set_pixel_aligned_scroll(true);
        text.read(cx).list_state().set_scroll_past_end(true);
        text.update(cx, |state, _| {
            state.set_search_compiler(crate::workspace::find::compile);
        });
        let search = DocumentFind::for_document(text.clone(), window, cx);
        let text_subscription = cx.observe(&text, |this: &mut Self, _, cx| this.reveal_pending(cx));
        let search_subscription = cx.observe(&search, |this: &mut Self, search, cx| {
            let search = search.read(cx);
            if !search.is_open() {
                this.vim_find_origin = None;
            }
            if search.has_matches() {
                this.fragment_jump_block = None;
            }
            cx.notify();
        });
        let displayed_images = online_images::DisplayedImages::new(cx);
        let image_subscription = cx.observe(&displayed_images, Self::refresh_image_layout);
        let reader = cx.weak_entity();
        document.graphics.observe(move |offsets, cx| {
            _ = reader.update(cx, |reader, cx| reader.refresh_graphic_layout(offsets, cx));
        });
        if workspace.upgrade().is_some() {
            let preview_ws = workspace.clone();
            document.graphics.set_diagram_preview(Arc::new(
                move |source, title, copy, window, cx| {
                    let copy = copy.map(|copy| crate::image_viewer::PreviewCopy {
                        svg: copy.svg,
                        mermaid_source: Some(copy.source),
                    });
                    _ = preview_ws.update(cx, |workspace, cx| {
                        workspace.open_image_preview(source, title, copy, window, cx);
                    });
                },
            ));
        }
        let diagram_menu_reader = cx.weak_entity();
        document.graphics.set_diagram_context_menu(Arc::new(
            move |request, position, window, cx| {
                context_menu::show(
                    diagram_menu_reader.clone(),
                    context_menu::Target {
                        diagram: Some(request),
                        ..Default::default()
                    },
                    position,
                    window,
                    cx,
                );
            },
        ));
        let mut reader = Self {
            typography: crate::config::Docs::default(),
            root,
            path,
            document,
            displayed_images,
            image_thumbnails: ImageThumbnails::new(cx),
            image_subscription,
            text,
            translation: None,
            search,
            vim_find_origin: None,
            workspace,
            _subscriptions: [text_subscription, search_subscription],
            show_outline: None,
            outline_width: px(195.),
            standalone: false,
            editor_preview: false,
            outline_was_visible: false,
            outline_scroll: ScrollHandle::new(),
            selected_heading: None,
            body_position: None,
            fragment_jump_block: None,
            pending_fragment: None,
            pending_source_location: None,
            history_source_offset: None,
            history_fragment: None,
            pending_position: None,
            restoring_line: false,
            navigate_saved_position: false,
            context_menu_target_seq: 0,
        };
        if let Some(fragment) = fragment {
            reader.jump_to_fragment_with_motion(&fragment, false, cx);
        }
        reader
    }

    pub(crate) fn release_online_images(&mut self, cx: &mut Context<Self>) {
        self.pause_ssh_images(true, cx);
        self.text
            .update(cx, |text, _| text.cancel_scroll_navigation());
        self.displayed_images = online_images::DisplayedImages::new(cx);
        self.image_subscription = cx.observe(&self.displayed_images, Self::refresh_image_layout);
        self.image_thumbnails = ImageThumbnails::new(cx);
        cx.notify();
    }

    pub(crate) fn pause_ssh_images(&self, pause: bool, cx: &App) {
        self.displayed_images.read(cx).pause_ssh(pause);
    }

    fn refresh_image_layout(
        &mut self,
        display: Entity<online_images::DisplayedImages>,
        cx: &mut Context<Self>,
    ) {
        let blocks = display.update(cx, |images, _| images.take_changed_blocks());
        self.refresh_inline_resources(blocks, cx);
    }

    pub(crate) fn refresh_graphic_layout(&mut self, offsets: &[usize], cx: &mut Context<Self>) {
        let text = self.text.read(cx);
        let blocks = offsets
            .iter()
            .filter_map(|offset| text.block_for_source_offset(*offset))
            .collect();
        self.refresh_inline_resources(blocks, cx);
    }

    fn refresh_inline_resources(&mut self, blocks: HashSet<usize>, cx: &mut Context<Self>) {
        if blocks.is_empty() {
            return;
        }
        let text = self.text.read(cx);
        let top = text.list_state().logical_scroll_top();
        let position = if blocks.contains(&top.item_ix)
            && self.fragment_jump_block.is_none()
            && !text.has_pending_reveal()
        {
            self.session_position(cx)
        } else {
            None
        };
        if let Some(position) = position.filter(|position| position.line.is_some()) {
            self.restore_position(Some(position));
        }
        self.text
            .update(cx, |text, cx| text.invalidate_inline_blocks(blocks, cx));
        cx.notify();
    }

    pub(crate) fn history_location(&self, cx: &App) -> DocumentLocation {
        DocumentLocation {
            position: self.pending_position.or_else(|| {
                if self.fragment_jump_block.is_some() {
                    return None;
                }
                let text = self.text.read(cx);
                if !text.has_pending_reveal()
                    && let Some(position) = self.session_position(cx)
                {
                    return Some(position);
                }
                self.history_source_offset.map(|offset| DocumentPosition {
                    source_offset: Some(offset),
                    block: text.block_for_source_offset(offset).unwrap_or_default(),
                    inset: 0.,
                    line: Some(DocumentLinePosition {
                        source_offset: offset,
                        viewport_inset: 0.,
                    }),
                })
            }),
            fragment: self.history_fragment.clone(),
        }
    }

    pub(crate) fn replay_history_location(
        &mut self,
        location: DocumentLocation,
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        self.pending_source_location = None;
        self.history_source_offset = None;
        if let Some(position) = location.position {
            self.pending_fragment = None;
            self.history_fragment = location.fragment;
            self.restore_position(Some(position));
            self.navigate_saved_position = animate;
        } else if !location
            .fragment
            .as_deref()
            .is_some_and(|fragment| self.jump_to_fragment_with_motion(fragment, animate, cx))
        {
            self.pending_fragment = None;
            self.history_fragment = None;
            self.restore_position(Some(DocumentPosition {
                source_offset: None,
                block: 0,
                inset: 0.,
                line: None,
            }));
            self.navigate_saved_position = animate;
        }
        cx.notify();
    }

    pub(crate) fn focus_content(&self, window: &mut Window, cx: &mut App) {
        self.text.read(cx).focus_handle().clone().focus(window, cx);
    }

    pub(crate) fn content_focused(&self, window: &Window, cx: &App) -> bool {
        self.text.read(cx).focus_handle().is_focused(window)
    }

    fn scroll_or_jump(&mut self, key: char, cx: &mut Context<Self>) -> bool {
        match key {
            'j' | 'k' => {
                let direction = if key == 'j' { 1. } else { -1. };
                let list = self.text.read(cx).list_state();
                list.navigate_by(px(self.typography.body_font_size as f32
                    * 1.72
                    * 3.
                    * direction));
                cx.notify();
            }
            'h' | 'l' => {
                let position = self.selected_heading;
                let index = if key == 'h' {
                    position.and_then(|index| index.checked_sub(1))
                } else {
                    let text = self.text.read(cx);
                    let before_first = self.document.headings.first().is_some_and(|heading| {
                        text.block_for_source_offset(heading.source.start)
                            .is_some_and(|first| {
                                text.list_state().logical_scroll_top().item_ix < first
                            })
                    });
                    Some(if before_first {
                        0
                    } else {
                        position.map_or(0, |index| index + 1)
                    })
                };
                if let Some(index) = index.filter(|index| *index < self.document.headings.len()) {
                    self.jump_to_heading(index, true, cx);
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn vim_key(
        &mut self,
        stroke: &Keystroke,
        key: Option<char>,
        top: bool,
        modal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if top {
            self.text
                .read(cx)
                .list_state()
                .navigate_to(ListOffset::default());
        } else if stroke.modifiers
            == (Modifiers {
                control: true,
                ..Default::default()
            })
            && matches!(stroke.key.as_str(), "d" | "u" | "f" | "b")
        {
            let list = self.text.read(cx).list_state();
            let direction = match stroke.key.as_str() {
                "d" => 0.5,
                "u" => -0.5,
                "f" => 0.9,
                _ => -0.9,
            };
            list.navigate_by(list.viewport_bounds().size.height * direction);
        } else {
            match key {
                Some('G') => {
                    let list = self.text.read(cx).list_state();
                    list.navigate_to(ListOffset {
                        item_ix: list.item_count(),
                        offset_in_item: px(0.),
                    });
                }
                Some('/' | '?') => {
                    if modal {
                        let query = self.search.read(cx).retained_query().to_owned();
                        let top = self.text.read(cx).list_state().logical_scroll_top();
                        self.vim_find_origin = Some((query, top));
                    }
                    self.find(window, cx);
                }
                Some('n' | 'N') => self.step_find_match(key == Some('N'), cx),
                Some(key) => return self.scroll_or_jump(key, cx),
                None => return false,
            }
        }
        cx.notify();
        true
    }

    pub(crate) fn step_find_match(&mut self, previous: bool, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.step(previous, cx));
    }

    pub(crate) fn session_position(&self, cx: &App) -> Option<DocumentPosition> {
        if self.pending_position.is_some()
            || self.pending_fragment.is_some()
            || self.pending_source_location.is_some()
        {
            return None;
        }
        let text = self.text.read(cx);
        let list = text.list_state();
        if list.item_count() == 0 || list.is_navigating() {
            return None;
        }
        let top = list.logical_scroll_top();
        Some(DocumentPosition {
            source_offset: text.source_offset_for_block(top.item_ix),
            block: top.item_ix,
            inset: top.offset_in_item.max(px(0.)).into(),
            line: text
                .viewport_line()
                .map(|(source_offset, inset)| DocumentLinePosition {
                    source_offset,
                    viewport_inset: inset.into(),
                }),
        })
    }

    pub(crate) fn restore_position(&mut self, position: Option<DocumentPosition>) {
        if position.is_some() {
            self.fragment_jump_block = None;
        }
        self.pending_position = position;
        self.restoring_line = false;
        self.navigate_saved_position = false;
    }

    fn apply_saved_position(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx);
        let list = text.list_state();
        if text.rendered_text().source() != self.document.source.as_ref() {
            return;
        }
        let Some(position) = self.pending_position else {
            return;
        };
        if self.restoring_line {
            if !text.has_pending_reveal() && !list.is_navigating() {
                self.restore_position(None);
            }
            cx.notify();
            return;
        }
        let block = position
            .source_offset
            .and_then(|offset| text.block_for_source_offset(offset))
            .unwrap_or(position.block);
        let anchor = ListOffset {
            item_ix: block,
            offset_in_item: px(position.inset),
        };
        let animate = self.navigate_saved_position
            && cx.smooth_scrolling()
            && !cx.reduce_motion()
            && list.viewport_bounds().size.height > px(0.);
        if let Some(line) = position.line {
            let rendered = text.rendered_text();
            let offset = line.source_offset;
            if let Some(character) = rendered
                .source()
                .get(offset..)
                .and_then(|rest| rest.chars().next())
                && let Some(range) =
                    rendered.range_for_source(offset..offset + character.len_utf8())
            {
                self.restoring_line = self.text.update(cx, |text, cx| {
                    text.scroll_to_range(range, Some(px(line.viewport_inset)), animate, cx)
                        .is_ok()
                });
            }
        }
        if !self.restoring_line {
            self.text.update(cx, |text, cx| {
                text.scroll_to_block(anchor, animate);
                cx.notify();
            });
            if animate {
                self.restoring_line = true;
            } else {
                self.pending_position = None;
            }
        }
        cx.notify();
    }

    pub(crate) fn set_typography(
        &mut self,
        typography: crate::config::Docs,
        cx: &mut Context<Self>,
    ) {
        if self.typography != typography {
            if self.fragment_jump_block.is_none()
                && let Some(position) = self.session_position(cx)
            {
                self.restore_position(Some(position));
            }
            self.typography = typography;
        }
        cx.notify();
    }

    pub(crate) fn finish_vim_find(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((query, top)) = &self.vim_find_origin else {
            return false;
        };
        let restore = (!commit).then_some(query.as_str());
        if !self.search.update(cx, |search, cx| {
            search.finish_modal_find(restore, window, cx)
        }) {
            return false;
        }
        if !commit {
            self.text.update(cx, |text, _| {
                text.cancel_scroll_navigation();
                text.list_state().scroll_to(*top);
            });
        }
        self.vim_find_origin = None;
        cx.notify();
        true
    }

    pub(crate) fn set_find_history(
        &mut self,
        history: std::rc::Rc<
            dyn gpui_component::input::SearchHistory<gpui_component::input::FindHistoryEntry>,
        >,
        cx: &mut Context<Self>,
    ) {
        self.search
            .update(cx, |search, _| search.set_history(history));
    }

    pub fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.toggle(window, cx));
    }

    pub(crate) fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.read(cx);
        let query = if text.focus_handle().contains_focused(window, cx) {
            text.selected_text()
        } else {
            String::new()
        };
        let search = self.search.read(cx);
        if query.is_empty() && search.is_open() {
            search.focus_handle(cx).focus(window, cx);
            window.dispatch_action(Box::new(SelectAll), cx);
        } else {
            self.search
                .update(cx, |search, cx| search.open_with_query(&query, window, cx));
        }
    }

    pub(crate) fn locate_source(
        &mut self,
        range: Range<usize>,
        fingerprint: [u8; 32],
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        let source = self.document.source.as_str();
        let normalized = source.replace("\r\n", "\n");
        if crate::locator::fingerprint(&normalized) != fingerprint {
            return;
        }
        let to_source_offset = |offset| {
            let mut relative = 0;
            for (index, byte) in source.bytes().enumerate() {
                if byte == b'\r' && source.as_bytes().get(index + 1) == Some(&b'\n') {
                    continue;
                }
                if relative == offset {
                    return index;
                }
                relative += 1;
            }
            source.len()
        };
        let source = to_source_offset(range.start)..to_source_offset(range.end);
        self.restore_position(None);
        self.history_fragment = None;
        self.history_source_offset = Some(source.start);
        self.fragment_jump_block = None;
        self.pending_fragment = None;
        self.pending_source_location = Some((source, animate));
        self.reveal_pending(cx);
    }

    fn reveal_source_range(&mut self, source: Range<usize>, animate: bool, cx: &mut Context<Self>) {
        let accent = cx.theme().accent.alpha(0.48);
        self.text.update(cx, |text, cx| {
            let rendered = text.rendered_text();
            if source.is_empty() {
                let start = source.start;
                let end = rendered.source()[start..]
                    .chars()
                    .next()
                    .map_or(start, |character| start + character.len_utf8());
                let range = rendered.range_for_source(start..end).or_else(|| {
                    let line_start = rendered.source()[..start]
                        .rfind('\n')
                        .map_or(0, |newline| newline + 1);
                    let line_end = rendered.source()[start..]
                        .find('\n')
                        .map_or(rendered.source().len(), |newline| start + newline);
                    rendered.range_for_source(line_start..line_end)
                });
                if let Some(range) = range {
                    _ = text.scroll_to_range(range.start..range.start, None, animate, cx);
                }
            } else if let Some(range) = rendered.range_for_source(source) {
                _ = text.set_range_highlights([RangeHighlight::new(range.clone(), accent)], cx);
                _ = text.scroll_to_range(range, None, animate, cx);
            }
        });
    }

    pub fn jump_to_fragment(&mut self, fragment: &str, cx: &mut Context<Self>) -> bool {
        self.jump_to_fragment_with_motion(fragment, true, cx)
    }

    pub(crate) fn jump_to_fragment_with_motion(
        &mut self,
        fragment: &str,
        animate: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.document.html_anchors.contains_key(fragment) {
            self.start_fragment_jump(DocumentFragment::HtmlId(fragment.to_owned()), animate, cx);
            true
        } else if let Some(index) = heading_index(&self.document.headings, fragment) {
            self.jump_to_heading(index, animate, cx);
            true
        } else {
            false
        }
    }

    fn jump_to_heading(&mut self, index: usize, animate: bool, cx: &mut Context<Self>) {
        self.select_heading(index);
        self.start_fragment_jump(DocumentFragment::Heading(index), animate, cx);
    }

    fn start_fragment_jump(
        &mut self,
        fragment: DocumentFragment,
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        self.restore_position(None);
        self.fragment_jump_block = None;
        self.pending_source_location = None;
        self.history_fragment = Some(match &fragment {
            DocumentFragment::Heading(index) => self.document.headings[*index].slug.clone(),
            DocumentFragment::HtmlId(id) => id.clone(),
        });
        self.pending_fragment = Some((fragment, animate));
        self.reveal_pending(cx);
        cx.notify();
    }

    fn reveal_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending_fragment.is_none() && self.pending_source_location.is_none() {
            return;
        }
        let text = self.text.read(cx);
        let rendered = text.rendered_text();
        if rendered.source() != self.document.source.as_ref() {
            return;
        }
        let Some((fragment, animate)) = self.pending_fragment.take() else {
            if let Some((source, animate)) = self.pending_source_location.take() {
                self.reveal_source_range(source, animate, cx);
            }
            return;
        };
        match fragment {
            DocumentFragment::Heading(index) => {
                let source = self.document.headings[index].source.clone();
                if let Some(range) = rendered.range_for_source(source.clone()) {
                    self.fragment_jump_block = text.block_for_source_offset(source.start);
                    self.text.update(cx, |text, cx| {
                        _ = text.scroll_to_range(
                            range.start..range.start,
                            Some(px(12.)),
                            animate,
                            cx,
                        );
                    });
                }
            }
            DocumentFragment::HtmlId(id) => {
                let source = self.document.html_anchors[id.as_str()];
                let heading = self
                    .document
                    .headings
                    .partition_point(|heading| heading.source.start <= source)
                    .saturating_sub(1);
                let block = self.text.update(cx, |text, cx| {
                    text.scroll_to_html_id(&id, px(12.), animate, cx)
                        .or_else(|| {
                            let block = text.block_for_source_offset(source)?;
                            text.scroll_to_block(
                                ListOffset {
                                    item_ix: block,
                                    offset_in_item: px(0.),
                                },
                                animate,
                            );
                            cx.notify();
                            Some(block)
                        })
                });
                if !self.document.headings.is_empty() {
                    self.select_heading(heading);
                    self.fragment_jump_block = block;
                }
            }
        }
    }

    fn select_heading(&mut self, index: usize) {
        self.selected_heading = Some(index);
        self.reveal_outline_heading(index);
    }

    fn reveal_outline_heading(&self, index: usize) {
        let scroll = &self.outline_scroll;
        let viewport = scroll.bounds();
        let Some(row) = scroll.bounds_for_item(index) else {
            return;
        };
        let first = scroll
            .bounds_for_item(index.saturating_sub(2))
            .unwrap_or(row);
        let last = scroll
            .bounds_for_item((index + 2).min(self.document.headings.len() - 1))
            .unwrap_or(row);
        let top = row.top() - viewport.top();
        scroll_row_with_context(
            scroll,
            top..top + row.size.height,
            viewport.size.height,
            scroll.max_offset().y,
            px(0.),
            (row.top() - first.top(), last.bottom() - row.bottom()),
        );
    }

    fn sync_outline(&mut self, cx: &mut Context<Self>) {
        if self.pending_fragment.is_some() || self.pending_position.is_some() {
            return;
        }
        let text = self.text.read(cx);
        let list = text.list_state();
        let top = list.logical_scroll_top();
        if list.is_navigating() || list.item_count() == 0 || self.document.headings.is_empty() {
            return;
        }
        let previous = self.body_position.replace(top);
        // An explicit reveal can place a heading anywhere within the visible page.
        // Keep the clicked heading until the reader moves away from that position.
        if let Some(target) = self.fragment_jump_block.take() {
            if list
                .bounds_for_item(target)
                .is_some_and(|bounds| list.viewport_bounds().intersects(&bounds))
            {
                return;
            }
            if text.has_pending_reveal() {
                self.fragment_jump_block = Some(target);
                return;
            }
        }
        if previous == Some(top) {
            return;
        }
        let reading_line = list.viewport_bounds().top() + px(16.);
        let mut block = top.item_ix;
        while list
            .bounds_for_item(block + 1)
            .is_some_and(|bounds| bounds.top() <= reading_line)
        {
            block += 1;
        }
        let source = (0..=block)
            .rev()
            .find_map(|ix| text.source_offset_for_block(ix))
            .unwrap_or_default();
        let index = self
            .document
            .headings
            .partition_point(|heading| heading.source.start <= source)
            .saturating_sub(1);
        if self.selected_heading != Some(index) {
            self.select_heading(index);
            cx.notify();
        }
    }

    fn outline(&self, cx: &Context<Self>, colors: Palette) -> impl IntoElement {
        let reader = cx.entity().downgrade();
        let headings = self
            .document
            .headings
            .iter()
            .enumerate()
            .map(|(index, heading)| {
                let heading_source = heading.source.start;
                let reader = reader.clone();
                div()
                    .id(("heading", index))
                    .debug_selector(move || format!("document-heading-{index}"))
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .pl(px(8. + 8. * f32::from(heading.depth.saturating_sub(2))))
                    .text_size(px(12.))
                    .line_height(relative(1.45))
                    .text_color(colors.muted)
                    .rounded_md()
                    .when(self.selected_heading == Some(index), |el| {
                        el.text_color(colors.accent).bg(colors.accent.opacity(0.12))
                    })
                    .cursor_pointer()
                    .hover(|el| el.bg(colors.hover))
                    .on_mouse_up(MouseButton::Right, move |event, window, cx| {
                        cx.stop_propagation();
                        context_menu::show(
                            reader.clone(),
                            context_menu::Target {
                                heading_source: Some(heading_source),
                                ..Default::default()
                            },
                            event.position,
                            window,
                            cx,
                        );
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let workspace = this.workspace.clone();
                        if workspace.upgrade().is_some() {
                            let path = this.path.clone();
                            let slug = this.document.headings[index].slug.clone();
                            window.defer(cx, move |window, cx| {
                                _ = workspace.update(cx, |workspace, cx| {
                                    workspace.navigate_document(path, Some(slug), window, cx);
                                });
                            });
                        } else {
                            this.jump_to_heading(index, true, cx);
                        }
                    }))
                    .child(heading.outline_label(self.typography.heading_numbers))
            });
        v_flex()
            .id("document-outline")
            .h_full()
            .min_h_0()
            .relative()
            .w(self.outline_width)
            .max_w(relative(0.45))
            .flex_shrink_0()
            .pl_2()
            .pt_3()
            .child(panel_resize(
                "document-outline-resize",
                gpui_component::resizable::HandleEdge::Leading,
                px(0.),
            ))
            .child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .pb_2()
                    .text_size(px(12.))
                    .font_semibold()
                    .text_color(colors.muted)
                    .child(t!("docs.outline")),
            )
            .child(
                v_flex()
                    .id("document-outline-list")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pr_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.outline_scroll)
                    .scrollbar_overlay(pane_scrollbar(&self.outline_scroll))
                    .children(headings),
            )
    }
}

impl Render for DocReader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_position.is_some() && !self.restoring_line {
            self.apply_saved_position(cx);
        }
        if self.pending_position.is_some() {
            cx.on_next_frame(window, |this, _, cx| this.apply_saved_position(cx));
        }
        let theme = cx.theme();
        let colors = Palette::for_mode(theme.mode);
        let DocumentMarkdownStyle {
            style,
            base_style: _,
            inline_code_style: inline_code,
            body_foreground,
            quote_border,
        } = document_markdown_style(
            px(self.typography.body_font_size as f32),
            px(self.typography.code_block_font_size as f32),
            rems(0.9),
            false,
            cx,
        );
        let translation_foreground = body_foreground.mix_oklab(colors.muted, 0.8);
        let reader = cx.weak_entity();
        let images = self.images();
        let code_languages = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).document_repository())
            .map_or_else(
                || crate::language::resources::LanguageResources::installed().code_languages(),
                |repo| repo.language_resources().code_languages(),
            );
        let follow_link = {
            let reader = reader.clone();
            let workspace = self.workspace.clone();
            let path = self.path.clone();
            let editor_preview = self.editor_preview;
            move |target: &SharedString, event: &ClickEvent, window: &mut Window, cx: &mut App| {
                if event.is_right_click() {
                    context_menu::show(
                        reader.clone(),
                        context_menu::Target {
                            link: Some(target.clone()),
                            ..Default::default()
                        },
                        event.position(),
                        window,
                        cx,
                    );
                    return;
                }
                if matches!(event, ClickEvent::Mouse(click) if matches!(click.up.button, MouseButton::Navigate(_)))
                {
                    return;
                }
                let target = target.clone();
                let reader = reader.clone();
                let workspace = workspace.clone();
                let path = path.clone();
                window.defer(cx, move |window, cx| {
                    if editor_preview {
                        _ = reader.update(cx, |reader, cx| {
                            reader.follow_preview_link(&target, window, cx);
                        });
                    } else {
                        _ = workspace.update(cx, |workspace, cx| {
                            workspace.follow_document_link(&path, &target, window, cx);
                        });
                    }
                });
            }
        };
        let mut extensions = if self.typography.heading_numbers {
            self.document.numbered_extensions.as_ref()
        } else {
            None
        }
        .unwrap_or(&self.document.extensions)
        .clone()
        .heading_context_menu({
            let reader = reader.clone();
            move |offset, link, image, position, window, cx| {
                context_menu::show(
                    reader.clone(),
                    context_menu::Target {
                        link: link.cloned(),
                        image: image.cloned(),
                        heading_source: Some(offset),
                        diagram: None,
                    },
                    position,
                    window,
                    cx,
                );
            }
        });
        if let Some(translations) = &self.translation {
            let translations = translations.clone();
            let prose = self.document.prose_keys.clone();
            let follow_link = follow_link.clone();
            let typography = self.typography.body_font_size;
            let style = style.clone();
            let inline_code = inline_code.clone();
            extensions = extensions.prose_suffix(move |offset, _, _| {
                let markdown = translations.get(prose.get(&offset)?)?;
                Some(
                    div()
                        .pt(rems(0.25))
                        .min_w_0()
                        .debug_selector(move || format!("document-translated-prose:{offset}"))
                        .child(
                            TextView::markdown(("document-translation", offset), markdown.clone())
                                .style(style.clone())
                                .text_color(translation_foreground)
                                .text_size(px(typography as f32))
                                .font_weight(FontWeight::NORMAL)
                                .line_height(relative(1.72))
                                .inline_code_style(inline_code.clone())
                                .on_link_click(follow_link.clone()),
                        ),
                )
            });
        }
        let link_source = link_preview::LinkPreviewSource {
            path: self.path.clone(),
            repository: self
                .workspace
                .upgrade()
                .and_then(|workspace| workspace.read(cx).document_repository()),
            workspace: self.workspace.clone(),
            editor_preview: self.editor_preview,
            agent_link: false,
        };
        let link_path = self.path.clone();
        let link_repo = link_source.repository.clone();
        let link_text = self.document.source.clone();
        let body = TextView::new(&self.text)
            .code_languages(code_languages)
            .scrollable(true)
            .wheel_line_height(px(30.))
            .style(style)
            .inline_code_style(inline_code)
            .blockquote_style(StyleRefinement::default().border_color(quote_border))
            .text_size(px(self.typography.body_font_size as f32))
            .line_height(relative(1.72))
            .text_color(body_foreground)
            .flex_1()
            .h_full()
            .min_h_0()
            .w_full()
            .markdown_extensions(extensions)
            .image_source_with_block({
                let images = images.clone();
                let thumbnails = self.image_thumbnails.clone();
                move |uri, block| {
                    images
                        .source(uri, block)
                        .map(|source| source.fit_to_display(&thumbnails))
                        .unwrap_or_else(|| {
                            ImageSource::Custom(Arc::new(|_, _| {
                                Some(Err(
                                    anyhow::anyhow!("Unsupported document image source").into()
                                ))
                            }))
                        })
                }
            })
            .on_image_click({
                let reader = reader.clone();
                move |uri, _, window, cx| {
                    _ = reader.update(cx, |reader, cx| reader.preview_image(uri, window, cx));
                }
            })
            .on_image_context_menu({
                let reader = reader.clone();
                move |uri, link, event, window, cx| {
                    context_menu::show(
                        reader.clone(),
                        context_menu::Target {
                            link: link.cloned(),
                            image: Some(uri.clone()),
                            ..Default::default()
                        },
                        event.position(),
                        window,
                        cx,
                    );
                }
            })
            .interactive_link_tooltip(
                move |target, window, cx| {
                    link_source.tooltip(target, link_text.clone(), window, cx)
                },
                move |target| {
                    matches!(
                        link_destination_for_repo(&link_path, link_repo.as_deref(), target),
                        Some(Destination::Local { .. })
                    )
                },
            )
            .on_link_click(follow_link)
            .code_block_actions(|code, _, cx| {
                code_block_overlay(
                    code.lang().filter(|l| !l.is_empty()),
                    code.code(),
                    "docs-code-lang",
                    "docs-copy-code",
                    true,
                    cx,
                )
            });
        let show_outline = self.outline_visible(window);
        if show_outline && !self.outline_was_visible {
            // The scroll handle learns the viewport bounds on the first layout.
            cx.on_next_frame(window, |this, window, cx| {
                if this.outline_visible(window)
                    && let Some(index) = this.selected_heading
                {
                    this.reveal_outline_heading(index);
                    cx.notify();
                }
            });
        }
        self.outline_was_visible = show_outline;
        let list = self.text.read(cx).list_state().clone();
        let body = div()
            .relative()
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .when(colors.bg.is_opaque(), |viewport| {
                viewport
                    .partial_scroll(move |_| list.painted_scroll_offset())
                    .child(scroll_viewport_background(colors.bg))
            })
            .child(body)
            .on_mouse_up(MouseButton::Right, {
                let reader = reader.clone();
                move |event, window, cx| {
                    context_menu::show(
                        reader.clone(),
                        context_menu::Target::default(),
                        event.position,
                        window,
                        cx,
                    );
                }
            })
            .when(!self.document.headings.is_empty(), |viewport| {
                viewport.child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, cx| {
                            let report = reader.read_with(cx, |reader, cx| {
                                reader.fragment_jump_block.is_some()
                                    || reader.body_position
                                        != Some(
                                            reader.text.read(cx).list_state().logical_scroll_top(),
                                        )
                            });
                            if report.unwrap_or(false) {
                                window.defer(cx, move |_, cx| {
                                    _ = reader.update(cx, Self::sync_outline);
                                });
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            });
        let body = div()
            .relative()
            .flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let text = this.text.read(cx);
                if event.keystroke.modifiers.modified() || !text.focus_handle().is_focused(window) {
                    return;
                }
                if let Some(key) = event.keystroke.key.chars().next()
                    && event.keystroke.key.len() == 1
                    && this.scroll_or_jump(key, cx)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                let direction = match event.keystroke.key.as_str() {
                    "pageup" => -1.,
                    "pagedown" => 1.,
                    _ => return,
                };
                let list = this.text.read(cx).list_state();
                list.navigate_by(list.viewport_bounds().size.height * (direction * 0.9));
                cx.stop_propagation();
                cx.notify();
            }))
            .child(body)
            .when(self.search.read(cx).is_open(), |viewport| {
                viewport.child(gpui_component::input::floating_search_overlay(
                    self.search.clone().into_any_element(),
                ))
            });
        v_flex()
            .w_full()
            .h_full()
            .min_h_0()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .when(self.search.read(cx).is_open(), |el| {
                el.key_context("DocumentFind").on_action(cx.listener(
                    |this, _: &Escape, window, cx| {
                        this.search
                            .update(cx, |search, cx| search.dismiss(window, cx));
                    },
                ))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .id("document-panes")
                    .on_drag_move(cx.listener(|this, event: &DragMoveEvent<PaneDrag>, _, cx| {
                        if event.drag(cx).edge != gpui_component::resizable::HandleEdge::Leading {
                            return;
                        }
                        let width =
                            event.bounds.right() - event.event.position.x + event.drag(cx).offset();
                        let width = this.set_outline_width(width, event.bounds.size.width, cx);
                        _ = this.workspace.update(cx, |workspace, _| {
                            workspace.outline_width = width;
                        });
                    }))
                    .items_start()
                    .child(body)
                    .when(show_outline, |el| el.child(self.outline(cx, colors))),
            )
    }
}

pub(crate) fn code_block_overlay(
    lang: Option<SharedString>,
    code: SharedString,
    lang_selector: &'static str,
    copy_selector: &'static str,
    show_toast: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = Palette::for_mode(theme.mode);
    let micro_size = (theme.font_size - px(1.5)).max(px(10.5));
    let copy_button = compact_icon_button("copy-code", IconName::Copy, t!("docs.copy_code"))
        .debug_selector(move || copy_selector.into())
        .size(px(18.))
        .opacity(0.)
        .group_hover(gpui_component::text::CODE_BLOCK_HOVER_GROUP, |s| {
            s.opacity(1.)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
            if show_toast {
                crate::workspace::toast::copied(code.as_ref(), window, cx);
            }
        });

    h_flex()
        .id("code-block-overlay")
        .items_center()
        .gap_1()
        .px(px(2.))
        .py(px(1.))
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .group_hover(gpui_component::text::CODE_BLOCK_HOVER_GROUP, move |s| {
            s.bg(colors.elevated.opacity(0.94))
                .border_color(colors.border)
        })
        .hover(move |s| {
            s.bg(colors.elevated.opacity(0.94))
                .border_color(colors.border)
        })
        .child(copy_button)
        .when_some(lang, |bar, lang| {
            bar.child(
                div()
                    .debug_selector(move || lang_selector.into())
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(colors.border.opacity(0.55))
                    .bg(colors.soft.opacity(0.88))
                    .font_family(theme.font_family.clone())
                    .text_size(micro_size)
                    .line_height(px(14.))
                    .text_color(colors.muted)
                    .group_hover(gpui_component::text::CODE_BLOCK_HOVER_GROUP, move |s| {
                        s.bg(transparent_black())
                            .border_color(transparent_black())
                            .text_color(colors.ink)
                    })
                    .child(lang),
            )
        })
        .into_any_element()
}

#[derive(Clone)]
pub(crate) struct DocumentMarkdownStyle {
    pub(crate) style: TextViewStyle,
    pub(crate) base_style: gpui_component::text::BaseTextViewStyle,
    pub(crate) inline_code_style: StyleRefinement,
    pub(crate) body_foreground: Hsla,
    pub(crate) quote_border: Hsla,
}

pub(crate) fn document_markdown_style(
    body_font_size: Pixels,
    code_block_font_size: Pixels,
    paragraph_gap: Rems,
    restrict_scroll_to_axis: bool,
    cx: &App,
) -> DocumentMarkdownStyle {
    let theme = cx.theme();
    let colors = Palette::for_mode(theme.mode);
    let dark = theme.mode == gpui_component::ThemeMode::Dark;
    let body_foreground = Hsla::from(rgb(if dark { 0xc5c8d0 } else { 0x24262b }));
    let quote_border = if dark {
        rgb(0x404550).into()
    } else {
        colors.surface
    };
    let code_font = crate::workspace::ui_code_font(cx);
    let inline_code_style = StyleRefinement::default().font_family(code_font.clone());
    let mut table = StyleRefinement::default().rounded(px(9.));
    table.overflow.x = Some(Overflow::Scroll);
    if restrict_scroll_to_axis {
        table.restrict_scroll_to_axis = Some(true);
    }
    let mut code_block = StyleRefinement::default()
        .rounded(px(9.))
        .border_0()
        .p(px(12.))
        .line_height(relative(1.5))
        .font_family(code_font)
        .text_size(code_block_font_size);
    code_block.overflow.x = Some(Overflow::Scroll);
    if restrict_scroll_to_axis {
        code_block.restrict_scroll_to_axis = Some(true);
    }
    let style = TextViewStyle {
        heading_base_font_size: body_font_size,
        highlight_theme: theme.highlight_theme.clone(),
        inline_code: HighlightStyle {
            background_color: Some(colors.soft),
            ..HighlightStyle::default()
        },
        is_dark: dark,
        ..TextViewStyle::default()
    }
    .paragraph_gap(paragraph_gap)
    .heading_font_size(|level, base| {
        base * match level {
            1 => 1.30,
            2 => 1.125,
            3 => 1.03,
            _ => 1.,
        }
    })
    .table(table)
    .table_head(
        StyleRefinement::default()
            .bg(colors.hover)
            .text_color(colors.ink),
    )
    // Tables keep only their row rules: a transparent cell border color
    // leaves the column dividers painted by the row slack invisible.
    .table_cell(StyleRefinement::default().border_color(theme.transparent))
    .code_block(code_block);

    let base_style = gpui_component::text::resolve_component_style(theme, style.clone());
    DocumentMarkdownStyle {
        style,
        base_style,
        inline_code_style,
        body_foreground,
        quote_border,
    }
}

pub(crate) fn read_for_reload(repo: Option<&Repository>, path: &Path) -> Result<Option<String>> {
    if let Some(repo) = repo.filter(|_| !path.is_absolute()) {
        return repo
            .bytes_if_present(path)?
            .map(decode_markdown)
            .transpose();
    }
    match read_local_resource(path, false, None) {
        Ok(bytes) => decode_markdown(bytes).map(Some),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn load_local(path: &Path) -> Result<PreparedDocument> {
    let bytes = read_local_resource(path, false, ResourceCache::for_desktop().as_ref())?;
    PreparedDocument::new(decode_markdown(bytes)?)
}

pub fn load(repo: &Repository, path: &Path) -> Result<PreparedDocument> {
    anyhow::ensure!(is_markdown(path), t!("docs.select_markdown"));
    let remote = (!path.is_absolute())
        .then(|| repo.remote_resources())
        .flatten();
    let cache = ResourceCache::for_desktop();
    let read = || {
        if let Some(remote) = &remote {
            remote.read(path, false, cache.as_ref())
        } else {
            let target = if path.is_absolute() {
                path.to_owned()
            } else {
                repo.root.join(path)
            };
            let target = target.canonicalize()?;
            anyhow::ensure!(target.is_file(), t!("storage.regular_file"));
            read_local_resource(&target, false, cache.as_ref())
        }
    };
    let source = read()
        .and_then(decode_markdown)
        .with_context(|| t!("docs.read_failed", path = paths::display(path)).into_owned())?;
    PreparedDocument::from_source(source, remote)
}

#[cfg(test)]
impl DocReader {
    pub(crate) fn block_bounds(&self, index: usize, cx: &App) -> Bounds<Pixels> {
        self.text
            .read(cx)
            .list_state()
            .bounds_for_item(index)
            .unwrap()
    }

    pub(crate) fn scroll_list_item(&self, cx: &App) -> (usize, usize, Pixels, Pixels) {
        let list = self.text.read(cx).list_state();
        (
            list.logical_scroll_top().item_ix,
            list.item_count(),
            -list.scroll_px_offset_for_scrollbar().y,
            list.max_offset_for_scrollbar().y,
        )
    }

    pub(crate) fn scroll_viewport_center(&self, cx: &App) -> Point<Pixels> {
        self.text.read(cx).list_state().viewport_bounds().center()
    }
}

#[cfg(test)]
mod tests;
