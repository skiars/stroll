mod mermaid;

use rust_i18n::t;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClipboardEntry, ClipboardItem, ClipboardString, DevicePixels, Font, Image, ImageContent,
    ImageFormat, ImageSource, InteractiveElement as _, IntoElement, MouseButton, ObjectFit,
    ParentElement as _, ParsedSvg, Pixels, Point, Rgba, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, SvgRenderer, SvgSize, Window,
    canvas, div, img, px, size, transparent_black,
};
use gpui_component::{
    ActiveTheme, ThemeMode, h_flex,
    menu::{PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, markdown_ast::Node,
    },
};
use gpui_kit_assets::IconName;
use ratex_layout::{LayoutOptions, layout, to_display_list};
use ratex_svg::{SvgColorSyntax, SvgOptions, render_to_svg_with_color_syntax};
use ratex_types::{color::Color, math_style::MathStyle};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GraphicDisplayMode {
    Document,
    Panel,
    Hover,
}

#[derive(Clone)]
pub(crate) struct SvgCopySource {
    pub parsed: Option<Arc<ParsedSvg>>,
    pub raw_svg: Arc<str>,
    pub png_background: Option<Rgba>,
    pub png_padding: f32,
}

#[derive(Clone)]
pub(crate) struct DiagramCopyData {
    pub svg: SvgCopySource,
    pub source: SharedString,
}

#[derive(Clone)]
pub(crate) struct DiagramContextMenuRequest {
    pub copy: DiagramCopyData,
    pub preview: Option<(ImageSource, SharedString)>,
}

pub(crate) type DiagramPreviewFn =
    dyn Fn(ImageSource, SharedString, Option<DiagramCopyData>, &mut Window, &mut App) + Send + Sync;

pub(crate) type DiagramContextMenuFn =
    dyn Fn(DiagramContextMenuRequest, Point<Pixels>, &mut Window, &mut App) + Send + Sync;

const MAX_PNG_EDGE: f32 = 8192.;
const MAX_PNG_PIXELS: f64 = 16_000_000.;
const DIAGRAM_PNG_PADDING: f32 = 12.;

pub(crate) fn copy_svg_to_clipboard(raw_svg: &str, window: &mut Window, cx: &mut App) {
    let item = ClipboardItem {
        entries: vec![
            ClipboardEntry::Image(Image::from_bytes(
                ImageFormat::Svg,
                raw_svg.as_bytes().to_vec(),
            )),
            ClipboardEntry::String(ClipboardString::new(raw_svg.to_owned())),
        ],
    };
    cx.write_to_clipboard(item);
    crate::workspace::toast::copied_status("svg-copied", t!("docs.svg_copied"), window, cx);
}

pub(crate) fn copy_svg_as_png(source: SvgCopySource, window: &mut Window, cx: &mut App) {
    let base_scale = window.scale_factor().max(2.);
    let renderer = DocumentFonts::from_theme(cx).svg_renderer(cx);
    window
        .spawn(cx, async move |cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let parsed = match source.parsed {
                        Some(parsed) => parsed,
                        None => Arc::new(renderer.parse_standalone_svg(&source.raw_svg)?),
                    };
                    let intrinsic = parsed.size();
                    let w = f32::from(intrinsic.width);
                    let h = f32::from(intrinsic.height);
                    ensure!(
                        w.is_finite() && h.is_finite() && w > 0. && h > 0.,
                        t!("docs.svg_invalid_size")
                    );
                    let padding = source.png_padding.max(0.);
                    let total_w = w + padding * 2.;
                    let total_h = h + padding * 2.;
                    let scale = base_scale
                        .min((MAX_PNG_EDGE / total_w).min(MAX_PNG_EDGE / total_h))
                        .min(
                            (MAX_PNG_PIXELS / (f64::from(total_w) * f64::from(total_h))).sqrt()
                                as f32,
                        );
                    ensure!(scale.is_finite() && scale > 0., t!("docs.svg_size_limit"));
                    let svg_size = size(
                        DevicePixels((w * scale).round().max(1.) as i32),
                        DevicePixels((h * scale).round().max(1.) as i32),
                    );
                    let pad = DevicePixels((padding * scale).round() as i32);
                    renderer.render_parsed_png(
                        &parsed,
                        SvgSize::ExactSize(svg_size),
                        source.png_background,
                        pad,
                    )
                })
                .await;
            let _ = cx.update(|window, cx| match result {
                Ok(png) => {
                    cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
                        ImageFormat::Png,
                        png,
                    )));
                    crate::workspace::toast::copied_status(
                        "png-copied",
                        t!("docs.png_copied"),
                        window,
                        cx,
                    );
                }
                Err(error) => {
                    eprintln!("Could not copy SVG as PNG: {error:#}");
                    crate::workspace::toast::error(window, cx, t!("docs.copy_png_failed"));
                }
            });
        })
        .detach();
}

pub(crate) fn svg_copy_menu_items(svg: SvgCopySource) -> Vec<PopupMenuItem> {
    let png_source = svg.clone();
    let raw_svg = svg.raw_svg;
    vec![
        PopupMenuItem::new(t!("docs.copy_as_png"))
            .icon(IconName::Image)
            .on_click(move |_, window, cx| {
                copy_svg_as_png(png_source.clone(), window, cx);
            }),
        PopupMenuItem::new(t!("docs.copy_as_svg"))
            .icon(IconName::FileCode)
            .on_click(move |_, window, cx| {
                copy_svg_to_clipboard(&raw_svg, window, cx);
            }),
    ]
}

pub(crate) fn populate_diagram_menu(
    mut menu: PopupMenu,
    request: DiagramContextMenuRequest,
    preview_fn: Option<Arc<DiagramPreviewFn>>,
) -> PopupMenu {
    let copy_data = request.copy;
    if let (Some(preview_fn), Some((source, title))) = (preview_fn, request.preview) {
        let preview_copy = copy_data.clone();
        menu = menu
            .item(
                PopupMenuItem::new(t!("docs.preview_diagram"))
                    .icon(IconName::Eye)
                    .on_click(move |_, window, cx| {
                        let preview_fn = preview_fn.clone();
                        let source = source.clone();
                        let title = title.clone();
                        let preview_copy = preview_copy.clone();
                        // Let the menu restore focus before the preview saves it.
                        window.defer(cx, move |window, cx| {
                            preview_fn(source, title, Some(preview_copy), window, cx);
                        });
                    }),
            )
            .separator();
    }
    for item in svg_copy_menu_items(copy_data.svg) {
        menu = menu.item(item);
    }
    let raw_source = copy_data.source;
    menu.item(
        PopupMenuItem::new(t!("docs.copy_code"))
            .icon(IconName::Copy)
            .on_click(move |_, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(raw_source.to_string()));
                crate::workspace::toast::copied(raw_source.as_ref(), window, cx);
            }),
    )
}

const GRAPHIC_HOVER_GROUP: &str = "doc-graphic-block";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum GraphicKind {
    Diagram,
    DisplayMath,
    InlineMath,
}

impl GraphicKind {
    pub fn source(self, node: &Node) -> Option<&str> {
        match (self, node) {
            (Self::Diagram, Node::Code(code)) if code.lang.as_deref() == Some("mermaid") => {
                Some(&code.value)
            }
            (Self::DisplayMath, Node::Math(math)) => Some(&math.value),
            (Self::InlineMath, Node::InlineMath(math)) => Some(&math.value),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Diagram => "mermaid",
            Self::DisplayMath => "display-math",
            Self::InlineMath => "inline-math",
        }
    }
}

#[derive(Clone)]
struct Picture<T = Arc<Image>> {
    image: T,
    raw_svg: Arc<str>,
    width: f32,
    height: f32,
    baseline: f32,
    reflowable: bool,
}

const MATH_FONT_SIZE: f32 = 16.;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct DocumentFonts {
    body: Font,
    mono: SharedString,
}

impl DocumentFonts {
    pub(crate) fn from_theme(cx: &App) -> Self {
        let mut body = gpui::font(cx.theme().font_family.clone());
        body.fallbacks = cx.theme().font_fallbacks.clone();
        Self {
            body,
            mono: crate::workspace::ui_code_font(cx),
        }
    }

    fn inherit(window: &Window, cx: &App) -> Self {
        Self {
            body: window.text_style().font(),
            mono: crate::workspace::ui_code_font(cx),
        }
    }

    pub(crate) fn svg_renderer(&self, cx: &App) -> SvgRenderer {
        cx.svg_renderer().with_text_fonts(
            cx.text_system().clone(),
            self.body.clone(),
            self.mono.clone(),
        )
    }
}

impl Picture<Arc<ParsedSvg>> {
    fn element(&self, scale: f32) -> gpui::Img {
        img(ImageContent::svg(self.image.clone()))
            .w(px(self.width * scale))
            .h(px(self.height * scale))
            .object_fit(ObjectFit::Fill)
    }
}

#[derive(Clone)]
enum GraphicState {
    Pending,
    Ready(Result<Picture<Arc<ParsedSvg>>, SharedString>),
    LimitReached,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct GraphicRequest {
    kind: GraphicKind,
    source: SharedString,
    dark: bool,
    reflowed: bool,
    diagram_fonts: Option<DocumentFonts>,
}

#[derive(Clone)]
struct DiagramPresentation {
    picture: Picture<Arc<ParsedSvg>>,
    scale: f32,
    width: f32,
    dark: bool,
    fonts: Option<DocumentFonts>,
}

type GraphicObserver = dyn Fn(&[usize], &mut App) + Send + Sync;

#[derive(Default)]
struct GeneratedGraphics {
    images: HashMap<GraphicRequest, GraphicState>,
    diagram_widths: HashMap<usize, f32>,
    diagrams: HashMap<usize, DiagramPresentation>,
    pending: usize,
    observer: Option<Arc<GraphicObserver>>,
    diagram_preview: Option<Arc<DiagramPreviewFn>>,
    diagram_context_menu: Option<Arc<DiagramContextMenuFn>>,
}

#[derive(Default)]
pub struct Graphics {
    sources: HashMap<GraphicKind, HashMap<String, Vec<usize>>>,
    generated: Mutex<GeneratedGraphics>,
}

impl Graphics {
    pub fn prepare(&mut self, kind: GraphicKind, source: &str, offset: usize) {
        let has_capacity = self.sources.values().map(HashMap::len).sum::<usize>() < 128;
        let sources = self.sources.entry(kind).or_default();
        if let Some(offsets) = sources.get_mut(source) {
            offsets.push(offset);
        } else if has_capacity {
            sources.insert(source.to_owned(), vec![offset]);
        }
    }

    pub(crate) fn observe(&self, refresh: impl Fn(&[usize], &mut App) + Send + Sync + 'static) {
        self.generated.lock().unwrap().observer = Some(Arc::new(refresh));
    }

    pub(crate) fn set_diagram_preview(&self, preview: Arc<DiagramPreviewFn>) {
        self.generated.lock().unwrap().diagram_preview = Some(preview);
    }

    pub(crate) fn diagram_preview(&self) -> Option<Arc<DiagramPreviewFn>> {
        self.generated.lock().unwrap().diagram_preview.clone()
    }

    pub(crate) fn set_diagram_context_menu(&self, handler: Arc<DiagramContextMenuFn>) {
        self.generated.lock().unwrap().diagram_context_menu = Some(handler);
    }

    fn diagram_context_menu(&self) -> Option<Arc<DiagramContextMenuFn>> {
        self.generated.lock().unwrap().diagram_context_menu.clone()
    }

    pub(crate) fn reuse_ready(&self, previous: &Self, remap: impl Fn(usize) -> Option<usize>) {
        let previous = previous.generated.lock().unwrap();
        let mut generated = self.generated.lock().unwrap();
        generated.images.extend(
            previous
                .images
                .iter()
                .filter(|(request, state)| {
                    matches!(state, GraphicState::Ready(_))
                        && self
                            .sources
                            .get(&request.kind)
                            .is_some_and(|sources| sources.contains_key(request.source.as_ref()))
                })
                .map(|(request, state)| (request.clone(), state.clone())),
        );
        let offsets: HashSet<_> = self
            .sources
            .get(&GraphicKind::Diagram)
            .into_iter()
            .flat_map(|sources| sources.values().flatten().copied())
            .collect();
        for (&old, &width) in &previous.diagram_widths {
            if let Some(offset) = remap(old)
                && offsets.contains(&offset)
            {
                generated.diagram_widths.insert(offset, width);
                if let Some(diagram) = previous.diagrams.get(&old) {
                    generated.diagrams.insert(offset, diagram.clone());
                }
            }
        }
    }

    fn state(&self, request: &GraphicRequest) -> GraphicState {
        if !self
            .sources
            .get(&request.kind)
            .is_some_and(|sources| sources.contains_key(request.source.as_ref()))
        {
            return GraphicState::LimitReached;
        }
        self.generated
            .lock()
            .unwrap()
            .images
            .get(request)
            .cloned()
            .unwrap_or(GraphicState::Pending)
    }

    fn request(self: &Arc<Self>, request: &GraphicRequest, cx: &mut App) {
        let mut generated = self.generated.lock().unwrap();
        if generated.pending >= 2 || generated.images.contains_key(request) {
            return;
        }
        if request.diagram_fonts.is_some() {
            generated.images.retain(|key, state| {
                key.diagram_fonts.is_none()
                    || key.diagram_fonts == request.diagram_fonts
                    || matches!(state, GraphicState::Pending)
            });
        }
        generated
            .images
            .insert(request.clone(), GraphicState::Pending);
        generated.pending += 1;
        drop(generated);

        let graphics = Arc::downgrade(self);
        let request = request.clone();
        let text_system = request
            .diagram_fonts
            .as_ref()
            .map(|_| cx.text_system().clone());
        let renderer = request
            .diagram_fonts
            .as_ref()
            .map_or_else(|| cx.svg_renderer(), |fonts| fonts.svg_renderer(cx));
        cx.spawn(async move |cx| {
            let work = request.clone();
            let picture = cx
                .background_executor()
                .spawn(async move {
                    let picture = match work.kind {
                        GraphicKind::Diagram => mermaid::diagram_with_fonts(
                            &work.source,
                            work.dark,
                            work.reflowed,
                            work.diagram_fonts.zip(text_system),
                        ),
                        _ => formula(
                            &work.source,
                            work.dark,
                            work.kind == GraphicKind::InlineMath,
                        ),
                    };
                    picture
                        .and_then(|picture| {
                            Ok(Picture {
                                image: Arc::new(renderer.parse_svg(picture.image.bytes())?),
                                raw_svg: picture.raw_svg,
                                width: picture.width,
                                height: picture.height,
                                baseline: picture.baseline,
                                reflowable: picture.reflowable,
                            })
                        })
                        .map_err(|error| format!("{error:#}").into())
                })
                .await;
            if let Some(graphics) = graphics.upgrade() {
                let offsets = &graphics.sources[&request.kind][request.source.as_ref()];
                let observer = {
                    let mut generated = graphics.generated.lock().unwrap();
                    generated
                        .images
                        .insert(request, GraphicState::Ready(picture));
                    generated.pending -= 1;
                    generated.observer.clone()
                };
                if let Some(observer) = observer {
                    cx.update(|cx| observer(offsets, cx));
                }
            }
        })
        .detach();
    }

    fn diagram_width(&self, offset: usize) -> f32 {
        self.generated
            .lock()
            .unwrap()
            .diagram_widths
            .get(&offset)
            .copied()
            .unwrap_or_default()
    }

    fn observe_diagram_width(&self, offset: usize, width: f32, window: &Window, cx: &mut App) {
        let observer = {
            let mut generated = self.generated.lock().unwrap();
            if generated
                .diagram_widths
                .get(&offset)
                .is_some_and(|old| (old - width).abs() < 0.5)
            {
                return;
            }
            generated.diagram_widths.insert(offset, width);
            generated.observer.clone()
        };
        if let Some(observer) = observer {
            window.defer(cx, move |_, cx| observer(&[offset], cx));
        }
    }

    fn placeholder(
        self: &Arc<Self>,
        request: GraphicRequest,
        width: f32,
        height: f32,
    ) -> impl IntoElement + use<> {
        let graphics = self.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                if !bounds.intersect(&window.content_mask().bounds).is_empty() {
                    graphics.request(&request, cx);
                }
            },
        )
        .w(px(width))
        .h(px(height))
    }
}

pub fn extensions(graphics: Arc<Graphics>, mode: GraphicDisplayMode) -> MarkdownExtensions {
    [
        GraphicKind::Diagram,
        GraphicKind::DisplayMath,
        GraphicKind::InlineMath,
    ]
    .into_iter()
    .fold(
        MarkdownExtensions::default().frontmatter(),
        |extensions, kind| {
            extensions.plugin(GraphicPlugin {
                kind,
                graphics: graphics.clone(),
                mode,
            })
        },
    )
}

struct GraphicPlugin {
    kind: GraphicKind,
    graphics: Arc<Graphics>,
    mode: GraphicDisplayMode,
}

impl GraphicPlugin {
    fn request(&self, node: &MarkdownNode, window: &Window, cx: &App) -> GraphicRequest {
        GraphicRequest {
            kind: self.kind,
            source: node.as_text().to_owned().into(),
            dark: cx.theme().mode == ThemeMode::Dark,
            reflowed: false,
            diagram_fonts: (self.kind == GraphicKind::Diagram)
                .then(|| DocumentFonts::inherit(window, cx)),
        }
    }

    fn preview_picture_for_diagram(
        &self,
        request: &GraphicRequest,
        fallback: &Picture<Arc<ParsedSvg>>,
    ) -> Picture<Arc<ParsedSvg>> {
        let base_request = GraphicRequest {
            reflowed: false,
            ..request.clone()
        };
        self.graphics
            .generated
            .lock()
            .unwrap()
            .images
            .get(&base_request)
            .and_then(|state| match state {
                GraphicState::Ready(Ok(picture)) => Some(picture.clone()),
                _ => None,
            })
            .unwrap_or_else(|| fallback.clone())
    }

    fn render_diagram(
        &self,
        node: &MarkdownNode,
        request: GraphicRequest,
        cx: &App,
    ) -> gpui::AnyElement {
        let offset = node.source_range().map_or(0, |range| range.start);
        let available = self.graphics.diagram_width(offset);
        let fallback = self
            .graphics
            .generated
            .lock()
            .unwrap()
            .diagrams
            .get(&offset)
            .filter(|diagram| {
                diagram.dark == request.dark && diagram.fonts == request.diagram_fonts
            })
            .cloned();
        let mut next = None;
        let mut completed = None;
        let picture = match self.graphics.state(&request) {
            GraphicState::Pending => {
                next = Some(request.clone());
                None
            }
            GraphicState::Ready(Ok(original)) if available > 0. => {
                let reflowed = if mermaid::should_reflow(available, &original) {
                    let reflow = GraphicRequest {
                        reflowed: true,
                        ..request.clone()
                    };
                    match self.graphics.state(&reflow) {
                        GraphicState::Ready(Ok(picture)) => Some(picture),
                        GraphicState::Pending => {
                            next = Some(reflow);
                            None
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if next.is_none() || fallback.is_none() {
                    // Keep the original layout available while a first-time reflow runs.
                    // A previously published layout stays in place on subsequent updates.
                    let (picture, scale) = mermaid::fit(available, original, reflowed);
                    let presentation = DiagramPresentation {
                        picture,
                        scale,
                        width: available,
                        dark: request.dark,
                        fonts: request.diagram_fonts.clone(),
                    };
                    if next.is_none() {
                        completed = Some(presentation.clone());
                    }
                    Some(Ok(presentation))
                } else {
                    None
                }
            }
            GraphicState::Ready(Ok(_)) => None,
            state => Some(Err(state)),
        };
        let resolved = picture.or_else(|| fallback.map(Ok));
        let is_ready = matches!(resolved, Some(Ok(_)));
        let preview_fn = (self.mode != GraphicDisplayMode::Hover)
            .then(|| self.graphics.diagram_preview())
            .flatten();
        let mut overlay = None;
        let mut diagram_context = None;
        let picture = match resolved {
            None => div().h(px(24.)).into_any_element(),
            Some(Err(state)) => graphic_error(
                node.as_text(),
                state,
                offset,
                self.mode != GraphicDisplayMode::Hover,
                cx,
            )
            .into_any_element(),
            Some(Ok(diagram)) => {
                let is_hover = self.mode == GraphicDisplayMode::Hover;
                let scale = if is_hover {
                    diagram
                        .scale
                        .min(available.max(1.) / diagram.picture.width)
                        .min(220. / diagram.picture.height)
                } else {
                    diagram.scale
                };
                let width = diagram.picture.width * scale;
                let height = diagram.picture.height * scale;
                let overflows = !is_hover && width > diagram.width + 0.5;
                let raw_source: SharedString = node.as_text().to_owned().into();
                let canonical = (!is_hover)
                    .then(|| self.preview_picture_for_diagram(&request, &diagram.picture));
                let copy_data = canonical.as_ref().map(|picture| DiagramCopyData {
                    svg: SvgCopySource {
                        parsed: Some(picture.image.clone()),
                        raw_svg: picture.raw_svg.clone(),
                        png_background: Some(mermaid::surface_rgba(diagram.dark)),
                        png_padding: DIAGRAM_PNG_PADDING,
                    },
                    source: raw_source.clone(),
                });
                let preview_svg = preview_fn
                    .as_ref()
                    .and(canonical.as_ref())
                    .map(|picture| picture.image.clone());
                if let Some(copy_data) = copy_data.clone() {
                    let preview = preview_fn
                        .as_ref()
                        .zip(preview_svg.as_ref())
                        .map(|(_, svg)| {
                            (
                                ImageContent::svg(svg.clone()).into(),
                                SharedString::from("Mermaid"),
                            )
                        });
                    let request = DiagramContextMenuRequest {
                        copy: copy_data,
                        preview,
                    };
                    let menu_handler = self.graphics.diagram_context_menu();
                    let preview_fallback = preview_fn.clone();
                    diagram_context = Some((request, menu_handler, preview_fallback));
                }
                let mut img_el = diagram
                    .picture
                    .element(scale)
                    .id(("document-mermaid-raster", offset))
                    .debug_selector(|| "document-mermaid-image".into());
                if let (Some(preview_fn), Some(preview_svg), Some(preview_copy)) =
                    (preview_fn.clone(), preview_svg.clone(), copy_data.clone())
                {
                    img_el = img_el.cursor_pointer().on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        preview_fn(
                            ImageContent::svg(preview_svg.clone()).into(),
                            "Mermaid".into(),
                            Some(preview_copy.clone()),
                            window,
                            cx,
                        );
                    });
                }
                let image = div()
                    .flex_shrink_0()
                    .child(img_el)
                    .when(!overflows, |image| image.mx_auto());
                let body = div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .h(px(height + if overflows { 8. } else { 0. }));
                if !is_hover {
                    let colors = crate::workspace::Palette::for_mode(cx.theme().mode);
                    let copy_btn = crate::workspace::compact_icon_button(
                        ("doc-diagram-copy", offset),
                        IconName::Copy,
                        t!("docs.copy_code"),
                    )
                    .debug_selector(|| "doc-diagram-copy".into())
                    .size(px(18.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(raw_source.to_string()));
                        crate::workspace::toast::copied(raw_source.as_ref(), window, cx);
                    });
                    let preview_btn = preview_fn.zip(preview_svg).zip(copy_data).map(
                        |((preview_fn, preview_svg), preview_copy)| {
                            crate::workspace::compact_icon_button(
                                ("doc-diagram-preview", offset),
                                IconName::Maximize2,
                                t!("docs.preview_diagram"),
                            )
                            .debug_selector(|| "doc-diagram-preview".into())
                            .size(px(18.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                preview_fn(
                                    ImageContent::svg(preview_svg.clone()).into(),
                                    "Mermaid".into(),
                                    Some(preview_copy.clone()),
                                    window,
                                    cx,
                                );
                            })
                        },
                    );
                    overlay = Some(
                        h_flex()
                            .id(("doc-diagram-overlay", offset))
                            .absolute()
                            .top_2()
                            .right_2()
                            .items_center()
                            .gap_1()
                            .px(px(2.))
                            .py(px(1.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.elevated.opacity(0.94))
                            .opacity(0.)
                            .group_hover(GRAPHIC_HOVER_GROUP, |s| s.opacity(1.))
                            .hover(|s| s.opacity(1.))
                            .children(preview_btn)
                            .child(copy_btn),
                    );
                }
                if is_hover {
                    body.child(image).into_any_element()
                } else {
                    body.overflow_x_content_scrollbar()
                        .id(("document-mermaid-scroll", offset))
                        .child(image)
                        .into_any_element()
                }
            }
        };
        let graphics = self.graphics.clone();
        let measure = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                if !bounds.intersect(&window.content_mask().bounds).is_empty() {
                    if let Some(diagram) = &completed {
                        graphics
                            .generated
                            .lock()
                            .unwrap()
                            .diagrams
                            .insert(offset, diagram.clone());
                    }
                    graphics.observe_diagram_width(
                        offset,
                        f32::from(bounds.size.width),
                        window,
                        cx,
                    );
                    if let Some(request) = &next {
                        graphics.request(request, cx);
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let measured = div()
            .relative()
            .w_full()
            .min_w_0()
            .child(picture)
            .child(measure);
        if self.mode == GraphicDisplayMode::Panel && is_ready {
            let colors = crate::workspace::Palette::for_mode(cx.theme().mode);
            div()
                .relative()
                .w_full()
                .min_w_0()
                .group(GRAPHIC_HOVER_GROUP)
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border.opacity(0.55))
                .px_2()
                .py_1p5()
                .when_some(
                    diagram_context,
                    |el, (request, menu_handler, preview_fallback)| {
                        el.on_mouse_up(MouseButton::Right, move |event, window, cx| {
                            cx.stop_propagation();
                            if let Some(handler) = &menu_handler {
                                handler(request.clone(), event.position, window, cx);
                            } else {
                                let request = request.clone();
                                let preview_fallback = preview_fallback.clone();
                                let position = event.position;
                                window.defer(cx, move |window, cx| {
                                    let menu = PopupMenu::build(window, cx, move |menu, _, _| {
                                        populate_diagram_menu(menu, request, preview_fallback)
                                    });
                                    if !menu.read(cx).is_empty() {
                                        PopupMenu::show_at(menu, position, window, cx);
                                    }
                                });
                            }
                        })
                    },
                )
                .child(measured)
                .children(overlay)
                .into_any_element()
        } else {
            measured
                .when(self.mode != GraphicDisplayMode::Hover, |el| {
                    el.group(GRAPHIC_HOVER_GROUP)
                        .when_some(
                            diagram_context,
                            |el, (request, menu_handler, preview_fallback)| {
                                el.on_mouse_up(MouseButton::Right, move |event, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(handler) = &menu_handler {
                                        handler(request.clone(), event.position, window, cx);
                                    } else {
                                        let request = request.clone();
                                        let preview_fallback = preview_fallback.clone();
                                        let position = event.position;
                                        window.defer(cx, move |window, cx| {
                                            let menu =
                                                PopupMenu::build(window, cx, move |menu, _, _| {
                                                    populate_diagram_menu(
                                                        menu,
                                                        request,
                                                        preview_fallback,
                                                    )
                                                });
                                            if !menu.read(cx).is_empty() {
                                                PopupMenu::show_at(menu, position, window, cx);
                                            }
                                        });
                                    }
                                })
                            },
                        )
                        .children(overlay)
                })
                .into_any_element()
        }
    }
}

fn graphic_error(
    source: &str,
    state: GraphicState,
    offset: usize,
    show_controls: bool,
    cx: &App,
) -> impl IntoElement {
    let error: SharedString = match state {
        GraphicState::Ready(Err(error)) => error,
        _ => t!("docs.graphics_limit").into(),
    };
    let colors = crate::workspace::Palette::for_mode(cx.theme().mode);
    let body = div()
        .w_full()
        .min_w_0()
        .rounded(px(8.))
        .bg(colors.soft.opacity(0.65))
        .px_3()
        .py_2()
        .text_sm()
        .font_family(crate::workspace::ui_code_font(cx))
        .text_color(colors.muted)
        .child(source.to_owned());

    if !show_controls {
        return body.into_any_element();
    }

    let source_owned: SharedString = source.to_owned().into();
    let copy_source_btn = crate::workspace::compact_icon_button(
        ("doc-graphic-copy-source", offset),
        IconName::Copy,
        t!("docs.copy_code"),
    )
    .debug_selector(|| "doc-graphic-copy-source".into())
    .size(px(18.))
    .opacity(0.)
    .group_hover(GRAPHIC_HOVER_GROUP, |s| s.opacity(1.))
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        cx.write_to_clipboard(ClipboardItem::new_string(source_owned.to_string()));
        crate::workspace::toast::copied(source_owned.as_ref(), window, cx);
    });

    let tooltip_text: SharedString = format!(
        "{}\n{}\n{}",
        t!("docs.render_failed"),
        error,
        t!("docs.copy_render_error")
    )
    .into();
    let copy_error_btn = crate::workspace::compact_icon_button(
        ("doc-graphic-copy-error", offset),
        IconName::CircleAlert,
        tooltip_text,
    )
    .debug_selector(|| "doc-graphic-copy-error".into())
    .size(px(18.))
    .rounded(px(5.))
    .border_1()
    .border_color(colors.border.opacity(0.55))
    .bg(colors.soft.opacity(0.88))
    .group_hover(GRAPHIC_HOVER_GROUP, |s| {
        s.bg(transparent_black()).border_color(transparent_black())
    })
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        cx.write_to_clipboard(ClipboardItem::new_string(error.to_string()));
        crate::workspace::toast::copied(error.as_ref(), window, cx);
    });

    let overlay = h_flex()
        .id(("doc-graphic-error-overlay", offset))
        .absolute()
        .top_1p5()
        .right_1p5()
        .items_center()
        .gap_1()
        .px(px(2.))
        .py(px(1.))
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .group_hover(GRAPHIC_HOVER_GROUP, move |s| {
            s.bg(colors.elevated.opacity(0.94))
                .border_color(colors.border)
        })
        .hover(move |s| {
            s.bg(colors.elevated.opacity(0.94))
                .border_color(colors.border)
        })
        .child(copy_source_btn)
        .child(copy_error_btn);

    div()
        .relative()
        .w_full()
        .min_w_0()
        .group(GRAPHIC_HOVER_GROUP)
        .child(body)
        .child(overlay)
        .into_any_element()
}

impl MarkdownPlugin for GraphicPlugin {
    fn is_block(&self) -> bool {
        self.kind != GraphicKind::InlineMath
    }

    fn name(&self) -> &str {
        self.kind.name()
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let source = self.kind.source(node)?;
        Some(
            MarkdownNode::new(self.name().to_owned(), source.to_owned())
                .text(source.to_owned())
                .markdown(cx.node_source(node).unwrap_or(source).to_owned()),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let request = self.request(node, window, cx);
        if self.kind == GraphicKind::Diagram {
            return self.render_diagram(node, request, cx);
        }
        let offset = node.source_range().map_or(0, |range| range.start);
        let inner = match self.graphics.state(&request) {
            GraphicState::Pending => self
                .graphics
                .placeholder(request, 48., 24.)
                .into_any_element(),
            GraphicState::Ready(Ok(picture)) => {
                let font_size = window.text_style().font_size.to_pixels(window.rem_size());
                let scale = f32::from(font_size) / MATH_FONT_SIZE;
                if self.mode == GraphicDisplayMode::Hover {
                    let available = self.graphics.diagram_width(offset);
                    let scale = scale
                        .min(available.max(1.) / picture.width)
                        .min(220. / picture.height);
                    let graphics = self.graphics.clone();
                    return div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .child(
                            div().flex().justify_center().child(
                                picture
                                    .element(scale)
                                    .debug_selector(|| "document-display-math-image".into()),
                            ),
                        )
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, (), window, cx| {
                                    if !bounds.intersect(&window.content_mask().bounds).is_empty() {
                                        graphics.observe_diagram_width(
                                            offset,
                                            f32::from(bounds.size.width),
                                            window,
                                            cx,
                                        );
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .into_any_element();
                }
                let colors = crate::workspace::Palette::for_mode(cx.theme().mode);
                let raw_source: SharedString = node.as_text().to_owned().into();
                let copy_btn = crate::workspace::compact_icon_button(
                    ("doc-math-copy", offset),
                    IconName::Copy,
                    t!("docs.copy_code"),
                )
                .debug_selector(|| "doc-math-copy".into())
                .size(px(18.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(raw_source.to_string()));
                    crate::workspace::toast::copied(raw_source.as_ref(), window, cx);
                });
                let overlay = h_flex()
                    .id(("doc-math-overlay", offset))
                    .absolute()
                    .top_1()
                    .right_1()
                    .items_center()
                    .px(px(2.))
                    .py(px(1.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated.opacity(0.94))
                    .opacity(0.)
                    .group_hover(GRAPHIC_HOVER_GROUP, |s| s.opacity(1.))
                    .hover(|s| s.opacity(1.))
                    .child(copy_btn);
                return div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .group(GRAPHIC_HOVER_GROUP)
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .h(px(picture.height * scale + 8.))
                            .overflow_x_content_scrollbar()
                            .id(("document-graphic", offset))
                            .child(
                                div().mx_auto().flex_shrink_0().child(
                                    picture
                                        .element(scale)
                                        .debug_selector(|| "document-display-math-image".into()),
                                ),
                            ),
                    )
                    .child(overlay)
                    .into_any_element();
            }
            state => graphic_error(
                node.as_text(),
                state,
                offset,
                self.mode != GraphicDisplayMode::Hover,
                cx,
            )
            .into_any_element(),
        };
        // Display math sits directly on the reading surface.
        h_flex()
            .w_full()
            .min_w_0()
            .justify_center()
            .child(inner)
            .into_any_element()
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let request = self.request(node, window, cx);
        let font_size = f32::from(context.font_size());
        match self.graphics.state(&request) {
            GraphicState::Pending => Some(
                InlineElement::new(self.graphics.placeholder(request, font_size, font_size))
                    .with_baseline(px(font_size * 0.8)),
            ),
            GraphicState::Ready(Ok(picture)) => {
                let mut scale = font_size / MATH_FONT_SIZE;
                if self.mode == GraphicDisplayMode::Hover {
                    let available =
                        f32::from(window.viewport_size().width - px(60.)).clamp(1., 220.);
                    scale = scale.min(available / picture.width);
                }
                Some(
                    InlineElement::new(
                        picture
                            .element(scale)
                            .debug_selector(|| "document-inline-math-image".into()),
                    )
                    .with_baseline(px(picture.baseline * scale)),
                )
            }
            GraphicState::LimitReached | GraphicState::Ready(Err(_)) => None,
        }
    }
}

fn formula(source: &str, dark: bool, inline: bool) -> Result<Picture> {
    ensure!(source.len() <= 8192, t!("docs.formula_too_long"));
    let nodes = ratex_parser::parse(source).map_err(|error| anyhow::anyhow!("{error}"))?;
    let color = if dark {
        Color::new(0.86, 0.87, 0.89, 1.)
    } else {
        Color::new(0.14, 0.15, 0.17, 1.)
    };
    let style = if inline {
        MathStyle::Text
    } else {
        MathStyle::Display
    };
    let list = to_display_list(&layout(
        &nodes,
        &LayoutOptions::default().with_style(style).with_color(color),
    ));
    let padding = if inline { 1. } else { 4. };
    let svg = render_to_svg_with_color_syntax(
        &list,
        &SvgOptions {
            font_size: f64::from(MATH_FONT_SIZE),
            padding,
            embed_glyphs: true,
            ..SvgOptions::default()
        },
        SvgColorSyntax::Rgb,
    );
    let (width, height) = svg_size(&svg)?;
    let raw_svg: Arc<str> = svg.as_str().into();
    Ok(Picture {
        image: Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes())),
        raw_svg,
        width,
        height,
        baseline: (list.height * f64::from(MATH_FONT_SIZE) + padding) as f32,
        reflowable: false,
    })
}

fn svg_size(svg: &str) -> Result<(f32, f32)> {
    let xml = roxmltree::Document::parse(svg)?;
    let root = xml.root_element();
    let parse = |value: &str| value.trim_end_matches("px").parse::<f32>().ok();
    let dimensions = root
        .attribute("viewBox")
        .and_then(|value| {
            let mut values = value
                .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
                .filter(|part| !part.is_empty())
                .skip(2);
            Some((parse(values.next()?)?, parse(values.next()?)?))
        })
        .or_else(|| {
            Some((
                parse(root.attribute("width")?)?,
                parse(root.attribute("height")?)?,
            ))
        });
    let (width, height) = dimensions.context(t!("docs.svg_invalid_size"))?;
    ensure!(
        width.is_finite()
            && height.is_finite()
            && width > 0.
            && height > 0.
            && width <= 8192.
            && height <= 8192.
            && width * height <= 16_000_000.,
        t!("docs.svg_size_limit")
    );
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_mermaid_fixtures_produce_rasterizable_images() {
        let rasterizer = gpui::SvgRenderer::new(Arc::new(()));
        let source = include_str!("../tests/fixtures/mermaid-layout.md").replace("\r\n", "\n");
        let mut count = 0;
        for block in source.split("```mermaid\n").skip(1) {
            let (source, _) = block.split_once("\n```").unwrap();
            let image = mermaid::diagram(source, false, false).unwrap().image;
            image.to_image_data(rasterizer.clone()).unwrap();
            count += 1;
        }
        assert_eq!(count, 7);
    }

    #[test]
    fn mermaid_preview_keeps_the_published_layout_for_shifted_and_edited_blocks() -> Result<()> {
        let original = "flowchart LR; A --> B";
        let mut previous = Graphics::default();
        previous.prepare(GraphicKind::Diagram, original, 12);
        let picture = mermaid::diagram(original, false, false)?;
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let svg = Arc::new(renderer.parse_svg(picture.image.bytes())?);
        {
            let mut generated = previous.generated.lock().unwrap();
            generated.diagram_widths.insert(12, 443.);
            generated.diagrams.insert(
                12,
                DiagramPresentation {
                    picture: Picture {
                        image: svg.clone(),
                        raw_svg: picture.raw_svg,
                        width: picture.width,
                        height: picture.height,
                        baseline: picture.baseline,
                        reflowable: picture.reflowable,
                    },
                    width: 443.,
                    scale: 0.75,
                    dark: false,
                    fonts: None,
                },
            );
        }

        for source in [original, "flowchart LR; A --> C"] {
            let mut replacement = Graphics::default();
            replacement.prepare(GraphicKind::Diagram, source, 22);
            replacement.reuse_ready(&previous, |offset| Some(offset + 10));
            assert_eq!(replacement.diagram_width(22), 443.);
            let generated = replacement.generated.lock().unwrap();
            let presentation = &generated.diagrams[&22];
            assert_eq!(presentation.scale, 0.75);
            assert!(Arc::ptr_eq(&presentation.picture.image, &svg));
            assert!(!generated.diagrams.contains_key(&12));
        }
        Ok(())
    }

    #[test]
    fn inline_and_display_math_produce_svg_with_expected_baseline() {
        let rasterizer = gpui::SvgRenderer::new(Arc::new(()));
        for (source, inline) in [(r"E=mc^2", true), (r"\frac{1}{\sqrt{2\pi}}", false)] {
            let picture = formula(source, true, inline).unwrap();
            assert!(picture.baseline > 0. && picture.baseline < picture.height);
            picture.image.to_image_data(rasterizer.clone()).unwrap();
        }
    }

    #[test]
    fn render_parsed_png_handles_background_padding_and_transparency() -> Result<()> {
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let opaque_svg = renderer.parse_svg(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#4f6bed"/></svg>"##,
        )?;
        let png = renderer.render_parsed_png(
            &opaque_svg,
            SvgSize::ScaleFactor(2.0),
            Some(gpui::rgb(0xffffff)),
            DevicePixels(4),
        )?;
        let decoded =
            image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
        assert_eq!(decoded.dimensions(), (48, 28));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(decoded.get_pixel(24, 14).0, [0x4f, 0x6b, 0xed, 255]);

        let alpha_svg = renderer.parse_svg(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect x="10" y="0" width="10" height="10" fill="#ff0000" fill-opacity="0.5"/></svg>"##,
        )?;
        let png = renderer.render_parsed_png(
            &alpha_svg,
            SvgSize::ScaleFactor(1.0),
            None,
            DevicePixels(0),
        )?;
        let decoded =
            image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
        assert_eq!(decoded.dimensions(), (20, 10));
        assert_eq!(decoded.get_pixel(2, 5).0[3], 0);
        let [r, g, b, a] = decoded.get_pixel(15, 5).0;
        assert!(
            r >= 250 && g <= 2 && b <= 2,
            "unexpected rgb: [{r}, {g}, {b}, {a}]"
        );
        assert!((126..=130).contains(&a), "unexpected alpha: {a}");
        Ok(())
    }
}
