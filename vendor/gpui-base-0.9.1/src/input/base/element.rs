use crate::input::{
    DiagnosticColors, DiagnosticSeverity, DisplayMap, FoldRange, GutterDecorationPlacement,
    GutterIcon, GutterIconKind, InputExtras as _, InputModeKind, OverviewRulerLane,
    RenderWhitespace, inlay_hints::InlayLine,
};
use gpui::{Animation, AnimationExt as _, Corners, Half, TransformationMatrix, percentage};
use gpui::{
    AnyElement, App, Bounds, ContentMask, Edges, Element, ElementId, ElementInputHandler, Entity,
    Font, FontWeight, GlobalElementId,
};
use gpui::{
    HighlightStyle, Hitbox, HitboxBehavior, Hsla, InteractiveElement, IntoElement, LayoutId,
    LongPressEvent, MouseButton, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement as _, Path,
    Pixels, Point, Position, ShapedLine, SharedString, Size, Style, Styled as _, TextAlign,
    TextRun, TextStyle, TouchDragEvent, TouchPhase, UnderlineStyle, Window, fill, point, px,
    relative, size,
};
use ropey::Rope;
use smallvec::SmallVec;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    rc::Rc,
    time::Duration,
};
use sum_tree::Bias;

use crate::{
    Scrollbar, ScrollbarMode,
    input::{RopeExt as _, blink_cursor::CURSOR_WIDTH, display_map::LineLayout},
    motion::{Transition, TransitionState},
    theme::ActiveTheme as _,
};

use super::{
    InputBaseState, PrepaintCaretGeometry, RangeDecorationStyle, TextDecoration,
    cursor::{CursorSelection, Selections},
    layout::{LastLayout, WhitespaceFilter, WhitespaceIndicators},
    mode::LayoutMode,
    state::ProjectedScroll,
    tab_stops::{expand_tabs, expanded_width, tab_stop_width},
};

#[derive(Default)]
pub(super) struct ShapedRows {
    font_generation: usize,
    font_size: Pixels,
    tab_stop: Pixels,
    rows: BTreeMap<usize, ShapedRow>,
}

impl ShapedRows {
    pub(super) fn clear(&mut self) {
        self.rows.clear();
    }
}

struct ShapedRow {
    text: String,
    window_start: usize,
    first_subrow: usize,
    wraps: SmallVec<[Range<usize>; 1]>,
    indent: u32,
    inlays: Option<Rc<InlayLine>>,
    runs: Vec<Vec<TextRun>>,
    layout: Rc<LineLayout>,
}

fn diagnostic_highlight_style(
    severity: crate::input::DiagnosticSeverity,
    colors: crate::input::DiagnosticColors,
) -> HighlightStyle {
    HighlightStyle {
        underline: Some(UnderlineStyle {
            color: Some(diagnostic_color(severity, colors)),
            thickness: px(1.),
            wavy: true,
            pattern: Default::default(),
        }),
        ..Default::default()
    }
}

fn diagnostic_color(severity: DiagnosticSeverity, colors: DiagnosticColors) -> Hsla {
    match severity {
        DiagnosticSeverity::Error => colors.error,
        DiagnosticSeverity::Warning => colors.warning,
        DiagnosticSeverity::Info => colors.info,
        DiagnosticSeverity::Hint => colors.hint,
    }
}

const BOTTOM_MARGIN_ROWS: usize = 3;
const CARET_HEIGHT_FRACTION: f32 = 0.85;
pub(super) const RIGHT_MARGIN: Pixels = px(10.);
pub(super) const LINE_NUMBER_RIGHT_MARGIN: Pixels = px(6.);
const FOLD_BUTTON_MAX_SIZE: Pixels = px(18.);
const FOLD_ICON_GLYPH_SIZE: Pixels = px(14.);
const FOLD_ICON_HITBOX_WIDTH: Pixels = px(18.);
const FOLD_EDGE_BAR_WIDTH: Pixels = px(2.);
const GUTTER_ICON_GLYPH_SIZE: Pixels = px(13.);
/// Space between the gutter decoration strip and the line numbers.
const GUTTER_DECORATION_GAP: Pixels = px(4.);
const GUTTER_ACTION_MARK_WIDTH: Pixels = px(5.);
const GUTTER_MIN_HIT_HEIGHT: Pixels = px(10.);
const GUTTER_HOVER_DURATION: Duration = Duration::from_millis(150);
/// Height of the pill an empty gutter decoration paints on a line boundary.
const GUTTER_BOUNDARY_MARK_HEIGHT: Pixels = px(8.);
const MIN_OVERVIEW_RULER_MARK_HEIGHT: Pixels = px(6.);
const MAX_HIGHLIGHT_LINE_LENGTH: usize = 10_000;
const HORIZONTAL_WINDOW_THRESHOLD: usize = 4_096;
const HORIZONTAL_WINDOW_OVERSCAN_CHARS: usize = 128;
const VERTICAL_SUBROW_SLICE_THRESHOLD: usize = 64;
const MIN_LINE_NUMBER_DIGITS: usize = 3;
const MAX_LINE_NUMBER_DIGITS: usize = 7;
const MAX_DISPLAYED_LINE_NUMBER: usize = 9_999_999;

#[derive(Clone, Debug)]
enum LineSliceSpec {
    Full,
    HorizontalWindow {
        byte_range: Range<usize>,
        x_offset: Pixels,
        estimated_cell_width: Pixels,
        full_line_width: Pixels,
    },
    SubrowSlice {
        first_subrow: usize,
        subrow_end: usize,
        first_byte_offset: usize,
        source_byte_range: Range<usize>,
    },
}

fn measure_font_cells(
    text_system: &gpui::WindowTextSystem,
    font: &Font,
    font_size: Pixels,
) -> (Option<Pixels>, Pixels, Pixels) {
    let measure = |sample: &str| {
        text_system
            .shape_line(
                sample.to_owned().into(),
                font_size,
                &[TextRun {
                    len: sample.len(),
                    font: font.clone(),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            )
            .width
    };
    let w_m = measure("M");
    let w_i = measure("i");
    let w_space = measure(" ");
    let avg = ((w_m + w_i + w_space) / 3.0).max(px(1.));
    let mono = ((w_m - w_i).abs() <= px(0.05) && (w_m - w_space).abs() <= px(0.05) && w_m > px(0.))
        .then_some(w_m);
    let cell = mono.unwrap_or(avg);
    let cjk = measure("中").max(cell * 2.0);
    (mono, cell, cjk)
}

fn fast_unwrapped_line_width(
    line: ropey::RopeSlice<'_>,
    mono_cell: Option<Pixels>,
    avg_cell: Pixels,
    cjk_cell: Pixels,
    tab_size: usize,
) -> Pixels {
    let cell = mono_cell.unwrap_or(avg_cell).max(px(1.));
    let tab_size = tab_size.max(1);
    let len_bytes = line.len();
    let len_chars = line.len_chars();
    if len_bytes == 0 {
        return px(0.);
    }
    if len_bytes == len_chars {
        let check_tabs = if len_bytes <= 64 * 1024 {
            true
        } else {
            line.slice(0..4096)
                .chunks()
                .any(|c| c.as_bytes().contains(&b'\t'))
        };
        if !check_tabs {
            return cell * len_bytes as f32;
        }
        if len_bytes <= 1024 * 1024 {
            let mut col = 0usize;
            for chunk in line.chunks() {
                for b in chunk.bytes() {
                    if b == b'\t' {
                        col += tab_size - (col % tab_size);
                    } else {
                        col += 1;
                    }
                }
            }
            return cell * col as f32;
        }
        return cell * len_bytes as f32;
    }

    if len_bytes <= 256 * 1024 {
        let mut width = px(0.);
        let mut col = 0usize;
        for chunk in line.chunks() {
            for ch in chunk.chars() {
                if ch == '\t' {
                    let advance = tab_size - (col % tab_size);
                    col += advance;
                    width += cell * advance as f32;
                } else if ch.is_ascii() {
                    col += 1;
                    width += cell;
                } else if ch as u32 >= 0x2E80 {
                    col += 2;
                    width += cjk_cell;
                } else {
                    col += 1;
                    width += avg_cell;
                }
            }
        }
        return width;
    }
    let extra_bytes = len_bytes.saturating_sub(len_chars);
    let est_wide = (extra_bytes / 2).min(len_chars);
    let est_narrow = len_chars.saturating_sub(est_wide);
    cell * est_narrow as f32 + cjk_cell * est_wide as f32
}

fn compute_horizontal_window(
    line: ropey::RopeSlice<'_>,
    scroll_x: Pixels,
    viewport_width: Pixels,
    mono_cell: Option<Pixels>,
    avg_cell: Pixels,
    cjk_cell: Pixels,
    tab_size: usize,
) -> (Range<usize>, Pixels, Pixels, Pixels) {
    let cell = mono_cell.unwrap_or(avg_cell).max(px(1.));
    let full_line_width = fast_unwrapped_line_width(line, mono_cell, avg_cell, cjk_cell, tab_size);
    let left_px = (-scroll_x).max(px(0.));
    let right_px = (left_px + viewport_width.max(px(200.))).max(left_px + px(200.));
    let len_bytes = line.len();
    let len_chars = line.len_chars();

    if len_bytes == len_chars {
        let has_leading_tab = line
            .slice(0..len_bytes.min(4096))
            .chunks()
            .any(|c| c.as_bytes().contains(&b'\t'));
        if !has_leading_tab {
            let start_col = ((f32::from(left_px) / f32::from(cell)).floor().max(0.) as usize)
                .saturating_sub(HORIZONTAL_WINDOW_OVERSCAN_CHARS)
                .min(len_bytes);
            let end_col = (((f32::from(right_px) / f32::from(cell)).ceil().max(0.) as usize)
                + HORIZONTAL_WINDOW_OVERSCAN_CHARS)
                .min(len_bytes)
                .max(start_col);
            let x_offset = cell * start_col as f32;
            return (start_col..end_col, x_offset, cell, full_line_width);
        }
    }

    let avg_char_px = if len_chars > 0 {
        (full_line_width / len_chars as f32).max(px(1.))
    } else {
        cell
    };
    let start_char = ((f32::from(left_px) / f32::from(avg_char_px))
        .floor()
        .max(0.) as usize)
        .saturating_sub(HORIZONTAL_WINDOW_OVERSCAN_CHARS)
        .min(len_chars);
    let end_char = (((f32::from(right_px) / f32::from(avg_char_px))
        .ceil()
        .max(0.) as usize)
        + HORIZONTAL_WINDOW_OVERSCAN_CHARS)
        .min(len_chars)
        .max(start_char);
    let start_byte = line.char_to_byte_idx(start_char);
    let end_byte = line.char_to_byte_idx(end_char);
    let x_offset = if start_byte <= 64 * 1024 {
        fast_unwrapped_line_width(
            line.slice(0..start_byte),
            mono_cell,
            avg_cell,
            cjk_cell,
            tab_size,
        )
    } else {
        avg_char_px * start_char as f32
    };
    (start_byte..end_byte, x_offset, avg_char_px, full_line_width)
}

fn line_number_len(total_lines: usize) -> usize {
    (total_lines.max(1).ilog10() as usize + 1).clamp(MIN_LINE_NUMBER_DIGITS, MAX_LINE_NUMBER_DIGITS)
}

fn displayed_line_number(number: usize) -> usize {
    number.min(MAX_DISPLAYED_LINE_NUMBER)
}
const FOLD_CHEVRON_RIGHT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>"#;
const FOLD_CHEVRON_DOWN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>"#;
const GUTTER_ICON_CHECK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>"#;
const GUTTER_ICON_WARNING_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>"#;
const GUTTER_ICON_ERROR_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>"#;
const GUTTER_ICON_SPINNER_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-6.219-8.56"/></svg>"#;

/// Combine highlight lists into ordered, non-overlapping runs.
///
/// This is the same endpoint sweep as [`gpui::combine_highlights`], but it
/// applies the active styles in input order. GPUI folds the active highlight
/// ids from a `HashSet`, so when two styles set the same property the winner
/// depends on hash iteration order: it changes with the ids of the styles in
/// the visible range and can even differ between identical compositions. Here
/// a later style always wins, which is the order the editor's decoration
/// layers document.
pub(super) fn combine_highlights(
    base: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    overrides: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let highlights: Vec<(Range<usize>, HighlightStyle)> = base
        .into_iter()
        .chain(overrides)
        .filter(|(range, _)| !range.is_empty())
        .collect::<Vec<_>>();

    let mut endpoints = Vec::with_capacity(highlights.len() * 2);
    for (ix, (range, _)) in highlights.iter().enumerate() {
        endpoints.push((range.start, ix, true));
        endpoints.push((range.end, ix, false));
    }
    endpoints.sort_unstable_by_key(|(position, _, _)| *position);

    let mut combined = Vec::with_capacity(highlights.len());
    let mut active: BTreeSet<usize> = BTreeSet::new();
    let mut position = 0;
    for (endpoint, id, is_start) in endpoints {
        if endpoint > position && !active.is_empty() {
            let style = active.iter().fold(HighlightStyle::default(), |style, id| {
                style.highlight(highlights[*id].1)
            });
            combined.push((position..endpoint, style));
        }
        position = endpoint;
        if is_start {
            active.insert(id);
        } else {
            active.remove(&id);
        }
    }
    combined
}

fn compose_decorations(
    mut styles: Vec<(Range<usize>, HighlightStyle)>,
    decorations: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    visible_byte_range: Range<usize>,
    active_ranges: Option<&[Range<usize>]>,
) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
    let mut clipped_decorations = Vec::new();
    for (range, style) in decorations {
        let range =
            range.start.max(visible_byte_range.start)..range.end.min(visible_byte_range.end);
        if range.is_empty() {
            continue;
        }
        if let Some(windows) = active_ranges {
            let mut idx = windows.partition_point(|w| w.end <= range.start);
            while idx < windows.len() && windows[idx].start < range.end {
                let lo = range.start.max(windows[idx].start);
                let hi = range.end.min(windows[idx].end);
                if lo < hi {
                    clipped_decorations.push((lo..hi, style));
                }
                idx += 1;
            }
        } else {
            clipped_decorations.push((range, style));
        }
    }

    if clipped_decorations.is_empty() {
        return (!styles.is_empty()).then_some(styles);
    }
    if styles.is_empty() {
        styles.push((visible_byte_range.clone(), HighlightStyle::default()));
    }

    // Decorations are application-authored overrides and must win over syntax
    // and semantic highlighting when both set the same style property.
    Some(combine_highlights(styles, clipped_decorations))
}

fn compose_decoration_collections<'a>(
    mut styles: Vec<(Range<usize>, HighlightStyle)>,
    collections: impl IntoIterator<Item = &'a [TextDecoration]>,
    visible_byte_range: Range<usize>,
    active_ranges: Option<&[Range<usize>]>,
) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
    // Apply collections in reverse creation order so the first collection is
    // composed last and retains its documented precedence.
    let collections = collections.into_iter().collect::<Vec<_>>();
    for decorations in collections.into_iter().rev() {
        styles = compose_decorations(
            styles,
            decorations
                .iter()
                .map(|decoration| (decoration.range.clone(), decoration.style)),
            visible_byte_range.clone(),
            active_ranges,
        )
        .unwrap_or_default();
    }

    (!styles.is_empty()).then_some(styles)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EditorScrollbarLayout {
    bounds: Bounds<Pixels>,
    scroll_size: Size<Pixels>,
    // Excludes editor padding from scroll range while the track still includes it.
    scroll_viewport_size: Size<Pixels>,
}

/// What the unwrapped width of the longest line depends on. While it holds,
/// prepaint reuses the stored width instead of copying the line and asking
/// the text system for it again on every frame.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LongestLineKey {
    document_revision: u64,
    row: usize,
    len: usize,
    font: gpui::Font,
    text_size: Pixels,
    wrap_width: Option<Pixels>,
    tab_size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct EditorScrollbarSnapshot {
    layout: EditorScrollbarLayout,
    cursor_scroll_offset: Point<Pixels>,
    soft_wrap: bool,
    line_height: Pixels,
    padding_top: Pixels,
    wrap_width: Option<Pixels>,
}

impl EditorScrollbarSnapshot {
    fn new<M: InputModeKind>(
        input_bounds: Bounds<Pixels>,
        last_layout: &LastLayout,
        scroll_size: Size<Pixels>,
        cursor_scroll_offset: Point<Pixels>,
        state: &InputBaseState<M>,
    ) -> Self {
        Self {
            layout: EditorScrollbarLayout::new(
                input_bounds,
                last_layout.line_number_width,
                scroll_size,
                state.editor_paddings,
            ),
            cursor_scroll_offset,
            soft_wrap: state.soft_wrap,
            line_height: last_layout.line_height,
            padding_top: state.editor_paddings.top,
            wrap_width: last_layout.wrap_width,
        }
    }
}

impl EditorScrollbarLayout {
    fn new(
        input_bounds: Bounds<Pixels>,
        line_number_width: Pixels,
        scroll_size: Size<Pixels>,
        paddings: Edges<Pixels>,
    ) -> Self {
        let left = if line_number_width == px(0.) {
            px(0.)
        } else {
            paddings.left + line_number_width - LINE_NUMBER_RIGHT_MARGIN
        };

        let bounds = Bounds::new(
            point(
                input_bounds.origin.x + left,
                input_bounds.origin.y - paddings.top,
            ),
            size(
                input_bounds.size.width - left + paddings.right,
                input_bounds.size.height + paddings.top + paddings.bottom,
            ),
        );

        Self {
            bounds,
            scroll_size: size(
                scroll_size.width - left + paddings.right + RIGHT_MARGIN,
                scroll_size.height,
            ),
            scroll_viewport_size: size(bounds.size.width, input_bounds.size.height),
        }
    }
}

pub(super) struct EditorScrollbar<M: InputModeKind> {
    state: Entity<InputBaseState<M>>,
}

impl<M: InputModeKind> EditorScrollbar<M> {
    pub(super) fn new(state: Entity<InputBaseState<M>>) -> Self {
        Self { state }
    }
}

impl<M: InputModeKind> IntoElement for EditorScrollbar<M> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<M: InputModeKind> Element for EditorScrollbar<M> {
    type RequestLayoutState = ();
    type PrepaintState = (Rc<[OverviewRulerMark]>, Option<AnyElement>);

    fn id(&self) -> Option<ElementId> {
        Some("editor-scrollbar".into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();

        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let state = self.state.read(cx);
        let Some(snapshot) = state.editor_scrollbar_snapshot.get() else {
            return (Rc::default(), None);
        };
        // Marks follow the track the theme gives the scrollbar.
        let track_width = Scrollbar::themed_track_width(cx);
        let ruler: Rc<[_]> = layout_overview_ruler(state, &snapshot, track_width).into();
        let scroll_handle = state.scroll_handle.clone();

        if scroll_handle.offset() != snapshot.cursor_scroll_offset {
            scroll_handle.set_offset(snapshot.cursor_scroll_offset);
        }

        let renderer = state.scrollbar_renderer.clone();
        let mut scrollbar = if let Some(renderer) = renderer {
            let presentation = super::EditorScrollbarContext {
                handle: scroll_handle,
                viewport: snapshot.layout.bounds,
                scroll_viewport: snapshot.layout.scroll_viewport_size,
                content: snapshot.layout.scroll_size,
                axis: if snapshot.soft_wrap {
                    crate::ScrollbarAxis::Vertical
                } else {
                    crate::ScrollbarAxis::Both
                },
            };
            renderer(presentation, window, cx)
        } else {
            // A code editor is a content reader: its scrollbar stays visible
            // instead of fading out after the idle hold. Textareas keep the
            // theme's auto-hide policy and stay out of the way.
            let mode = if state.is_code_editor() {
                ScrollbarMode::Always
            } else {
                cx.theme().scrollbar.mode()
            };
            if !snapshot.soft_wrap {
                Scrollbar::new(&scroll_handle)
            } else {
                Scrollbar::vertical(&scroll_handle)
            }
            .overview_target(
                (state.extras.overview_ruler_gutter_revision().is_some() && !ruler.is_empty())
                    .then(|| {
                        let ruler = ruler.clone();
                        Rc::new(move |position| {
                            overview_target(&ruler, &snapshot.layout, track_width, position)
                        }) as crate::scrollbar::OverviewTarget
                    }),
            )
            .mode(mode)
            .viewport_bounds(snapshot.layout.bounds)
            .scroll_viewport_size(snapshot.layout.scroll_viewport_size)
            .scroll_size(snapshot.layout.scroll_size)
            .top_inset(state.top_scroll_inset)
            .into_any_element()
        };

        scrollbar.prepaint_as_root(
            snapshot.layout.bounds.origin,
            snapshot.layout.bounds.size.into(),
            window,
            cx,
        );
        (ruler, Some(scrollbar))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Beneath the scrollbar, so its thumb passes over the marks and fades
        // without taking them along.
        for mark in prepaint.0.iter() {
            window.paint_quad(mark.quad.clone());
        }
        if let Some(scrollbar) = prepaint.1.as_mut() {
            scrollbar.paint(window, cx);
        }
    }
}

// Prepaint and retained state must use the same range, including after content shrinks.
pub(super) fn clamp_horizontal_scroll_offset(
    offset: Pixels,
    scroll_width: Pixels,
    input_width: Pixels,
    text_align: TextAlign,
) -> Pixels {
    let caret_clearance = if text_align == TextAlign::Left {
        px(0.)
    } else {
        -CURSOR_WIDTH
    };
    let min_offset = (input_width - scroll_width + caret_clearance).min(caret_clearance);
    offset.clamp(min_offset, px(0.))
}

fn clamp_vertical_scroll_offset(
    scroll_top: Pixels,
    scroll_height: Pixels,
    input_height: Pixels,
    max_scroll_y: Pixels,
) -> Pixels {
    scroll_top.clamp((input_height - scroll_height).min(px(0.)), max_scroll_y)
}

fn editor_gutter_bounds(
    input_bounds: Bounds<Pixels>,
    line_number_width: Pixels,
    ghost_lines_height: Pixels,
    paddings: Edges<Pixels>,
) -> Bounds<Pixels> {
    Bounds {
        origin: point(
            input_bounds.origin.x - paddings.left,
            input_bounds.origin.y - paddings.top,
        ),
        size: size(
            line_number_width + paddings.left,
            input_bounds.size.height + ghost_lines_height + paddings.top + paddings.bottom,
        ),
    }
}

/// Where a gutter or overview ruler decoration sits, in display rows.
#[derive(Clone, Debug, PartialEq)]
enum DecorationRows {
    /// The rows of every line the range touches. A range that starts inside a fold
    /// begins on the fold's row, which `folded_start` flags.
    Lines {
        rows: Range<usize>,
        folded_start: bool,
    },
    /// The boundary at the top of this row, for an empty range.
    Boundary(usize),
}

fn decoration_rows(text: &Rope, display_map: &DisplayMap, range: &Range<usize>) -> DecorationRows {
    let start_line = text.offset_to_point(range.start).row;
    let folded_start = display_map.is_buffer_line_hidden(start_line);
    let start = display_map.buffer_line_to_display_row(start_line);
    if range.is_empty() && !folded_start {
        let rows = display_map
            .buffer_line_to_display_row_range(start_line)
            .unwrap_or_default();
        // At a line's start the boundary is above it; anywhere else, such as the
        // end of a document without a final newline, below it.
        return DecorationRows::Boundary(if text.line_start_offset(start_line) == range.start {
            rows.start
        } else {
            rows.end
        });
    }
    let mut end_line = text.offset_to_point(range.end).row;
    // A half-open range ending at a line's start does not touch that line.
    if end_line > start_line && text.line_start_offset(end_line) == range.end {
        end_line -= 1;
    }
    let end = match display_map.buffer_line_to_display_row_range(end_line) {
        Some(rows) => rows.end,
        None => display_map.buffer_line_to_display_row(end_line) + 1,
    };
    DecorationRows::Lines {
        rows: start..end.max(start + 1),
        folded_start,
    }
}

/// The buffer bytes behind the visible rows, folded text included, so a query
/// finds every decoration that can paint in them. The end is the start of the
/// first line below the viewport, so it also takes a fold whose row is the last
/// one shown.
fn visible_buffer_span(
    text: &Rope,
    display_map: &DisplayMap,
    visible_range: &Range<usize>,
) -> Range<usize> {
    if visible_range.is_empty() {
        return 0..0;
    }
    let last_row = display_map.buffer_line_to_display_row(visible_range.end - 1);
    let end = if last_row + 1 < display_map.display_row_count() {
        text.line_start_offset(display_map.display_row_to_buffer_line(last_row + 1))
    } else {
        text.len()
    };
    text.line_start_offset(visible_range.start)..end
}

/// Overview ruler marks in display rows, sorted by lane and row. Painting keeps
/// them while the decorations, the text, the folds and the wrapping stay the same,
/// and only maps them onto the track each frame.
#[derive(Default)]
pub(super) struct OverviewRulerRows {
    key: Option<OverviewRulerKey>,
    rows: Vec<(OverviewRulerLane, OverviewColor, Range<usize>)>,
}

enum OverviewColor {
    Decoration { color: Option<Hsla>, fallback: bool },
    Diagnostic(DiagnosticSeverity),
}

#[derive(PartialEq)]
struct OverviewRulerKey {
    decorations: u64,
    sources: Option<(u64, u64)>,
    document: u64,
    wrap_rows: usize,
    display_rows: usize,
    wrap_width: Option<Pixels>,
    folds: Vec<FoldRange>,
}

impl OverviewRulerKey {
    fn matches<M: InputModeKind>(
        &self,
        state: &InputBaseState<M>,
        snapshot: &EditorScrollbarSnapshot,
        sources: Option<(u64, u64)>,
    ) -> bool {
        self.decorations == state.extras.overview_ruler_revision()
            && self.sources == sources
            && self.document == state.document_revision
            && self.wrap_rows == state.display_map.wrap_row_count()
            && self.display_rows == state.display_map.display_row_count()
            && self.wrap_width == snapshot.wrap_width
            && self.folds.as_slice() == state.display_map.folded_ranges()
    }
}

fn lane_index(lane: OverviewRulerLane) -> u8 {
    match lane {
        OverviewRulerLane::Left => 0,
        OverviewRulerLane::Center => 1,
        OverviewRulerLane::Right => 2,
        OverviewRulerLane::Full => 3,
    }
}

pub(super) struct OverviewRulerMark {
    quad: PaintQuad,
    lane: OverviewRulerLane,
    /// Projected coordinates before expanding the mark to its minimum height.
    target: Range<Pixels>,
    priority: u8,
    fallback: bool,
}

fn overview_content_height(layout: &EditorScrollbarLayout) -> Pixels {
    layout.scroll_size.height + layout.bounds.size.height - layout.scroll_viewport_size.height
}

fn overview_target(
    marks: &[OverviewRulerMark],
    layout: &EditorScrollbarLayout,
    track_width: Pixels,
    position: Point<Pixels>,
) -> Option<Pixels> {
    let prefer = if position.x < layout.bounds.right() - track_width / 2. {
        OverviewRulerLane::Left
    } else {
        OverviewRulerLane::Right
    };
    let mark = marks
        .iter()
        .filter(|mark| {
            position.y >= mark.quad.bounds.top() && position.y < mark.quad.bounds.bottom()
        })
        .min_by(|a, b| {
            let score = |mark: &OverviewRulerMark| {
                let distance =
                    (position.y - position.y.clamp(mark.target.start, mark.target.end)).abs();
                (
                    mark.lane == OverviewRulerLane::Full
                        || position.x < mark.quad.bounds.left()
                        || position.x >= mark.quad.bounds.right(),
                    mark.lane != prefer,
                    mark.fallback,
                    distance,
                    std::cmp::Reverse(mark.priority),
                )
            };
            score(a)
                .partial_cmp(&score(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;
    let target = position.y.clamp(mark.target.start, mark.target.end);
    let y = (target - layout.bounds.top()) / layout.bounds.size.height
        * overview_content_height(layout);
    let max = (layout.scroll_size.height - layout.scroll_viewport_size.height).max(px(0.));
    Some(-(y - layout.bounds.size.height / 2.).clamp(px(0.), max))
}

/// Overview ruler marks on the vertical track, `track_width` wide, at the right of
/// the scrollbar's bounds.
fn layout_overview_ruler<M: InputModeKind>(
    state: &InputBaseState<M>,
    snapshot: &EditorScrollbarSnapshot,
    track_width: Pixels,
) -> Vec<OverviewRulerMark> {
    let layout = &snapshot.layout;
    // The content height the thumb maps onto the track, padding included.
    let content_height = overview_content_height(layout);
    if content_height <= px(0.) || layout.bounds.size.height <= px(0.) {
        return Vec::new();
    }
    let diagnostics = state.diagnostics();
    let sources = state
        .extras
        .overview_ruler_gutter_revision()
        .map(|gutter| (gutter, diagnostics.map_or(0, |set| set.revision)));
    let mut cache = state.overview_ruler_rows.borrow_mut();
    if !cache
        .key
        .as_ref()
        .is_some_and(|key| key.matches(state, snapshot, sources))
    {
        let mut rows: Vec<_> = state
            .extras
            .overview_ruler_decorations()
            .into_iter()
            .map(|decoration| {
                (
                    decoration.lane(),
                    OverviewColor::Decoration {
                        color: decoration.color(),
                        fallback: false,
                    },
                    decoration.range().clone(),
                )
            })
            .collect();
        if sources.is_some() {
            rows.extend(
                state
                    .extras
                    .overview_ruler_gutter()
                    .into_iter()
                    .map(|mark| {
                        (
                            OverviewRulerLane::Left,
                            OverviewColor::Decoration {
                                color: mark.color(),
                                fallback: mark.is_fallback(),
                            },
                            mark.range().clone(),
                        )
                    }),
            );
            rows.extend(
                diagnostics
                    .into_iter()
                    .flat_map(|set| set.iter())
                    .map(|entry| {
                        (
                            OverviewRulerLane::Right,
                            OverviewColor::Diagnostic(entry.severity),
                            entry.range.clone(),
                        )
                    }),
            );
        }
        let mut rows: Vec<_> = rows
            .into_iter()
            .map(|(lane, color, range)| {
                let rows = match decoration_rows(&state.text, &state.display_map, &range) {
                    DecorationRows::Lines { rows, .. } => rows,
                    DecorationRows::Boundary(row) => row..row,
                };
                (lane, color, rows)
            })
            .collect();
        rows.sort_by_key(|(lane, _, rows)| (lane_index(*lane), rows.start));
        *cache = OverviewRulerRows {
            key: Some(OverviewRulerKey {
                decorations: state.extras.overview_ruler_revision(),
                sources,
                document: state.document_revision,
                wrap_rows: state.display_map.wrap_row_count(),
                display_rows: state.display_map.display_row_count(),
                wrap_width: snapshot.wrap_width,
                folds: state.display_map.folded_ranges().to_vec(),
            }),
            rows,
        };
    }
    if cache.rows.is_empty() {
        return Vec::new();
    }

    let track = Bounds::new(
        point(layout.bounds.right() - track_width, layout.bounds.top()),
        size(track_width, layout.bounds.size.height),
    );
    let scale = track.size.height / content_height;
    let y = |row: usize| {
        track.top()
            + (snapshot.padding_top + state.display_map.display_row_top(row, snapshot.line_height))
                * scale
    };
    let foreground = state.editor_style.foreground;
    let third = track.size.width / 3.;
    let mut marks: Vec<OverviewRulerMark> = Vec::new();
    for (lane, color, rows) in &cache.rows {
        let target = y(rows.start)..y(rows.end);
        // A short mark grows around its centre and stays inside the track.
        let height = (target.end - target.start)
            .max(MIN_OVERVIEW_RULER_MARK_HEIGHT)
            .min(track.size.height);
        let top =
            ((target.start + target.end - height) / 2.).clamp(track.top(), track.bottom() - height);
        let (color, priority, fallback) = match color {
            OverviewColor::Decoration { color, fallback } => {
                (color.unwrap_or(foreground), 0, *fallback)
            }
            OverviewColor::Diagnostic(severity) => (
                diagnostic_color(*severity, state.editor_style.diagnostics),
                match severity {
                    DiagnosticSeverity::Error => 4,
                    DiagnosticSeverity::Warning => 3,
                    DiagnosticSeverity::Info => 2,
                    DiagnosticSeverity::Hint => 1,
                },
                false,
            ),
        };
        if let Some(last) = marks.last_mut()
            && last.lane == *lane
            && last.priority == priority
            && last.fallback == fallback
            && last.quad.background == color.into()
            && top <= last.quad.bounds.bottom() + px(1.)
        {
            last.quad.bounds.size.height = last
                .quad
                .bounds
                .size
                .height
                .max(top + height - last.quad.bounds.top());
            last.target.end = last.target.end.max(target.end);
            continue;
        }
        let (left, width) = match lane {
            OverviewRulerLane::Left if sources.is_some() => (px(1.), px(3.)),
            OverviewRulerLane::Right if sources.is_some() => (track.size.width - px(4.), px(3.)),
            OverviewRulerLane::Left => (px(0.), third),
            OverviewRulerLane::Center => (third, third),
            OverviewRulerLane::Right => (third * 2., third),
            OverviewRulerLane::Full => (px(0.), track.size.width),
        };
        marks.push(OverviewRulerMark {
            quad: fill(
                Bounds::new(point(track.left() + left, top), size(width, height)),
                color,
            ),
            lane: *lane,
            target,
            priority,
            fallback,
        });
    }
    if sources.is_some() {
        marks.sort_by_key(|mark| (!mark.fallback, mark.priority));
    }
    marks
}

use super::MASK_CHAR;

/// Convert a byte offset in the original text to a byte offset in the masked display string.
///
/// The masked string consists of `MASK_CHAR` repeated once per character in the original text.
/// Since `MASK_CHAR` may be multi-byte in UTF-8, the byte offset in the masked string is
/// `char_index * MASK_CHAR.len_utf8()`.
fn masked_display_offset(text: &Rope, original_offset: usize) -> usize {
    text.offset_to_char_index(original_offset) * MASK_CHAR.len_utf8()
}

/// Move the IME marked range (tracked against the original text) into the display text
/// coordinate space, so that a run boundary can't land inside a multi-byte `MASK_CHAR`
/// and panic text shaping on a non-char-boundary slice.
fn ime_marked_display_range(
    text: &Rope,
    marked_range: Option<Range<usize>>,
    masked: bool,
) -> Option<Range<usize>> {
    let marked = marked_range?;
    if masked {
        Some(masked_display_offset(text, marked.start)..masked_display_offset(text, marked.end))
    } else {
        Some(marked)
    }
}

/// Viewport capacity in display rows, independent of logical buffer lines.
///
/// Shared by both scroll-into-view paths (`layout_cursors` and
/// `scroll_to_with_padding`) so they agree on the visible-line count even
/// when soft-wrapped lines make logical and display rows diverge.
pub(super) fn viewport_visible_lines(viewport_height: Pixels, line_height: Pixels) -> usize {
    (viewport_height / line_height) as usize
}

/// Minimum pixel padding the cursor is kept clear of the viewport's
/// top/bottom edges before auto-scroll engages. Backs
/// [`InputBaseState::cursor_surrounding_lines`].
///
/// Auto-grow uses one line. Otherwise `None` falls back to the historical
/// heuristic ([`BOTTOM_MARGIN_ROWS`] lines, or one line on small
/// viewports); `Some(n)` uses `n` lines. The result is saturated against
/// half the viewport so an oversized override can't invert the
/// top/bottom thresholds into a scroll feedback loop. `visible_lines` is the
/// viewport capacity in display rows, independent of logical buffer lines.
pub(super) fn cursor_surrounding_padding(
    is_auto_grow: bool,
    override_lines: Option<usize>,
    visible_lines: usize,
    line_height: Pixels,
) -> Pixels {
    if is_auto_grow {
        return line_height;
    }
    let raw = match override_lines {
        Some(lines) => lines as f32 * line_height,
        None => {
            if visible_lines < BOTTOM_MARGIN_ROWS * 8 {
                line_height
            } else {
                BOTTOM_MARGIN_ROWS * line_height
            }
        }
    };
    // Saturate against half the viewport so top + bottom margins can coexist.
    let viewport_half = (visible_lines as f32 * line_height).half();
    raw.min(viewport_half)
}

/// Reveal the whole visual row without changing the usual edge clearance.
/// Reserve the row's height below its insertion position before allocating
/// top padding. A viewport shorter than a row can only align its start.
pub(super) fn reveal_row(
    offset: Pixels,
    row_top: Pixels,
    line_height: Pixels,
    viewport_height: Pixels,
    top_inset: Pixels,
    edge_padding: Pixels,
    max_scroll_y: Pixels,
) -> Pixels {
    let row_height = line_height.min(viewport_height);
    let bottom = edge_padding.max(row_height).min(viewport_height);
    let top_clearance = if top_inset > px(0.) {
        let extra = edge_padding.max(line_height * 2.);
        (top_inset + extra).min((viewport_height - bottom).max(top_inset))
    } else {
        edge_padding.min(viewport_height - bottom)
    };
    offset
        .clamp(top_clearance - row_top, viewport_height - bottom - row_top)
        .min(max_scroll_y)
}

/// Pixel height of the empty area below the last line in the editor's
/// scrollable region. Backs [`InputBaseState::scroll_beyond_last_line`].
///
/// `0` outside code-editor mode. Inside it, `None` is half the viewport
/// (floored at [`BOTTOM_MARGIN_ROWS`] line-heights); `Some(n)` is exactly
/// `n` line-heights.
fn empty_bottom_height(
    is_code_editor: bool,
    override_rows: Option<usize>,
    viewport_height: Pixels,
    line_height: Pixels,
) -> Pixels {
    if !is_code_editor {
        return px(0.);
    }
    match override_rows {
        Some(rows) => rows as f32 * line_height,
        None => viewport_height.half().max(BOTTOM_MARGIN_ROWS * line_height),
    }
}

/// What folded lines draw: a background across the editor, under the text,
/// and a placeholder after the text.
#[derive(Default)]
struct FoldedLines {
    backgrounds: Vec<PaintQuad>,
    placeholders: Vec<AnyElement>,
}

struct HunkSectionLayout {
    line: usize,
    added: usize,
    deleted_background: Hsla,
    added_background: Hsla,
    boundary: usize,
    index: usize,
}

#[derive(Default)]
struct HunkLayout {
    backgrounds: Vec<PaintQuad>,
    deleted_lines: Vec<(Point<Pixels>, ShapedLine)>,
    toolbar: Option<AnyElement>,
    toolbar_hover: Option<Bounds<Pixels>>,
}

struct LaidOutLineOverlay {
    element: AnyElement,
    hover_bounds: Bounds<Pixels>,
    was_hovered: bool,
}

struct FoldSlot {
    buffer_line: usize,
    is_folded: bool,
    slot_hitbox: Option<Hitbox>,
    fold_icon: Option<gpui::AnyElement>,
    gutter_icon: Option<gpui::AnyElement>,
}

/// Layout information for fold icons and fold-column gutter icons.
struct FoldIconLayout {
    /// Hitbox for the line number area (used for hover detection)
    line_number_hitbox: Hitbox,
    /// Per-row slot items in the fold column
    slots: Vec<FoldSlot>,
}

struct GutterMark {
    quad: PaintQuad,
    placement: GutterDecorationPlacement,
    action: Option<usize>,
    hitbox: Option<Hitbox>,
    fallback: bool,
    tooltip: Option<SharedString>,
    tooltip_trigger: Option<AnyElement>,
}

fn prioritize_gutter_marks(marks: Vec<GutterMark>) -> Vec<GutterMark> {
    let (fold_edge, left_edge): (Vec<_>, Vec<_>) = marks
        .into_iter()
        .partition(|mark| mark.placement == GutterDecorationPlacement::FoldEdge);
    let mut prioritized = prioritize_left_edge_gutter_marks(left_edge);
    prioritized.extend(fold_edge);
    prioritized
}

fn prioritize_left_edge_gutter_marks(marks: Vec<GutterMark>) -> Vec<GutterMark> {
    if marks.iter().all(|mark| !mark.fallback) {
        return marks;
    }
    let (fallback, foreground): (Vec<_>, Vec<_>) =
        marks.into_iter().partition(|mark| mark.fallback);
    let mut occupied = foreground
        .iter()
        .map(|mark| {
            let bounds = mark.quad.bounds;
            let padding = if mark.action.is_some() {
                (GUTTER_MIN_HIT_HEIGHT - bounds.size.height)
                    .max(px(0.))
                    .half()
            } else {
                px(0.)
            };
            bounds.top() - padding..bounds.bottom() + padding
        })
        .collect::<Vec<_>>();
    occupied.sort_unstable_by_key(|range| range.start);
    let mut marks = Vec::new();
    for mark in fallback {
        let mut top = mark.quad.bounds.top();
        let bottom = mark.quad.bounds.bottom();
        let mut push = |from, to| {
            let mut quad = mark.quad.clone();
            quad.bounds.origin.y = from;
            quad.bounds.size.height = to - from;
            marks.push(GutterMark {
                quad,
                placement: GutterDecorationPlacement::LeftEdge,
                action: mark.action,
                hitbox: None,
                fallback: true,
                tooltip: mark.tooltip.clone(),
                tooltip_trigger: None,
            });
        };
        for range in occupied.iter().take_while(|range| range.start < bottom) {
            if range.end <= top {
                continue;
            }
            if range.start > top {
                push(top, range.start);
            }
            top = range.end;
            if top >= bottom {
                break;
            }
        }
        if top < bottom {
            push(top, bottom);
        }
    }
    marks.extend(foreground);
    marks
}

struct GutterTooltip(SharedString);

impl gpui::Render for GutterTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let colors = cx.theme().tokens.colors;
        crate::Tooltip::new("editor-gutter-tooltip")
            .rounded(px(4.))
            .px(px(7.))
            .py(px(4.))
            .bg(colors.surface)
            .text_color(colors.surface_foreground)
            .border_1()
            .border_color(colors.border)
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

#[derive(Default)]
struct GutterPointer {
    exited: Cell<bool>,
    window_hovered: Cell<bool>,
}

pub(super) struct TextElement<M: InputModeKind> {
    pub(crate) state: Entity<InputBaseState<M>>,
    placeholder: SharedString,
}

impl<M: InputModeKind> TextElement<M> {
    pub(super) fn new(state: Entity<InputBaseState<M>>) -> Self {
        Self {
            state,
            placeholder: SharedString::default(),
        }
    }

    /// Set the placeholder text of the input field.
    pub(super) fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    fn paint_mouse_listeners(&mut self, hitbox: &Hitbox, window: &mut Window, _: &mut App) {
        // Text with room to scroll keeps the wheel from the scroll areas
        // around it; its own listener scrolls it in the bubble phase.
        window.on_mouse_event({
            let state = self.state.clone();
            let hitbox = hitbox.id;
            move |event: &gpui::ScrollEvent, phase, window, cx| {
                if phase.capture()
                    && hitbox.should_handle_scroll(window)
                    && state.read(cx).takes_scroll(event.delta.content_delta())
                {
                    crate::scroll_bounce::claim_scroll(hitbox, cx);
                }
            }
        });

        // Every touch is offered as a drag first; that is how a tap's mouse
        // events are later told apart from a mouse's.
        window.on_mouse_event(move |event: &TouchDragEvent, phase, _, cx| {
            if phase.capture() && event.phase == TouchPhase::Started {
                crate::GlobalState::note_touch(cx);
            }
        });

        // A long press is touch's way to select: the word under the finger,
        // then whatever the finger sweeps over. Claiming it keeps the moves
        // out of the pan recognizer, so the input does not scroll instead.
        window.on_mouse_event({
            let state = self.state.clone();
            let hitbox = hitbox.clone();
            move |event: &LongPressEvent, phase, window, cx| {
                if !phase.bubble() {
                    return;
                }
                if event.phase == TouchPhase::Started {
                    if window.default_prevented() || !hitbox.is_hovered(window) {
                        return;
                    }
                    if !state.update(cx, |state, cx| state.on_long_press(event, window, cx)) {
                        return;
                    }
                    window.capture_long_press(&state);
                } else if !window.has_long_press_capture(&state) {
                    return;
                } else {
                    state.update(cx, |state, cx| {
                        state.on_long_press(event, window, cx);
                    });
                }
                window.prevent_default();
                cx.stop_propagation();
            }
        });

        window.on_mouse_event({
            let state = self.state.clone();
            let hitbox = hitbox.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                if !hitbox.is_hovered(window) && window.is_pointer_motion() {
                    // An already visible popup owns its own pointer handoff.
                    M::leave_hover_hitbox(&state, cx);
                }
                let is_middle_column_drag = event.pressed_button == Some(MouseButton::Middle)
                    && state.read(cx).column_select_start.is_some();
                if event.dragging() || is_middle_column_drag {
                    state.update(cx, |state, cx| {
                        state.on_drag_move(event, window, cx);
                    });
                } else if !window.has_long_press_capture(&state)
                    && (state.read(cx).selecting || state.read(cx).column_select_start.is_some())
                {
                    state.update(cx, |state, cx| {
                        let had_alt_drag = state.alt_drag_mode.is_some();
                        state.end_mouse_selection();
                        if had_alt_drag {
                            cx.notify();
                        }
                    });
                }
            }
        });

        if M::CODE_EDITOR {
            let state = self.state.clone();
            window.on_mouse_event(move |_: &gpui::MouseDownEvent, phase, _, cx| {
                if phase.capture() {
                    M::cancel_pending_keyboard_hover(&state, cx);
                }
            });
        }

        window.on_mouse_event({
            let state = self.state.clone();
            move |_: &gpui::MouseExitEvent, phase, _, cx| {
                if phase.capture() {
                    M::leave_hover_hitbox(&state, cx);
                }
            }
        });

        window.on_mouse_event({
            let state = self.state.clone();
            move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture()
                    && matches!(
                        event.button,
                        MouseButton::Left | MouseButton::Right | MouseButton::Middle
                    )
                    && !window.has_long_press_capture(&state)
                    && (state.read(cx).selecting || state.read(cx).column_select_start.is_some())
                {
                    state.update(cx, |state, cx| {
                        let had_alt_drag = state.alt_drag_mode.is_some();
                        state.end_mouse_selection();
                        if had_alt_drag {
                            cx.notify();
                        }
                    });
                }
            }
        });
    }

    pub(super) fn reflow_around_viewport(
        state: &mut InputBaseState<M>,
        line_height: Pixels,
        window: Option<&mut Window>,
        update: impl FnOnce(&mut InputBaseState<M>) -> bool,
    ) -> bool {
        let current = state.scroll_handle.offset();
        let deferred = state.deferred_scroll_offset;
        let padding = state.editor_paddings.top;
        let projected = state.projected_rows.is_some();
        let capture = |map: &DisplayMap, scroll: Point<Pixels>| {
            let top = (-scroll.y - padding).max(px(0.));
            let row = map.display_row_at_y(top, line_height);
            // Inside an inline hunk, anchor to the following source row.
            let row = if !projected && map.block_row_count() != 0 {
                map.display_row_to_wrap_row(row)
                    .and_then(|wrap_row| map.wrap_row_to_display_row(wrap_row))
                    .unwrap_or_else(|| {
                        map.nearest_visible_display_row(map.wrap_row_count().saturating_sub(1))
                    })
            } else {
                row
            };
            let old_top = map.display_row_top(row, line_height);
            let old_height = map.display_row_top(row + 1, line_height) - old_top;
            let line = map.projected_buffer_line(row);
            let line_offset = row.saturating_sub(map.buffer_line_to_display_row(line));
            let anchor = map.display_pos_to_buffer_pos(crate::input::DisplayPoint::new(row, 0));
            move |map: &DisplayMap| {
                let row = if projected {
                    let top = map.buffer_line_to_display_row(line);
                    let height = map.buffer_line_to_display_row(line + 1).saturating_sub(top);
                    top + line_offset.min(height.saturating_sub(1))
                } else {
                    map.buffer_pos_to_display_pos(anchor).row
                };
                let new_top = map.display_row_top(row, line_height);
                let new_height = map.display_row_top(row + 1, line_height) - new_top;
                let inset = top - old_top;
                let new_inset = if projected && new_height <= inset && inset < old_height {
                    (new_height - px(0.01)).max(px(0.))
                } else {
                    inset
                };
                point(
                    scroll.x,
                    scroll.y - ((new_top - old_top) + (new_inset - inset)),
                )
            }
        };
        let target_anchor = deferred.map(|offset| capture(&state.display_map, offset));
        // An incoming keyboard target and the currently displayed viewport
        // can reference different rows during an animated reveal.
        let viewport_anchor = (deferred.is_none() || state.pending_scroll_navigation)
            .then(|| capture(&state.display_map, current));
        if !update(state) {
            return false;
        }
        if state.input_bounds.size.height > px(0.) {
            let total_wrapped_lines =
                state.display_map.wrap_row_count() + state.display_map.block_row_count();
            let empty_bottom = empty_bottom_height(
                state.is_code_editor(),
                state.scroll_beyond_last_line,
                state.input_bounds.size.height,
                line_height,
            );
            state.scroll_size.height = (state
                .display_map
                .display_row_top(total_wrapped_lines, line_height)
                + empty_bottom)
                .max(state.input_bounds.size.height);
        }
        if let Some(anchor) = viewport_anchor {
            let next = anchor(&state.display_map);
            let delta = next - current;
            state.scroll_handle.set_offset(next);
            state.reflow_scroll_delta_y += delta.y;
            if let Some(window) = window {
                state.scroll_handle.smooth_scroll().shift_wheel(delta, window);
            } else {
                state.scroll_handle.smooth_scroll().shift_wheel_pending(delta);
            }
        }
        if let Some(anchor) = target_anchor {
            state.deferred_scroll_offset = Some(anchor(&state.display_map));
        }
        true
    }

    fn reveal_edited_caret(&self, line_height: Pixels, viewport_height: Pixels, cx: &mut App) {
        let state = self.state.read(cx);
        if !state.pending_edit_reveal
            || state.deferred_scroll_offset.is_some()
            || state.auto_scroll.is_active()
        {
            return;
        }
        let row = state
            .display_map
            .offset_to_display_row(state.cursor(), state.cursor_line_end_affinity);
        let row_top = state.display_map.display_row_top(row, line_height);
        let caret_height = CARET_HEIGHT_FRACTION * line_height;
        let offset = state.scroll_handle.offset();
        let y = reveal_row(
            offset.y,
            row_top + (line_height - caret_height) / 2.,
            caret_height,
            viewport_height,
            state.top_scroll_inset,
            px(0.),
            state.max_scroll_y(),
        );
        if y != offset.y {
            state.scroll_handle.set_offset(point(offset.x, y));
        }
    }

    fn resolve_projected_scroll(
        state: &mut InputBaseState<M>,
        request: ProjectedScroll,
        line_height: Pixels,
        viewport_height: Pixels,
    ) {
        state.deferred_scroll_offset = Some(Self::projected_scroll_offset(
            state,
            request,
            line_height,
            viewport_height,
        ));
    }

    fn projected_scroll_offset(
        state: &InputBaseState<M>,
        request: ProjectedScroll,
        line_height: Pixels,
        viewport_height: Pixels,
    ) -> Point<Pixels> {
        let map = &state.display_map;
        let (row, inset) = match request {
            ProjectedScroll::Line { line, inset } => (map.buffer_line_to_display_row(line), inset),
            ProjectedScroll::Caret {
                context_lines,
                leading_block,
                inset,
            } => {
                let row = leading_block
                    .and_then(|line| map.block_start(line))
                    .unwrap_or_else(|| {
                        map.offset_to_display_row(state.cursor(), state.cursor_line_end_affinity)
                    });
                let inset = inset.unwrap_or_else(|| {
                    (context_lines * line_height).min((viewport_height - line_height).max(px(0.)))
                });
                (row, inset)
            }
            ProjectedScroll::Viewport {
                position,
                inset,
                horizontal,
            } => {
                let offset = state.text.position_to_offset(&position);
                let row = map.offset_to_display_row(offset, false);
                let top = map.display_row_top(row, line_height) + inset.clamp(px(0.), line_height);
                let y = if top == px(0.) {
                    px(0.)
                } else {
                    -top - state.editor_paddings.top
                };
                return point(horizontal, y);
            }
        };
        let y = inset - map.display_row_top(row, line_height);
        point(state.scroll_handle.offset().x, y)
    }

    fn begin_scroll_navigation(
        &self,
        line_height: Pixels,
        viewport_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state = self.state.read(cx);
        if !state.pending_scroll_navigation
            || state.last_layout.is_none()
            || !cx.smooth_scrolling()
            || cx.reduce_motion()
        {
            return;
        }
        let Some(target) = state.deferred_scroll_offset else {
            return;
        };
        let projected = state.pending_projected_scroll;
        let caret = state.cursor();
        let reveal = state.pending_caret_reveal;
        let (offset, affinity) = reveal.map_or((caret, state.cursor_line_end_affinity), |reveal| {
            (reveal.offset, reveal.line_end_affinity)
        });
        let revision = state.document_revision;
        let row_top = move |state: &InputBaseState<M>, height| {
            let row = state.display_map.offset_to_display_row(offset, affinity);
            state.display_map.display_row_top(row, height)
        };
        let clamp_y = |state: &InputBaseState<M>, y, height, viewport| {
            let map = &state.display_map;
            let rows = map.wrap_row_count() + map.block_row_count();
            let content = map.display_row_top(rows, height)
                + empty_bottom_height(
                    state.is_code_editor(),
                    state.scroll_beyond_last_line,
                    viewport,
                    height,
                );
            clamp_vertical_scroll_offset(y, content, viewport, state.max_scroll_y())
        };
        let current = state.scroll_offset();
        let top = row_top(state, line_height);
        // A frame of the previous animation may have run after the key was
        // dispatched. Reveal from the current viewport in the updated wrap map.
        let y = match (projected, reveal) {
            (None, Some(reveal)) => {
                reveal.scroll_y(state, current.y, top, line_height, viewport_height)
            }
            _ => target.y,
        };
        let target = point(target.x, clamp_y(state, y, line_height, viewport_height));
        let scroll = state.scroll_handle.smooth_scroll();
        if current == target {
            scroll.cancel_navigation();
            self.state.update(cx, |state, _| {
                state.deferred_scroll_offset = Some(target);
            });
            return;
        }
        let inset = target.y + top;
        // Reflow adjusts the physical offset to keep the same source row in
        // view. Retarget in the existing curve's coordinates to keep its speed.
        let start_y = if scroll.is_navigating() {
            state.navigation_y
        } else {
            current.y
        };
        let start = point(current.x, start_y);
        let target = point(target.x, start_y + (target.y - current.y));
        self.state.update(cx, |state, _| {
            state.deferred_scroll_offset = None;
            state.overscroll.reset();
            state.navigation_y = start_y;
        });
        let editor = self.state.downgrade();
        scroll.navigate(
            start,
            target,
            viewport_height,
            window,
            cx,
            move |last, next, _, cx| {
                editor
                    .update(cx, |state, cx| {
                        // The frame callback runs before prepaint can install the
                        // queued keyboard target. Sample this curve through the
                        // handoff so the new target can inherit its velocity.
                        if state.document_revision != revision
                            || (state.cursor() != caret
                                && (projected.is_some() || !state.pending_scroll_navigation))
                        {
                            return None;
                        }
                        let current = state.scroll_offset();
                        let height = state.line_height().unwrap_or(line_height);
                        let viewport = state.input_bounds.size.height;
                        let y = projected.map_or_else(
                            || inset - row_top(state, height),
                            |request| {
                                Self::projected_scroll_offset(state, request, height, viewport).y
                            },
                        );
                        let y = clamp_y(state, y, height, viewport);
                        let y = if next == target {
                            y
                        } else if target.y == last.y {
                            current.y
                        } else {
                            current.y + (y - current.y) * ((next.y - last.y) / (target.y - last.y))
                        };
                        state.scroll_handle.set_offset(point(next.x, y));
                        state.navigation_y = next.y;
                        cx.notify();
                        Some(next)
                    })
                    .ok()
                    .flatten()
            },
        );
    }

    fn active_caret_selection(state: &InputBaseState<M>) -> CursorSelection {
        let mut selection = *state.active_selection();
        if let Some(marked) = state.ime_marked_range {
            selection.place_at(marked.end, None);
        }
        selection
    }

    /// Lays out the carets and updates the scroll position for the active one.
    fn layout_cursors(
        &self,
        last_layout: &LastLayout,
        bounds: &mut Bounds<Pixels>,
        scroll_size: Size<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> (Vec<CursorRenderInfo>, Point<Pixels>, Option<usize>, bool) {
        let state = self.state.read(cx);

        let line_height = last_layout.line_height;
        let visible_range = &last_layout.visible_range;
        let lines = &last_layout.lines;
        let line_number_width = last_layout.line_number_width;

        let active_selection = Self::active_caret_selection(state);
        let edited = state.pending_edit_reveal;
        let navigating = state.scroll_handle.smooth_scroll().is_navigating();
        let jump = matches!(
            state.pending_projected_scroll,
            Some(ProjectedScroll::Caret { .. })
        );
        let mut scroll_offset = state.scroll_handle.offset();
        let mut current_row = None;
        let mut resize_reveal_owned = false;
        let mut cursor_infos: Vec<CursorRenderInfo> = Vec::with_capacity(state.selections.len());

        // Padding kept between the cursor and the viewport's top/bottom
        // edges, used by the auto-scroll-into-view computation below.
        let top_bottom_margin = cursor_surrounding_padding(
            state.mode.is_auto_grow(),
            state.cursor_surrounding_lines,
            viewport_visible_lines(bounds.size.height, line_height),
            line_height,
        );

        // Keep a visible, focused caret visible when its viewport reflows, but
        // do not undo deliberate scrolling away from an unchanged selection.
        let resized = state.last_bounds.is_some_and(|old| old.size != bounds.size)
            || state
                .last_layout
                .as_ref()
                .is_some_and(|old| old.line_height != line_height);
        let reveal_on_resize = resized
            && !navigating
            && state.deferred_scroll_offset.is_none()
            && state.focus_handle.is_focused(window)
            && state.prepaint_caret_geometry.is_some_and(|old| {
                // An unshaped caret has provisional x until the notified
                // repaint. Consecutive resize frames retain ownership only
                // while no intervening scroll changed the viewport.
                if old.resize_reveal_owned {
                    return old.scroll_offset() == scroll_offset;
                }
                let caret = old.cursor_bounds();
                let viewport = old.input_bounds();
                let top = caret.top() + scroll_offset.y;
                // Cached x already contains its painted scroll; account only
                // for a wheel offset change since that geometry was produced.
                let left = caret.left() + scroll_offset.x - old.scroll_offset().x;
                top >= viewport.top()
                    && top + caret.size.height <= viewport.bottom()
                    && left >= viewport.left()
                    && left + caret.size.width <= viewport.right()
            });

        // Resolve a cursor or selection endpoint to a content-space position.
        let visible_buffer_lines = &last_layout.visible_buffer_lines;
        let caret_for = |row: usize, offset: usize, affinity: bool| -> Point<Pixels> {
            // y of the top of buffer line `row` in content space.
            let map = &state.display_map;
            let top = map.display_row_top(map.buffer_line_to_display_row(row), line_height);
            let line_origin = point(px(0.), top);

            if let Some(vi) = visible_buffer_lines.iter().position(|&bl| bl == row) {
                let line = &lines[vi];
                let line_start = last_layout.visible_line_byte_offsets[vi];
                let local = offset.saturating_sub(line_start);
                if let Some(pos) = line.position_for_index(local, last_layout, affinity) {
                    return line_origin + pos;
                }
            }
            if state.masked {
                return line_origin;
            }
            point(
                px(0.),
                map.display_row_top(map.offset_to_display_row(offset, affinity), line_height),
            )
        };

        let cursor_height = CARET_HEIGHT_FRACTION * line_height;

        for selection in state.selections.iter() {
            let is_active = selection.id == active_selection.id;
            if !is_active && state.modal_block.is_some() {
                continue;
            }
            let mut selected_range = if is_active {
                active_selection
            } else {
                *selection
            };
            let mut cursor = if is_active {
                state.cursor()
            } else {
                selected_range.cursor_offset()
            };
            let selection_changed = state.last_selected_range != Some(selected_range);
            let is_selected_all =
                state.modal_head.is_none() && selected_range.len() == state.text.len();

            // Buffer rows from the raw (pre-mask) offsets, used to locate the cursor line.
            let cursor_row = state.text.offset_to_point(cursor).row;

            // Skip inactive cursors that are far outside the visible range. The
            // active cursor is always processed so scroll tracking keeps working.
            if !is_active
                && (cursor_row + 2 < visible_range.start || cursor_row > visible_range.end + 2)
            {
                continue;
            }

            let block_end = state.modal_editing.then(|| {
                let end = state.grapheme_boundary(cursor.saturating_add(1), Bias::Right);
                if state.masked {
                    masked_display_offset(&state.text, end)
                } else {
                    end
                }
            });
            let sel_start_row = state.text.offset_to_point(selected_range.start).row;
            let sel_end_row = state.text.offset_to_point(selected_range.end).row;
            if state.masked {
                selected_range.start = masked_display_offset(&state.text, selected_range.start);
                selected_range.end = masked_display_offset(&state.text, selected_range.end);
                cursor = masked_display_offset(&state.text, cursor);
            }

            let affinity = is_active && state.cursor_line_end_affinity;
            let cursor_pos = caret_for(cursor_row, cursor, affinity);
            let cursor_start = caret_for(sel_start_row, selected_range.start, false);
            let cursor_end = caret_for(sel_end_row, selected_range.end, false);

            if is_active {
                current_row = Some(cursor_row);

                let auto_scrolling = state.auto_scroll.is_active();
                if (selection_changed || reveal_on_resize || edited || jump) && !is_selected_all {
                    // Resize-follow owns only vertical visibility. An unshaped
                    // target has no reliable x; retain the existing x offset.
                    if selection_changed || edited || jump {
                        // Right-aligned carets are clamped instead of scrolling.
                        let safety_margin = match last_layout.text_align {
                            TextAlign::Left if !edited => RIGHT_MARGIN,
                            TextAlign::Right => px(0.),
                            _ => CURSOR_WIDTH,
                        };
                        scroll_offset.x = if scroll_offset.x + cursor_pos.x
                            > (bounds.size.width - line_number_width - safety_margin)
                        {
                            bounds.size.width - line_number_width - safety_margin - cursor_pos.x
                        } else if scroll_offset.x + cursor_pos.x < px(0.) {
                            -cursor_pos.x
                        } else {
                            scroll_offset.x
                        };
                    }

                    // Vertical cursor-follow is suppressed while auto-scroll manages the y axis,
                    // to prevent fighting the background scroll task.
                    if !auto_scrolling && !navigating && !edited {
                        scroll_offset.y = reveal_row(
                            scroll_offset.y,
                            cursor_pos.y,
                            line_height,
                            bounds.size.height,
                            state.top_scroll_inset,
                            top_bottom_margin,
                            state.max_scroll_y(),
                        );
                        resize_reveal_owned = reveal_on_resize;
                    }

                    // For selection to move scroll
                    if state.modal_head.is_none() && !edited && selected_range.reversed {
                        if selection_changed && scroll_offset.x + cursor_start.x < px(0.) {
                            // selection start is out of left
                            scroll_offset.x = -cursor_start.x;
                        }
                        if !auto_scrolling
                            && !navigating
                            && scroll_offset.y + cursor_start.y < state.top_scroll_inset
                        {
                            // selection start is out of top
                            scroll_offset.y = state.top_scroll_inset - cursor_start.y;
                        }
                    } else if state.modal_head.is_none() && !edited {
                        // TODO: Consider to remove this part,
                        // maybe is not necessary (But selection_reversed is needed).
                        if selection_changed && scroll_offset.x + cursor_end.x <= px(0.) {
                            // selection end is out of left
                            scroll_offset.x = -cursor_end.x;
                        }
                        if !auto_scrolling
                            && !navigating
                            && scroll_offset.y + cursor_end.y <= state.top_scroll_inset
                        {
                            // selection end is out of top
                            scroll_offset.y = state.top_scroll_inset - cursor_end.y;
                        }
                    }
                }
            }

            // Apply the final horizontal offset to every caret after cursor-follow and
            // deferred scrolling have been resolved, regardless of selection order.
            let extra_columns = state
                .modal_block
                .as_ref()
                .map_or(0, |block| block.caret_columns);
            let cursor_x = bounds.left()
                + cursor_pos.x
                + line_number_width
                + extra_columns * last_layout.space_width;
            let mut block_glyphs = None;
            let cursor_width = if state.modal_editing && extra_columns > 0 {
                last_layout.space_width
            } else if let Some(next) = block_end {
                visible_buffer_lines
                    .iter()
                    .position(|&row| row == cursor_row)
                    .and_then(|index| {
                        let line = &lines[index];
                        let start = last_layout.visible_line_byte_offsets[index];
                        let local = cursor.checked_sub(start)?;
                        let end = next.checked_sub(start)?;
                        let (wrapped_row, glyphs, width) =
                            line.block_caret(local, end, affinity)?;
                        block_glyphs = Some((index, wrapped_row, glyphs));
                        Some(width)
                    })
                    .unwrap_or(last_layout.space_width)
            } else {
                CURSOR_WIDTH
            };
            cursor_infos.push(CursorRenderInfo {
                bounds: Bounds::new(
                    point(
                        cursor_x,
                        bounds.top() + cursor_pos.y + ((line_height - cursor_height) / 2.),
                    ),
                    size(cursor_width, cursor_height),
                ),
                is_active,
                block_glyphs,
            });
        }

        if let Some(deferred_scroll_offset) = state.deferred_scroll_offset {
            if jump {
                scroll_offset.y = deferred_scroll_offset.y;
            } else {
                scroll_offset = deferred_scroll_offset;
            }
        }
        scroll_offset.x = clamp_horizontal_scroll_offset(
            scroll_offset.x,
            scroll_size.width,
            bounds.size.width,
            last_layout.text_align,
        );
        for info in &mut cursor_infos {
            info.bounds.origin.x += scroll_offset.x;
            // Right-aligned text keeps the caret inside the viewport edge.
            if last_layout.text_align == TextAlign::Right {
                info.bounds.origin.x = info.bounds.origin.x.min(bounds.right() - CURSOR_WIDTH);
            }
        }
        scroll_offset.y = clamp_vertical_scroll_offset(
            scroll_offset.y,
            scroll_size.height,
            bounds.size.height,
            state.max_scroll_y(),
        );

        bounds.origin = bounds.origin + scroll_offset;

        (
            cursor_infos,
            scroll_offset,
            current_row,
            resize_reveal_owned,
        )
    }

    /// Layout the match range to a Path.
    pub(crate) fn layout_match_range(
        range: Range<usize>,
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
    ) -> Option<Path<Pixels>> {
        let points = Self::layout_range_outline(&range, last_layout, bounds)?;
        closed_outline_path(gpui::PathBuilder::fill(), points)
    }

    fn layout_range_outline(
        range: &Range<usize>,
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
    ) -> Option<Vec<Point<Pixels>>> {
        let corners = Self::layout_range_corners(range, last_layout)?;
        let origin = bounds.origin + point(last_layout.line_number_width, px(0.));
        let mut points = frame_outline_points(&corners);
        for point in &mut points {
            *point = origin + *point;
        }
        Some(points)
    }

    /// Project a buffer range through the visible (non-folded) shaped lines.
    /// Half-open intersections give soft-wrap ends their trailing affinity and
    /// prevent ranges on later lines from painting an earlier line's first glyph.
    fn layout_range_corners(
        range: &Range<usize>,
        last_layout: &LastLayout,
    ) -> Option<Vec<Corners<Point<Pixels>>>> {
        let range = range.start.max(last_layout.visible_range_offset.start)
            ..range.end.min(last_layout.visible_range_offset.end);
        if range.is_empty() {
            return None;
        }

        let mut corners = Vec::new();
        for (ix, (&line_offset, line)) in last_layout
            .visible_line_byte_offsets
            .iter()
            .zip(last_layout.lines.iter())
            .enumerate()
        {
            let source_start = range.start.saturating_sub(line_offset);
            let source_end = range.end.saturating_sub(line_offset);
            let display_start = line.display_offset(source_start, true);
            let display_end = line.display_offset(source_end, false);
            let alignment = last_layout.alignment_offset(line.longest_width);
            if let Some(win) = &line.window_byte_range {
                let y = last_layout.line_top(ix);
                let Some(shaped) = line.wrapped_lines.first() else {
                    continue;
                };
                let line_len = line.len();
                let newline = source_start <= line_len && source_end > line_len;
                let clamped_start = display_start.max(win.start).min(win.end);
                let clamped_end = display_end.max(win.start).min(win.end);
                if clamped_start < clamped_end
                    || (display_start < win.start && display_end > win.start)
                    || newline
                {
                    let left = if display_start < win.start {
                        alignment
                    } else {
                        alignment
                            + line.window_x_offset
                            + shaped.x_for_index(clamped_start - win.start)
                    };
                    let right = if newline || display_end > line_len {
                        alignment + line.full_line_width + last_layout.space_width
                    } else if display_end > win.end {
                        alignment + line.full_line_width
                    } else {
                        alignment
                            + line.window_x_offset
                            + shaped.x_for_index(clamped_end - win.start)
                    };
                    if right > left {
                        corners.push(Corners {
                            top_left: point(left, y),
                            top_right: point(right, y),
                            bottom_left: point(left, y + last_layout.line_height),
                            bottom_right: point(right, y + last_layout.line_height),
                        });
                    }
                }
                continue;
            }
            let mut y =
                last_layout.line_top(ix) + line.first_subrow as f32 * last_layout.line_height;
            let mut offset = line.first_subrow_byte_offset;
            for (row, shaped) in line.wrapped_lines.iter().enumerate() {
                let subrow = line.first_subrow + row;
                let end = offset + shaped.len;
                let start_ix = display_start.max(offset);
                let end_ix = display_end.min(end);
                let is_last = subrow + 1 == line.total_subrows;
                // A selected newline has a one-space cell, including empty lines.
                // A wrap boundary is not a newline and must not get such a cell.
                let newline = is_last && source_start <= line.len() && source_end > line.len();
                if start_ix < end_ix || newline {
                    let indent = if subrow == 0 {
                        px(0.)
                    } else {
                        line.wrap_indent
                    };
                    let left = alignment + indent + shaped.x_for_index(start_ix.min(end) - offset);
                    let right = alignment
                        + indent
                        + if newline {
                            shaped.width + last_layout.space_width
                        } else {
                            shaped.x_for_index(end_ix - offset)
                        };
                    corners.push(Corners {
                        top_left: point(left, y),
                        top_right: point(right, y),
                        bottom_left: point(left, y + last_layout.line_height),
                        bottom_right: point(right, y + last_layout.line_height),
                    });
                }
                offset = end;
                y += last_layout.line_height;
            }
        }
        (!corners.is_empty()).then_some(corners)
    }

    fn layout_range_decorations(
        &self,
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
        window: &Window,
        content_mask: Bounds<Pixels>,
        cx: &App,
    ) -> (Vec<(Path<Pixels>, Hsla)>, Vec<(Path<Pixels>, Hsla)>) {
        let state = self.state.read(cx);
        let mut fills = Vec::new();
        let mut frames = Vec::new();
        // Query separate buffer spans across folds instead of scanning annotations
        // in the hidden text between the first and last visible buffer offsets.
        let mut visible_spans: Vec<Range<usize>> = Vec::new();
        for (&offset, line) in last_layout
            .visible_line_byte_offsets
            .iter()
            .zip(last_layout.lines.iter())
        {
            let end = (offset + line.len() + 1).min(last_layout.visible_range_offset.end);
            if let Some(previous) = visible_spans.last_mut().filter(|span| span.end == offset) {
                previous.end = end;
            } else if offset < end {
                visible_spans.push(offset..end);
            }
        }
        let push_frame = |range: &Range<usize>,
                          color: Hsla,
                          frames: &mut Vec<(Path<Pixels>, Hsla)>| {
            let Some(corners) = Self::layout_range_corners(range, last_layout) else {
                return;
            };
            let origin = bounds.origin + point(last_layout.line_number_width, px(0.));
            let corners = pad_frame_corners(&corners, px(1.));
            let points = frame_outline_points(&corners)
                .into_iter()
                .map(|point| origin + point)
                .collect::<Vec<_>>();
            let (stroke_width, points) = snap_frame_outline(&points, px(1.), window.scale_factor());
            let points = clamp_frame_to_content_mask(points, stroke_width, content_mask);
            if let Some(path) = closed_outline_path(gpui::PathBuilder::stroke(stroke_width), points)
            {
                frames.push((path, color));
            }
        };
        for decoration in state.extras.range_decorations(&visible_spans) {
            match decoration.style() {
                RangeDecorationStyle::Fill => {
                    let color = decoration
                        .color()
                        .unwrap_or(state.editor_style.foreground.opacity(0.12));
                    if let Some(path) =
                        Self::layout_match_range(decoration.range().clone(), last_layout, bounds)
                    {
                        fills.push((path, color));
                    }
                }
                RangeDecorationStyle::Frame => {
                    let color = decoration.color().unwrap_or(state.editor_style.foreground);
                    push_frame(decoration.range(), color, &mut frames);
                }
            }
        }
        (fills, frames)
    }

    fn layout_matching_bracket_highlights(
        &self,
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
        content_mask: Bounds<Pixels>,
        cx: &App,
        window: &Window,
    ) -> Vec<gpui::PaintQuad> {
        let state = self.state.read(cx);
        if state
            .editor_style
            .highlight_styles
            .style("bracket.depth0")
            .is_none()
            || !window.is_window_active()
            || !state.focus_handle.is_focused(window)
        {
            return Vec::new();
        }
        let origin = bounds.origin + point(last_layout.line_number_width, px(0.));
        let is_dark = state.editor_style.background.l < 0.5;
        let bg_alpha = if is_dark { 0.20 } else { 0.16 };
        let thickness = px(2.);
        let mut quads = Vec::new();
        for (range, capture) in M::matching_bracket_highlights(state, cx) {
            let color = state
                .editor_style
                .highlight_styles
                .style(capture)
                .and_then(|style| style.color)
                .unwrap_or(state.editor_style.foreground);
            let Some(corners) = Self::layout_range_corners(&range, last_layout) else {
                continue;
            };
            for corner in corners {
                let raw_left = origin.x + corner.bottom_left.x;
                let raw_right = origin.x + corner.bottom_right.x;
                let cell_width = raw_right - raw_left;

                let bg_inset = (cell_width * 0.05).min(px(0.5));
                let bg_left = raw_left + bg_inset;
                let bg_right = (raw_right - bg_inset).max(bg_left + px(2.).min(cell_width));
                let bg_top = origin.y + corner.top_left.y + px(1.5);
                let bg_bottom = origin.y + corner.bottom_left.y - px(1.);
                let bg_bounds = Bounds::from_corners(
                    point(
                        bg_left.max(content_mask.left()),
                        bg_top.max(content_mask.top()),
                    ),
                    point(
                        bg_right.min(content_mask.right()),
                        bg_bottom.min(content_mask.bottom()),
                    ),
                );
                if bg_bounds.size.width > px(0.) && bg_bounds.size.height > px(0.) {
                    quads.push(fill(bg_bounds, color.opacity(bg_alpha)).corner_radii(px(1.)));
                }

                let bar_inset = (cell_width * 0.1).min(px(0.75));
                let bar_left = raw_left + bar_inset;
                let bar_right = (raw_right - bar_inset).max(bar_left + px(2.).min(cell_width));
                let bar_top = bg_bottom - thickness;
                let bar_bottom = bg_bottom;
                let bar_bounds = Bounds::from_corners(
                    point(
                        bar_left.max(content_mask.left()),
                        bar_top.max(content_mask.top()),
                    ),
                    point(
                        bar_right.min(content_mask.right()),
                        bar_bottom.min(content_mask.bottom()),
                    ),
                );
                if bar_bounds.size.width > px(0.) && bar_bounds.size.height > px(0.) {
                    quads.push(fill(bar_bounds, color).corner_radii(px(1.)));
                }
            }
        }
        quads
    }

    fn layout_search_matches(
        &self,
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
        window: &Window,
        cx: &App,
    ) -> (Vec<Path<Pixels>>, Option<Path<Pixels>>) {
        let state = self.state.read(cx);
        if !state.search_session.is_active() {
            return (Vec::new(), None);
        }
        let ranges = state.search_session.matcher.matched_ranges();
        let current_match_ix = state.search_session.matcher.current_match_index();

        // Matches are sorted and do not overlap, so only the ones that reach
        // into the visible range need a layout.
        let visible_range = &last_layout.visible_range_offset;
        let first = ranges.partition_point(|range| range.end <= visible_range.start);
        let mut paths = Vec::new();
        let mut active_outline = None;
        for (index, range) in ranges
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, range)| range.start < visible_range.end)
        {
            let Some(points) = Self::layout_range_outline(range, last_layout, bounds) else {
                continue;
            };
            if index == current_match_ix {
                let (width, outline) = snap_frame_outline(&points, px(1.), window.scale_factor());
                active_outline = closed_outline_path(gpui::PathBuilder::stroke(width), outline);
            }
            paths.extend(closed_outline_path(gpui::PathBuilder::fill(), points));
        }

        (paths, active_outline)
    }

    fn layout_hover_highlight(
        &self,
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
        cx: &mut App,
    ) -> Option<Path<Pixels>> {
        let state = self.state.read(cx);
        let Some(symbol_range) = state.extras.hover_symbol_range() else {
            return None;
        };

        Self::layout_match_range(symbol_range, last_layout, bounds)
    }

    fn layout_document_colors(
        &self,
        document_colors: &[(Range<usize>, Hsla)],
        last_layout: &LastLayout,
        bounds: &Bounds<Pixels>,
        _cx: &mut App,
    ) -> Vec<(Path<Pixels>, Hsla)> {
        let mut paths = vec![];
        for (range, color) in document_colors.iter() {
            if let Some(path) = Self::layout_match_range(range.clone(), last_layout, bounds) {
                paths.push((path, *color));
            }
        }

        paths
    }

    fn layout_selections(
        &self,
        last_layout: &LastLayout,
        bounds: &mut Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<Path<Pixels>> {
        let state = self.state.read(cx);
        if !state.has_selection_focus(window, cx) {
            return vec![];
        }

        if let Some(block) = &state.modal_block {
            let mut paths = Vec::new();
            let origin = bounds.origin + point(last_layout.line_number_width, px(0.));
            for (index, &row) in last_layout.visible_buffer_lines.iter().enumerate() {
                let Some((range, (leading, trailing))) = row
                    .checked_sub(block.first_row)
                    .and_then(|row| block.rows.get(row))
                else {
                    continue;
                };
                let line = &last_layout.lines[index];
                let y = last_layout.line_top(index);
                let span = last_layout.line_height;
                let space = last_layout.space_width;
                let mut corners = if range.is_empty() {
                    let x = line
                        .position_for_index(line.len(), last_layout, false)
                        .unwrap_or_default();
                    vec![Corners {
                        top_left: point(x.x, y + x.y),
                        top_right: point(x.x, y + x.y),
                        bottom_left: point(x.x, y + x.y + span),
                        bottom_right: point(x.x, y + x.y + span),
                    }]
                } else if let Some(corners) = Self::layout_range_corners(range, last_layout) {
                    corners
                } else {
                    continue;
                };
                let first = corners.first_mut().unwrap();
                first.top_left.x += space * *leading;
                first.bottom_left.x += space * *leading;
                let last = corners.last_mut().unwrap();
                last.top_right.x += space * *trailing;
                last.bottom_right.x += space * *trailing;
                for row in corners {
                    if row.top_right.x <= row.top_left.x {
                        continue;
                    }
                    let mut builder = gpui::PathBuilder::fill();
                    builder.move_to(origin + row.top_left);
                    builder.line_to(origin + row.top_right);
                    builder.line_to(origin + row.bottom_right);
                    builder.line_to(origin + row.bottom_left);
                    builder.close();
                    paths.extend(builder.build());
                }
            }
            return paths;
        }

        let active_id = state.active_selection().id;
        let mut paths = Vec::new();

        for selection in state.selections.iter() {
            let is_active = selection.id == active_id;
            let mut selected_range = *selection;

            // IME composition replaces the active selection with a collapsed
            // caret, so it never paints a selection highlight.
            if is_active {
                if let Some(ime_marked_range) = &state.ime_marked_range {
                    if !ime_marked_range.is_empty() {
                        selected_range = (ime_marked_range.end..ime_marked_range.end).into();
                    }
                }
            }
            if selected_range.is_empty() {
                continue;
            }

            if state.masked {
                selected_range.start = masked_display_offset(&state.text, selected_range.start);
                selected_range.end = masked_display_offset(&state.text, selected_range.end);
            }

            let (start_ix, end_ix) = if selected_range.start < selected_range.end {
                (selected_range.start, selected_range.end)
            } else {
                (selected_range.end, selected_range.start)
            };

            let range = start_ix.max(last_layout.visible_range_offset.start)
                ..end_ix.min(last_layout.visible_range_offset.end);

            if range.is_empty() {
                continue;
            }

            // A selected token shows its own selected state, so the text
            // highlight stops at its edges instead of painting behind it.
            let mut start = range.start;
            if state.tokens_visible() {
                let spans = state.token_spans();
                let first = spans.partition_point(|s| s.range().end <= range.start);
                for span in spans[first..]
                    .iter()
                    .take_while(|s| s.range().start < range.end)
                {
                    if start < span.range().start {
                        paths.extend(Self::layout_match_range(
                            start..span.range().start,
                            last_layout,
                            bounds,
                        ));
                    }
                    start = span.range().end.max(start);
                }
            }
            if start < range.end {
                paths.extend(Self::layout_match_range(
                    start..range.end,
                    last_layout,
                    bounds,
                ));
            }
        }

        paths
    }

    /// Calculate the visible range of lines in the viewport.
    ///
    /// Returns
    ///
    /// - visible_range: The visible range is based on unwrapped lines (Zero based).
    /// - visible_buffer_lines: Indices of non-hidden buffer lines within the visible range.
    /// - visible_top: The top position of the first visible line in the scroll viewport.
    fn calculate_visible_range(
        &self,
        state: &InputBaseState<M>,
        line_height: Pixels,
        input_height: Pixels,
    ) -> (Range<usize>, Vec<usize>, Pixels) {
        // Add extra rows to avoid showing empty space when scroll to bottom.
        let extra_rows = 1;
        if state.is_single_line() {
            return (0..1, vec![0], px(0.));
        }

        let total_lines = state.display_map.wrap_row_count() + state.display_map.block_row_count();
        let display_count = state.display_map.display_row_count();
        let buffer_line_count = state.display_map.buffer_line_count();
        if display_count == 0 || buffer_line_count == 0 {
            return (0..0, Vec::new(), px(0.));
        }

        let mut scroll_top = if let Some(deferred_scroll_offset) = state.deferred_scroll_offset {
            deferred_scroll_offset.y
        } else {
            state.scroll_handle.offset().y
        };
        // Clamp as `layout_cursors` does, so we lay out the rows we paint.
        // Ghost lines are left out: a tighter clamp only lays out extra rows
        // above, and the last row stays in range.
        let scroll_height = state.display_map.display_row_top(total_lines, line_height)
            + empty_bottom_height(
                state.is_code_editor(),
                state.scroll_beyond_last_line,
                input_height,
                line_height,
            );
        scroll_top = clamp_vertical_scroll_offset(
            scroll_top,
            scroll_height,
            input_height,
            state.max_scroll_y(),
        );

        let viewport_top =
            (-scroll_top - state.editor_paddings.top - px(state.overscroll.offset())).max(px(0.));
        let viewport_bottom = (-scroll_top + input_height + state.editor_paddings.bottom
            - px(state.overscroll.offset()))
        .max(viewport_top);
        let map = &state.display_map;
        let first_display = map.display_row_at_y(viewport_top, line_height);
        let bottom_row = map.display_row_at_y(viewport_bottom, line_height);
        let last_display = (bottom_row
            + usize::from(map.display_row_top(bottom_row, line_height) < viewport_bottom))
        .min(display_count - 1);

        let start_line = if state.projected_rows.is_some() {
            state.display_map.projected_buffer_line(first_display)
        } else {
            state.display_map.display_row_to_buffer_line(first_display)
        };
        let end_line = state.display_map.display_row_to_buffer_line(last_display);

        // y of the top of the first visible buffer line (in content space).
        let visible_top = match state
            .display_map
            .buffer_line_to_display_row_range(start_line)
        {
            Some(range) => map.display_row_top(range.start, line_height),
            None => map.display_row_top(first_display, line_height),
        };

        let visible_range = start_line..(end_line + 1 + extra_rows).min(buffer_line_count);

        // Collect non-hidden buffer lines within the visible range
        let mut visible_buffer_lines = Vec::with_capacity(visible_range.len());
        for ix in visible_range.clone() {
            if state.display_map.visible_wrap_row_count_for_buffer_line(ix) > 0 {
                visible_buffer_lines.push(ix);
            }
        }

        (visible_range, visible_buffer_lines, visible_top)
    }

    fn wrap_virtual_section_lines<'a>(
        sections: impl Iterator<Item = &'a [SharedString]>,
        wrap_width: Option<Pixels>,
        text_size: Pixels,
        window: &Window,
    ) -> Vec<Vec<SharedString>> {
        let Some(width) = wrap_width else {
            return sections.map(|lines| lines.to_vec()).collect();
        };
        let width = width.max(px(1.));
        let mut wrapper = window
            .text_system()
            .line_wrapper(window.text_style().font(), text_size);
        sections
            .map(|lines| {
                let mut rows = Vec::new();
                for line in lines {
                    let mut start = 0;
                    let fragments = [gpui::LineFragment::text(line.as_str())];
                    for boundary in
                        wrapper.wrap_line(&fragments, width, gpui::IndentAdjustment::NoIndent)
                    {
                        rows.push(line[start..boundary.ix].to_owned().into());
                        start = boundary.ix;
                    }
                    rows.push(if start == 0 {
                        line.clone()
                    } else {
                        line[start..].to_owned().into()
                    });
                }
                rows
            })
            .collect()
    }

    fn shape_virtual_line(
        line: &SharedString,
        text_size: Pixels,
        font: &Font,
        fg: Hsla,
        tab_stop: Pixels,
        window: &Window,
    ) -> ShapedLine {
        let mut shaped = window.text_system().shape_line(
            line.clone(),
            text_size,
            &[TextRun {
                len: line.len(),
                font: font.clone(),
                color: fg,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        expand_tabs(&mut shaped, tab_stop);
        shaped
    }

    fn display_row_window_top(
        display_map: &DisplayMap,
        bounds_y: Pixels,
        row: usize,
        line_height: Pixels,
        ghost_rows: Option<(usize, Pixels)>,
    ) -> Pixels {
        let ghost = ghost_rows
            .filter(|(after, _)| row > *after)
            .map_or(px(0.), |(_, height)| height);
        bounds_y + display_map.display_row_top(row, line_height) + ghost
    }

    fn editor_row_viewport(
        viewport: Bounds<Pixels>,
        padding: Edges<Pixels>,
        window: &Window,
    ) -> Bounds<Pixels> {
        Bounds::from_corners(
            point(viewport.left() - padding.left, viewport.top() - padding.top),
            point(
                viewport.right() + padding.right,
                viewport.bottom() + padding.bottom,
            ),
        )
        .intersect(&window.content_mask().bounds)
    }

    fn project_hunk_sections(
        &self,
        wrap_width: Option<Pixels>,
        text_size: Pixels,
        window: &Window,
        cx: &App,
    ) -> Vec<Vec<SharedString>> {
        let state = self.state.read(cx);
        let Some(hunk) = state.extras.gutter_hunk() else {
            return Vec::new();
        };
        Self::wrap_virtual_section_lines(
            hunk.sections
                .iter()
                .map(|section| section.deleted.as_slice()),
            wrap_width,
            text_size,
            window,
        )
    }

    fn project_virtual_sections(
        &self,
        wrap_width: Option<Pixels>,
        text_size: Pixels,
        window: &Window,
        cx: &App,
    ) -> Vec<Vec<SharedString>> {
        let state = self.state.read(cx);
        if state.virtual_lines.is_empty() {
            return Vec::new();
        }
        Self::wrap_virtual_section_lines(
            state
                .virtual_lines
                .iter()
                .map(|section| section.lines.as_slice()),
            wrap_width,
            text_size,
            window,
        )
    }

    fn update_block_projection(
        state: &mut InputBaseState<M>,
        hunk_rows: &[usize],
        virtual_rows: &[usize],
        line_height: Pixels,
    ) -> bool {
        let mut raw_blocks = Vec::new();
        if let Some(hunk) = state.extras.gutter_hunk() {
            for (section, &rows) in hunk.sections.iter().zip(hunk_rows) {
                if rows > 0
                    && let Some(boundary) = state.display_map.block_boundary(section.line)
                {
                    raw_blocks.push((boundary, rows));
                }
            }
        }
        for (section, &rows) in state.virtual_lines.iter().zip(virtual_rows) {
            if rows > 0
                && let Some(boundary) = state.display_map.block_boundary(section.line)
            {
                raw_blocks.push((boundary, rows));
            }
        }
        raw_blocks.sort_by_key(|&(boundary, _)| boundary);
        let mut blocks: Vec<(usize, usize)> = Vec::with_capacity(raw_blocks.len());
        for (boundary, rows) in raw_blocks {
            if let Some((last_boundary, last_rows)) = blocks.last_mut()
                && *last_boundary == boundary
            {
                *last_rows += rows;
            } else {
                blocks.push((boundary, rows));
            }
        }
        if blocks.is_empty() && !state.projected_min_rows.is_empty() {
            blocks.extend(state.projected_min_rows.iter().enumerate().filter_map(
                |(line, &minimum)| {
                    let rows = state
                        .display_map
                        .visible_wrap_row_count_for_buffer_line(line);
                    let extra = minimum.saturating_sub(rows);
                    (extra != 0).then_some((state.display_map.block_boundary(line + 1)?, extra))
                },
            ));
        }
        let changed = state.display_map.blocks() != blocks;
        if changed {
            state.display_map.set_blocks(blocks);
        }
        let height_changed = state
            .display_map
            .set_row_heights(state.projected_block_heights.iter().copied(), line_height);
        changed || height_changed
    }

    fn layout_gutter_hunk(
        &self,
        deleted_lines: &[Vec<SharedString>],
        layout: &LastLayout,
        bounds: Bounds<Pixels>,
        viewport: Bounds<Pixels>,
        text_size: Pixels,
        ghost_rows: Option<(usize, Pixels)>,
        window: &mut Window,
        cx: &mut App,
    ) -> (HunkLayout, Vec<GutterMark>) {
        let (sections, render, gutter_width, action, outline, color, fallback, tooltip, tab_size) = {
            let state = self.state.read(cx);
            let Some(hunk) = state.extras.gutter_hunk() else {
                return (HunkLayout::default(), Vec::new());
            };
            let gutter_width = state.extras.gutter_decorations_width().unwrap_or_default();
            let sections = hunk
                .sections
                .iter()
                .enumerate()
                .filter_map(|(index, section)| {
                    Some(HunkSectionLayout {
                        line: section.line,
                        added: section.added,
                        deleted_background: section.deleted_background,
                        added_background: section.added_background,
                        boundary: state.display_map.block_boundary(section.line)?,
                        index,
                    })
                })
                .collect::<Vec<_>>();
            (
                sections,
                hunk.render.clone(),
                gutter_width,
                hunk.action,
                hunk.outlined,
                hunk.marker_color,
                hunk.fallback,
                hunk.tooltip.clone(),
                state.mode.tab_size().tab_size,
            )
        };
        let line_height = layout.line_height;
        let top = |row: usize| {
            Self::display_row_window_top(
                &self.state.read(cx).display_map,
                bounds.origin.y,
                row,
                line_height,
                ghost_rows,
            )
        };
        let left = viewport.left() + layout.line_number_width;
        let width = (viewport.right() - left).max(px(0.));
        let padding = self.state.read(cx).editor_paddings;
        let row_viewport = Self::editor_row_viewport(viewport, padding, window);
        let text_viewport =
            Bounds::from_corners(point(left, row_viewport.top()), row_viewport.bottom_right());
        let font = window.text_style().font();
        let fg = window.text_style().color;
        let tab_stop = tab_stop_width(window.text_system(), &font, text_size, tab_size);
        let mut hunk = HunkLayout::default();
        let mut marks = Vec::new();
        let mut boundary_offsets: BTreeMap<usize, usize> = BTreeMap::new();
        let mut toolbar_top = None;
        let mut toolbar_bottom = None;
        for section in sections {
            let deleted_lines = &deleted_lines[section.index];
            let block_start = self
                .state
                .read(cx)
                .display_map
                .block_start(section.line)
                .unwrap_or(section.boundary);
            let offset = boundary_offsets.entry(section.boundary).or_insert(0);
            let start = block_start + *offset;
            let count = deleted_lines.len();
            let end = start + count;
            *offset += count;
            let virtual_bounds = Bounds::from_corners(
                point(row_viewport.left(), top(start)),
                point(row_viewport.right(), top(end)),
            );
            if count > 0 {
                toolbar_top.get_or_insert(virtual_bounds.top());
                toolbar_bottom = Some(virtual_bounds.bottom());
            }
            let visible_rows = |row| {
                top(row) < row_viewport.bottom() && top(row) + line_height > row_viewport.top()
            };
            if count > 0
                && virtual_bounds.bottom() > row_viewport.top()
                && virtual_bounds.top() < row_viewport.bottom()
            {
                hunk.backgrounds.push(fill(
                    virtual_bounds.intersect(&row_viewport),
                    section.deleted_background,
                ));
                let mark_width = gutter_width.min(GUTTER_ACTION_MARK_WIDTH);
                if mark_width > px(0.) && color.a > 0. {
                    // The strip starts at the editor's left edge, so the mark
                    // sits on the outer border and never leaves tint to its
                    // left when the hunk row background is painted.
                    let x = row_viewport.left();
                    let mut quad = fill(
                        Bounds::new(
                            point(x, virtual_bounds.top()),
                            size(mark_width, virtual_bounds.size.height),
                        )
                        .intersect(&row_viewport),
                        color,
                    );
                    if outline {
                        quad.border_widths = Edges::all(px(1.));
                        quad.border_color = color;
                        quad.background = gpui::transparent_black().into();
                    }
                    marks.push(GutterMark {
                        quad,
                        placement: GutterDecorationPlacement::LeftEdge,
                        action: Some(action),
                        hitbox: None,
                        fallback,
                        tooltip: tooltip.clone(),
                        tooltip_trigger: None,
                    });
                }
                for (ix, line) in deleted_lines.iter().enumerate() {
                    let row = start + ix;
                    if !visible_rows(row) {
                        continue;
                    }
                    let shaped =
                        Self::shape_virtual_line(line, text_size, &font, fg, tab_stop, window);
                    hunk.deleted_lines.push((
                        point(bounds.left() + layout.line_number_width, top(row)),
                        shaped,
                    ));
                }
            }
            let state = self.state.read(cx);
            for line in section.line..section.line + section.added {
                let Some(rows) = state.display_map.buffer_line_to_display_row_range(line) else {
                    continue;
                };
                let bounds = Bounds::from_corners(
                    point(row_viewport.left(), top(rows.start)),
                    point(row_viewport.right(), top(rows.end - 1) + line_height),
                );
                toolbar_top.get_or_insert(bounds.top());
                toolbar_bottom = Some(bounds.bottom());
                if bounds.bottom() > row_viewport.top() && bounds.top() < row_viewport.bottom() {
                    hunk.backgrounds.push(fill(
                        bounds.intersect(&row_viewport),
                        section.added_background,
                    ));
                }
            }
        }
        if let Some((top, bottom)) = toolbar_top.zip(toolbar_bottom)
            && top < row_viewport.bottom()
            && bottom > row_viewport.top()
        {
            let hover = Bounds::from_corners(
                point(row_viewport.left(), top),
                point(row_viewport.right(), bottom),
            )
            .intersect(&row_viewport);
            hunk.toolbar_hover = Some(hover);
        }
        if let Some(hover) = hunk.toolbar_hover
            && let Some(mut toolbar) = render(hover.contains(&window.mouse_position()), window, cx)
        {
            toolbar.layout_as_root(
                size(
                    gpui::AvailableSpace::Definite(width),
                    gpui::AvailableSpace::MinContent,
                ),
                window,
                cx,
            );
            window.with_content_mask(
                Some(ContentMask {
                    bounds: text_viewport,
                }),
                |window| toolbar.prepaint_at(point(left, hover.top()), window, cx),
            );
            hunk.toolbar = Some(toolbar);
        }
        (hunk, marks)
    }

    fn layout_virtual_lines(
        &self,
        virtual_lines: &[Vec<SharedString>],
        layout: &LastLayout,
        bounds: Bounds<Pixels>,
        viewport: Bounds<Pixels>,
        text_size: Pixels,
        ghost_rows: Option<(usize, Pixels)>,
        window: &Window,
        cx: &App,
    ) -> (Vec<PaintQuad>, Vec<(Point<Pixels>, ShapedLine)>) {
        let state = self.state.read(cx);
        if state.virtual_lines.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let line_height = layout.line_height;
        if line_height <= px(0.) {
            return (Vec::new(), Vec::new());
        }
        let row_viewport = Self::editor_row_viewport(viewport, state.editor_paddings, window);
        if row_viewport.size.width <= px(0.) || row_viewport.size.height <= px(0.) {
            return (Vec::new(), Vec::new());
        }
        let top = |row: usize| {
            Self::display_row_window_top(
                &state.display_map,
                bounds.origin.y,
                row,
                line_height,
                ghost_rows,
            )
        };
        let mut boundary_offsets: BTreeMap<usize, usize> = BTreeMap::new();
        if let Some(hunk) = state.extras.gutter_hunk() {
            for section in &hunk.sections {
                if !section.deleted.is_empty()
                    && let Some(boundary) = state.display_map.block_boundary(section.line)
                {
                    let count = state
                        .display_map
                        .blocks()
                        .iter()
                        .find(|&&(b, _)| b == boundary)
                        .map_or(0, |&(_, total)| total);
                    // Only offset by hunk rows when both share the same boundary.
                    let virtual_at_boundary: usize = state
                        .virtual_lines
                        .iter()
                        .zip(virtual_lines)
                        .filter(|(v, _)| state.display_map.block_boundary(v.line) == Some(boundary))
                        .map(|(_, lines)| lines.len())
                        .sum();
                    let hunk_at_boundary = count.saturating_sub(virtual_at_boundary);
                    *boundary_offsets.entry(boundary).or_insert(0) = hunk_at_boundary;
                }
            }
        }
        let font = window.text_style().font();
        let fg = window.text_style().color;
        let tab_stop = tab_stop_width(
            window.text_system(),
            &font,
            text_size,
            state.mode.tab_size().tab_size,
        );
        let mut backgrounds = Vec::new();
        let mut shaped_lines = Vec::new();
        for (section, lines) in state.virtual_lines.iter().zip(virtual_lines) {
            if lines.is_empty() {
                continue;
            }
            let Some(boundary) = state.display_map.block_boundary(section.line) else {
                continue;
            };
            let block_start = state
                .display_map
                .block_start(section.line)
                .unwrap_or(boundary);
            let offset = boundary_offsets.entry(boundary).or_insert(0);
            let start = block_start + *offset;
            let count = lines.len();
            let end = start + count;
            *offset += count;
            let virtual_bounds = Bounds::from_corners(
                point(row_viewport.left(), top(start)),
                point(row_viewport.right(), top(end)),
            );
            if virtual_bounds.bottom() <= row_viewport.top()
                || virtual_bounds.top() >= row_viewport.bottom()
            {
                continue;
            }
            backgrounds.push(fill(
                virtual_bounds.intersect(&row_viewport),
                section.background,
            ));
            for (ix, line) in lines.iter().enumerate() {
                let row = start + ix;
                let row_top = top(row);
                if row_top >= row_viewport.bottom() || row_top + line_height <= row_viewport.top() {
                    continue;
                }
                let shaped = Self::shape_virtual_line(line, text_size, &font, fg, tab_stop, window);
                shaped_lines.push((
                    point(bounds.left() + layout.line_number_width, row_top),
                    shaped,
                ));
            }
        }
        (backgrounds, shaped_lines)
    }

    fn layout_line_backgrounds(
        &self,
        layout: &LastLayout,
        bounds: Bounds<Pixels>,
        viewport: Bounds<Pixels>,
        ghost_rows: Option<(usize, Pixels)>,
        window: &Window,
        cx: &App,
    ) -> Vec<PaintQuad> {
        let state = self.state.read(cx);
        if state.line_backgrounds.is_empty() || layout.visible_buffer_lines.is_empty() {
            return Vec::new();
        }
        let line_height = layout.line_height;
        if line_height <= px(0.) {
            return Vec::new();
        }
        let row_viewport = Self::editor_row_viewport(viewport, state.editor_paddings, window);
        if row_viewport.size.width <= px(0.) || row_viewport.size.height <= px(0.) {
            return Vec::new();
        }
        let line_count = state.text.lines_len();
        let first_visible = *layout.visible_buffer_lines.first().unwrap();
        let last_visible = *layout.visible_buffer_lines.last().unwrap();
        let top = |row: usize| {
            Self::display_row_window_top(
                &state.display_map,
                bounds.origin.y,
                row,
                line_height,
                ghost_rows,
            )
        };
        let mut quads = Vec::new();
        for bg in &state.line_backgrounds {
            let start = bg.start_row.min(line_count).max(first_visible);
            let end = bg.end_row.min(line_count).min(last_visible + 1);
            if start >= end {
                continue;
            }
            let mut span: Option<(usize, usize)> = None;
            let mut push_span = |run_start: usize, run_end: usize| {
                let last_row_height = state.display_map.display_row_top(run_end, line_height)
                    - state.display_map.display_row_top(run_end - 1, line_height);
                let rect = Bounds::from_corners(
                    point(row_viewport.left(), top(run_start)),
                    point(row_viewport.right(), top(run_end - 1) + last_row_height),
                )
                .intersect(&row_viewport);
                if rect.size.height > px(0.) && rect.size.width > px(0.) {
                    quads.push(fill(rect, bg.color));
                }
            };
            for line in start..end {
                let Some(rows) = state.display_map.buffer_line_to_display_row_range(line) else {
                    continue;
                };
                match &mut span {
                    Some((_, run_end)) if *run_end == rows.start => {
                        *run_end = rows.end;
                    }
                    Some((run_start, run_end)) => {
                        push_span(*run_start, *run_end);
                        span = Some((rows.start, rows.end));
                    }
                    None => {
                        span = Some((rows.start, rows.end));
                    }
                }
            }
            if let Some((run_start, run_end)) = span {
                push_span(run_start, run_end);
            }
        }
        quads
    }

    fn layout_line_overlays(
        &self,
        layout: &LastLayout,
        bounds: Bounds<Pixels>,
        viewport: Bounds<Pixels>,
        ghost_rows: Option<(usize, Pixels)>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<LaidOutLineOverlay> {
        let (overlays, line_count, editor_paddings) = {
            let state = self.state.read(cx);
            if state.line_overlays.is_empty() {
                return Vec::new();
            }
            (
                state.line_overlays.clone(),
                state.text.lines_len(),
                state.editor_paddings,
            )
        };
        let line_height = layout.line_height;
        if line_height <= px(0.) || line_count == 0 {
            return Vec::new();
        }
        let text_left = viewport.left() + layout.line_number_width;
        let width = (viewport.right() - text_left).max(px(0.));
        let content_mask = window.content_mask().bounds;
        let row_viewport = Self::editor_row_viewport(viewport, editor_paddings, window);
        let text_viewport = Bounds::from_corners(
            point(text_left, row_viewport.top()),
            point(row_viewport.right(), row_viewport.bottom()),
        )
        .intersect(&content_mask);
        let sticky_top =
            (row_viewport.top() + self.state.read(cx).top_scroll_inset).max(content_mask.top());
        let viewport_bottom = viewport.bottom().min(content_mask.bottom());
        if width <= px(0.) || viewport_bottom <= sticky_top {
            return Vec::new();
        }
        let mut laid_out = Vec::new();
        for overlay in overlays {
            let start = overlay.anchor_row.min(line_count);
            let end = overlay.block_end_row.min(line_count);
            if start >= end {
                continue;
            }
            let (block_top, block_bottom) = {
                let state = self.state.read(cx);
                let first = (start..end)
                    .find_map(|line| state.display_map.buffer_line_to_display_row_range(line));
                let last = (start..end)
                    .rev()
                    .find_map(|line| state.display_map.buffer_line_to_display_row_range(line));
                let (Some(first_rows), Some(last_rows)) = (first, last) else {
                    continue;
                };
                let block_top = Self::display_row_window_top(
                    &state.display_map,
                    bounds.origin.y,
                    first_rows.start,
                    line_height,
                    ghost_rows,
                );
                let last_row_height = state
                    .display_map
                    .display_row_top(last_rows.end, line_height)
                    - state
                        .display_map
                        .display_row_top(last_rows.end - 1, line_height);
                let block_bottom = Self::display_row_window_top(
                    &state.display_map,
                    bounds.origin.y,
                    last_rows.end - 1,
                    line_height,
                    ghost_rows,
                ) + last_row_height;
                (block_top, block_bottom)
            };
            if block_top >= viewport_bottom {
                continue;
            }
            let overlay_y = if block_top >= sticky_top {
                block_top
            } else if overlay.sticky {
                if block_bottom <= sticky_top {
                    continue;
                }
                sticky_top.min(block_bottom - line_height)
            } else {
                if block_top + line_height <= sticky_top {
                    continue;
                }
                block_top
            };
            let hover_bounds = Bounds::from_corners(
                point(row_viewport.left(), block_top),
                point(row_viewport.right(), block_bottom),
            )
            .intersect(&row_viewport);
            let was_hovered = hover_bounds.contains(&window.mouse_position());
            let Some(mut element) = (overlay.render)(was_hovered, line_height, window, cx) else {
                continue;
            };
            element.layout_as_root(
                size(
                    gpui::AvailableSpace::Definite(width),
                    gpui::AvailableSpace::Definite(line_height),
                ),
                window,
                cx,
            );
            window.with_content_mask(
                Some(ContentMask {
                    bounds: text_viewport,
                }),
                |window| {
                    element.prepaint_at(point(text_left, overlay_y), window, cx);
                },
            );
            laid_out.push(LaidOutLineOverlay {
                element,
                hover_bounds,
                was_hovered,
            });
        }
        laid_out
    }

    /// Return (line_number_width, line_number_len)
    fn layout_line_numbers(
        state: &InputBaseState<M>,
        text: &Rope,
        font_size: Pixels,
        style: &TextStyle,
        window: &mut Window,
    ) -> (Pixels, usize) {
        let total_lines = state.projected_rows.as_ref().map_or_else(
            || text.lines_len(),
            |rows| {
                rows.iter()
                    .filter_map(|(number, _)| *number)
                    .max()
                    .unwrap_or(1)
            },
        );
        // Reserve three digits for small documents, then follow the actual
        // line count up to seven digits.
        let line_number_len = line_number_len(total_lines);

        let mut line_number_width = if state.mode.line_number() {
            let empty_line_number = window.text_system().shape_line(
                "+".repeat(line_number_len).into(),
                font_size,
                &[TextRun {
                    len: line_number_len,
                    font: style.font(),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            );

            empty_line_number.width + LINE_NUMBER_RIGHT_MARGIN
        } else if state.is_code_editor() {
            LINE_NUMBER_RIGHT_MARGIN
        } else {
            px(0.)
        };

        if state.mode.is_folding() || state.extras.has_gutter_icons() {
            // Add extra space for fold / status icons
            line_number_width += FOLD_ICON_HITBOX_WIDTH
        }

        line_number_width += Self::gutter_line_number_offset(state);

        (line_number_width, line_number_len)
    }

    fn gutter_line_number_offset(state: &InputBaseState<M>) -> Pixels {
        state
            .extras
            .gutter_decorations_width()
            .map_or(px(0.), |width| {
                if state.extras.interactive_gutter() {
                    // The gutter starts before the text element, in its left padding.
                    (width - state.editor_paddings.left).max(px(0.))
                } else {
                    width + GUTTER_DECORATION_GAP
                }
            })
    }

    /// Layout shaped lines for whitespace indicators (space and tab).
    ///
    /// Returns `WhitespaceIndicators` with shaped lines for space and tab characters.
    fn layout_whitespace_indicators(
        state: &InputBaseState<M>,
        text_size: Pixels,
        style: &TextStyle,
        window: &mut Window,
        _cx: &App,
    ) -> Option<WhitespaceIndicators> {
        if state.render_whitespace == RenderWhitespace::None || state.masked {
            return None;
        }

        let invisible_color = state
            .editor_style
            .editor_invisible
            .unwrap_or(state.editor_style.muted_foreground);

        let space_font_size = text_size.half();
        let tab_font_size = text_size;

        let space_text = SharedString::new_static("•");
        let space = window.text_system().shape_line(
            space_text.clone(),
            space_font_size,
            &[TextRun {
                len: space_text.len(),
                font: style.font(),
                color: invisible_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );

        let tab_text = SharedString::new_static("→");
        let tab = window.text_system().shape_line(
            tab_text.clone(),
            tab_font_size,
            &[TextRun {
                len: tab_text.len(),
                font: style.font(),
                color: invisible_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );

        Some(WhitespaceIndicators { space, tab })
    }

    /// Compute inline completion ghost lines for rendering.
    ///
    /// Returns (first_line, ghost_lines) where:
    /// - first_line: Shaped text for the first line (goes after cursor on same line)
    /// - ghost_lines: Shaped lines for subsequent lines (shift content down)
    fn layout_inline_completion(
        state: &InputBaseState<M>,
        visible_range: &Range<usize>,
        font_size: Pixels,
        window: &mut Window,
        _cx: &App,
    ) -> (Option<ShapedLine>, Vec<ShapedLine>) {
        // Must be focused to show inline completion
        if !state.focus_handle.is_focused(window) {
            return (None, vec![]);
        }

        let Some(completion_item) = state.extras.inline_completion_item() else {
            return (None, vec![]);
        };

        // Get cursor row from cursor position
        let cursor_row = state.cursor_position().line as usize;

        // Only show if cursor row is visible
        if cursor_row < visible_range.start || cursor_row >= visible_range.end {
            return (None, vec![]);
        }

        let completion_text = &completion_item.insert_text;
        let completion_color = state.editor_style.muted_foreground.opacity(0.5);

        let text_style = window.text_style();
        let font = text_style.font();

        let lines: Vec<&str> = completion_text.split('\n').collect();
        if lines.is_empty() {
            return (None, vec![]);
        }

        // Shape first line (goes after cursor)
        let first_text: SharedString = lines[0].to_string().into();
        let first_line = if !first_text.is_empty() {
            let first_run = TextRun {
                len: first_text.len(),
                font: font.clone(),
                color: completion_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            Some(
                window
                    .text_system()
                    .shape_line(first_text, font_size, &[first_run], None),
            )
        } else {
            None
        };

        // Shape ghost lines (lines 2+ that shift content down)
        let ghost_lines: Vec<ShapedLine> = lines[1..]
            .iter()
            .map(|line_text| {
                let text: SharedString = line_text.to_string().into();
                let len = text.len().max(1); // Ensure at least 1 for empty lines
                let run = TextRun {
                    len,
                    font: font.clone(),
                    color: completion_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                // Use space for empty lines so they take up height
                let shaped_text = if text.is_empty() { " ".into() } else { text };
                window
                    .text_system()
                    .shape_line(shaped_text, font_size, &[run], None)
            })
            .collect();

        (first_line, ghost_lines)
    }

    /// Bars and boundary pills for gutter decorations, in the strip at the
    /// editor's left edge before the line numbers. Rows below `ghost_rows.0`
    /// move down by the inline completion's ghost lines, `ghost_rows.1` tall,
    /// as line numbers do.
    fn layout_gutter_decorations(
        &self,
        bounds: &Bounds<Pixels>,
        viewport: &Bounds<Pixels>,
        last_layout: &LastLayout,
        ghost_rows: Option<(usize, Pixels)>,
        cx: &App,
    ) -> Vec<GutterMark> {
        let state = self.state.read(cx);
        let left_width = state.extras.gutter_decorations_width();
        // The editor pads its text element, but the gutter is part of the
        // window-facing border: start the strip where the editor itself starts.
        let origin_x = viewport.left() - state.editor_paddings.left;
        let fold_edge_x = viewport.left() + last_layout.line_number_width - FOLD_EDGE_BAR_WIDTH;
        let line_height = last_layout.line_height;
        let span = visible_buffer_span(&state.text, &state.display_map, &last_layout.visible_range);
        let top = |row: usize| {
            let ghost = ghost_rows
                .filter(|(after, _)| row > *after)
                .map_or(px(0.), |(_, height)| height);
            bounds.origin.y + state.display_map.display_row_top(row, line_height) + ghost
        };

        let foreground = state.editor_style.foreground;
        state
            .extras
            // One past the end, so a boundary below the last visible line is found.
            .gutter_decorations(span.start..span.end + 1)
            .into_iter()
            .filter_map(|decoration| {
                let placement = decoration.placement();
                let (mark_x, mark_width) = match placement {
                    GutterDecorationPlacement::LeftEdge => {
                        let width = left_width?;
                        let mark_width = if decoration.action().is_some() {
                            width.min(GUTTER_ACTION_MARK_WIDTH)
                        } else {
                            width
                        };
                        (origin_x, mark_width)
                    }
                    GutterDecorationPlacement::FoldEdge => (fold_edge_x, FOLD_EDGE_BAR_WIDTH),
                };
                let color = decoration.color().unwrap_or(foreground);
                let mut marks = SmallVec::<[PaintQuad; 2]>::new();
                let bar = |rows: Range<usize>, color| {
                    let bottom = top(rows.end.saturating_sub(1).max(rows.start)) + line_height;
                    fill(
                        Bounds::from_corners(
                            point(mark_x, top(rows.start)),
                            point(mark_x + mark_width, bottom),
                        ),
                        color,
                    )
                };
                match decoration_rows(&state.text, &state.display_map, decoration.range()) {
                    DecorationRows::Lines {
                        rows,
                        folded_start: false,
                    } => marks.push(bar(rows, color)),
                    // The fold's row takes the folded color, the visible rest the
                    // decoration's own.
                    DecorationRows::Lines {
                        rows,
                        folded_start: true,
                    } => {
                        let folded = decoration.folded_color().unwrap_or(color);
                        marks.push(bar(rows.start..rows.start + 1, folded));
                        if rows.len() > 1 {
                            marks.push(bar(rows.start + 1..rows.end, color));
                        }
                    }
                    DecorationRows::Boundary(row) => marks.push(
                        fill(
                            Bounds::new(
                                point(mark_x, top(row) - GUTTER_BOUNDARY_MARK_HEIGHT.half()),
                                size(mark_width, GUTTER_BOUNDARY_MARK_HEIGHT),
                            ),
                            color,
                        )
                        .corner_radii(mark_width.half()),
                    ),
                }
                Some(marks.into_iter().map(move |mut quad| {
                    if decoration.is_outlined() {
                        quad.border_widths = Edges::all(px(1.));
                        quad.border_color = color;
                        quad.background = gpui::transparent_black().into();
                    }
                    GutterMark {
                        quad,
                        placement,
                        action: decoration.action(),
                        hitbox: None,
                        fallback: decoration.is_fallback(),
                        tooltip: decoration.tooltip().cloned(),
                        tooltip_trigger: None,
                    }
                }))
            })
            .flatten()
            .filter(|mark| {
                mark.quad.bounds.bottom() >= viewport.top()
                    && mark.quad.bounds.top() <= viewport.bottom()
            })
            .collect()
    }

    fn paint_gutter_decorations(
        &self,
        marks: Vec<GutterMark>,
        interactive_width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut hovered = None;
        let mut progress = BTreeMap::new();
        if interactive_width.is_some() && !marks.is_empty() {
            let hitboxes = marks
                .iter()
                .rev()
                .filter_map(|mark| Some((mark.action?, mark.hitbox.as_ref()?.id)))
                .collect::<SmallVec<[_; 8]>>();
            // Use the same priority as the click listeners where marks overlap.
            let hovered_action = move |window: &Window| {
                hitboxes
                    .iter()
                    .find_map(|&(action, hitbox)| hitbox.is_hovered(window).then_some(action))
            };
            let pointer = window
                .use_keyed_state(("gutter-pointer", self.state.entity_id()), cx, |_, _| {
                    Rc::new(GutterPointer::default())
                })
                .read(cx)
                .clone();
            let window_hovered = window.is_window_hovered();
            if pointer.window_hovered.replace(window_hovered) && !window_hovered {
                pointer.exited.set(true);
            }
            if !pointer.exited.get() {
                hovered = hovered_action(window);
            }
            let current_view = window.current_view();
            window.on_mouse_event({
                let pointer = pointer.clone();
                move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase.capture() {
                        pointer.exited.set(false);
                        if hovered_action(window) != hovered {
                            cx.notify(current_view);
                        }
                    }
                }
            });
            window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                if phase.capture() {
                    pointer.exited.set(true);
                    if hovered.is_some() {
                        cx.notify(current_view);
                    }
                }
            });
        }

        for GutterMark {
            mut quad,
            placement,
            action,
            hitbox,
            mut tooltip_trigger,
            ..
        } in marks
        {
            if placement == GutterDecorationPlacement::LeftEdge
                && let (Some(width), Some(action)) = (interactive_width, action)
            {
                let progress = *progress.entry(action).or_insert_with(|| {
                    window.with_element_namespace(("gutter", self.state.entity_id()), |window| {
                        let transition = window
                            .use_keyed_state(("gutter-width", action), cx, |_, _| {
                                TransitionState::<f32>::default()
                            })
                            .read(cx)
                            .clone();
                        let target = if hovered == Some(action) { 1. } else { 0. };
                        transition
                            .sample_from(
                                Some(0.),
                                target,
                                Transition::new(GUTTER_HOVER_DURATION),
                                window,
                                cx,
                            )
                            .value
                    })
                });
                let resting_width = quad.bounds.size.width;
                let expanded_width = (width - GUTTER_DECORATION_GAP).max(resting_width);
                // Rebuild the quad at the sampled width so an outlined mark
                // keeps its original stroke on every frame.
                quad.bounds.size.width += (expanded_width - resting_width) * progress;
            }
            window.paint_quad(quad);
            if let (Some(action), Some(hitbox)) = (action, hitbox) {
                if let Some(trigger) = tooltip_trigger.as_mut() {
                    window.with_element_namespace(("gutter-tooltip-action", action), |window| {
                        trigger.paint(window, cx);
                    });
                }
                window.set_cursor_style(gpui::CursorStyle::PointingHand, &hitbox);
                let state = self.state.clone();
                window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase.bubble()
                        && event.button == MouseButton::Left
                        && hitbox.is_hovered(window)
                    {
                        state.update(cx, |_, cx| cx.emit(super::InputEvent::GutterClick(action)));
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                });
            }
        }
    }

    /// Layout fold icons and fold-column gutter icons during prepaint phase.
    ///
    /// This creates hitboxes for the fold icon area, positioned in the channel
    /// between line numbers and code text. Icons are created and prepainted here
    /// to avoid panics.
    fn layout_fold_icons(
        &self,
        origin_x: Pixels,
        bounds: &Bounds<Pixels>,
        last_layout: &LastLayout,
        ghost_rows: Option<(usize, Pixels)>,
        window: &mut Window,
        cx: &mut App,
    ) -> FoldIconLayout {
        struct SlotInfo {
            buffer_line: usize,
            is_fold_candidate: bool,
            is_folded: bool,
            gutter_icon: Option<GutterIcon>,
            offset_y: Pixels,
        }

        let line_number_hitbox = window.insert_hitbox(
            Bounds::new(
                point(origin_x, bounds.origin.y + last_layout.visible_top),
                size(last_layout.line_number_width, bounds.size.height),
            ),
            HitboxBehavior::Normal,
        );

        let mut icon_layout = FoldIconLayout {
            line_number_hitbox,
            slots: vec![],
        };

        let slot_infos: Vec<SlotInfo> = {
            let state = self.state.read(cx);
            let folding = state.mode.is_folding();
            let has_icons = state.extras.has_gutter_icons();
            if !folding && !has_icons {
                return icon_layout;
            }

            let mut icons_by_line: BTreeMap<usize, GutterIcon> = BTreeMap::new();
            if has_icons {
                let span = visible_buffer_span(
                    &state.text,
                    &state.display_map,
                    &last_layout.visible_range,
                );
                for icon in state.extras.gutter_icons(span.start..span.end + 1) {
                    let row = state.text.offset_to_point(icon.range().start).row;
                    icons_by_line.entry(row).or_insert_with(|| icon.clone());
                }
            }

            let mut infos = Vec::with_capacity(last_layout.visible_buffer_lines.len());
            let mut ghost_offset = px(0.);
            for (ix, &buffer_line) in last_layout.visible_buffer_lines.iter().enumerate() {
                let offset_y = last_layout.line_top(ix) + ghost_offset;
                let is_fold_candidate = folding && state.display_map.is_fold_candidate(buffer_line);
                let gutter_icon = icons_by_line.remove(&buffer_line);
                if is_fold_candidate || gutter_icon.is_some() {
                    let is_folded =
                        is_fold_candidate && state.display_map.is_folded_at(buffer_line);
                    infos.push(SlotInfo {
                        buffer_line,
                        is_fold_candidate,
                        is_folded,
                        gutter_icon,
                        offset_y,
                    });
                }
                if let Some((row, height)) = ghost_rows
                    && row == buffer_line
                {
                    ghost_offset += height;
                }
            }

            infos
        }; // state is dropped here

        // Second pass: create and prepaint icons centered in the full channel
        // between line numbers and code text.
        let line_height = last_layout.line_height;
        let slot_width = FOLD_ICON_HITBOX_WIDTH + LINE_NUMBER_RIGHT_MARGIN;
        let slot_x = origin_x + last_layout.line_number_width - slot_width;
        let button_size = FOLD_BUTTON_MAX_SIZE.min(line_height).max(px(0.));
        let fold_icon_size = FOLD_ICON_GLYPH_SIZE.min(button_size);
        let status_icon_size = GUTTER_ICON_GLYPH_SIZE.min(button_size);

        let mut fold_ix = 0usize;
        for info in slot_infos {
            // Position slot between line numbers and code text.
            // Use origin_x (unscrolled) so icons stay fixed in the gutter during horizontal scroll.
            let fold_slot_bounds = Bounds::new(
                point(slot_x, bounds.origin.y + info.offset_y),
                size(slot_width, line_height),
            );
            let buffer_line = info.buffer_line;
            let status_tooltip = info
                .gutter_icon
                .as_ref()
                .and_then(|icon| icon.tooltip().cloned());

            let fold_icon = if info.is_fold_candidate {
                let ix = fold_ix;
                fold_ix += 1;
                let child = self
                    .state
                    .read(cx)
                    .editor_style
                    .fold_icon_renderer
                    .as_ref()
                    .map(|render| render(ix, info.is_folded, button_size, fold_icon_size))
                    .unwrap_or_else(|| {
                        let (path, svg) = if info.is_folded {
                            ("input-fold-chevron-right", FOLD_CHEVRON_RIGHT_SVG)
                        } else {
                            ("input-fold-chevron-down", FOLD_CHEVRON_DOWN_SVG)
                        };
                        gpui::div()
                            .size(button_size)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                gpui::canvas(
                                    |_, _, _| {},
                                    move |bounds, _, window, cx| {
                                        let color = window.text_style().color;
                                        let _ = window.paint_svg(
                                            bounds,
                                            path.into(),
                                            Some(svg),
                                            gpui::TransformationMatrix::default(),
                                            color,
                                            cx,
                                        );
                                    },
                                )
                                .size(fold_icon_size),
                            )
                            .into_any_element()
                    });
                use gpui::{AppContext as _, StatefulInteractiveElement as _};
                let mut el = gpui::div()
                    .id(("fold", ix))
                    .debug_selector(move || format!("fold-slot-{buffer_line}"))
                    .w(slot_width)
                    .h(line_height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(child)
                    .on_mouse_down(MouseButton::Left, {
                        let state = self.state.clone();
                        move |_, _: &mut Window, cx: &mut App| {
                            cx.stop_propagation();

                            state.update(cx, |state, cx| {
                                state.display_map.toggle_fold(buffer_line);
                                cx.notify();
                            });
                        }
                    });
                if let Some(label) = status_tooltip.clone() {
                    el = el.tooltip(move |_, cx| cx.new(|_| GutterTooltip(label.clone())).into());
                }
                let mut el = el.into_any_element();
                el.prepaint_as_root(
                    fold_slot_bounds.origin,
                    fold_slot_bounds.size.into(),
                    window,
                    cx,
                );
                Some(el)
            } else {
                None
            };

            let gutter_icon = if let Some(icon) = info.gutter_icon {
                let kind = icon.kind();
                let color = icon.color();
                let (kind_name, path, svg) = match kind {
                    GutterIconKind::Check => {
                        ("check", "input-gutter-icon-check", GUTTER_ICON_CHECK_SVG)
                    }
                    GutterIconKind::Warning => (
                        "warning",
                        "input-gutter-icon-warning",
                        GUTTER_ICON_WARNING_SVG,
                    ),
                    GutterIconKind::Error => {
                        ("error", "input-gutter-icon-error", GUTTER_ICON_ERROR_SVG)
                    }
                    GutterIconKind::Spinner => (
                        "spinner",
                        "input-gutter-icon-spinner",
                        GUTTER_ICON_SPINNER_SVG,
                    ),
                };
                let glyph = if kind == GutterIconKind::Spinner {
                    gpui::div()
                        .size(status_icon_size)
                        .debug_selector(move || format!("gutter-icon-{kind_name}-{buffer_line}"))
                        .with_animation(
                            ("gutter-icon-spinner", buffer_line),
                            Animation::new(Duration::from_millis(800)).repeat(),
                            move |el, delta| {
                                el.child(
                                    gpui::canvas(
                                        |_, _, _| {},
                                        move |bounds, _, window, cx| {
                                            let scale = window.scale_factor();
                                            let center = bounds.center();
                                            let matrix = TransformationMatrix::unit()
                                                .translate(center.scale(scale))
                                                .rotate(percentage(delta).into())
                                                .translate(center.scale(-scale));
                                            let _ = window.paint_svg(
                                                bounds,
                                                path.into(),
                                                Some(svg),
                                                matrix,
                                                color,
                                                cx,
                                            );
                                        },
                                    )
                                    .size(status_icon_size),
                                )
                            },
                        )
                        .into_any_element()
                } else {
                    gpui::div()
                        .size(status_icon_size)
                        .debug_selector(move || format!("gutter-icon-{kind_name}-{buffer_line}"))
                        .child(
                            gpui::canvas(
                                |_, _, _| {},
                                move |bounds, _, window, cx| {
                                    let _ = window.paint_svg(
                                        bounds,
                                        path.into(),
                                        Some(svg),
                                        TransformationMatrix::default(),
                                        color,
                                        cx,
                                    );
                                },
                            )
                            .size(status_icon_size),
                        )
                        .into_any_element()
                };
                use gpui::{AppContext as _, StatefulInteractiveElement as _};
                let mut el = gpui::div()
                    .id(("gutter-icon-slot", buffer_line))
                    .debug_selector(move || format!("gutter-icon-{buffer_line}"))
                    .w(slot_width)
                    .h(line_height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui::div()
                            .size(button_size)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(glyph),
                    );
                if let Some(label) = icon.tooltip().cloned() {
                    el = el.tooltip(move |_, cx| cx.new(|_| GutterTooltip(label.clone())).into());
                }
                if let Some(action) = icon.action() {
                    let state = self.state.clone();
                    el = el.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        move |_, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            state.update(cx, |_, cx| {
                                cx.emit(super::InputEvent::GutterIconClick(action));
                            });
                        },
                    );
                }
                let mut el = el.into_any_element();
                el.prepaint_as_root(
                    fold_slot_bounds.origin,
                    fold_slot_bounds.size.into(),
                    window,
                    cx,
                );
                Some(el)
            } else {
                None
            };

            let slot_hitbox = (fold_icon.is_some() && gutter_icon.is_some() && !info.is_folded)
                .then(|| window.insert_hitbox(fold_slot_bounds, HitboxBehavior::Normal));

            icon_layout.slots.push(FoldSlot {
                buffer_line,
                is_folded: info.is_folded,
                slot_hitbox,
                fold_icon,
                gutter_icon,
            });
        }

        icon_layout
    }

    /// The background of each folded line and the placeholder right after
    /// its text, as set with `set_fold_background` and
    /// `set_fold_placeholder_renderer`. Rows below `ghost_rows.0` move down by the
    /// inline completion's ghost lines, `ghost_rows.1` tall, as the text does.
    fn layout_folded_lines(
        &self,
        original_x: Pixels,
        bounds: &Bounds<Pixels>,
        last_layout: &LastLayout,
        ghost_rows: Option<(usize, Pixels)>,
        window: &mut Window,
        cx: &mut App,
    ) -> FoldedLines {
        let mut folded_lines = FoldedLines::default();
        let line_height = last_layout.line_height;
        let (background, render, folded) = {
            let state = self.state.read(cx);
            if !state.mode.is_folding()
                || state.fold_background.is_none() && state.fold_placeholder_renderer.is_none()
            {
                return folded_lines;
            }

            // Each folded line on screen, the top of its first row, how many
            // rows it wraps to, and where its text ends.
            let mut folded = Vec::new();
            let mut ghost_offset = px(0.);
            for (ix, (line, &buffer_line)) in last_layout
                .lines
                .iter()
                .zip(last_layout.visible_buffer_lines.iter())
                .enumerate()
            {
                let offset_y = last_layout.line_top(ix) + ghost_offset;
                let rows = line.total_subrows;
                if state.display_map.is_folded_at(buffer_line)
                    && let Some(last) = line.wrapped_lines.last()
                {
                    let indent = if rows > 1 { line.wrap_indent } else { px(0.) };
                    let end = last_layout.alignment_offset(line.longest_width)
                        + line.window_x_offset
                        + indent
                        + last.width;
                    folded.push((buffer_line, offset_y, rows, end));
                }
                if let Some((row, height)) = ghost_rows
                    && row == buffer_line
                {
                    ghost_offset += height;
                }
            }
            (
                state.fold_background,
                state.fold_placeholder_renderer.clone(),
                folded,
            )
        };

        let origin = bounds.origin + point(last_layout.line_number_width, px(0.));
        for (buffer_line, top, rows, end) in folded {
            if let Some(color) = background {
                let bounds = Bounds::new(
                    point(original_x, bounds.origin.y + top),
                    size(bounds.size.width, rows * line_height),
                );
                folded_lines.backgrounds.push(fill(bounds, color));
            }
            let Some(render) = render.as_ref() else {
                continue;
            };
            // Centered on the row, but only the placeholder itself takes the
            // pointer and the click.
            let unfold = gpui::div()
                .id(("fold-placeholder", buffer_line))
                .cursor_pointer()
                .child(render(buffer_line))
                .on_mouse_down(MouseButton::Left, {
                    let state = self.state.clone();
                    move |_, _: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state.update(cx, |state, cx| {
                            state.display_map.set_folded(buffer_line, false);
                            cx.notify();
                        });
                    }
                });
            let mut placeholder = gpui::div()
                .h(line_height)
                .flex()
                .items_center()
                .child(unfold)
                .into_any_element();
            placeholder.prepaint_as_root(
                origin + point(end, top + (rows - 1) * line_height),
                size(gpui::AvailableSpace::MinContent, line_height.into()),
                window,
                cx,
            );
            folded_lines.placeholders.push(placeholder);
        }
        folded_lines
    }

    /// Paint fold icons using prepaint hitboxes.
    ///
    /// This handles:
    /// - Rendering fold icons (chevron-right for folded, chevron-down for expanded)
    /// - Mouse click handling to toggle fold state
    /// - Cursor style changes on hover
    /// - Only show icon on hover or for current line
    fn paint_fold_icons(
        &mut self,
        fold_icon_layout: &mut FoldIconLayout,
        current_row: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // The gutter is not text: show the arrow there, as code editors do,
        // rather than the text cursor of the editor around it.
        window.set_cursor_style(
            gpui::CursorStyle::Arrow,
            &fold_icon_layout.line_number_hitbox,
        );
        let is_hovered = fold_icon_layout.line_number_hitbox.is_hovered(window);
        let hovered_slot = fold_icon_layout.slots.iter().find_map(|slot| {
            slot.slot_hitbox
                .as_ref()
                .is_some_and(|hb| hb.is_hovered(window))
                .then_some(slot.buffer_line)
        });
        let has_fold_icons = fold_icon_layout
            .slots
            .iter()
            .any(|slot| slot.fold_icon.is_some());
        if has_fold_icons {
            // Mouse moves do not repaint the editor, so repaint when the pointer
            // enters or leaves the gutter or a per-row icon/fold slot.
            let hitbox = fold_icon_layout.line_number_hitbox.clone();
            let slot_hitboxes: Vec<(usize, Hitbox)> = fold_icon_layout
                .slots
                .iter()
                .filter_map(|slot| Some((slot.buffer_line, slot.slot_hitbox.clone()?)))
                .collect();
            let entity_id = self.state.entity_id();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase.bubble() {
                    let next_hovered = hitbox.is_hovered(window);
                    let next_slot = slot_hitboxes
                        .iter()
                        .find_map(|(line, hb)| hb.is_hovered(window).then_some(*line));
                    if next_hovered != is_hovered || next_slot != hovered_slot {
                        cx.notify(entity_id);
                    }
                }
            });
        }
        for slot in &mut fold_icon_layout.slots {
            if slot.is_folded {
                if let Some(fold_icon) = slot.fold_icon.as_mut() {
                    fold_icon.paint(window, cx);
                }
                continue;
            }
            if let Some(gutter_icon) = slot.gutter_icon.as_mut() {
                let slot_hovered = hovered_slot == Some(slot.buffer_line);
                if slot_hovered && let Some(fold_icon) = slot.fold_icon.as_mut() {
                    fold_icon.paint(window, cx);
                } else {
                    gutter_icon.paint(window, cx);
                }
                continue;
            }
            if let Some(fold_icon) = slot.fold_icon.as_mut() {
                let is_current_line = current_row == Some(slot.buffer_line);
                if is_hovered || is_current_line {
                    fold_icon.paint(window, cx);
                }
            }
        }
    }

    fn token_element(
        &self,
        token: &super::InlineTokenContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        use gpui::{
            InteractiveElement as _, StatefulInteractiveElement as _, prelude::FluentBuilder as _,
        };
        let presentation = self.state.read(cx).token_presentation.clone();
        let child = presentation.render(token, window, cx);
        // Preserve interaction state only for the same token occurrence and
        // hover eligibility. Replacements and re-enabling start fresh.
        let start = token.range().start;
        let down_state = self.state.clone();
        let click_state = self.state.clone();
        let move_state = self.state.clone();
        let hover_state = self.state.clone();
        let hover_token = token.token().clone();
        let disabled = token.is_disabled();
        let hover_enabled = presentation.has_hover_listener() && !disabled;
        let id = gpui::ElementId::from(("inline-token", start));
        let id = gpui::ElementId::from((id, token.token().id().clone()));
        let id = gpui::ElementId::from((id, token.token().text().clone()));
        let id = gpui::ElementId::from((id, token.token().label().clone()));
        let id = gpui::ElementId::from((
            id,
            gpui::SharedString::from(if hover_enabled {
                "hover-enabled"
            } else {
                "hover-disabled"
            }),
        ));
        let accessible = presentation.has_listener() && !disabled;
        let accessible_state = self.state.clone();
        gpui::div()
            .id(id)
            .flex()
            .items_center()
            .h(token.line_height())
            .max_w(token.available_width())
            .overflow_hidden()
            // A token is an object, not text: the arrow, never the I-beam.
            .cursor_default()
            .when(accessible, |this| {
                this.role(gpui::Role::Button)
                    .aria_label(token.token().label().clone())
                    .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                        let state = accessible_state.read(cx);
                        let activation = state
                            .token_spans()
                            .iter()
                            .find(|s| s.range().start == start)
                            .and_then(|span| {
                                state.range_to_bounds(&span.range()).and_then(|bounds| {
                                    state.token_activation(
                                        start,
                                        bounds,
                                        gpui::ClickEvent::Keyboard(gpui::KeyboardClickEvent {
                                            bounds,
                                            ..Default::default()
                                        }),
                                    )
                                })
                            });
                        if let Some((listener, event)) = activation {
                            listener(&event, window, cx);
                        }
                    })
            })
            .capture_any_mouse_down(move |_, window, cx| {
                if disabled {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .capture_any_mouse_up(move |_, window, cx| {
                if disabled {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .capture_key_down(move |_, _, cx| {
                if disabled {
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if window.default_prevented() {
                    return;
                }
                down_state.update(cx, |state, cx| {
                    state.pressed_token = None;
                    if event.click_count == 2 {
                        if let Some(span) = state
                            .token_spans()
                            .iter()
                            .find(|s| s.range().start == start)
                        {
                            state.set_selected_range(span.range(), cx);
                            state.focus(window, cx);
                            window.prevent_default();
                        }
                    } else if event.click_count == 1
                        && !event.modifiers.shift
                        && !event.modifiers.alt
                    {
                        state.pressed_token =
                            Some((start, state.document_revision, event.position));
                    }
                });
            })
            .on_mouse_move(move |event, _, cx| {
                move_state.update(cx, |state, _| {
                    if state.pressed_token.as_ref().is_some_and(|(_, _, p)| {
                        (event.position.x - p.x).abs() + (event.position.y - p.y).abs() > px(4.)
                    }) {
                        state.pressed_token = None;
                    }
                });
            })
            .on_click(move |event, window, cx| {
                let activation = click_state.update(cx, |state, cx| {
                    let (pressed, revision, _) = state.pressed_token.take()?;
                    if pressed != start || revision != state.document_revision {
                        return None;
                    }
                    if event.modifiers().shift || event.modifiers().alt {
                        return None;
                    }
                    let span = state
                        .token_spans()
                        .iter()
                        .find(|s| s.range().start == start)?
                        .clone();
                    // A click selects the whole token; opening it is the
                    // listener's decision.
                    state.set_selected_range(span.range(), cx);
                    let bounds = state.range_to_bounds(&span.range())?;
                    state.token_activation(start, bounds, event.clone())
                });
                if let Some((listener, event)) = activation {
                    listener(&event, window, cx);
                }
            })
            .on_hover(move |hovered, window, cx| {
                // Hover never selects or edits; it only reports presence so the
                // application can show a tooltip or run custom logic.
                let hovered = *hovered;
                let activation = hover_state.update(cx, |state, _| {
                    // Anchor to the real laid-out token rect, not the
                    // range-to-bounds guess: a token at a soft-wrap boundary
                    // would otherwise report a zero/negative width or a
                    // two-row height.
                    let bounds = if hovered {
                        state.token_bounds.get(&start).copied()?
                    } else {
                        // Exits use entry geometry even if an earlier callback
                        // removed the token and its current bounds.
                        Bounds::default()
                    };
                    state.token_hover(start, bounds, hovered, Some(&hover_token))
                });
                if let Some((listener, event)) = activation {
                    listener(&event, window, cx);
                }
            })
            .child(child)
            .into_any_element()
    }

    fn measure_tokens(
        &self,
        width: Pixels,
        line_height: Pixels,
        viewport: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> std::collections::HashMap<usize, (AnyElement, Size<Pixels>)> {
        let style = window.text_style();
        let state = self.state.read(cx);
        let key = (
            style.font(),
            style.font_size.to_pixels(window.rem_size()),
            width,
            line_height,
            state.is_single_line() || !state.soft_wrap,
        );
        if !state.tokens_visible() {
            if state.token_layout_cache.is_none() {
                let mut exit = self.state.update(cx, |state, _| {
                    state.token_bounds.clear();
                    state.reconcile_token_hover()
                });
                while let Some((listener, event)) = exit {
                    listener(&event, window, cx);
                    exit = self
                        .state
                        .update(cx, |state, _| state.reconcile_token_hover());
                }
                return Default::default();
            }
            self.state.update(cx, |state, cx| {
                state.display_map.set_inline_metrics(Rc::from([]), cx)
            });
            let mut exit = self.state.update(cx, |state, _| {
                state.token_bounds.clear();
                state.reconcile_token_hover()
            });
            while let Some((listener, event)) = exit {
                listener(&event, window, cx);
                exit = self
                    .state
                    .update(cx, |state, _| state.reconcile_token_hover());
            }
            return Default::default();
        }
        let revision = state.document_revision;
        let cache = state.token_layout_cache.as_ref();
        let all = cache.is_none_or(|cache| {
            cache.key.as_ref() != Some(&key)
                || cache.revision != revision
                || state
                    .token_spans()
                    .iter()
                    .any(|span| !cache.widths.contains_key(span.token()))
        });
        let (visible, _, _) = self.calculate_visible_range(state, line_height, viewport);
        let start = state.text.line_start_offset(visible.start);
        let end = state.text.line_end_offset(visible.end.saturating_sub(1));
        let spans = state.token_spans();
        let first = if all {
            0
        } else {
            spans.partition_point(|s| s.range().end <= start)
        };
        let contexts: Vec<_> = spans[first..]
            .iter()
            .take_while(|s| all || s.range().start <= end)
            .filter(|span| {
                let range = span.range();
                (range.start <= end && range.end >= start)
                    || cache.is_none_or(|cache| {
                        cache.key.as_ref() != Some(&key) || !cache.widths.contains_key(span.token())
                    })
            })
            .map(|span| state.token_context(span, line_height, width))
            .collect();
        let mut elements = std::collections::HashMap::new();
        let mut measured = Vec::new();
        for token in contexts {
            let mut element = self.token_element(&token, window, cx);
            let size = element.layout_as_root(
                size(
                    gpui::AvailableSpace::MaxContent,
                    gpui::AvailableSpace::Definite(line_height),
                ),
                window,
                cx,
            );
            measured.push((token.token().clone(), size.width.min(width).max(px(1.))));
            elements.insert(token.range().start, (element, size));
        }
        self.state.update(cx, |state, cx| {
            let mut cache = state.token_layout_cache.take().unwrap_or_default();
            let mut changed = cache.key.as_ref() != Some(&key) || cache.revision != revision;
            if cache.key.as_ref() != Some(&key) {
                cache.widths.clear();
            }
            for (token, width) in measured {
                changed |= cache.widths.get(&token) != Some(&width);
                cache.widths.insert(token, width);
            }
            cache.key = Some(key);
            if changed {
                let spans = state.token_spans();
                let tokens: std::collections::HashSet<_> =
                    spans.iter().map(|s| s.token()).collect();
                cache.widths.retain(|token, _| tokens.contains(token));
                cache.metrics = spans
                    .iter()
                    .filter_map(|span| {
                        cache
                            .widths
                            .get(span.token())
                            .map(|width| (span.range(), *width))
                    })
                    .collect();
                cache.revision = revision;
                if state.is_single_line() || !state.soft_wrap {
                    let mut rows: Vec<_> = spans
                        .iter()
                        .map(|s| state.text.offset_to_point(s.range().start).row)
                        .collect();
                    rows.push(state.display_map.longest_row());
                    rows.sort_unstable();
                    rows.dedup();
                    cache.unwrapped_width = rows
                        .into_iter()
                        .map(|row| {
                            let start = state.text.line_start_offset(row);
                            let text = state.text.slice_line(row).to_string();
                            let mut offset = 0;
                            let mut width = px(0.);
                            let first = spans.partition_point(|s| s.range().end <= start);
                            for span in spans[first..]
                                .iter()
                                .take_while(|s| s.range().start < start + text.len())
                            {
                                let local = span.range().start - start..span.range().end - start;
                                let part = &text[offset..local.start];
                                width += window
                                    .text_system()
                                    .shape_line(
                                        part.to_owned().into(),
                                        style.font_size.to_pixels(window.rem_size()),
                                        &[style.to_run(part.len())],
                                        None,
                                    )
                                    .width;
                                width +=
                                    cache.widths.get(span.token()).copied().unwrap_or_default();
                                offset = local.end;
                            }
                            let part = &text[offset..];
                            width
                                + window
                                    .text_system()
                                    .shape_line(
                                        part.to_owned().into(),
                                        style.font_size.to_pixels(window.rem_size()),
                                        &[style.to_run(part.len())],
                                        None,
                                    )
                                    .width
                        })
                        .max()
                        .unwrap_or_default();
                }
            }
            let metrics = cache.metrics.clone();
            state.token_layout_cache = Some(cache);
            state.display_map.set_inline_metrics(metrics, cx);
            if state.mode.is_auto_grow() {
                let rows = state.mode.rows();
                state.mode.update_auto_grow(&state.display_map);
                if state.mode.rows() != rows {
                    cx.notify();
                }
            }
        });
        elements
    }

    fn layout_token_lines(
        state: &InputBaseState<M>,
        last_layout: &LastLayout,
        font_size: Pixels,
        runs: &[TextRun],
        window: &mut Window,
    ) -> Vec<Rc<LineLayout>> {
        use crate::input::display_map::{InlineFragment, InputLine};
        let spans = state.token_spans();
        let cache = state
            .token_layout_cache
            .as_ref()
            .expect("tokens measured before shaping");
        let mut run_offset = 0;
        last_layout
            .visible_buffer_lines
            .iter()
            .map(|&row| {
                let line_start = state.text.line_start_offset(row);
                let text: String = state.text.slice_line(row).into();
                let ranges = if state.is_single_line() {
                    smallvec::smallvec![0..text.len()]
                } else {
                    state
                        .display_map
                        .line(row)
                        .expect("prepared line")
                        .wrapped_lines
                        .clone()
                };
                let mut lines: SmallVec<[InputLine; 1]> = SmallVec::new();
                for range in ranges {
                    let mut fragments = Vec::new();
                    let mut offset = range.start;
                    let mut x = px(0.);
                    let first =
                        spans.partition_point(|s| s.range().end <= line_start + range.start);
                    for span in spans[first..]
                        .iter()
                        .take_while(|s| s.range().start < line_start + range.end)
                    {
                        let local = span.range().start - line_start..span.range().end - line_start;
                        if offset < local.start {
                            let part = offset..local.start;
                            let shaped = window.text_system().shape_line(
                                text[part.clone()].to_owned().into(),
                                font_size,
                                &runs_for_range(runs, run_offset, &part),
                                None,
                            );
                            let width = shaped.width;
                            fragments.push(InlineFragment {
                                range: part.start - range.start..part.end - range.start,
                                x,
                                width,
                                text: Some(shaped),
                            });
                            x += width;
                        }
                        let width = cache.widths.get(span.token()).copied().unwrap_or_default();
                        fragments.push(InlineFragment {
                            range: local.start - range.start..local.end - range.start,
                            x,
                            width,
                            text: None,
                        });
                        x += width;
                        offset = local.end;
                    }
                    if offset < range.end {
                        let part = offset..range.end;
                        let shaped = window.text_system().shape_line(
                            text[part.clone()].to_owned().into(),
                            font_size,
                            &runs_for_range(runs, run_offset, &part),
                            None,
                        );
                        let width = shaped.width;
                        fragments.push(InlineFragment {
                            range: part.start - range.start..part.end - range.start,
                            x,
                            width,
                            text: Some(shaped),
                        });
                    }
                    lines.push(InputLine::inline(text[range].to_owned().into(), fragments));
                }
                let indent = state.display_map.line(row).map_or(0, |line| line.indent);
                let wrap_indent = if indent > 0 && lines.len() > 1 {
                    let bytes = text
                        .char_indices()
                        .nth(indent as usize)
                        .map_or(text.len(), |(ix, _)| ix);
                    lines[0].x_for_index(bytes)
                } else {
                    px(0.)
                };
                run_offset += text.len() + 1;
                Rc::new(
                    LineLayout::new()
                        .inline_lines(lines)
                        .wrap_indent(wrap_indent),
                )
            })
            .collect()
    }

    /// Asks the scroll containers around a focused input to bring it into
    /// view, once when it gains focus and again whenever the fully visible
    /// part of the window changes, so manual scrolling in between is left
    /// alone. Ancestors must support autoscroll requests; inset-only keyboard
    /// avoidance additionally requires the ancestor to use the fully visible
    /// viewport for its scrolling bounds and scroll range. Stock GPUI's List
    /// uses layout bounds and does not avoid inset-only occlusion.
    ///
    /// A single-line input asks for all of itself. A taller one asks for the
    /// line with the caret, or its top part when it has no caret.
    fn request_reveal(
        &self,
        input_bounds: Bounds<Pixels>,
        cursor_infos: &[CursorRenderInfo],
        cursor_scroll_offset: Point<Pixels>,
        line_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) {
        /// Room left around the request for the field's padding and border.
        const REVEAL_MARGIN: Pixels = px(8.);
        /// How much of a caretless multi-line input is revealed.
        const REVEAL_MAX_HEIGHT: Pixels = px(120.);

        let focused = self.state.read(cx).focus_handle.is_focused(window);
        let viewport = window.fully_visible_bounds();
        let reveal = self.state.update(cx, |state, _| {
            let target = focused.then_some(viewport);
            let changed = state.revealed_viewport != target;
            state.revealed_viewport = target;
            focused && changed
        });
        if !reveal || input_bounds.size.height <= px(0.) {
            return;
        }

        let (top, height) = if !self.state.read(cx).is_multi_line() {
            (input_bounds.top(), input_bounds.size.height)
        } else if let Some(caret) = cursor_infos.iter().find(|info| info.is_active) {
            let top = (caret.bounds.top() + cursor_scroll_offset.y)
                .clamp(input_bounds.top(), input_bounds.bottom());
            (top, line_height.min(input_bounds.bottom() - top))
        } else {
            (
                input_bounds.top(),
                input_bounds.size.height.min(REVEAL_MAX_HEIGHT),
            )
        };
        let request = Bounds::new(
            point(input_bounds.left(), top),
            size(input_bounds.size.width, height),
        );
        window.request_autoscroll(request.dilate(REVEAL_MARGIN));
    }

    fn prepaint_tokens(
        &self,
        layout: &LastLayout,
        bounds: Bounds<Pixels>,
        mut measured: std::collections::HashMap<usize, (AnyElement, Size<Pixels>)>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let state = self.state.read(cx);
        if !state.tokens_visible() {
            let mut exit = self.state.update(cx, |state, _| {
                state.token_bounds.clear();
                state.reconcile_token_hover()
            });
            while let Some((listener, event)) = exit {
                listener(&event, window, cx);
                exit = self
                    .state
                    .update(cx, |state, _| state.reconcile_token_hover());
            }
            return vec![];
        }
        let width = state
            .token_layout_cache
            .as_ref()
            .and_then(|c| c.key.as_ref())
            .map_or(bounds.size.width, |k| k.2);
        let mut placements = Vec::new();
        for (ix, &row) in layout.visible_buffer_lines.iter().enumerate() {
            let y = layout.line_top(ix);
            let start = state.text.line_start_offset(row);
            let end = state.text.line_end_offset(row);
            let spans = state.token_spans();
            let first = spans.partition_point(|s| s.range().end <= start);
            for span in spans[first..].iter().take_while(|s| s.range().start < end) {
                if let Some(position) =
                    layout.lines[ix].position_for_index(span.range().start - start, layout, false)
                {
                    placements.push((
                        state.token_context(span, layout.line_height, width),
                        bounds.origin + position + point(layout.line_number_width, y),
                    ));
                }
            }
        }
        let mut out = Vec::new();
        let mut token_bounds = std::collections::HashMap::new();
        for (token, origin) in placements {
            let (mut element, element_size) = match measured.remove(&token.range().start) {
                Some(found) => found,
                None => {
                    let mut element = self.token_element(&token, window, cx);
                    let element_size = element.layout_as_root(
                        size(
                            gpui::AvailableSpace::MaxContent,
                            gpui::AvailableSpace::Definite(layout.line_height),
                        ),
                        window,
                        cx,
                    );
                    (element, element_size)
                }
            };
            element.prepaint_at(origin, window, cx);
            token_bounds.insert(token.range().start, Bounds::new(origin, element_size));
            out.push(element);
        }
        let mut exit = self.state.update(cx, |state, _| {
            state.token_bounds = token_bounds;
            state.reconcile_token_hover()
        });
        while let Some((listener, event)) = exit {
            listener(&event, window, cx);
            exit = self
                .state
                .update(cx, |state, _| state.reconcile_token_hover());
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_lines(
        state: &InputBaseState<M>,
        display_text: &Rope,
        last_layout: &LastLayout,
        line_slices: &[LineSliceSpec],
        font_size: Pixels,
        runs: &[TextRun],
        bg_segments: &[(Range<usize>, Hsla)],
        whitespace_indicators: Option<WhitespaceIndicators>,
        window: &mut Window,
    ) -> Vec<Rc<LineLayout>> {
        let is_single_line = state.is_single_line();
        if state.tokens_visible() {
            return Self::layout_token_lines(state, last_layout, font_size, runs, window);
        }

        let tab_stop = tab_stop_width(
            window.text_system(),
            &window.text_style().font(),
            font_size,
            state.mode.tab_size().tab_size,
        );

        if is_single_line {
            let text: SharedString = display_text.to_string().into();
            let aligned_runs = align_runs_to_char_boundaries(&text, runs);
            let line_runs = aligned_runs.as_deref().unwrap_or(runs);
            let mut shaped_line = window
                .text_system()
                .shape_line(text, font_size, line_runs, None);
            expand_tabs(&mut shaped_line, tab_stop);

            let line_filter = whitespace_indicators.as_ref().and_then(|_| {
                line_whitespace_filter(
                    state.render_whitespace,
                    display_text.slice_line(0),
                    0,
                    &state.selections,
                )
            });
            let line_whitespace = line_filter
                .as_ref()
                .and(whitespace_indicators.as_ref())
                .cloned();
            let line_layout = LineLayout::new()
                .lines(smallvec::smallvec![shaped_line])
                .with_background(has_background(line_runs))
                .with_whitespaces(
                    line_whitespace,
                    line_filter.as_ref().unwrap_or(&WhitespaceFilter::All),
                );
            return vec![Rc::new(line_layout)];
        }

        // Empty to use placeholder, the placeholder is not in the wrapper map.
        if state.text.len() == 0 {
            let placeholder_text = display_text.to_string();
            let mut placeholder_lines = SmallVec::new();
            let mut line_has_background = false;

            for (line, line_runs) in placeholder_line_runs(&placeholder_text, runs) {
                let shaped_line = window.text_system().shape_line(
                    line.to_string().into(),
                    font_size,
                    &line_runs,
                    None,
                );
                line_has_background |= has_background(&line_runs);
                placeholder_lines.push(shaped_line);
            }

            // Keep placeholder lines in a single layout to stay parallel with visible_* metadata.
            let line_layout = LineLayout::new()
                .lines(placeholder_lines)
                .with_background(line_has_background)
                .with_whitespaces(None, &WhitespaceFilter::All);
            return vec![Rc::new(line_layout)];
        }

        let mut lines = Vec::with_capacity(last_layout.visible_buffer_lines.len());
        // run_offset tracks position in the runs vec coordinate space (only visible line bytes).
        // This is separate from the visible_text offset because runs from highlight_lines
        // only cover visible (non-folded) lines.
        let mut run_offset = 0;
        let mut runs = TextRunCursor { runs, offset: 0 };

        // Keep overlapping viewport rows. The exact styled runs include syntax,
        // diagnostics and IME, so a late background update cannot reuse stale text.
        let mut cache = state.shaped_rows.borrow_mut();
        let font_generation = window.text_system().font_generation();
        let mut previous = std::mem::take(&mut cache.rows);
        if (cache.font_generation, cache.font_size, cache.tab_stop)
            != (font_generation, font_size, tab_stop)
        {
            previous.clear();
        }
        cache.font_generation = font_generation;
        cache.font_size = font_size;
        cache.tab_stop = tab_stop;

        for (vi, &buffer_line) in last_layout.visible_buffer_lines.iter().enumerate() {
            let text = display_text.slice_line(buffer_line);
            let inlays = state.display_map.inlay_line(buffer_line);
            let line = state
                .display_map
                .line(buffer_line)
                .expect("line should exist in wrapper");
            debug_assert_eq!(
                line.len(),
                inlays.map_or_else(|| text.len(), |line| line.text.len())
            );
            let line_filter = whitespace_indicators.as_ref().and_then(|_| {
                line_whitespace_filter(
                    state.render_whitespace,
                    text,
                    last_layout.visible_line_byte_offsets[vi],
                    &state.selections,
                )
            });
            let line_whitespace = line_filter
                .as_ref()
                .and(whitespace_indicators.as_ref())
                .cloned();

            let slice_spec = line_slices.get(vi).unwrap_or(&LineSliceSpec::Full);
            let hint_run = TextRun {
                len: 0,
                font: Font {
                    weight: FontWeight::LIGHT,
                    ..window.text_style().font()
                },
                color: state.editor_style.muted_foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            };

            match slice_spec {
                LineSliceSpec::HorizontalWindow {
                    byte_range,
                    x_offset,
                    estimated_cell_width,
                    full_line_width,
                } => {
                    let win = byte_range.start.min(text.len())..byte_range.end.min(text.len());
                    let line_runs = runs.take_range(run_offset + win.start..run_offset + win.end);
                    let line_runs = if bg_segments.is_empty() {
                        line_runs
                    } else {
                        split_runs_by_bg_segments(
                            last_layout.visible_line_byte_offsets[vi] + win.start,
                            &line_runs,
                            bg_segments,
                        )
                    };
                    let styled_runs = vec![line_runs];
                    run_offset += text.len() + 1;

                    let cache_row = line_whitespace.is_none() && win.len() <= 64 * 1024;
                    if cache_row
                        && let Some(row) = previous.remove(&buffer_line)
                        && row.window_start == win.start
                        && row.first_subrow == 0
                        && row.inlays.is_none()
                        && row.layout.window_x_offset == *x_offset
                        && row.layout.full_line_width == *full_line_width
                        && row.runs == styled_runs
                        && text
                            .slice(win.clone())
                            .chunks()
                            .flat_map(str::bytes)
                            .eq(row.text.bytes())
                    {
                        lines.push(row.layout.clone());
                        cache.rows.insert(buffer_line, row);
                        continue;
                    }

                    let sub_text: SharedString = text.slice(win.clone()).to_string().into();
                    let line_runs = &styled_runs[0];
                    let aligned = align_runs_to_char_boundaries(&sub_text, line_runs);
                    let shaped_runs = aligned.as_deref().unwrap_or(line_runs);
                    let mut shaped = window.text_system().shape_line(
                        sub_text.clone(),
                        font_size,
                        shaped_runs,
                        None,
                    );
                    expand_tabs(&mut shaped, tab_stop);
                    let line_has_background = has_background(shaped_runs);

                    let layout = Rc::new(
                        LineLayout::new()
                            .lines(smallvec::smallvec![shaped])
                            .with_horizontal_window(
                                win.clone(),
                                *x_offset,
                                *estimated_cell_width,
                                *full_line_width,
                                text.len(),
                            )
                            .with_background(line_has_background)
                            .with_whitespaces(
                                line_whitespace.clone(),
                                line_filter.as_ref().unwrap_or(&WhitespaceFilter::All),
                            ),
                    );
                    if cache_row {
                        cache.rows.insert(
                            buffer_line,
                            ShapedRow {
                                text: sub_text.to_string(),
                                window_start: win.start,
                                first_subrow: 0,
                                wraps: smallvec::smallvec![win],
                                indent: 0,
                                inlays: None,
                                runs: styled_runs,
                                layout: layout.clone(),
                            },
                        );
                    }
                    lines.push(layout);
                }
                LineSliceSpec::SubrowSlice {
                    first_subrow,
                    subrow_end,
                    first_byte_offset,
                    ..
                } => {
                    let first = (*first_subrow).min(line.wrapped_lines.len());
                    let end = (*subrow_end).min(line.wrapped_lines.len()).max(first);
                    let sub_wraps = &line.wrapped_lines[first..end];
                    let total_subrows = line.wrapped_lines.len();
                    let total_display_len = line.len();

                    let styled_runs = sub_wraps
                        .iter()
                        .map(|range| {
                            let source = inlays.map_or_else(
                                || range.clone(),
                                |inlay| {
                                    inlay.source_offset(range.start)..inlay.source_offset(range.end)
                                },
                            );
                            let line_runs =
                                runs.take_range(run_offset + source.start..run_offset + source.end);
                            let line_runs = if bg_segments.is_empty() {
                                line_runs
                            } else {
                                split_runs_by_bg_segments(
                                    last_layout.visible_line_byte_offsets[vi] + source.start,
                                    &line_runs,
                                    bg_segments,
                                )
                            };
                            if let Some(inlays) = inlays {
                                inlay_text_runs(inlays, range, &line_runs, &hint_run)
                            } else {
                                line_runs
                            }
                        })
                        .collect::<Vec<_>>();
                    run_offset += text.len() + 1;

                    let slice_start = sub_wraps.first().map_or(*first_byte_offset, |r| r.start);
                    let slice_end = sub_wraps.last().map_or(slice_start, |r| r.end);
                    let sub_bytes = slice_end.saturating_sub(slice_start);
                    let cache_row =
                        line_whitespace.is_none() && inlays.is_none() && sub_bytes <= 64 * 1024;
                    if cache_row
                        && let Some(row) = previous.remove(&buffer_line)
                        && row.window_start == 0
                        && row.first_subrow == first
                        && row.indent == line.indent
                        && row.inlays.is_none()
                        && row.wraps.as_slice() == sub_wraps
                        && row.runs == styled_runs
                        && row.layout.total_subrows == total_subrows
                        && text
                            .slice(slice_start..slice_end)
                            .chunks()
                            .flat_map(str::bytes)
                            .eq(row.text.bytes())
                    {
                        lines.push(row.layout.clone());
                        cache.rows.insert(buffer_line, row);
                        continue;
                    }

                    let mut wrapped_lines =
                        SmallVec::<[ShapedLine; 1]>::with_capacity(sub_wraps.len());
                    let mut line_has_background = false;
                    let mut cached_slice_text =
                        String::with_capacity(if cache_row { sub_bytes } else { 0 });
                    for (range, line_runs) in sub_wraps.iter().zip(&styled_runs) {
                        let sub_str = match inlays {
                            Some(inlay) => inlay.text[range.clone()].to_string(),
                            None => text.slice(range.clone()).to_string(),
                        };
                        if cache_row {
                            cached_slice_text.push_str(&sub_str);
                        }
                        let sub_line: SharedString = sub_str.into();
                        let aligned = align_runs_to_char_boundaries(&sub_line, line_runs);
                        let line_runs = aligned.as_deref().unwrap_or(line_runs);
                        let mut shaped = window
                            .text_system()
                            .shape_line(sub_line, font_size, line_runs, None);
                        expand_tabs(&mut shaped, tab_stop);
                        line_has_background |= has_background(line_runs);
                        wrapped_lines.push(shaped);
                    }

                    let wrap_indent = if line.indent > 0 && total_subrows > 1 {
                        let prefix = match inlays {
                            Some(inlay) => inlay
                                .text
                                .chars()
                                .take(line.indent as usize)
                                .collect::<String>(),
                            None => text.chars().take(line.indent as usize).collect::<String>(),
                        };
                        let prefix_len = prefix.len();
                        let indent_shaped = window.text_system().shape_line(
                            prefix.into(),
                            font_size,
                            &[TextRun {
                                len: prefix_len,
                                ..hint_run.clone()
                            }],
                            None,
                        );
                        indent_shaped.x_for_index(prefix_len)
                    } else {
                        px(0.)
                    };

                    let layout = Rc::new(
                        LineLayout::new()
                            .lines(wrapped_lines)
                            .with_subrow_slice(first, slice_start, total_subrows, total_display_len)
                            .wrap_indent(wrap_indent)
                            .with_background(line_has_background)
                            .with_inlays(inlays.cloned())
                            .with_whitespaces(
                                line_whitespace.clone(),
                                line_filter.as_ref().unwrap_or(&WhitespaceFilter::All),
                            ),
                    );
                    if cache_row {
                        cache.rows.insert(
                            buffer_line,
                            ShapedRow {
                                text: cached_slice_text,
                                window_start: 0,
                                first_subrow: first,
                                wraps: sub_wraps.iter().cloned().collect(),
                                indent: line.indent,
                                inlays: None,
                                runs: styled_runs,
                                layout: layout.clone(),
                            },
                        );
                    }
                    lines.push(layout);
                }
                LineSliceSpec::Full => {
                    let styled_runs = line
                        .wrapped_lines
                        .iter()
                        .map(|range| {
                            let source = inlays.map_or_else(
                                || range.clone(),
                                |line| {
                                    line.source_offset(range.start)..line.source_offset(range.end)
                                },
                            );
                            let line_runs =
                                runs.take_range(run_offset + source.start..run_offset + source.end);
                            let line_runs = if bg_segments.is_empty() {
                                line_runs
                            } else {
                                split_runs_by_bg_segments(
                                    last_layout.visible_line_byte_offsets[vi] + source.start,
                                    &line_runs,
                                    bg_segments,
                                )
                            };
                            if let Some(inlays) = inlays {
                                inlay_text_runs(inlays, range, &line_runs, &hint_run)
                            } else {
                                line_runs
                            }
                        })
                        .collect::<Vec<_>>();
                    run_offset += text.len() + 1;

                    let cache_row = line_whitespace.is_none() && text.len() <= 64 * 1024;
                    if cache_row
                        && let Some(row) = previous.remove(&buffer_line)
                        && row.window_start == 0
                        && row.first_subrow == 0
                        && row.indent == line.indent
                        && row.inlays.as_ref() == inlays
                        && row.wraps.as_slice() == line.wrapped_lines.as_slice()
                        && row.runs == styled_runs
                        && (inlays.is_some()
                            || text.chunks().flat_map(str::bytes).eq(row.text.bytes()))
                    {
                        lines.push(row.layout.clone());
                        cache.rows.insert(buffer_line, row);
                        continue;
                    }

                    let line_text = inlays.map_or_else(|| text.into(), |line| line.text.clone());
                    let mut wrapped_lines = SmallVec::<[ShapedLine; 1]>::new();
                    let mut line_has_background = false;
                    for (range, line_runs) in line.wrapped_lines.iter().zip(&styled_runs) {
                        let sub_line: SharedString = line_text[range.clone()].to_string().into();
                        let aligned = align_runs_to_char_boundaries(&sub_line, line_runs);
                        let line_runs = aligned.as_deref().unwrap_or(line_runs);
                        let mut shaped = window
                            .text_system()
                            .shape_line(sub_line, font_size, line_runs, None);
                        expand_tabs(&mut shaped, tab_stop);
                        line_has_background |= has_background(line_runs);
                        wrapped_lines.push(shaped);
                    }

                    let wrap_indent = if line.indent > 0 && wrapped_lines.len() > 1 {
                        let indent_byte_len = line_text
                            .char_indices()
                            .nth(line.indent as usize)
                            .map_or(line_text.len(), |(ix, _)| ix);
                        wrapped_lines[0].x_for_index(indent_byte_len)
                    } else {
                        px(0.)
                    };

                    let layout = Rc::new(
                        LineLayout::new()
                            .lines(wrapped_lines)
                            .wrap_indent(wrap_indent)
                            .with_background(line_has_background)
                            .with_inlays(inlays.cloned())
                            .with_whitespaces(
                                line_whitespace.clone(),
                                line_filter.as_ref().unwrap_or(&WhitespaceFilter::All),
                            ),
                    );
                    if cache_row {
                        cache.rows.insert(
                            buffer_line,
                            ShapedRow {
                                text: line_text,
                                window_start: 0,
                                first_subrow: 0,
                                wraps: line.wrapped_lines.iter().cloned().collect(),
                                indent: line.indent,
                                inlays: inlays.cloned(),
                                runs: styled_runs,
                                layout: layout.clone(),
                            },
                        );
                    }
                    lines.push(layout);
                }
            }
        }
        lines
    }

    /// First usize is the offset of skipped.
    fn highlight_lines(
        &mut self,
        visible_buffer_lines: &[usize],
        line_slices: &[LineSliceSpec],
        _visible_top: Pixels,
        visible_byte_range: Range<usize>,
        cx: &mut App,
    ) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
        let state = self.state.read(cx);
        let text = &state.text;
        let is_multi_line = state.is_multi_line();

        let has_sliced = line_slices
            .iter()
            .any(|spec| !matches!(spec, LineSliceSpec::Full));
        let active_ranges = has_sliced.then(|| {
            let mut ranges = Vec::with_capacity(visible_buffer_lines.len());
            for (vi, &line) in visible_buffer_lines.iter().enumerate() {
                let byte_start = text.line_start_offset(line);
                let byte_end = if is_multi_line {
                    text.line_start_offset(line + 1)
                } else {
                    text.line_end_offset(line)
                };
                match line_slices.get(vi).unwrap_or(&LineSliceSpec::Full) {
                    LineSliceSpec::Full => {
                        if byte_start < byte_end {
                            ranges.push(byte_start..byte_end);
                        }
                    }
                    LineSliceSpec::HorizontalWindow { byte_range, .. } => {
                        let lo = (byte_start + byte_range.start).min(byte_end);
                        let hi = (byte_start + byte_range.end).min(byte_end);
                        if lo < hi {
                            ranges.push(lo..hi);
                        }
                    }
                    LineSliceSpec::SubrowSlice {
                        source_byte_range, ..
                    } => {
                        let lo = (byte_start + source_byte_range.start).min(byte_end);
                        let hi = (byte_start + source_byte_range.end).min(byte_end);
                        if lo < hi {
                            ranges.push(lo..hi);
                        }
                    }
                }
            }
            ranges
        });

        if state.has_projected_source() {
            let resolver = state.editor_style.highlight_styles.as_ref();
            let mut styles = Vec::new();
            for (vi, &line) in visible_buffer_lines.iter().enumerate() {
                let start = text.line_start_offset(line);
                let end = text.line_end_offset(line);
                let active = match line_slices.get(vi).unwrap_or(&LineSliceSpec::Full) {
                    LineSliceSpec::HorizontalWindow { byte_range, .. }
                    | LineSliceSpec::SubrowSlice {
                        source_byte_range: byte_range,
                        ..
                    } => byte_range.start.min(end - start)..byte_range.end.min(end - start),
                    LineSliceSpec::Full => 0..end - start,
                };
                let Some((source, source_start)) = state.projected_source_editor(start, cx) else {
                    if let Some(fallback) = &state.projected_syntax {
                        styles.extend(
                            fallback(start, active, resolver, cx).into_iter().map(
                                |(range, style)| (start + range.start..start + range.end, style),
                            ),
                        );
                    }
                    continue;
                };
                let source = source.read(cx);
                let source_range = source_start + active.start..source_start + active.end;
                if source_range.end > source.text().len()
                    || (end - start > MAX_HIGHLIGHT_LINE_LENGTH
                        && !source.mode.highlighter().is_some_and(|highlighter| {
                            highlighter
                                .borrow()
                                .as_ref()
                                .is_some_and(|highlighter| highlighter.supports_long_lines())
                        }))
                {
                    continue;
                }
                styles.extend(
                    source
                        .file_highlight_styles(&source_range, resolver)
                        .into_iter()
                        .filter_map(|(range, style)| {
                            let lo = range.start.max(source_range.start);
                            let hi = range.end.min(source_range.end);
                            (lo < hi).then(|| {
                                (start + lo - source_start..start + hi - source_start, style)
                            })
                        }),
                );
            }
            // Text runs are consumed by length. Gaps for headers, unchanged
            // text, and line breaks must occupy their original bytes.
            styles = combine_highlights(
                [(visible_byte_range.clone(), HighlightStyle::default())],
                styles,
            );
            if let Some(hover_style) = M::hover_definition_style(state, cx) {
                styles = combine_highlights(styles, [hover_style]);
            }
            return compose_decoration_collections(
                styles,
                state.extras.decoration_layers().into_iter(),
                visible_byte_range,
                active_ranges.as_deref(),
            );
        }

        let (mut highlighter, diagnostics) = match &state.mode {
            LayoutMode::CodeEditor {
                highlighter,
                diagnostics,
                ..
            } => (highlighter.borrow_mut(), diagnostics),
            _ => {
                return (!state.masked)
                    .then(|| {
                        compose_decoration_collections(
                            Vec::new(),
                            state.extras.decoration_layers().into_iter(),
                            visible_byte_range,
                            active_ranges.as_deref(),
                        )
                    })
                    .flatten();
            }
        };
        let Some(highlighter) = highlighter.as_mut() else {
            return (!state.masked)
                .then(|| {
                    compose_decoration_collections(
                        Vec::new(),
                        state.extras.decoration_layers().into_iter(),
                        visible_byte_range,
                        active_ranges.as_deref(),
                    )
                })
                .flatten();
        };

        let supports_long = highlighter.supports_long_lines();
        let mut styles = Vec::with_capacity(visible_buffer_lines.len());
        // Byte ranges of the flushed line groups; the composed styles are
        // clipped to these at the end so the resulting runs cover exactly the
        // visible (non-folded) lines' bytes.
        let mut group_ranges: Vec<Range<usize>> = Vec::new();

        // Helper to flush a contiguous range of lines. These ranges are disjoint,
        // so appending avoids repeatedly cloning and recombining prior styles.
        let flush_range = |start_line: usize,
                           end_line: usize,
                           skip: bool,
                           styles: &mut Vec<_>,
                           group_ranges: &mut Vec<Range<usize>>| {
            let byte_start = text.line_start_offset(start_line);
            let byte_end = if is_multi_line {
                // +1 for `\n`
                text.line_start_offset(end_line + 1)
            } else {
                text.line_end_offset(end_line)
            };
            let range_styles = if skip {
                vec![(byte_start..byte_end, HighlightStyle::default())]
            } else {
                highlighter.styles(
                    &(byte_start..byte_end),
                    state.editor_style.highlight_styles.as_ref(),
                )
            };

            group_ranges.push(byte_start..byte_end);
            styles.extend(range_styles);
        };

        let flush_window = |line: usize,
                            win_local: Range<usize>,
                            allow_highlight: bool,
                            styles: &mut Vec<_>,
                            group_ranges: &mut Vec<Range<usize>>| {
            let byte_start = text.line_start_offset(line);
            let byte_end = if is_multi_line {
                text.line_start_offset(line + 1)
            } else {
                text.line_end_offset(line)
            };
            let lo = (byte_start + win_local.start).min(byte_end);
            let hi = (byte_start + win_local.end).min(byte_end);
            group_ranges.push(byte_start..byte_end);
            if byte_start < lo {
                styles.push((byte_start..lo, HighlightStyle::default()));
            }
            if lo < hi {
                if allow_highlight {
                    styles.extend(
                        highlighter.styles(&(lo..hi), state.editor_style.highlight_styles.as_ref()),
                    );
                } else {
                    styles.push((lo..hi, HighlightStyle::default()));
                }
            }
            if hi < byte_end {
                styles.push((hi..byte_end, HighlightStyle::default()));
            }
        };

        // Group contiguous visible lines into ranges and call styles() once per range
        let mut range_start: Option<usize> = None;

        for (vi, &line) in visible_buffer_lines.iter().enumerate() {
            let line_len = text.slice_line(line).len();
            match line_slices.get(vi).unwrap_or(&LineSliceSpec::Full) {
                LineSliceSpec::HorizontalWindow { byte_range, .. } => {
                    if let Some(start) = range_start.take() {
                        flush_range(
                            start,
                            visible_buffer_lines[vi - 1],
                            false,
                            &mut styles,
                            &mut group_ranges,
                        );
                    }
                    let allow = supports_long || line_len <= MAX_HIGHLIGHT_LINE_LENGTH;
                    flush_window(
                        line,
                        byte_range.clone(),
                        allow,
                        &mut styles,
                        &mut group_ranges,
                    );
                    continue;
                }
                LineSliceSpec::SubrowSlice {
                    source_byte_range, ..
                } => {
                    if let Some(start) = range_start.take() {
                        flush_range(
                            start,
                            visible_buffer_lines[vi - 1],
                            false,
                            &mut styles,
                            &mut group_ranges,
                        );
                    }
                    let allow = supports_long || line_len <= MAX_HIGHLIGHT_LINE_LENGTH;
                    flush_window(
                        line,
                        source_byte_range.clone(),
                        allow,
                        &mut styles,
                        &mut group_ranges,
                    );
                    continue;
                }
                LineSliceSpec::Full => {}
            }

            if !supports_long && line_len > MAX_HIGHLIGHT_LINE_LENGTH {
                // Flush any accumulated range first
                if let Some(start) = range_start.take() {
                    flush_range(start, line - 1, false, &mut styles, &mut group_ranges);
                }

                flush_range(line, line, true, &mut styles, &mut group_ranges);
                continue;
            }

            range_start.get_or_insert(line);

            // Check if next line is contiguous AND Full, if so keep accumulating
            let next_is_contiguous_full = visible_buffer_lines.get(vi + 1).is_some_and(|&next| {
                next == line + 1
                    && matches!(
                        line_slices.get(vi + 1).unwrap_or(&LineSliceSpec::Full),
                        LineSliceSpec::Full
                    )
            });
            if next_is_contiguous_full {
                continue;
            }

            // Flush the contiguous range
            let start_line = range_start.take().unwrap();
            flush_range(start_line, line, false, &mut styles, &mut group_ranges);
        }

        let mut visible_diagnostics: Vec<_> = match active_ranges.as_deref() {
            Some(windows) => windows
                .iter()
                .flat_map(|w| diagnostics.range(w.clone()))
                .collect(),
            None => diagnostics.range(visible_byte_range.clone()).collect(),
        };
        visible_diagnostics.sort_by_key(|entry| match entry.severity {
            crate::input::DiagnosticSeverity::Hint => 0,
            crate::input::DiagnosticSeverity::Info => 1,
            crate::input::DiagnosticSeverity::Warning => 2,
            crate::input::DiagnosticSeverity::Error => 3,
        });
        let diagnostic_styles = visible_diagnostics.into_iter().map(|entry| {
            (
                entry.range.clone(),
                diagnostic_highlight_style(entry.severity, state.editor_style.diagnostics),
            )
        });

        // Range semantic tokens, resolved from the LSP provider's cached
        // result through the active highlight theme so it shares the same
        // colour vocabulary as the tree-sitter path. Empty Vec when no
        // provider is set, so composition leaves the syntax styles unchanged.
        let custom_styles = if active_ranges.is_some() {
            active_ranges
                .as_deref()
                .unwrap_or_default()
                .iter()
                .flat_map(|w| {
                    state.extras.semantic_token_styles(
                        text,
                        state.document_revision,
                        w,
                        state.editor_style.highlight_styles.as_ref(),
                    )
                })
                .collect()
        } else {
            state.extras.semantic_token_styles(
                text,
                state.document_revision,
                &visible_byte_range,
                state.editor_style.highlight_styles.as_ref(),
            )
        };

        // Compose tree-sitter, semantic, rainbow brackets, active links, application, then diagnostic styles.
        let resolver = state.editor_style.highlight_styles.as_ref();
        let bracket_styles: Vec<_> = if let Some(windows) = active_ranges.as_deref() {
            windows
                .iter()
                .flat_map(|w| highlighter.bracket_styles(w, resolver))
                .collect()
        } else {
            group_ranges
                .iter()
                .flat_map(|g| highlighter.bracket_styles(g, resolver))
                .collect()
        };
        let hover = M::hover_definition_style(self.state.read(cx), cx);
        styles = combine_highlights(
            styles,
            custom_styles.into_iter().chain(bracket_styles).chain(hover),
        );
        if !state.masked {
            styles = compose_decoration_collections(
                styles,
                state.extras.decoration_layers().into_iter(),
                visible_byte_range.clone(),
                active_ranges.as_deref(),
            )
            .unwrap_or_default();
        }
        styles = combine_highlights(styles, diagnostic_styles);

        // Some sources reach outside the flushed groups — a diagnostic
        // straddling the viewport edge, or any range inside a folded region —
        // which would inject extra bytes into the runs coordinate space and
        // shift every later run boundary (see `layout_lines`). Clip the
        // composed styles back to the groups.
        styles = clip_styles_to_ranges(styles, &group_ranges);

        Some(styles)
    }
}

/// Layout data for a single caret, produced by [`TextElement::layout_cursors`].
#[derive(Clone, Debug)]
struct CursorRenderInfo {
    bounds: Bounds<Pixels>,
    is_active: bool,
    block_glyphs: Option<(usize, usize, Range<usize>)>,
}

pub(super) struct PrepaintState {
    /// The lines of entire lines.
    last_layout: LastLayout,
    token_elements: Vec<AnyElement>,
    /// The lines only contains the visible lines in the viewport, based on `visible_range`.
    ///
    /// The child is `(first_row_shaped_line, total_subrows)`.
    line_numbers: Option<Vec<(ShapedLine, usize)>>,
    /// Size of the scrollable area by entire lines.
    scroll_size: Size<Pixels>,
    /// Caret bounds for every selection, active flagged.
    cursor_infos: Vec<CursorRenderInfo>,
    cursor_scroll_offset: Point<Pixels>,
    /// row index (zero based), no wrap, same line as the cursor.
    current_row: Option<usize>,
    selection_paths: Vec<Path<Pixels>>,
    hover_highlight_path: Option<Path<Pixels>>,
    search_match_paths: Vec<Path<Pixels>>,
    active_search_outline: Option<Path<Pixels>>,
    document_color_paths: Vec<(Path<Pixels>, Hsla)>,
    range_decoration_fills: Vec<(Path<Pixels>, Hsla)>,
    range_decoration_frames: Vec<(Path<Pixels>, Hsla)>,
    matching_bracket_quads: Vec<PaintQuad>,
    gutter_decorations: Vec<GutterMark>,
    interactive_gutter_width: Option<Pixels>,
    gutter_hunk: HunkLayout,
    line_backgrounds: Vec<PaintQuad>,
    virtual_lines: Vec<(Point<Pixels>, ShapedLine)>,
    line_overlays: Vec<LaidOutLineOverlay>,
    /// How far the gutter decoration strip pushes the line numbers right.
    line_number_offset: Pixels,
    hover_definition_hitbox: Option<Hitbox>,
    indent_guides: Vec<Bounds<Pixels>>,
    /// The whole input, for deciding whether a long press started in it.
    hitbox: Hitbox,
    bounds: Bounds<Pixels>,
    /// Fold icon layout data
    fold_icon_layout: FoldIconLayout,
    folded_lines: FoldedLines,
    // Inline completion rendering data
    /// Shaped ghost lines to paint after cursor row (completion lines 2+)
    ghost_lines: Vec<ShapedLine>,
    /// First line of inline completion (painted after cursor on same line)
    ghost_first_line: Option<ShapedLine>,
    ghost_lines_height: Pixels,
}

impl PrepaintState {
    /// Returns all cursor infos adjusted for scroll offset.
    fn cursor_infos_with_scroll(&self) -> Vec<CursorRenderInfo> {
        self.cursor_infos
            .iter()
            .map(|info| {
                let mut bounds = info.bounds;
                bounds.origin.y += self.cursor_scroll_offset.y;
                CursorRenderInfo {
                    bounds,
                    ..info.clone()
                }
            })
            .collect()
    }
}

/// Align a caret to whole device pixels.
///
/// Text positions are fractional, and a one-pixel caret at a fractional x is
/// spread over two device pixels by antialiasing, which draws it faint and
/// thin. Rounding its edges to the device grid keeps every caret crisp.
fn snap_caret_to_device_pixels(bounds: Bounds<Pixels>, scale_factor: f32) -> Bounds<Pixels> {
    let x = (bounds.origin.x * scale_factor).round() / scale_factor;
    let width = (bounds.size.width * scale_factor).round().max(px(1.)) / scale_factor;
    Bounds::new(point(x, bounds.origin.y), size(width, bounds.size.height))
}

impl<M: InputModeKind> IntoElement for TextElement<M> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// A debug function to print points as SVG path.
#[allow(unused)]
fn print_points_as_svg_path(
    line_corners: &Vec<gpui::Corners<Pixels>>,
    points: &Vec<Point<Pixels>>,
) {
    for corners in line_corners {
        println!(
            "tl: ({}, {}), tr: ({}, {}), bl: ({}, {}), br: ({}, {})",
            corners.top_left.as_f32() as i32,
            corners.top_left.as_f32() as i32,
            corners.top_right.as_f32() as i32,
            corners.top_right.as_f32() as i32,
            corners.bottom_left.as_f32() as i32,
            corners.bottom_left.as_f32() as i32,
            corners.bottom_right.as_f32() as i32,
            corners.bottom_right.as_f32() as i32,
        );
    }

    if points.len() > 0 {
        println!(
            "M{},{}",
            points[0].x.as_f32() as i32,
            points[0].y.as_f32() as i32
        );
        for p in points.iter().skip(1) {
            println!("L{},{}", p.x.as_f32() as i32, p.y.as_f32() as i32);
        }
    }
}

fn frame_outline_points(corners: &[Corners<Point<Pixels>>]) -> Vec<Point<Pixels>> {
    let rects = corners
        .iter()
        .map(|corners| (corners.top_left, corners.bottom_right))
        .collect::<Vec<_>>();
    let mut points = Vec::with_capacity(rects.len() * 4);
    let first = rects[0];
    let last = rects[rects.len() - 1];
    points.push(first.0);
    points.push(point(first.1.x, first.0.y));
    for pair in rects.windows(2) {
        let current = pair[0];
        let next = pair[1];
        points.push(current.1);
        points.push(point(next.1.x, current.1.y));
        points.push(point(next.1.x, next.1.y));
    }
    if points.last() != Some(&last.1) {
        points.push(last.1);
    }
    points.push(point(last.0.x, last.1.y));
    for pair in rects.windows(2).rev() {
        let current = pair[1];
        let next = pair[0];
        points.push(point(current.0.x, current.0.y));
        points.push(point(next.0.x, current.0.y));
        points.push(point(next.0.x, next.0.y));
    }
    if points.last() != points.first() {
        points.push(points[0]);
    }
    points
}

fn closed_outline_path(
    mut builder: gpui::PathBuilder,
    points: Vec<Point<Pixels>>,
) -> Option<Path<Pixels>> {
    let mut points = points.into_iter();
    builder.move_to(points.next()?);
    for point in points {
        builder.line_to(point);
    }
    builder.close();
    builder.build().ok()
}

fn pad_frame_corners(
    corners: &[Corners<Point<Pixels>>],
    horizontal_padding: Pixels,
) -> Vec<Corners<Point<Pixels>>> {
    corners
        .iter()
        .map(|corners| Corners {
            top_left: point(corners.top_left.x - horizontal_padding, corners.top_left.y),
            top_right: point(
                corners.top_right.x + horizontal_padding,
                corners.top_right.y,
            ),
            bottom_left: point(
                corners.bottom_left.x - horizontal_padding,
                corners.bottom_left.y,
            ),
            bottom_right: point(
                corners.bottom_right.x + horizontal_padding,
                corners.bottom_right.y,
            ),
        })
        .collect()
}

fn snap_frame_outline(
    points: &[Point<Pixels>],
    stroke_width: Pixels,
    scale_factor: f32,
) -> (Pixels, Vec<Point<Pixels>>) {
    let physical_width = ((stroke_width.as_f32() * scale_factor).abs() - 0.5)
        .ceil()
        .max(1.);
    let stroke_width = px(physical_width / scale_factor);
    let center_offset = if physical_width % 2. == 0. { 0. } else { 0.5 };
    let snap = |value: Pixels| {
        px(
            ((value.as_f32() * scale_factor - center_offset).round() + center_offset)
                / scale_factor,
        )
    };
    (
        stroke_width,
        points
            .iter()
            .map(|point| point.map(snap))
            .collect::<Vec<_>>(),
    )
}

fn clamp_frame_to_content_mask(
    points: Vec<Point<Pixels>>,
    stroke_width: Pixels,
    content_mask: Bounds<Pixels>,
) -> Vec<Point<Pixels>> {
    let half_width = stroke_width / 2.;
    let min_x = content_mask.left() + half_width;
    let max_x = (content_mask.right() - half_width).max(min_x);
    points
        .into_iter()
        .map(|p| point(p.x.max(min_x).min(max_x), p.y))
        .collect()
}

impl<M: InputModeKind> Element for TextElement<M> {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = self.state.read(cx);
        let line_height = window.line_height();

        let mut style = Style::default();
        style.size.width = relative(1.).into();
        if state.is_multi_line() {
            style.flex_grow = 1.0;
            style.size.height = relative(1.).into();
            // At least `rows` tall (auto grow: the content's rows, capped at
            // `max_rows`); a taller parent still fills it.
            let rows = state.mode.max_rows().min(state.mode.rows());
            style.min_size.height = (rows * line_height).into();
        } else {
            // For single-line inputs, the minimum height should be the line height
            style.size.height = line_height.into();
        };

        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = window.text_style();
        let font = style.font();
        let text_size = style.font_size.to_pixels(window.rem_size());
        // Past the end of a line there are no glyphs to hit-test against, so a pointer
        // out there is measured in spaces instead.
        let space_width = {
            let font_id = window.text_system().resolve_font(&font);
            window.text_system().layout_width(font_id, text_size, ' ')
        };

        // Text stretched past an end is drawn that far from where it scrolled
        // to, inside the frame that clips it, and springs back over the next
        // frames. Scrolling and everything measured from it stay exact.
        let mut stretch = self.state.update(cx, |state, cx| {
            if cx.reduce_motion() {
                state.overscroll.reset();
            } else if state.overscroll.step(cx.background_executor().now()) {
                window.request_animation_frame();
            }
            state.overscroll.offset()
        });

        let state = self.state.read(cx);
        let multi_line = state.is_multi_line();
        let text = state.text.clone();
        let is_empty = text.len() == 0;
        let placeholder = self.placeholder.clone();

        let text_style = window.text_style();
        let disabled = state.disabled;
        let dim = |color: Hsla| if disabled { color.opacity(0.5) } else { color };
        let fg = dim(text_style.color);
        let (display_text, text_color) = if is_empty {
            (
                &Rope::from(placeholder.as_str()),
                dim(state.editor_style.muted_foreground),
            )
        } else if state.masked {
            (
                &Rope::from(MASK_CHAR.to_string().repeat(text.chars().count())),
                fg,
            )
        } else {
            (&text, fg)
        };

        // Calculate the width of the line numbers
        let (line_number_width, line_number_len) =
            Self::layout_line_numbers(&state, &text, text_size, &text_style, window);

        let mut bounds = bounds;
        let wrap_width = if multi_line && state.soft_wrap {
            Some(bounds.size.width - line_number_width - RIGHT_MARGIN)
        } else {
            None
        };

        let wrapping_indent = state.wrapping_indent;
        let wrap_width_changed = state
            .last_layout
            .as_ref()
            .map(|l| l.wrap_width != wrap_width)
            .unwrap_or(true);

        let wrapping_indent_changed = state
            .last_layout
            .as_ref()
            .map(|l| l.wrapping_indent != wrapping_indent)
            .unwrap_or(true);

        let line_height = window.line_height();
        let deleted_lines = self.project_hunk_sections(wrap_width, text_size, window, cx);
        let virtual_section_lines =
            self.project_virtual_sections(wrap_width, text_size, window, cx);
        let hunk_rows = deleted_lines.iter().map(Vec::len).collect::<Vec<_>>();
        let virtual_rows = virtual_section_lines
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>();
        self.state.update(cx, |state, cx| {
            let tab_size = state.mode.tab_size().tab_size;
            let needs_block_projection = !deleted_lines.is_empty()
                || !virtual_section_lines.is_empty()
                || state.display_map.block_row_count() != 0
                || !state.projected_min_rows.is_empty()
                || !state.projected_block_heights.is_empty();
            let closing_hunk = deleted_lines.is_empty()
                && virtual_section_lines.is_empty()
                && state.display_map.block_row_count() != 0
                && state.deferred_scroll_offset.is_none()
                && state.projected_rows.is_none();
            let can_anchor_reflow = state.last_layout.is_some() && line_height > px(0.);
            let anchor_blocks =
                line_height > px(0.) && (state.projected_rows.is_some() || closing_hunk);
            let apply_layout = |state: &mut InputBaseState<M>, cx: &mut App| {
                let mut layout_changed = false;
                layout_changed |= state.display_map.set_font(font.clone(), text_size, cx);
                layout_changed |= state.display_map.set_tab_size(tab_size, cx);
                layout_changed |= state.display_map.ensure_text_prepared(&state.text, cx);
                if wrap_width_changed {
                    layout_changed |= state.display_map.on_layout_changed(wrap_width, cx);
                }
                if wrapping_indent_changed {
                    layout_changed |= state
                        .display_map
                        .set_wrapping_indent(wrapping_indent, cx);
                }
                layout_changed
            };
            if can_anchor_reflow {
                let top_y =
                    (-state.scroll_handle.offset().y - state.editor_paddings.top).max(px(0.));
                let anchor_row = state.display_map.display_row_at_y(top_y, line_height);
                let anchor_line = state.display_map.projected_buffer_line(anchor_row);
                let visible_lines = ((bounds.size.height / line_height).ceil() as usize).max(1) + 4;
                Self::reflow_around_viewport(state, line_height, Some(window), |state| {
                    let layout_changed = apply_layout(state, cx);
                    if layout_changed && state.display_map.wrap_pending() {
                        let total = state.text.lines_len();
                        let start = anchor_line.saturating_sub(2).min(total);
                        let end = (anchor_line + visible_lines).min(total);
                        if start < end {
                            state.display_map.prepare_wrap_rows(start..end, cx);
                        }
                    }
                    let blocks_changed = if needs_block_projection {
                        Self::update_block_projection(state, &hunk_rows, &virtual_rows, line_height)
                    } else {
                        false
                    };
                    layout_changed || (blocks_changed && anchor_blocks)
                });
            } else {
                apply_layout(state, cx);
                if needs_block_projection {
                    if anchor_blocks {
                        // Anchor removal of inline deleted rows as well as padding
                        // updates from the other projected diff column.
                        Self::reflow_around_viewport(state, line_height, Some(window), |state| {
                            Self::update_block_projection(
                                state,
                                &hunk_rows,
                                &virtual_rows,
                                line_height,
                            )
                        });
                    } else {
                        Self::update_block_projection(state, &hunk_rows, &virtual_rows, line_height);
                    }
                }
            }
        });
        let projected_scroll = self.state.read(cx).pending_projected_scroll;
        if let Some(request) = projected_scroll {
            self.state.update(cx, |state, cx| {
                if state.display_map.wrap_pending() {
                    let row = match request {
                        ProjectedScroll::Caret { .. } => {
                            state.text.offset_to_point(state.cursor()).row
                        }
                        ProjectedScroll::Viewport { position, .. } => position.line as usize,
                        ProjectedScroll::Line { line, .. } => line,
                    };
                    if row < state.text.lines_len() {
                        state.display_map.prepare_wrap_rows(row..row + 1, cx);
                        Self::update_block_projection(
                            state,
                            &hunk_rows,
                            &virtual_rows,
                            line_height,
                        );
                    }
                }
                Self::resolve_projected_scroll(state, request, line_height, bounds.size.height);
            });
        }
        if self.state.read(cx).display_map.wrap_pending() && line_height > px(0.) {
            let (_, visible, _) =
                self.calculate_visible_range(self.state.read(cx), line_height, bounds.size.height);
            self.state.update(cx, |state, cx| {
                Self::reflow_around_viewport(state, line_height, Some(window), |state| {
                    let mut iter = visible.into_iter().peekable();
                    while let Some(first) = iter.next() {
                        let mut end = first + 1;
                        while end - first < 8 && iter.next_if_eq(&end).is_some() {
                            end += 1;
                        }
                        state.display_map.prepare_wrap_rows(first..end, cx);
                        let map = &state.display_map;
                        if wrap_width_changed
                            && state.last_layout.is_none()
                            && map.display_row_top(map.buffer_line_to_display_row(end), line_height)
                                >= bounds.size.height + line_height
                        {
                            break;
                        }
                    }
                    let caret = state.text.offset_to_point(state.cursor()).row;
                    if state.last_cursor != Some(state.cursor()) || state.pending_edit_reveal {
                        state.display_map.prepare_wrap_rows(caret..caret + 1, cx);
                    }
                    Self::update_block_projection(state, &hunk_rows, &virtual_rows, line_height);
                    true
                });
                if let Some(request) = projected_scroll {
                    Self::resolve_projected_scroll(state, request, line_height, bounds.size.height);
                }
                if let Some((job, batch)) = state.display_map.wrap_batch(cx) {
                    let hunk_rows = hunk_rows.clone();
                    let virtual_rows = virtual_rows.clone();
                    let hunk_render = state.extras.gutter_hunk().map(|hunk| hunk.render.clone());
                    cx.spawn_in(window, async move |editor, cx| {
                        let (rows, items) = batch.await;
                        _ = editor.update_in(cx, |state, window, cx| {
                            let line_height = state.line_height().unwrap_or(line_height);
                            if Self::reflow_around_viewport(
                                state,
                                line_height,
                                Some(window),
                                |state| {
                                    if !state.display_map.apply_wrap_batch(&job, rows, items) {
                                        return false;
                                    }
                                    if !state.projected_min_rows.is_empty()
                                        || !state.projected_block_heights.is_empty()
                                        || !state.virtual_lines.is_empty()
                                        || state
                                            .extras
                                            .gutter_hunk()
                                            .zip(hunk_render.as_ref())
                                            .is_some_and(|(hunk, render)| {
                                                Rc::ptr_eq(render, &hunk.render)
                                            })
                                    {
                                        let virtual_rows =
                                            if state.virtual_lines.len() == virtual_rows.len() {
                                                virtual_rows.as_slice()
                                            } else {
                                                &[]
                                            };
                                        Self::update_block_projection(
                                            state,
                                            &hunk_rows,
                                            virtual_rows,
                                            line_height,
                                        );
                                    }
                                    true
                                },
                            ) {
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            });
        }
        let token_elements = self.measure_tokens(
            (bounds.size.width - line_number_width - RIGHT_MARGIN).max(px(1.)),
            line_height,
            bounds.size.height,
            window,
            cx,
        );
        self.begin_scroll_navigation(line_height, bounds.size.height, window, cx);
        // Choose the destination viewport before shaping its rows. Editing
        // only needs enough scroll to reveal the caret in the fresh layout.
        self.reveal_edited_caret(line_height, bounds.size.height, cx);
        let state = self.state.read(cx);

        let (visible_range, visible_buffer_lines, visible_top) =
            self.calculate_visible_range(&state, line_height, bounds.size.height);
        let visible_start_offset = state.text.line_start_offset(visible_range.start);
        let visible_end_offset = state
            .text
            .line_end_offset(visible_range.end.saturating_sub(1));

        let tab_size = state.mode.tab_size().tab_size;
        let visible_text_width = (bounds.size.width - line_number_width).max(px(1.));
        let needs_cell_metrics = !is_empty
            && !state.masked
            && ((multi_line && !state.soft_wrap && state.text_align == TextAlign::Left)
                || state.is_single_line()
                || !state.soft_wrap);
        let font_cells = needs_cell_metrics
            .then(|| measure_font_cells(window.text_system(), &style.font(), text_size));

        let mut preview_scroll_x = state
            .deferred_scroll_offset
            .map_or(state.scroll_handle.offset().x, |offset| offset.x);
        if multi_line && !state.soft_wrap && state.text_align == TextAlign::Left && !is_empty {
            let active_selection = Self::active_caret_selection(&state);
            let selection_changed = state.last_selected_range != Some(active_selection);
            let jump = matches!(projected_scroll, Some(ProjectedScroll::Caret { .. }));
            if let Some((mono_cell, avg_cell, cjk_cell)) = font_cells
                && (selection_changed || state.pending_edit_reveal || jump)
            {
                let cursor = state.cursor();
                let cursor_row = state.text.offset_to_point(cursor).row;
                let cursor_line = display_text.slice_line(cursor_row);
                if cursor_line.len() > HORIZONTAL_WINDOW_THRESHOLD {
                    let line_start = state.text.line_start_offset(cursor_row);
                    let col_bytes = cursor_line.floor_char_boundary(
                        cursor.saturating_sub(line_start).min(cursor_line.len()),
                    );
                    let cursor_x = fast_unwrapped_line_width(
                        cursor_line.slice(0..col_bytes),
                        mono_cell,
                        avg_cell,
                        cjk_cell,
                        tab_size,
                    );
                    let safety_margin = if state.pending_edit_reveal {
                        CURSOR_WIDTH
                    } else {
                        RIGHT_MARGIN
                    };
                    if preview_scroll_x + cursor_x > visible_text_width - safety_margin {
                        preview_scroll_x = visible_text_width - safety_margin - cursor_x;
                    } else if preview_scroll_x + cursor_x < px(0.) {
                        preview_scroll_x = -cursor_x;
                    }
                }
            }
        }

        let (scroll_y_for_subrows, viewport_top_y, viewport_bottom_y) = {
            let scroll_top = state
                .deferred_scroll_offset
                .map_or(state.scroll_handle.offset().y, |offset| offset.y);
            let top = (-scroll_top - state.editor_paddings.top - px(state.overscroll.offset()))
                .max(px(0.));
            let bottom = (-scroll_top + bounds.size.height + state.editor_paddings.bottom
                - px(state.overscroll.offset()))
            .max(top);
            (scroll_top, top, bottom)
        };
        let _ = scroll_y_for_subrows;

        let line_slices: Vec<LineSliceSpec> = visible_buffer_lines
            .iter()
            .map(|&buffer_line| {
                if is_empty || state.masked || !multi_line {
                    return LineSliceSpec::Full;
                }
                let line_text = display_text.slice_line(buffer_line);
                let inlays = state.display_map.inlay_line(buffer_line);
                if !state.soft_wrap
                    && state.text_align == TextAlign::Left
                    && inlays.is_none()
                    && line_text.len() > HORIZONTAL_WINDOW_THRESHOLD
                    && let Some((mono_cell, avg_cell, cjk_cell)) = font_cells
                {
                    let (byte_range, x_offset, estimated_cell_width, full_line_width) =
                        compute_horizontal_window(
                            line_text,
                            preview_scroll_x,
                            visible_text_width,
                            mono_cell,
                            avg_cell,
                            cjk_cell,
                            tab_size,
                        );
                    return LineSliceSpec::HorizontalWindow {
                        byte_range,
                        x_offset,
                        estimated_cell_width,
                        full_line_width,
                    };
                }
                if state.soft_wrap
                    && line_height > px(0.)
                    && let Some(line) = state.display_map.line(buffer_line)
                    && line.wrapped_lines.len() > VERTICAL_SUBROW_SLICE_THRESHOLD
                {
                    let line_top = state.display_map.display_row_top(
                        state.display_map.buffer_line_to_display_row(buffer_line),
                        line_height,
                    );
                    let total = line.wrapped_lines.len();
                    let first_subrow = ((f32::from(viewport_top_y - line_top)
                        / f32::from(line_height))
                    .floor()
                    .max(0.) as usize)
                        .saturating_sub(2)
                        .min(total.saturating_sub(1));
                    let subrow_end = (((f32::from(viewport_bottom_y - line_top)
                        / f32::from(line_height))
                    .ceil()
                    .max(0.) as usize)
                        + 3)
                    .min(total)
                    .max(first_subrow + 1);
                    let first_byte_offset = line.wrapped_lines[first_subrow].start;
                    let end_display = line.wrapped_lines[subrow_end - 1].end;
                    let source_byte_range = inlays.map_or_else(
                        || first_byte_offset..end_display,
                        |inlay| {
                            inlay.source_offset(first_byte_offset)..inlay.source_offset(end_display)
                        },
                    );
                    return LineSliceSpec::SubrowSlice {
                        first_subrow,
                        subrow_end,
                        first_byte_offset,
                        source_byte_range,
                    };
                }
                LineSliceSpec::Full
            })
            .collect();

        let highlight_styles = self.highlight_lines(
            &visible_buffer_lines,
            &line_slices,
            visible_top,
            visible_start_offset..visible_end_offset,
            cx,
        );

        let state = self.state.read(cx);

        let visible_line_byte_offsets: Vec<usize> = visible_buffer_lines
            .iter()
            .map(|&bl| state.text.line_start_offset(bl))
            .collect();

        // For password input (masked: true), convert byte offsets to masked display byte offsets so that
        // layout_match_range and position_for_index work in the correct coordinate space.
        let (visible_line_byte_offsets, visible_range_offset) = if state.masked {
            let offsets = visible_line_byte_offsets
                .iter()
                .map(|&o| masked_display_offset(&text, o))
                .collect();
            let range_offset = masked_display_offset(&text, visible_start_offset)
                ..masked_display_offset(&text, visible_end_offset);
            (offsets, range_offset)
        } else {
            (
                visible_line_byte_offsets,
                visible_start_offset..visible_end_offset,
            )
        };

        let visible_line_tops = visible_buffer_lines
            .iter()
            .map(|&line| {
                let map = &state.display_map;
                map.display_row_top(map.buffer_line_to_display_row(line), line_height)
            })
            .collect();
        let mut last_layout = LastLayout {
            visible_range,
            visible_buffer_lines,
            visible_line_byte_offsets,
            visible_top,
            visible_line_tops,
            visible_range_offset,
            line_height,
            wrap_width,
            wrapping_indent,
            line_number_width,
            space_width,
            lines: Rc::new(vec![]),
            cursor_bounds: None,
            text_align: state.text_align,
            content_width: bounds.size.width,
            text_style: text_style.clone(),
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let marked_run = TextRun {
            len: 0,
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(text_color),
                wavy: false,
                pattern: Default::default(),
            }),
            strikethrough: None,
        };

        let ime_marked_range = ime_marked_display_range(
            &text,
            state.ime_marked_range.as_ref().map(|m| m.start..m.end),
            state.masked,
        );

        let runs = if let (false, Some(highlight_styles)) = (is_empty, highlight_styles) {
            let mut runs = Vec::with_capacity(highlight_styles.len() + 2);

            for (range, style) in &highlight_styles {
                let mut run = text_style.clone().highlight(*style).to_run(range.len());
                if disabled {
                    run.color = run.color.opacity(0.5);
                }

                runs.extend(split_run_for_ime_underline(
                    run,
                    range.clone(),
                    ime_marked_range.clone(),
                    marked_run.underline,
                ));
            }
            runs
        } else {
            split_run_for_ime_underline(
                run,
                0..display_text.len(),
                ime_marked_range,
                marked_run.underline,
            )
            .into_vec()
        };

        let document_colors = state
            .extras
            .document_color_swatches(&text, &last_layout.visible_range);

        // Create shaped lines for whitespace indicators before layout
        let whitespace_indicators =
            Self::layout_whitespace_indicators(&state, text_size, &text_style, window, cx);

        let lines = Self::layout_lines(
            &state,
            &display_text,
            &last_layout,
            &line_slices,
            text_size,
            &runs,
            &document_colors,
            whitespace_indicators,
            window,
        );

        let mut longest_line_width = wrap_width.unwrap_or(px(0.));
        // 1. Single line
        // 2. Multi-line with soft wrap disabled.
        if state.is_single_line() || !state.soft_wrap {
            // The longest line by byte length is only a candidate: a shorter
            // line can render wider (wide glyphs, proportional fonts). The
            // visible lines have already been shaped, so keep their widest
            // measured width as a lower bound. Caching it with the candidate
            // keeps the scroll extent stable while scrolling the line away.
            // Empty inputs lay out the placeholder, which is not scrollable content.
            let widest_laid_out_line = if is_empty {
                px(0.)
            } else {
                lines
                    .iter()
                    .map(|line| line.longest_width)
                    .max()
                    .unwrap_or(px(0.))
            };

            let longest_row = state.display_map.longest_row();
            let longest_line = state.display_map.rendered_text().slice_line(longest_row);
            let key = LongestLineKey {
                document_revision: state.document_revision,
                row: longest_row,
                len: longest_line.len(),
                font: style.font(),
                text_size,
                wrap_width,
                tab_size: state.mode.tab_size().tab_size,
            };
            let cached = state
                .longest_line_width
                .take()
                .filter(|(cached_key, _)| *cached_key == key);
            longest_line_width = match cached {
                Some((_, width)) => width.max(widest_laid_out_line),
                None if longest_line.len() > HORIZONTAL_WINDOW_THRESHOLD => {
                    let (mono_cell, avg_cell, cjk_cell) = font_cells.unwrap_or_else(|| {
                        measure_font_cells(window.text_system(), &key.font, text_size)
                    });
                    fast_unwrapped_line_width(
                        longest_line,
                        mono_cell,
                        avg_cell,
                        cjk_cell,
                        key.tab_size,
                    )
                    .max(widest_laid_out_line)
                }
                None => {
                    let longest_line: SharedString = longest_line.to_string().into();
                    let tab_stop =
                        tab_stop_width(window.text_system(), &key.font, text_size, key.tab_size);
                    let shaped = window.text_system().shape_line(
                        longest_line.clone(),
                        text_size,
                        &[TextRun {
                            len: longest_line.len(),
                            font: key.font.clone(),
                            color: gpui::black(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                        wrap_width,
                    );
                    expanded_width(&shaped, &longest_line, tab_stop).max(widest_laid_out_line)
                }
            };
            state
                .longest_line_width
                .set(Some((key, longest_line_width)));
        }
        if state.tokens_visible() {
            longest_line_width = if let Some(width) = wrap_width {
                width
            } else {
                state
                    .token_layout_cache
                    .as_ref()
                    .map_or(px(0.), |cache| cache.unwrapped_width)
            };
        }
        last_layout.lines = Rc::new(lines);

        let (ghost_first_line, ghost_lines) = Self::layout_inline_completion(
            state,
            &last_layout.visible_range,
            text_size,
            window,
            cx,
        );
        let ghost_line_count = ghost_lines.len();
        let ghost_lines_height = ghost_line_count as f32 * line_height;

        let total_wrapped_lines =
            state.display_map.wrap_row_count() + state.display_map.block_row_count();
        let empty_bottom_height = empty_bottom_height(
            state.is_code_editor(),
            state.scroll_beyond_last_line,
            bounds.size.height,
            line_height,
        );

        // Empty bottom and ghost lines both describe extra height past the
        // last content row, so take the max rather than summing — summing
        // left a band of empty space the cursor could never reach.
        let mut scroll_size = size(
            if longest_line_width + line_number_width + RIGHT_MARGIN > bounds.size.width {
                longest_line_width + line_number_width + RIGHT_MARGIN
            } else {
                longest_line_width
            },
            (state
                .display_map
                .display_row_top(total_wrapped_lines, line_height)
                + empty_bottom_height.max(ghost_lines_height))
            .max(bounds.size.height),
        );

        // TODO: should be add some gap to right, to convenient to focus on boundary position
        if last_layout.text_align == TextAlign::Right || last_layout.text_align == TextAlign::Center
        {
            scroll_size.width = longest_line_width + line_number_width;
        }

        // `position_for_index` for example
        //
        // #### text
        //
        // Hello 世界，this is GPUI component.
        // The GPUI Component is a collection of UI components for
        // GPUI framework, including Button, Input, Checkbox, Radio,
        // Dropdown, Tab, and more...
        //
        // wrap_width: 444px, line_height: 20px
        //
        // #### lines[0]
        //
        // | index | pos              | line |
        // |-------|------------------|------|
        // | 5     | (37 px, 0.0)     | 0    |
        // | 38    | (261.7 px, 20.0) | 0    |
        // | 40    | None             | -    |
        //
        // #### lines[1]
        //
        // | index | position              | line |
        // |-------|-----------------------|------|
        // | 5     | (43.578125 px, 0.0)   | 0    |
        // | 56    | (422.21094 px, 0.0)   | 0    |
        // | 57    | (11.6328125 px, 20.0) | 1    |
        // | 114   | (429.85938 px, 20.0)  | 1    |
        // | 115   | (11.3125 px, 40.0)    | 2    |

        // Calculate the scroll offset to keep the cursor in view

        // Save the unscrolled x before layout_cursors modifies bounds.origin with scroll_offset.
        // Fold icons and their hitboxes must use this value so they stay fixed in the gutter
        // regardless of horizontal scroll position.
        let input_bounds = bounds;
        let original_x = bounds.origin.x;
        // Resolved content and viewport sizes can change during a gesture.
        // A non-scrolling input must not retain a drag that will no longer
        // receive its Ended packet through the overscroll path.
        if scroll_size.height <= input_bounds.size.height {
            self.state.update(cx, |state, _| state.overscroll.reset());
            stretch = 0.;
        }
        // Keep viewport geometry for scrollbars and hitboxes fixed; only
        // text, its carets, selections, and gutter contents are displaced.
        bounds.origin.y += px(stretch);

        let (cursor_infos, cursor_scroll_offset, current_row, resize_reveal_owned) =
            self.layout_cursors(&last_layout, &mut bounds, scroll_size, window, cx);
        // Completion/code-action menus position at the active caret.
        last_layout.cursor_bounds = cursor_infos
            .iter()
            .find(|info| info.is_active)
            .map(|info| info.bounds);

        // Stash the fresh caret geometry for caret-anchored popups. Their
        // deferred prepaint runs after this prepaint but before paint, so
        // they anchor to the current frame's caret instead of the previous
        // frame's. The rest of the layout is published at the end of prepaint.
        let caret_geometry = last_layout.cursor_bounds.map(|cursor_bounds| {
            let mut scroll_offset = cursor_scroll_offset;
            // Mirror update_scroll_offset's clamping with the fresh values,
            // so the stash matches what prepaint will publish.
            let state = self.state.read(cx);
            let safe_y_range =
                (-scroll_size.height + input_bounds.size.height).min(px(0.))..state.max_scroll_y();
            scroll_offset.y = if state.is_single_line() {
                px(0.)
            } else {
                scroll_offset.y.clamp(safe_y_range.start, safe_y_range.end)
            };
            scroll_offset.x = clamp_horizontal_scroll_offset(
                scroll_offset.x,
                scroll_size.width,
                input_bounds.size.width,
                last_layout.text_align,
            );
            let mut geometry = PrepaintCaretGeometry::new(
                cursor_bounds,
                line_height,
                text_size,
                input_bounds,
                scroll_offset,
            );
            geometry.resize_reveal_owned = resize_reveal_owned;
            geometry
        });
        self.state.update(cx, |state, _| {
            state.prepaint_caret_geometry = caret_geometry;
        });

        let (search_match_paths, active_search_outline) =
            self.layout_search_matches(&last_layout, &bounds, window, cx);
        let selection_paths = self.layout_selections(&last_layout, &mut bounds, window, cx);
        let hover_highlight_path = self.layout_hover_highlight(&last_layout, &mut bounds, cx);
        let document_color_paths =
            self.layout_document_colors(&document_colors, &last_layout, &bounds, cx);
        let (range_decoration_fills, range_decoration_frames) = self.layout_range_decorations(
            &last_layout,
            &bounds,
            window,
            window.content_mask().bounds,
            cx,
        );
        let matching_bracket_quads = self.layout_matching_bracket_highlights(
            &last_layout,
            &bounds,
            window.content_mask().bounds,
            cx,
            window,
        );

        let state = self.state.read(cx);
        let line_numbers = if state.mode.line_number() {
            let mut line_numbers = Vec::with_capacity(last_layout.visible_buffer_lines.len());
            let other_line_runs = vec![TextRun {
                len: line_number_len,
                font: style.font(),
                color: state.editor_style.muted_foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            }];
            let current_line_runs = vec![TextRun {
                len: line_number_len,
                font: style.font(),
                color: state.editor_style.foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            }];

            // build line numbers
            for (line, &buffer_line) in last_layout
                .lines
                .iter()
                .zip(last_layout.visible_buffer_lines.iter())
            {
                let number = state
                    .projected_rows
                    .as_ref()
                    .map_or(Some(buffer_line + 1), |rows| {
                        rows.get(buffer_line).and_then(|(number, _)| *number)
                    });
                // Rows without a source number (diff headers, fold markers, the
                // trailing empty line of a projected document) render a blank
                // gutter instead of the default number `0`.
                let label = number
                    .map(|number| displayed_line_number(number).to_string())
                    .unwrap_or_default();
                let line_no: SharedString =
                    format!("{label:>width$}", width = line_number_len).into();

                let runs = if current_row == Some(buffer_line) {
                    &current_line_runs
                } else {
                    &other_line_runs
                };

                let mut sub_lines = window
                    .text_system()
                    .shape_line(line_no, text_size, &runs, None);
                let _ = &mut sub_lines;
                line_numbers.push((sub_lines, line.total_subrows.max(1)));
            }
            Some(line_numbers)
        } else {
            None
        };

        let hover_definition_hitbox = M::hover_definition_hitbox(state, window, cx);
        let indent_guides =
            self.layout_indent_guides(state, &bounds, &last_layout, &text_style, window);
        state
            .editor_scrollbar_snapshot
            .set(Some(EditorScrollbarSnapshot::new(
                input_bounds,
                &last_layout,
                scroll_size,
                cursor_scroll_offset,
                state,
            )));
        let fold_icon_layout = self.layout_fold_icons(
            original_x,
            &bounds,
            &last_layout,
            current_row
                .filter(|_| !ghost_lines.is_empty())
                .map(|row| (row, ghost_lines_height)),
            window,
            cx,
        );
        let folded_lines = self.layout_folded_lines(
            original_x,
            &bounds,
            &last_layout,
            current_row.map(|row| (row, ghost_lines_height)),
            window,
            cx,
        );
        let ghost_rows = current_row.filter(|_| !ghost_lines.is_empty()).map(|row| {
            let display_map = &self.state.read(cx).display_map;
            let rows = display_map
                .buffer_line_to_display_row_range(row)
                .unwrap_or_default();
            (rows.end.saturating_sub(1), ghost_lines_height)
        });
        let (mut gutter_hunk, extra_marks) = self.layout_gutter_hunk(
            &deleted_lines,
            &last_layout,
            bounds,
            input_bounds,
            text_size,
            ghost_rows,
            window,
            cx,
        );
        let (virtual_backgrounds, virtual_lines) = self.layout_virtual_lines(
            &virtual_section_lines,
            &last_layout,
            bounds,
            input_bounds,
            text_size,
            ghost_rows,
            window,
            cx,
        );
        let mut line_backgrounds = self.layout_line_backgrounds(
            &last_layout,
            bounds,
            input_bounds,
            ghost_rows,
            window,
            cx,
        );
        line_backgrounds.extend(virtual_backgrounds);
        let mut gutter_decorations =
            self.layout_gutter_decorations(&bounds, &input_bounds, &last_layout, ghost_rows, cx);
        gutter_decorations.extend(extra_marks);
        let mut gutter_decorations = prioritize_gutter_marks(gutter_decorations);
        // Marks now start in the editor's left padding, outside the text
        // element's bounds, so their click targets must include that padding.
        let state = self.state.read(cx);
        let editor_paddings = state.editor_paddings;
        let interactive_gutter_width = state
            .extras
            .gutter_decorations_width()
            .filter(|_| state.extras.interactive_gutter());
        let mark_hitbox_bounds = Bounds::from_corners(
            point(
                input_bounds.left() - editor_paddings.left,
                input_bounds.top()
                    - interactive_gutter_width.map_or(px(0.), |_| editor_paddings.top),
            ),
            point(
                input_bounds.right(),
                input_bounds.bottom()
                    + interactive_gutter_width.map_or(px(0.), |_| editor_paddings.bottom),
            ),
        );
        for (index, mark) in gutter_decorations.iter_mut().enumerate() {
            if mark.placement == GutterDecorationPlacement::LeftEdge
                && let Some(action) = mark.action
            {
                let mut bounds = mark.quad.bounds;
                if let Some(width) = interactive_gutter_width {
                    bounds.origin.x = mark_hitbox_bounds.left();
                    bounds.size.width = width;
                } else if mark.quad.border_widths == Edges::all(px(0.)) {
                    bounds.size.width += GUTTER_DECORATION_GAP;
                }
                if !mark.fallback && bounds.size.height < GUTTER_MIN_HIT_HEIGHT {
                    bounds.origin.y -= (GUTTER_MIN_HIT_HEIGHT - bounds.size.height).half();
                    bounds.size.height = GUTTER_MIN_HIT_HEIGHT;
                }
                let bounds = bounds.intersect(&mark_hitbox_bounds);
                mark.hitbox = Some(window.insert_hitbox(bounds, HitboxBehavior::Normal));
                if let Some(label) = mark.tooltip.clone() {
                    use gpui::{AppContext as _, StatefulInteractiveElement as _};
                    let mut trigger = gpui::div()
                        .id(("gutter-tooltip", index))
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .tooltip(move |_, cx| cx.new(|_| GutterTooltip(label.clone())).into())
                        .into_any_element();
                    window.with_element_namespace(("gutter-tooltip-action", action), |window| {
                        trigger.layout_as_root(bounds.size.into(), window, cx);
                        trigger.prepaint_at(bounds.origin, window, cx);
                    });
                    mark.tooltip_trigger = Some(trigger);
                }
            }
        }
        let state = self.state.read(cx);
        if let Some(rows) = state.projected_rows.as_ref() {
            let padding = state.editor_paddings;
            for (ix, &line) in last_layout.visible_buffer_lines.iter().enumerate() {
                if let Some((_, Some(color))) = rows.get(line) {
                    let y = bounds.top() + last_layout.line_top(ix);
                    let Some(display_rows) =
                        state.display_map.buffer_line_to_display_row_range(line)
                    else {
                        continue;
                    };
                    let end = state.projected_line_display_end(line, display_rows);
                    let height = state.display_map.display_row_top(end, line_height)
                        - last_layout.line_top(ix);
                    gutter_hunk.backgrounds.push(fill(
                        Bounds::new(
                            point(input_bounds.left() - padding.left, y),
                            size(
                                input_bounds.size.width + padding.left + padding.right,
                                height,
                            ),
                        ),
                        *color,
                    ));
                }
            }
        }

        let line_number_offset = Self::gutter_line_number_offset(state);
        let hitbox = window.insert_hitbox(input_bounds, HitboxBehavior::Normal);
        self.request_reveal(
            input_bounds,
            &cursor_infos,
            cursor_scroll_offset,
            line_height,
            window,
            cx,
        );

        let token_elements = self.prepaint_tokens(&last_layout, bounds, token_elements, window, cx);

        // The layout is published here, at the end of prepaint, not in paint.
        // Under GPUI Fast a view drawn again from the last frame around a view
        // built again was checked before the nested view paints, so a write
        // while painting reads as a change to what it read, and it is built
        // again on the next frame, every frame this input is painted.
        let (focused, selected_range) = {
            let state = self.state.read(cx);
            (
                state.focus_handle.is_focused(window),
                Self::active_caret_selection(state),
            )
        };
        self.state.update(cx, |state, cx| {
            // What the input draws depends on where it is only through what
            // reads its caret, as an open menu does, and only a focused input
            // has one of those. Otherwise a list scrolling inputs would render
            // each of them again on every frame.
            let origin = state.last_bounds.map(|last| last.origin);
            let moved = origin != Some(bounds.origin);
            // Places inside the bounds, from window coordinates that carry
            // float error once the input has moved.
            let same_place = |a: Point<Pixels>, b: Point<Pixels>| {
                (a.x - b.x).abs() < px(0.01) && (a.y - b.y).abs() < px(0.01)
            };
            let geometry_changed = (focused && moved)
                || state.last_bounds.map(|last| last.size) != Some(bounds.size)
                || state.input_bounds.size != input_bounds.size
                || origin.is_none_or(|origin| {
                    !same_place(
                        state.input_bounds.origin - origin,
                        input_bounds.origin - bounds.origin,
                    )
                })
                || state.scroll_size != scroll_size
                || state.last_layout.as_ref().is_none_or(|layout| {
                    let caret_moved = origin.is_none_or(|origin| {
                        match (layout.cursor_bounds, last_layout.cursor_bounds) {
                            (Some(last), Some(caret)) => {
                                last.size != caret.size
                                    || !same_place(
                                        last.origin - origin,
                                        caret.origin - bounds.origin,
                                    )
                            }
                            (last, caret) => last.is_some() != caret.is_some(),
                        }
                    });
                    caret_moved || layout.line_height != last_layout.line_height
                });
            state.last_layout = Some(last_layout.clone());
            if let Some(observer) = &state.viewport_observer {
                observer(
                    &last_layout.visible_buffer_lines,
                    state.document_revision,
                    cx,
                );
            }
            state.last_bounds = Some(bounds);
            state.last_cursor = Some(state.cursor());
            state.set_input_bounds(input_bounds, cx);
            state.visible_text_bounds = input_bounds.intersect(&window.content_mask().bounds);
            state.last_selected_range = Some(selected_range);
            state.pending_edit_reveal = false;
            state.scroll_size = scroll_size;
            let old_scroll = state.scroll_handle.offset();
            state.update_scroll_offset(Some(cursor_scroll_offset), cx);
            if std::mem::take(&mut state.preserve_wheel_scroll) {
                let delta = state.scroll_handle.offset() - old_scroll;
                state.reflow_scroll_delta_y += delta.y;
                state
                    .scroll_handle
                    .smooth_scroll()
                    .shift_wheel(delta, window);
            }
            state.deferred_scroll_offset = None;
            state.pending_projected_scroll = None;
            state.pending_scroll_navigation = false;
            state.pending_caret_reveal = None;
            M::validate_hover_anchor(state, cx);
            #[cfg(test)]
            {
                state.last_line_background_bounds =
                    line_backgrounds.iter().map(|quad| quad.bounds).collect();
            }

            // Layout consumers need changed geometry, not another notification
            // for every paint of an unchanged input.
            if geometry_changed {
                cx.notify();
            }
        });

        let line_overlays =
            self.layout_line_overlays(&last_layout, bounds, input_bounds, ghost_rows, window, cx);

        PrepaintState {
            token_elements,
            hitbox,
            bounds,
            last_layout,
            scroll_size,
            line_numbers,
            cursor_infos,
            cursor_scroll_offset,
            current_row,
            selection_paths,
            search_match_paths,
            active_search_outline,
            hover_highlight_path,
            hover_definition_hitbox,
            document_color_paths,
            range_decoration_fills,
            range_decoration_frames,
            matching_bracket_quads,
            gutter_decorations,
            interactive_gutter_width,
            gutter_hunk,
            line_backgrounds,
            virtual_lines,
            line_overlays,
            line_number_offset,
            indent_guides,
            fold_icon_layout,
            folded_lines,
            ghost_first_line,
            ghost_lines,
            ghost_lines_height,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        input_bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, show_cursor, disabled, modal_editing, editor_style, editor_paddings) = {
            let state = self.state.read(cx);
            (
                state.focus_handle.clone(),
                state.show_cursor(window, cx),
                state.disabled,
                state.modal_editing,
                state.editor_style.clone(),
                state.editor_paddings,
            )
        };
        let focused = focus_handle.is_focused(window);
        let bounds = prepaint.bounds;
        let text_align = prepaint.last_layout.text_align;

        if !modal_editing {
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.state.clone()),
                cx,
            );
        }
        // The platform's IME panel opens at the caret; tell it when that moves.
        if focused && !modal_editing {
            let anchor = (bounds.origin, prepaint.last_layout.cursor_bounds);
            let moved = self.state.update(cx, |state, _| {
                state.ime_anchor.replace(anchor) != Some(anchor)
            });
            if moved {
                window.invalidate_character_coordinates();
            }
        } else if self.state.read(cx).ime_anchor.is_some() {
            // Focused again, it reports its caret again.
            self.state.update(cx, |state, _| state.ime_anchor = None);
        }

        // Paint multi line text
        let line_height = window.line_height();
        let origin = bounds.origin;

        let active_line_is_changed = prepaint.current_row.is_some_and(|row| {
            let layout = &prepaint.last_layout;
            layout
                .visible_buffer_lines
                .binary_search(&row)
                .is_ok_and(|ix| {
                    let y = origin.y + layout.line_top(ix);
                    prepaint.gutter_hunk.backgrounds.iter().any(|background| {
                        background.bounds.top() < y + line_height && background.bounds.bottom() > y
                    })
                })
        });
        let active_line_color = editor_style
            .editor_active_line
            .filter(|_| !active_line_is_changed)
            .map(|color| if disabled { color.opacity(0.5) } else { color });
        let editor_background = if disabled {
            editor_style.background.opacity(0.5)
        } else {
            editor_style.background
        };

        for background in std::mem::take(&mut prepaint.folded_lines.backgrounds) {
            window.paint_quad(background);
        }

        for background in &prepaint.gutter_hunk.backgrounds {
            window.paint_quad(background.clone());
        }
        for background in &prepaint.line_backgrounds {
            window.paint_quad(background.clone());
        }
        // Paint active line
        if let Some(line_numbers) = prepaint.line_numbers.as_ref() {
            // Each item is `(shaped_line, total_subrows)`.
            for (ix, &(_, subrows)) in line_numbers.iter().enumerate() {
                let buffer_line = prepaint.last_layout.visible_buffer_lines[ix];
                let offset_y = prepaint.last_layout.line_top(ix);
                let is_active = prepaint.current_row == Some(buffer_line);
                let p = point(input_bounds.origin.x, origin.y + offset_y);
                let height = line_height * subrows as f32;
                // Paint the current line background
                if is_active {
                    if let Some(bg_color) = active_line_color {
                        let visible_bounds = Bounds::new(p, size(bounds.size.width, height))
                            .intersect(&input_bounds);
                        if visible_bounds.size.height > px(0.) {
                            window.paint_quad(fill(visible_bounds, bg_color));
                        }
                    }
                }
            }
        }

        // Keep scrollbar offset always be positive，Start from the left position
        let scroll_offset = if text_align == TextAlign::Right {
            (prepaint.scroll_size.width - prepaint.bounds.size.width).max(px(0.))
        } else if text_align == TextAlign::Center {
            (prepaint.scroll_size.width - prepaint.bounds.size.width)
                .half()
                .max(px(0.))
        } else {
            px(0.)
        };

        // Paint glyph backgrounds
        //
        // gpui's `paint` only draws glyphs, underlines, and strikethroughs, so decoration
        // backgrounds need their own pass. It runs ahead of the indent guides, selections,
        // and text so a highlighted range sits under them instead of covering them.
        let mut ghost_offset = px(0.);
        for (ix, (line, &buffer_line)) in prepaint
            .last_layout
            .lines
            .iter()
            .zip(prepaint.last_layout.visible_buffer_lines.iter())
            .enumerate()
        {
            let offset_y = prepaint.last_layout.line_top(ix) + ghost_offset;
            let p = point(
                origin.x + prepaint.last_layout.line_number_width + scroll_offset,
                origin.y + offset_y,
            );

            line.paint_background(
                p,
                line_height,
                text_align,
                Some(prepaint.last_layout.content_width),
                window,
                cx,
            );

            // Ghost lines shift every later line down.
            if Some(buffer_line) == prepaint.current_row {
                ghost_offset += prepaint.ghost_lines_height;
            }
        }

        // Paint indent guides
        let indent_color = editor_style.border.opacity(0.85);
        for &guide in &prepaint.indent_guides {
            window.paint_quad(fill(guide, indent_color));
        }

        // Application decorations sit below the user's selection.
        for (path, color) in &prepaint.range_decoration_fills {
            window.paint_path(path.clone(), *color);
        }
        for (path, color) in &prepaint.range_decoration_frames {
            window.paint_path(path.clone(), *color);
        }
        for quad in prepaint.matching_bracket_quads.drain(..) {
            window.paint_quad(quad);
        }

        // Paint selections
        if window.is_window_active() {
            let secondary_selection = Hsla {
                s: 0.1,
                ..editor_style.selection
            };
            let search_background = editor_style
                .editor_search_match_background
                .unwrap_or(secondary_selection);
            for path in prepaint.search_match_paths.drain(..) {
                window.paint_path(path, search_background);
            }
            if let Some(outline) = prepaint.active_search_outline.take() {
                let fill = editor_style.background.blend(search_background);
                let outline_color = Hsla {
                    l: if fill.l < 0.5 { 0.70 } else { 0.30 },
                    a: 1.,
                    ..search_background
                };
                window.paint_path(outline, outline_color);
            }

            for path in prepaint.selection_paths.drain(..) {
                window.paint_path(path, editor_style.selection);
            }

            // Paint hover highlight
            if let Some(path) = prepaint.hover_highlight_path.take() {
                window.paint_path(path, secondary_selection);
            }
        }

        // Paint document colors
        for (path, color) in prepaint.document_color_paths.iter() {
            let color = if disabled { color.opacity(0.5) } else { *color };
            window.paint_path(path.clone(), color);
        }

        // Paint text with inline completion ghost line support
        let mut ghost_offset = px(0.);
        let ghost_lines = &prepaint.ghost_lines;
        let has_ghost_lines = !ghost_lines.is_empty();

        // Track the y-position of the cursor row for positioning the first line suffix
        let mut cursor_row_y = None;

        for (ix, (line, &buffer_line)) in prepaint
            .last_layout
            .lines
            .iter()
            .zip(prepaint.last_layout.visible_buffer_lines.iter())
            .enumerate()
        {
            let mut offset_y = prepaint.last_layout.line_top(ix) + ghost_offset;
            let row = buffer_line;
            let line_y = origin.y + offset_y;
            let p = point(
                origin.x + prepaint.last_layout.line_number_width + (scroll_offset),
                line_y,
            );

            // Paint the actual line
            _ = line.paint(
                p,
                line_height,
                text_align,
                Some(prepaint.last_layout.content_width),
                window,
                cx,
            );
            offset_y += line.size(line_height).height;

            if Some(row) == prepaint.current_row {
                cursor_row_y = Some(line_y);
            }

            // After the cursor row, paint ghost lines (which shifts subsequent content down)
            if has_ghost_lines && Some(row) == prepaint.current_row {
                let ghost_x = origin.x + prepaint.last_layout.line_number_width;

                for ghost_line in ghost_lines {
                    let ghost_p = point(ghost_x, origin.y + offset_y);

                    // Paint semi-transparent background for ghost line
                    let ghost_bounds = Bounds::new(
                        ghost_p,
                        size(
                            bounds.size.width - prepaint.last_layout.line_number_width,
                            line_height,
                        ),
                    );
                    window.paint_quad(fill(ghost_bounds, editor_background));

                    // Paint ghost line text
                    _ = ghost_line.paint(
                        ghost_p,
                        line_height,
                        text_align,
                        Some(prepaint.last_layout.content_width),
                        window,
                        cx,
                    );
                    offset_y += line_height;
                    ghost_offset += line_height;
                }
            }
        }

        let gutter_hunk_clip = Bounds::from_corners(
            point(
                input_bounds.left() + prepaint.last_layout.line_number_width,
                input_bounds.top() - editor_paddings.top,
            ),
            point(
                input_bounds.right() + editor_paddings.right,
                input_bounds.bottom() + editor_paddings.bottom,
            ),
        );
        if !prepaint.gutter_hunk.deleted_lines.is_empty() || !prepaint.virtual_lines.is_empty() {
            window.with_content_mask(
                Some(ContentMask {
                    bounds: gutter_hunk_clip,
                }),
                |window| {
                    for (origin, line) in prepaint
                        .gutter_hunk
                        .deleted_lines
                        .iter()
                        .chain(&prepaint.virtual_lines)
                    {
                        _ = line.paint(*origin, line_height, TextAlign::Left, None, window, cx);
                    }
                },
            );
        }

        for element in &mut prepaint.token_elements {
            element.paint(window, cx);
        }
        for placeholder in &mut prepaint.folded_lines.placeholders {
            placeholder.paint(window, cx);
        }

        // Paint blinking cursors (shared blink state for all carets)
        if focused && show_cursor {
            for cursor_info in prepaint.cursor_infos_with_scroll() {
                let rect = snap_caret_to_device_pixels(cursor_info.bounds, window.scale_factor());
                if modal_editing {
                    let (block, glyph) = if editor_style.background.l > 0.5 {
                        (gpui::rgb(0x585a61), gpui::Hsla::white())
                    } else {
                        (gpui::rgb(0xd4d6da), gpui::Hsla::black())
                    };
                    window.paint_quad(fill(rect, block));
                    if let Some((line, row, range)) = cursor_info.block_glyphs {
                        let line = &prepaint.last_layout.lines[line].wrapped_lines[row];
                        window.with_content_mask(Some(ContentMask { bounds: rect }), |window| {
                            line.paint_block_glyphs(
                                cursor_info.bounds.origin
                                    - point(
                                        px(0.),
                                        (line_height - cursor_info.bounds.size.height) / 2.,
                                    ),
                                line_height,
                                range,
                                glyph,
                                window,
                            );
                        });
                    }
                } else {
                    window.paint_quad(
                        fill(rect, editor_style.caret)
                            .corner_radii(px(1.).min(rect.size.width / 2.)),
                    );
                }
            }
        }

        // Paint line numbers
        let mut ghost_offset = px(0.);
        if let Some(line_numbers) = prepaint.line_numbers.as_ref() {
            // The gutter is a fixed overlay above horizontally scrolling text.
            // Always give it an opaque editor background when the theme does not
            // provide a dedicated gutter color, and cover the complete gutter so
            // text cannot show through its right-side spacing/fold-icon area.
            let gutter_bg = editor_style
                .editor_gutter_background
                .unwrap_or(editor_background);
            let gutter_bounds = editor_gutter_bounds(
                input_bounds,
                prepaint.last_layout.line_number_width,
                prepaint.ghost_lines_height,
                editor_paddings,
            );
            window.paint_quad(fill(gutter_bounds, gutter_bg));
            // The opaque gutter masks scrolled text. Restore the diff tint above it,
            // using the same editor background as the rest of the changed row.
            for background in prepaint
                .gutter_hunk
                .backgrounds
                .iter()
                .chain(&prepaint.line_backgrounds)
            {
                let bounds = background.bounds.intersect(&gutter_bounds);
                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                    window.paint_quad(fill(bounds, editor_background));
                    window.paint_quad(PaintQuad {
                        bounds,
                        ..background.clone()
                    });
                }
            }

            // Each item is `(shaped_line, total_subrows)`.
            for (ix, ((line, subrows), &buffer_line)) in line_numbers
                .iter()
                .zip(prepaint.last_layout.visible_buffer_lines.iter())
                .enumerate()
            {
                let offset_y = prepaint.last_layout.line_top(ix) + ghost_offset;
                let p = point(input_bounds.origin.x, origin.y + offset_y);
                let is_active = prepaint.current_row == Some(buffer_line);

                let height = line_height * *subrows as f32;
                // paint active line number background
                if is_active {
                    if let Some(bg_color) = active_line_color {
                        let visible_bounds = Bounds::new(
                            point(gutter_bounds.origin.x, p.y),
                            size(gutter_bounds.size.width, height),
                        )
                        .intersect(&gutter_bounds);
                        if visible_bounds.size.height > px(0.) {
                            window.paint_quad(fill(visible_bounds, bg_color));
                        }
                    }
                }

                let x = p.x + prepaint.line_number_offset;
                _ = line.paint(
                    point(x, origin.y + offset_y),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );

                // Add ghost line height after cursor row for line numbers alignment
                if !prepaint.ghost_lines.is_empty() && prepaint.current_row == Some(buffer_line) {
                    ghost_offset += prepaint.ghost_lines_height;
                }
            }
        }

        self.paint_gutter_decorations(
            std::mem::take(&mut prepaint.gutter_decorations),
            prepaint.interactive_gutter_width,
            window,
            cx,
        );

        // Paint fold icons (only visible on hover or for current line)
        self.paint_fold_icons(
            &mut prepaint.fold_icon_layout,
            prepaint.current_row,
            window,
            cx,
        );

        if let Some(hitbox) = prepaint.hover_definition_hitbox.as_ref()
            && !window.modifiers().alt
        {
            window.set_cursor_style(gpui::CursorStyle::PointingHand, &hitbox);
        }

        // Paint inline completion first line suffix (after cursor on same line)
        if focused {
            if let Some(first_line) = &prepaint.ghost_first_line {
                let active_cursor = prepaint
                    .cursor_infos_with_scroll()
                    .into_iter()
                    .find(|info| info.is_active);
                if let (Some(cursor_info), Some(cursor_row_y)) = (active_cursor, cursor_row_y) {
                    let cursor_bounds = cursor_info.bounds;
                    let first_line_x = cursor_bounds.origin.x + cursor_bounds.size.width;
                    let p = point(first_line_x, cursor_row_y);

                    // Paint background to cover any existing text
                    let bg_bounds = Bounds::new(p, size(first_line.width + px(4.), line_height));
                    window.paint_quad(fill(bg_bounds, editor_background));

                    // Paint first line completion text
                    _ = first_line.paint(p, line_height, text_align, None, window, cx);
                }
            }
        }

        self.paint_mouse_listeners(&prepaint.hitbox, window, cx);
        if let Some(bounds) = prepaint.gutter_hunk.toolbar_hover {
            let was_hovered = bounds.contains(&window.mouse_position());
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase.capture() && bounds.contains(&event.position) != was_hovered {
                    window.refresh();
                }
            });
        }
        if let Some(toolbar) = prepaint.gutter_hunk.toolbar.as_mut() {
            window.with_content_mask(
                Some(ContentMask {
                    bounds: gutter_hunk_clip,
                }),
                |window| {
                    toolbar.paint(window, cx);
                },
            );
        }
        if !prepaint.line_overlays.is_empty() {
            let hover_states: SmallVec<[(Bounds<Pixels>, bool); 8]> = prepaint
                .line_overlays
                .iter()
                .map(|overlay| (overlay.hover_bounds, overlay.was_hovered))
                .collect();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase.capture()
                    && hover_states.iter().any(|&(bounds, was_hovered)| {
                        bounds.contains(&event.position) != was_hovered
                    })
                {
                    window.refresh();
                }
            });
            let overlay_clip = Bounds::from_corners(
                point(
                    input_bounds.left() + prepaint.last_layout.line_number_width,
                    input_bounds.top() - editor_paddings.top,
                ),
                point(
                    input_bounds.right() + editor_paddings.right,
                    input_bounds.bottom() + editor_paddings.bottom,
                ),
            )
            .intersect(&window.content_mask().bounds);
            window.with_content_mask(
                Some(ContentMask {
                    bounds: overlay_clip,
                }),
                |window| {
                    for overlay in &mut prepaint.line_overlays {
                        overlay.element.paint(window, cx);
                    }
                },
            );
        }
    }
}

/// Split placeholder text into display lines and trim runs to each line.
fn placeholder_line_runs<'a>(
    display_text: &'a str,
    runs: &[TextRun],
) -> Vec<(&'a str, Vec<TextRun>)> {
    let mut result = Vec::new();
    let mut line_offset = 0;

    for line in display_text.split('\n') {
        let line_runs = runs_for_range(runs, line_offset, &(0..line.len()));
        debug_assert_eq!(
            line_runs.iter().map(|run| run.len).sum::<usize>(),
            line.len()
        );
        result.push((line, line_runs));
        // Advance in the whole-placeholder coordinate space, including the separator.
        line_offset += line.len() + 1;
    }

    result
}

/// Consume ordered, disjoint visual-line ranges without scanning earlier
/// syntax runs again for every wrapped fragment.
struct TextRunCursor<'a> {
    runs: &'a [TextRun],
    offset: usize,
}

fn inlay_text_runs(
    line: &InlayLine,
    display: &Range<usize>,
    source_runs: &[TextRun],
    hint: &TextRun,
) -> Vec<TextRun> {
    let mut source_runs = TextRunCursor {
        runs: source_runs,
        offset: 0,
    };
    let source_start = line.source_offset(display.start);
    let mut source = 0;
    let first = line
        .spans
        .partition_point(|span| span.display.end <= display.start);
    let mut runs = Vec::new();
    for span in &line.spans[first..] {
        if span.display.start >= display.end {
            break;
        }
        let start = span.display.start.max(display.start);
        let end = span.display.end.min(display.end);
        let anchor = line.source_offset(start) - source_start;
        runs.extend(source_runs.take_range(source..anchor));
        runs.push(TextRun {
            len: end - start,
            ..hint.clone()
        });
        source = anchor;
    }
    runs.extend(source_runs.take_range(source..line.source_offset(display.end) - source_start));
    runs
}

impl TextRunCursor<'_> {
    fn take_range(&mut self, range: Range<usize>) -> Vec<TextRun> {
        let mut result = Vec::new();
        while let Some(run) = self.runs.first() {
            if self.offset >= range.end {
                break;
            }
            let end = self.offset + run.len;
            let start = self.offset.max(range.start);
            let len = end.min(range.end).saturating_sub(start);
            if len > 0 {
                result.push(TextRun { len, ..run.clone() });
            }
            if end > range.end {
                break;
            }
            self.offset = end;
            self.runs = &self.runs[1..];
        }
        result
    }
}

/// Get the runs for the given range.
///
/// The range is the byte range of the wrapped line.
pub(super) fn runs_for_range(
    runs: &[TextRun],
    line_offset: usize,
    range: &Range<usize>,
) -> Vec<TextRun> {
    TextRunCursor { runs, offset: 0 }.take_range(line_offset + range.start..line_offset + range.end)
}

/// Clip sorted `styles` to the sorted, disjoint `ranges`, splitting styles
/// that span several ranges and dropping coverage in the gaps between them.
fn clip_styles_to_ranges(
    styles: Vec<(Range<usize>, HighlightStyle)>,
    ranges: &[Range<usize>],
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut result = Vec::with_capacity(styles.len());
    let mut range_ix = 0;

    for (style_range, style) in styles {
        while range_ix < ranges.len() && ranges[range_ix].end <= style_range.start {
            range_ix += 1;
        }

        let mut ix = range_ix;
        while ix < ranges.len() && ranges[ix].start < style_range.end {
            let start = style_range.start.max(ranges[ix].start);
            let end = style_range.end.min(ranges[ix].end);
            if start < end {
                result.push((start..end, style));
            }
            ix += 1;
        }
    }

    result
}

/// Snap run boundaries to char boundaries of `text` and cap them at its
/// length. Style ranges are byte offsets that can drift off char boundaries
/// (a stale syntax tree, a range in the wrong coordinate space) and the
/// platform text system panics when a run splits a multi-byte character.
///
/// Returns `None` when the runs are already aligned (the common case).
pub(super) fn align_runs_to_char_boundaries(text: &str, runs: &[TextRun]) -> Option<Vec<TextRun>> {
    let mut end = 0;
    let aligned = runs.iter().all(|run| {
        end += run.len;
        end <= text.len() && text.is_char_boundary(end)
    });
    if aligned {
        return None;
    }

    let mut result = Vec::with_capacity(runs.len());
    let mut cursor = 0;
    let mut raw_end = 0;
    for run in runs {
        raw_end = (raw_end + run.len).min(text.len());
        let mut end = raw_end;
        while !text.is_char_boundary(end) {
            end += 1;
        }
        if end > cursor {
            result.push(TextRun {
                len: end - cursor,
                ..run.clone()
            });
            cursor = end;
        }
    }

    Some(result)
}

fn split_run_for_ime_underline(
    run: TextRun,
    run_range: Range<usize>,
    marked_range: Option<Range<usize>>,
    marked_underline: Option<UnderlineStyle>,
) -> SmallVec<[TextRun; 3]> {
    if run.len == 0 {
        return SmallVec::new();
    }

    let Some(marked) = marked_range else {
        return [run].into_iter().collect();
    };

    let intersection_start = run_range.start.max(marked.start);
    let intersection_end = run_range.end.min(marked.end);
    if intersection_start >= intersection_end {
        return [run].into_iter().collect();
    }

    [
        TextRun {
            len: intersection_start - run_range.start,
            ..run.clone()
        },
        TextRun {
            len: intersection_end - intersection_start,
            underline: marked_underline,
            ..run.clone()
        },
        TextRun {
            len: run_range.end - intersection_end,
            ..run
        },
    ]
    .into_iter()
    .filter(|run| run.len > 0)
    .collect()
}

/// Whether any of these runs paints a glyph background, used to skip the background
/// paint pass for lines without highlights.
fn has_background(runs: &[TextRun]) -> bool {
    runs.iter().any(|run| run.background_color.is_some())
}

fn split_runs_by_bg_segments(
    start_offset: usize,
    runs: &[TextRun],
    bg_segments: &[(Range<usize>, Hsla)],
) -> Vec<TextRun> {
    let mut result = vec![];

    let mut cursor = start_offset;
    for run in runs {
        let mut run_start = cursor;
        let run_end = cursor + run.len;

        for (bg_range, bg_color) in bg_segments {
            if run_end <= bg_range.start || run_start >= bg_range.end {
                continue;
            }

            // Overlap exists
            if run_start < bg_range.start {
                // Add the part before the background range
                result.push(TextRun {
                    len: bg_range.start - run_start,
                    ..run.clone()
                });
            }

            // Add the overlapping part with background color
            let overlap_start = run_start.max(bg_range.start);
            let overlap_end = run_end.min(bg_range.end);
            let text_color = if bg_color.l >= 0.5 {
                gpui::black()
            } else {
                gpui::white()
            };

            let run_len = overlap_end.saturating_sub(overlap_start);
            if run_len > 0 {
                result.push(TextRun {
                    len: run_len,
                    color: text_color,
                    ..run.clone()
                });

                cursor = bg_range.end;
                run_start = cursor;
            }
        }

        if run_end > cursor {
            // Add the part after the background range
            result.push(TextRun {
                len: run_end - cursor,
                ..run.clone()
            });
        }

        cursor = run_end;
    }

    result
}

fn line_whitespace_filter(
    mode: RenderWhitespace,
    line: ropey::RopeSlice<'_>,
    line_start_offset: usize,
    selections: &Selections,
) -> Option<WhitespaceFilter> {
    match mode {
        RenderWhitespace::None => None,
        RenderWhitespace::All => Some(WhitespaceFilter::All),
        RenderWhitespace::Selection => {
            let line_len = line.len();
            let line_end = line_start_offset + line_len;
            let mut ranges = SmallVec::<[Range<usize>; 2]>::new();
            for sel in selections.iter() {
                if sel.is_empty() {
                    continue;
                }
                let start = sel.start.max(line_start_offset);
                let end = sel.end.min(line_end);
                if start < end {
                    ranges.push((start - line_start_offset)..(end - line_start_offset));
                }
            }
            if ranges.is_empty() {
                None
            } else {
                Some(WhitespaceFilter::Selection(ranges))
            }
        }
        RenderWhitespace::Trailing => {
            let mut trailing_start = 0;
            let mut offset = 0;
            let mut has_ws_after = false;
            for chunk in line.chunks() {
                for (ix, ch) in chunk.char_indices() {
                    let byte_ix = offset + ix;
                    if !ch.is_whitespace() {
                        trailing_start = byte_ix + ch.len_utf8();
                        has_ws_after = false;
                    } else if matches!(ch, ' ' | '\t') {
                        has_ws_after = true;
                    }
                }
                offset += chunk.len();
            }
            if has_ws_after {
                Some(WhitespaceFilter::Trailing { trailing_start })
            } else {
                None
            }
        }
        RenderWhitespace::Boundary => {
            let mut leading_end = None;
            let mut trailing_start = 0;
            let mut offset = 0;
            let mut space_run_start: Option<usize> = None;
            let mut multi_space_ranges = SmallVec::<[Range<usize>; 4]>::new();
            let mut has_renderable = false;

            for chunk in line.chunks() {
                for (ix, ch) in chunk.char_indices() {
                    let byte_ix = offset + ix;
                    if ch == ' ' {
                        if space_run_start.is_none() {
                            space_run_start = Some(byte_ix);
                        }
                        if leading_end.is_none() {
                            has_renderable = true;
                        }
                    } else {
                        if let Some(run_start) = space_run_start.take()
                            && byte_ix - run_start >= 2
                        {
                            has_renderable = true;
                            multi_space_ranges.push(run_start..byte_ix);
                        }
                        if ch == '\t' {
                            has_renderable = true;
                        } else if !ch.is_whitespace() {
                            if leading_end.is_none() {
                                leading_end = Some(byte_ix);
                            }
                            trailing_start = byte_ix + ch.len_utf8();
                        }
                    }
                }
                offset += chunk.len();
            }
            if let Some(run_start) = space_run_start
                && offset - run_start >= 2
            {
                has_renderable = true;
                multi_space_ranges.push(run_start..offset);
            }
            let leading_end = leading_end.unwrap_or(offset);
            if trailing_start < offset
                && line
                    .slice(trailing_start..offset)
                    .chars()
                    .any(|c| matches!(c, ' ' | '\t'))
            {
                has_renderable = true;
            }
            if !has_renderable {
                None
            } else {
                Some(WhitespaceFilter::Boundary {
                    leading_end,
                    trailing_start,
                    multi_space_ranges,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{
        EditorMode, EditorState, FoldPlaceholderRenderer, FoldRange, GutterDecoration,
        GutterDecorationCollection, OverviewRulerDecoration, OverviewRulerDecorationCollection,
        RangeDecoration, Redo, Undo,
    };
    use gpui::{
        AppContext as _, Context, EntityInputHandler as _, ListAlignment, ListOffset, ListState,
        Render, TestAppContext, VisualTestContext, div, list, prelude::FluentBuilder as _,
    };

    #[test]
    fn line_number_column_stays_at_three_digits_then_grows_up_to_seven() {
        assert_eq!(line_number_len(1), 3);
        assert_eq!(line_number_len(9), 3);
        assert_eq!(line_number_len(10), 3);
        assert_eq!(line_number_len(999), 3);
        assert_eq!(line_number_len(1_000), 4);
        assert_eq!(line_number_len(999_999), 6);
        assert_eq!(line_number_len(9_999_999), 7);
        assert_eq!(line_number_len(10_000_000), 7);
    }

    #[test]
    fn displayed_line_number_stays_within_seven_digits() {
        assert_eq!(displayed_line_number(42), 42);
        assert_eq!(displayed_line_number(9_999_999), 9_999_999);
        assert_eq!(displayed_line_number(10_000_000), 9_999_999);
    }

    struct DecorationHarness(Entity<EditorState>);

    impl Render for DecorationHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    fn decoration_editor(
        cx: &mut TestAppContext,
        text: &str,
        wrap: bool,
    ) -> (Entity<EditorState>, gpui::WindowHandle<DecorationHarness>) {
        cx.update(crate::init);
        let mut editor = None;
        let window = cx.open_window(size(px(240.), px(140.)), |window, cx| {
            let state = cx.new(|cx| {
                EditorState::new(window, cx)
                    .soft_wrap(wrap)
                    .folding(true)
                    .default_value(text)
            });
            editor = Some(state.clone());
            DecorationHarness(state)
        });
        (editor.unwrap(), window)
    }

    /// A list as tall as the window, whose second item is an input that
    /// starts 180 px down, so its bottom is cut off by the window's edge.
    struct RevealHarness {
        input: Entity<crate::input::InputState>,
        list: ListState,
        show_input: bool,
    }

    impl Render for RevealHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let input = self.input.clone();
            let show_input = self.show_input;
            list(self.list.clone(), move |ix, _, _| {
                if ix == 0 {
                    div().h(px(180.)).into_any_element()
                } else {
                    div()
                        .when(show_input, |this| this.child(input.clone()))
                        .into_any_element()
                }
            })
            .size_full()
        }
    }

    #[gpui::test]
    fn focused_input_asks_its_scroll_container_to_reveal_it(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let list_state = ListState::new(2, ListAlignment::Top, px(0.));
        let mut input = None;
        let window = cx.open_window(size(px(240.), px(200.)), |window, cx| {
            let state = cx.new(|cx| crate::input::InputState::new(window, cx));
            input = Some(state.clone());
            RevealHarness {
                input: state,
                list: list_state.clone(),
                show_input: true,
            }
        });
        let input = input.unwrap();
        let view = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let draw = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
        };
        let revealed = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let bounds = input.read(cx).input_bounds();
                bounds.top() >= px(0.) && bounds.bottom() <= window.viewport_size().height
            })
        };
        let at_top = || {
            list_state.logical_scroll_top().item_ix == 0
                && list_state.logical_scroll_top().offset_in_item == px(0.)
        };

        draw(&mut cx);
        assert!(at_top());
        assert!(!revealed(&mut cx));

        // Gaining focus reveals the input.
        cx.update(|window, cx| input.update(cx, |state, cx| state.focus(window, cx)));
        draw(&mut cx);
        draw(&mut cx);
        assert!(!at_top());
        assert!(revealed(&mut cx));

        // Scrolling away while focused is left alone.
        list_state.scroll_to(ListOffset::default());
        draw(&mut cx);
        draw(&mut cx);
        assert!(at_top());

        // A temporarily unmounted input does not prepaint while unfocused.
        // Its blur event must still reset the reveal cache before remounting.
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.show_input = false;
                window.blur(cx);
                cx.notify();
            });
        });
        draw(&mut cx);
        input.read_with(&cx, |state, _| assert!(state.revealed_viewport.is_none()));
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.show_input = true;
                input.update(cx, |state, cx| state.focus(window, cx));
                cx.notify();
            });
        });
        draw(&mut cx);
        draw(&mut cx);
        assert!(!at_top());
        assert!(revealed(&mut cx));

        list_state.scroll_to(ListOffset::default());
        draw(&mut cx);
        draw(&mut cx);
        assert!(at_top());

        // A smaller visible area (an on-screen keyboard) reveals it again.
        cx.simulate_resize(size(px(240.), px(195.)));
        draw(&mut cx);
        draw(&mut cx);
        assert!(!at_top());
        assert!(revealed(&mut cx));
    }

    struct TextareaHarness(Entity<crate::input::TextareaState>);

    #[gpui::test]
    fn scroll_bounce_keeps_the_scrollbar_viewport_fixed(cx: &mut TestAppContext) {
        let text = (0..60)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewport = editor
                .read(cx)
                .editor_scrollbar_snapshot
                .get()
                .unwrap()
                .layout
                .bounds;
            let text_origin = editor.read(cx).last_bounds.unwrap().origin;
            editor.update(cx, |state, cx| {
                state.set_scroll_bounce(true, cx);
                state.on_scroll_wheel(
                    &gpui::ScrollEvent {
                        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(60.))),
                        touch_phase: gpui::TouchPhase::Started,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let stretch = state.overscroll.offset();
            assert!(stretch > 0.);
            assert_eq!(
                state.editor_scrollbar_snapshot.get().unwrap().layout.bounds,
                viewport
            );
            assert_eq!(
                state.last_bounds.unwrap().origin.y,
                text_origin.y + px(stretch)
            );
        });
    }

    /// A scrollbar supplied through `set_scrollbar_renderer` gets the editor's own
    /// scroll range through the standard ScrollbarHandle contract, so a
    /// scrollbar can drag to the same end as wheel scrolling.
    #[gpui::test]
    fn scrollbar_renderer_receives_the_editors_scroll_range(cx: &mut TestAppContext) {
        use crate::ScrollbarHandle as _;

        let text = (0..60)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (editor, window) = decoration_editor(cx, &text, true);
        let presented = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.set_scroll_bounce(false, cx);
                state.set_editor_paddings(Edges {
                    top: px(10.),
                    bottom: px(10.),
                    ..Default::default()
                });
                let presented = presented.clone();
                state.set_scrollbar_renderer(Some(std::rc::Rc::new(move |context, _, _| {
                    *presented.borrow_mut() = Some(context.clone());
                    Scrollbar::vertical(&context)
                        .mode(crate::ScrollbarMode::Always)
                        .into_any_element()
                })));
            });
            window.draw(cx).clear(cx);
            editor.update(cx, |state, cx| {
                state.on_scroll_wheel(
                    &gpui::ScrollEvent {
                        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-10_000.))),
                        touch_phase: gpui::TouchPhase::Moved,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
        });

        let context = presented.borrow().clone().unwrap();
        let track = context.viewport_bounds();
        let wheel_end = context.offset();
        assert!(wheel_end.y < px(0.));
        assert_eq!(
            track.size.height - context.scroll_viewport_size().height,
            px(20.)
        );
        cx.update(|window, cx| {
            context.set_offset(Point::default());
            window.refresh();
            window.draw(cx).clear(cx);
        });

        let grab = point(track.right() - px(5.), track.top() + px(10.));
        let end = point(grab.x, track.bottom() - px(1.));
        cx.simulate_mouse_down(grab, gpui::MouseButton::Left, gpui::Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_move(
            end,
            Some(gpui::MouseButton::Left),
            gpui::Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::default());

        assert_eq!(
            editor.read_with(&cx, |state, _| state.scroll_offset()),
            wheel_end
        );
        assert_eq!(
            context.content_size().height - track.size.height,
            -wheel_end.y
        );
    }

    impl Render for TextareaHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    /// A textarea 100 px down a taller bouncing scroll area.
    struct NestedTextarea(Entity<crate::input::TextareaState>, gpui::ScrollHandle);
    use gpui::StatefulInteractiveElement as _;

    impl Render for NestedTextarea {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::ScrollBounce::new(
                "outer",
                &self.1,
                div()
                    .id("outer-viewport")
                    .w(px(240.))
                    .h(px(300.))
                    .overflow_y_scroll()
                    .track_scroll(&self.1)
                    .child(div().h(px(100.)))
                    .child(div().h(px(120.)).child(self.0.clone()))
                    .child(div().h(px(600.))),
            )
            .enabled(true)
        }
    }

    #[gpui::test]
    fn a_textarea_keeps_its_scroll_from_the_area_around_it(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let text = (1..=40)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let outer = gpui::ScrollHandle::new();
        let mut textarea = None;
        let window = cx.open_window(size(px(240.), px(400.)), |window, cx| {
            let state =
                cx.new(|cx| crate::input::TextareaState::new(window, cx).default_value(text));
            textarea = Some(state.clone());
            NestedTextarea(state, outer.clone())
        });
        let textarea = textarea.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let swipe = |cx: &mut VisualTestContext, y: f32| {
            cx.simulate_event(gpui::ScrollEvent {
                position: point(px(100.), px(y)),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-40.))),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        swipe(&mut cx, 160.);
        let scrolled = cx.update(|_, cx| textarea.read(cx).scroll_handle.offset().y);
        assert!(scrolled < px(0.), "the textarea scrolls");
        assert_eq!(outer.offset().y, px(0.), "the area around it does not");
        swipe(&mut cx, 40.);
        assert_eq!(outer.offset().y, px(-40.), "outside the textarea it does");
    }

    #[gpui::test]
    fn set_scroll_offset_past_the_end_is_clamped(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let text = (1..=40)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut textarea = None;
        let window = cx.open_window(size(px(240.), px(400.)), |window, cx| {
            let state =
                cx.new(|cx| crate::input::TextareaState::new(window, cx).default_value(text));
            textarea = Some(state.clone());
            TextareaHarness(state)
        });
        let textarea = textarea.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            textarea.update(cx, |state, cx| {
                state.set_scroll_offset(point(px(0.), px(-10_000.)), cx)
            });
            window.draw(cx).clear(cx);

            let state = textarea.read(cx);
            let painted = state
                .editor_scrollbar_snapshot
                .get()
                .unwrap()
                .cursor_scroll_offset;
            let furthest = (state.input_bounds.size.height - state.scroll_size.height).min(px(0.));
            assert!(furthest < px(0.));
            assert_eq!(painted.y, furthest);

            let layout = state.last_layout.as_ref().unwrap();
            let rows = viewport_visible_lines(state.input_bounds.size.height, layout.line_height);
            assert!(layout.visible_range.len() >= rows);
        });
    }

    #[gpui::test]
    fn set_scroll_offset_past_the_end_is_clamped_in_a_code_editor(cx: &mut TestAppContext) {
        let text = (1..=40)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            editor.update(cx, |state, cx| {
                state.set_scroll_offset(point(px(0.), px(-10_000.)), cx)
            });
            window.draw(cx).clear(cx);

            let state = editor.read(cx);
            let painted = state
                .editor_scrollbar_snapshot
                .get()
                .unwrap()
                .cursor_scroll_offset;
            // The furthest offset includes the room below the last line.
            let furthest = state.input_bounds.size.height - state.scroll_size.height;
            assert!(-furthest > state.input_bounds.size.height);
            assert_eq!(painted.y, furthest);
        });
    }

    #[gpui::test]
    fn selection_paths_follow_the_input_and_its_menu_focus(cx: &mut TestAppContext) {
        let (editor, window) = decoration_editor(cx, "alpha beta", false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let menu_focus = cx.focus_handle();
            let other_focus = cx.focus_handle();
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..5, cx);
                state.focus(window, cx);
            });

            let selection_paths = |window: &mut Window, cx: &mut App| {
                window.draw(cx).clear(cx);
                let state = editor.read(cx);
                let layout = state.last_layout.clone().unwrap();
                let mut bounds = state.input_bounds;
                TextElement::new(editor.clone()).layout_selections(&layout, &mut bounds, window, cx)
            };
            let focused_paths = selection_paths(window, cx).len();
            assert!(focused_paths > 0);

            editor.update(cx, |state, cx| {
                state.set_selection_focus(Some(menu_focus.clone()), cx);
            });
            menu_focus.focus(window, cx);
            assert!(!editor.read(cx).focus_handle.is_focused(window));
            assert_eq!(selection_paths(window, cx).len(), focused_paths);
            // The opening frame can still use the input's old focus. Check
            // another frame with the menu already focused as well.
            assert_eq!(selection_paths(window, cx).len(), focused_paths);

            other_focus.focus(window, cx);
            assert!(selection_paths(window, cx).is_empty());
            assert_eq!(editor.read(cx).selected_range(), 0..5);

            menu_focus.focus(window, cx);
            editor.update(cx, |state, cx| state.set_selection_focus(None, cx));
            assert!(selection_paths(window, cx).is_empty());
            editor.update(cx, |state, cx| state.focus(window, cx));
            assert_eq!(selection_paths(window, cx).len(), focused_paths);

            // Retaining the input must not keep a removed menu alive.
            let weak_menu = menu_focus.downgrade();
            editor.update(cx, |state, cx| {
                state.set_selection_focus(Some(menu_focus.clone()), cx);
            });
            menu_focus.focus(window, cx);
            drop(menu_focus);
            assert!(weak_menu.upgrade().is_none());
            assert!(selection_paths(window, cx).is_empty());
        });
    }

    /// Paints an input moved by its parent, then counts the views a draw with
    /// nothing else to do builds: a notify during a draw only marks a view
    /// dirty, for the next draw. Only GPUI Fast reuses a clean view.
    #[cfg(feature = "gpui-fast")]
    #[gpui::test]
    fn an_input_moved_by_its_parent_is_dirty_only_while_focused(cx: &mut TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        struct Moved {
            input: Entity<crate::input::InputState>,
            top: Rc<Cell<f32>>,
            width: Rc<Cell<f32>>,
        }

        impl Render for Moved {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().pt(px(self.top.get())).child(
                    div()
                        .w(px(self.width.get()))
                        .child(crate::input::Input::new(&self.input)),
                )
            }
        }

        cx.update(crate::init);
        let (top, width) = (Rc::new(Cell::new(0.)), Rc::new(Cell::new(200.)));
        let mut input = None;
        let window = cx.open_window(size(px(400.), px(300.)), |window, cx| {
            let state = cx.new(|cx| crate::input::InputState::new(window, cx).default_value("a"));
            input = Some(state.clone());
            Moved {
                input: state,
                top: top.clone(),
                width: width.clone(),
            }
        });
        let input = input.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let dirty_after_painting_at = |y: f32, cx: &mut VisualTestContext| {
            top.set(y);
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let built = window.layout_stats().views_built;
                window.draw(cx).clear(cx);
                window.layout_stats().views_built - built
            })
        };

        for y in [10., 20., 30., 10.] {
            assert_eq!(
                dirty_after_painting_at(y, &mut cx),
                0,
                "moved to {y}, not focused"
            );
        }

        width.set(240.);
        assert_ne!(dirty_after_painting_at(30., &mut cx), 0, "a new size");

        cx.update(|window, cx| input.update(cx, |state, cx| state.focus(window, cx)));
        dirty_after_painting_at(30., &mut cx);
        assert_ne!(dirty_after_painting_at(40., &mut cx), 0, "moved, focused");
    }

    /// A wheel over a list builds the view holding it again, and draws the
    /// page around that view from the last frame. The page was checked before
    /// the view in it painted, so an input in that view writing its layout
    /// while painting would read as a change to what the page read, and the
    /// page would be built again on the next frame. Only GPUI Fast draws a
    /// view around another.
    #[cfg(feature = "gpui-fast")]
    #[gpui::test]
    fn drawing_an_input_leaves_the_view_around_it_clean(cx: &mut TestAppContext) {
        use gpui::{
            InteractiveElement as _, ScrollDelta, ScrollEvent, StatefulInteractiveElement as _,
        };
        use std::{cell::Cell, rc::Rc};

        struct Form(Entity<crate::input::InputState>);

        impl Render for Form {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .child(div().w(px(200.)).child(crate::input::Input::new(&self.0)))
                    .child(
                        div()
                            .id("list")
                            .h(px(200.))
                            .overflow_y_scroll()
                            .child(div().h(px(1000.))),
                    )
            }
        }

        struct Page(Entity<Form>, Rc<Cell<usize>>);

        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.1.set(self.1.get() + 1);
                div().size_full().child(self.0.clone())
            }
        }

        cx.update(crate::init);
        let renders = Rc::new(Cell::new(0));
        let window = cx.open_window(size(px(400.), px(300.)), |window, cx| {
            let input = cx.new(|cx| crate::input::InputState::new(window, cx).default_value("a"));
            Page(cx.new(|_| Form(input)), renders.clone())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        // The input's first layout notifies it, for a second frame.
        for _ in 0..2 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }

        let page_renders = renders.get();
        for wheel in 0..3 {
            // A test window draws as soon as the wheel leaves it dirty.
            cx.simulate_event(ScrollEvent {
                position: point(px(100.), px(150.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-8.))),
                ..Default::default()
            });
            cx.run_until_parked();
            // The next frame, with nothing dirty.
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(renders.get(), page_renders, "wheel {wheel}");
        }
    }

    #[gpui::test]
    fn a_focused_input_reports_a_moved_caret_to_the_platform(cx: &mut TestAppContext) {
        let (editor, window) = decoration_editor(cx, "alpha beta", false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            // `invalidate_character_coordinates` asks for the caret on the
            // next frame, which is what tells the platform where it is.
            let frame = |window: &mut Window, cx: &mut App| {
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx)
            };
            frame(window, cx);
            assert_eq!(frame(window, cx), 0, "not focused");
            editor.update(cx, |state, cx| state.focus(window, cx));
            assert_eq!(frame(window, cx), 1, "focused");
            assert_eq!(frame(window, cx), 0, "the caret stands still");
            editor.update(cx, |state, cx| state.set_selected_range(5..5, cx));
            assert_eq!(frame(window, cx), 1, "the caret moved");
            assert_eq!(frame(window, cx), 0, "the caret stands still");

            cx.focus_handle().focus(window, cx);
            assert_eq!(frame(window, cx), 0, "not focused");
            editor.update(cx, |state, cx| state.focus(window, cx));
            assert_eq!(frame(window, cx), 1, "focused again");
        });
    }

    #[gpui::test]
    fn horizontal_scroll_is_clamped_before_text_and_caret_layout(cx: &mut TestAppContext) {
        let (editor, window) = decoration_editor(cx, "short text", false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let layout = state.last_layout.clone().unwrap();
            let input_bounds = state.input_bounds;
            let scroll_size = input_bounds.size;
            let element = TextElement::new(editor.clone());
            let mut bounds = input_bounds;
            let (baseline, _, _, _) =
                element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);

            // Both a stale offset after deletion and a deferred scroll target must
            // be limited before either text or carets are positioned this frame.
            for deferred in [None, Some(point(px(-80.), px(0.)))] {
                editor.update(cx, |state, _| {
                    state.scroll_handle.set_offset(point(px(-40.), px(0.)));
                    state.deferred_scroll_offset = deferred;
                });
                let mut bounds = input_bounds;
                let (carets, offset, _, _) =
                    element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);
                assert_eq!(offset.x, px(0.));
                assert_eq!(bounds.origin.x, input_bounds.origin.x);
                assert_eq!(carets.len(), baseline.len());
                for (caret, original) in carets.iter().zip(&baseline) {
                    assert_eq!(caret.bounds.origin.x, original.bounds.origin.x);
                }
                editor.update(cx, |state, cx| {
                    state.scroll_size = scroll_size;
                    state.update_scroll_offset(Some(offset), cx);
                    assert_eq!(state.scroll_handle.offset().x, offset.x);
                });
            }
        });
    }

    /// Scroll to the far right and assert the caret at `end` lands inside the
    /// viewport, so the line ending there can be revealed completely.
    fn assert_horizontal_scroll_reaches_line_end(
        editor: &Entity<EditorState>,
        end: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (layout, input_bounds, scroll_size) = {
            let state = editor.read(cx);
            (
                state.last_layout.clone().expect("layout"),
                state.input_bounds,
                state.scroll_size,
            )
        };

        editor.update(cx, |state, cx| {
            state.set_selected_range(end..end, cx);
            state.deferred_scroll_offset = Some(point(px(-1_000_000.), px(0.)));
        });

        let element = TextElement::new(editor.clone());
        let mut bounds = input_bounds;
        let (carets, offset, _, _) =
            element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);
        let caret = carets.first().expect("a caret").bounds;
        assert!(
            caret.left() <= input_bounds.right() + px(1.),
            "scrolling to the end ({offset:?}) leaves the caret at {caret:?} past {:?}",
            input_bounds.right()
        );
    }

    #[gpui::test]
    fn horizontal_scroll_extent_excludes_placeholder(cx: &mut TestAppContext) {
        let (editor, window) = decoration_editor(cx, "", false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let empty_width = editor.read(cx).scroll_size.width;

            for placeholder in ["W".repeat(300), "Short hint".to_string()] {
                editor.update(cx, |state, cx| {
                    state.set_placeholder(placeholder, window, cx);
                });
                window.draw(cx).clear(cx);
                assert_eq!(
                    editor.read(cx).scroll_size.width,
                    empty_width,
                    "placeholder must not create horizontal scrollable content"
                );
            }
        });
    }

    #[gpui::test]
    fn horizontal_scroll_extent_covers_the_widest_laid_out_line(cx: &mut TestAppContext) {
        // The first line is longest by bytes, but the second renders wider.
        let narrow = format!("e{}", "\u{301}".repeat(200));
        let wide = "W".repeat(300);
        let text = format!("{narrow}\n{wide}");
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_horizontal_scroll_reaches_line_end(&editor, text.len(), window, cx);

            // Editing the wider line invalidates the cached measurement.
            let wider = "W".repeat(400);
            let edited = format!("{narrow}\n{wider}");
            editor.update(cx, |state, cx| state.set_value(edited.as_str(), window, cx));
            window.draw(cx).clear(cx);
            assert_horizontal_scroll_reaches_line_end(&editor, edited.len(), window, cx);

            // A larger font must widen the extent instead of reusing the old
            // measurement.
            let before = editor.read(cx).scroll_size.width;
            window.set_rem_size(px(24.));
            window.draw(cx).clear(cx);
            let after = editor.read(cx).scroll_size.width;
            assert!(
                after > before,
                "growing the font should widen the scroll extent: {after} > {before}"
            );
            assert_horizontal_scroll_reaches_line_end(&editor, edited.len(), window, cx);
        });
    }

    #[gpui::test]
    fn aligned_horizontal_scroll_clamps_deferred_targets(cx: &mut TestAppContext) {
        let (editor, window) = decoration_editor(cx, &"wide text ".repeat(80), false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let mut layout = editor.read(cx).last_layout.clone().unwrap();
            let input_bounds = editor.read(cx).input_bounds;
            let element = TextElement::new(editor.clone());

            for alignment in [TextAlign::Left, TextAlign::Right, TextAlign::Center] {
                layout.text_align = alignment;
                for overflow in [px(0.), px(120.)] {
                    let scroll_size =
                        size(input_bounds.size.width + overflow, input_bounds.size.height);
                    let minimum = if alignment == TextAlign::Left {
                        -overflow
                    } else {
                        -overflow - CURSOR_WIDTH
                    };
                    editor.update(cx, |state, _| {
                        state.text_align = alignment;
                        state.last_selected_range = Some(*state.active_selection());
                        state.deferred_scroll_offset = Some(point(minimum, px(0.)));
                    });
                    let mut bounds = input_bounds;
                    let (expected, _, _, _) =
                        element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);

                    for target in [minimum - px(100.), px(100.)] {
                        editor.update(cx, |state, _| {
                            state.deferred_scroll_offset = Some(point(target, px(0.)));
                        });
                        let mut bounds = input_bounds;
                        let (carets, offset, _, _) =
                            element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);
                        let expected_offset = if target < minimum { minimum } else { px(0.) };
                        assert_eq!(offset.x, expected_offset);
                        assert_eq!(bounds.left(), input_bounds.left() + expected_offset);
                        if target < minimum {
                            assert_eq!(carets[0].bounds, expected[0].bounds);
                        }
                        if alignment == TextAlign::Right {
                            assert!(carets[0].bounds.right() <= input_bounds.right());
                        }
                        editor.update(cx, |state, cx| {
                            state.scroll_size = scroll_size;
                            state.update_scroll_offset(Some(offset), cx);
                            assert_eq!(state.scroll_handle.offset().x, expected_offset);
                        });
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn deferred_horizontal_scroll_moves_every_caret(cx: &mut TestAppContext) {
        use super::super::{cursor::CursorSelection, selection::CursorId};

        let (editor, window) = decoration_editor(cx, &"wide text ".repeat(80), false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let layout = editor.read(cx).last_layout.clone().unwrap();
            let input_bounds = editor.read(cx).input_bounds;
            let scroll_size = size(input_bounds.size.width + px(120.), input_bounds.size.height);
            let element = TextElement::new(editor.clone());

            for offsets in [[0, 2, 4], [0, 4, 2], [4, 0, 2]] {
                editor.update(cx, |state, _| {
                    state.selections.replace_all(
                        offsets
                            .into_iter()
                            .enumerate()
                            .map(|(id, offset)| {
                                CursorSelection::new(CursorId::new(id), offset, offset)
                            })
                            .collect(),
                    );
                    state.last_selected_range = Some(*state.active_selection());
                    state.scroll_handle.set_offset(point(px(0.), px(0.)));
                    state.deferred_scroll_offset = None;
                });
                let mut bounds = input_bounds;
                let (baseline, _, _, _) =
                    element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);
                editor.update(cx, |state, _| {
                    state.deferred_scroll_offset = Some(point(px(-60.), px(0.)));
                });
                let mut bounds = input_bounds;
                let (carets, offset, _, _) =
                    element.layout_cursors(&layout, &mut bounds, scroll_size, window, cx);
                assert_eq!(offset.x, px(-60.));
                assert_eq!(carets.len(), 3);
                for (caret, original) in carets.iter().zip(baseline) {
                    assert_eq!(caret.bounds.left(), original.bounds.left() - px(60.));
                }
            }
        });
    }

    #[gpui::test]
    fn editor_line_number_gutter_resizes_with_document_lines(cx: &mut TestAppContext) {
        let (editor, window) = decoration_editor(cx, &"x\n".repeat(8), false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let narrow = editor
                .read(cx)
                .last_layout
                .as_ref()
                .unwrap()
                .line_number_width;

            let longer_text = "x\n".repeat(99);
            editor.update(cx, |state, cx| {
                state.set_value(longer_text.as_str(), window, cx)
            });
            window.draw(cx).clear(cx);
            let middle = editor
                .read(cx)
                .last_layout
                .as_ref()
                .unwrap()
                .line_number_width;
            assert_eq!(middle, narrow, "one to three digits must share a width");

            let longest_text = "x\n".repeat(999);
            editor.update(cx, |state, cx| {
                state.set_value(longest_text.as_str(), window, cx)
            });
            window.draw(cx).clear(cx);
            let wide = editor
                .read(cx)
                .last_layout
                .as_ref()
                .unwrap()
                .line_number_width;

            assert!(
                wide > narrow,
                "more line-number digits must widen the gutter"
            );
        });
    }

    #[gpui::test]
    fn geometric_decorations_clip_scrolled_viewport_and_cull_offscreen_ranges(
        cx: &mut TestAppContext,
    ) {
        let text = "abcdefghij\n".repeat(100);
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.create_range_decorations_collection(
                    vec![
                        RangeDecoration::new(0..text.len()).with_style(RangeDecorationStyle::Fill),
                        RangeDecoration::new(0..text.len()),
                        RangeDecoration::new(0..3),
                        RangeDecoration::new(text.len() - 3..text.len()),
                    ],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            editor.update(cx, |state, cx| {
                let height = state.last_layout.as_ref().unwrap().line_height;
                state.set_scroll_offset(point(px(0.), -height * 40.), cx);
            });
            // Deferred scroll is committed by prepaint and reflected next frame.
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let layout = state.last_layout.as_ref().unwrap();
            assert!(layout.visible_range_offset.start > 0);
            assert!(layout.visible_range_offset.end < text.len());
            let all =
                TextElement::<EditorMode>::layout_range_corners(&(0..text.len()), layout).unwrap();
            let clipped = TextElement::<EditorMode>::layout_range_corners(
                &layout.visible_range_offset,
                layout,
            )
            .unwrap();
            assert_eq!(all, clipped);
            assert!(!all.is_empty());
            assert!(TextElement::<EditorMode>::layout_range_corners(&(0..3), layout).is_none());
            // Also execute the production path building seam, not just the corner helper.
            let (fills, frames) = TextElement::new(editor.clone()).layout_range_decorations(
                layout,
                &state.input_bounds,
                window,
                state.input_bounds,
                cx,
            );
            assert_eq!(fills.len(), 1);
            assert_eq!(frames.len(), 1);
        });
    }

    #[gpui::test]
    fn geometric_decorations_use_shaped_wrap_boundaries_and_newline_cells(cx: &mut TestAppContext) {
        let text = "    héllo world héllo world héllo world héllo world\n\nlast";
        let (editor, window) = decoration_editor(cx, text, true);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let layout = state.last_layout.as_ref().unwrap();
            let first = &layout.lines[0];
            assert!(first.wrapped_lines.len() > 1);
            assert!(first.wrap_indent > px(0.));
            let boundary = first.wrapped_lines[0].len;
            let first_row =
                TextElement::<EditorMode>::layout_range_corners(&(0..boundary), layout).unwrap();
            assert_eq!(
                first_row.len(),
                1,
                "a wrap end must not open the next visual row"
            );
            assert_eq!(first_row[0].top_right.x, first.wrapped_lines[0].width);
            let rest =
                TextElement::<EditorMode>::layout_range_corners(&(boundary..first.len()), layout)
                    .unwrap();
            assert_eq!(rest.len(), first.wrapped_lines.len() - 1);
            assert_eq!(rest[0].top_left.y, layout.visible_top + layout.line_height);
            for (index, corners) in rest.iter().enumerate() {
                assert_eq!(
                    corners.top_right.x,
                    first.wrap_indent + first.wrapped_lines[index + 1].width
                );
                assert_eq!(
                    corners.bottom_left.y - corners.top_left.y,
                    layout.line_height
                );
            }
            let blank_offset = text.find("\n\n").unwrap() + 1;
            let blank = TextElement::<EditorMode>::layout_range_corners(
                &(blank_offset..blank_offset + 1),
                layout,
            )
            .unwrap();
            assert_eq!(blank.len(), 1);
            assert_eq!(
                blank[0].top_right.x - blank[0].top_left.x,
                layout.space_width
            );
            // A later-line decoration cannot paint the first row via saturating_sub.
            let last_offset = text.rfind("last").unwrap();
            let last =
                TextElement::<EditorMode>::layout_range_corners(&(last_offset..text.len()), layout)
                    .unwrap();
            assert_eq!(last.len(), 1);
            assert!(last[0].top_left.y > rest.last().unwrap().top_left.y);
        });
    }

    #[gpui::test]
    fn geometric_decorations_include_crlf_boundaries(cx: &mut TestAppContext) {
        let text = "one\r\ntwo\r\nthree";
        let (editor, window) = decoration_editor(cx, text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.create_range_decorations_collection(
                    vec![
                        RangeDecoration::new(0..8),
                        RangeDecoration::new(3..5),
                        RangeDecoration::new(4..5),
                        RangeDecoration::new(5..8),
                        RangeDecoration::new(9..10),
                    ],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let layout = state.last_layout.as_ref().unwrap();
            // Shaping retains '\r'; only '\n' needs an additional newline cell.
            assert_eq!(layout.lines[0].len(), "one\r".len());
            assert_eq!(layout.visible_line_byte_offsets, vec![0, 5, 10]);
            let spanning =
                TextElement::<EditorMode>::layout_range_corners(&(0..8), layout).unwrap();
            assert_eq!(spanning.len(), 2);
            for range in [3..5, 4..5, 9..10] {
                let corners =
                    TextElement::<EditorMode>::layout_range_corners(&range, layout).unwrap();
                assert_eq!(corners.len(), 1);
                assert!(corners[0].top_right.x > corners[0].top_left.x);
            }
            let (fills, frames) = TextElement::new(editor.clone()).layout_range_decorations(
                layout,
                &state.input_bounds,
                window,
                state.input_bounds,
                cx,
            );
            assert!(fills.is_empty());
            assert_eq!(frames.len(), 5);
        });
    }

    #[gpui::test]
    fn gutter_decorations_reserve_a_strip_and_mark_lines_and_boundaries(cx: &mut TestAppContext) {
        let text = "one\ntwo\nthree\nfour";
        let (editor, window) = decoration_editor(cx, text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let gutter_width = |cx: &App| {
                editor
                    .read(cx)
                    .last_layout
                    .as_ref()
                    .unwrap()
                    .line_number_width
            };
            window.draw(cx).clear(cx);
            let without = gutter_width(cx);
            let collection = editor.update(cx, |state, cx| {
                state.create_gutter_decorations_collection(Vec::new(), cx)
            });
            window.draw(cx).clear(cx);
            assert_eq!(
                gutter_width(cx),
                without + px(3.) + GUTTER_DECORATION_GAP,
                "an empty collection still reserves the strip"
            );

            let two = text.find("two").unwrap();
            let four = text.find("four").unwrap();
            collection.set(
                vec![
                    GutterDecoration::new(two..four).with_color(gpui::red()),
                    GutterDecoration::new(four..four),
                    GutterDecoration::new(text.len()..text.len()),
                ],
                cx,
            );
            window.draw(cx).clear(cx);
            {
                let state = editor.read(cx);
                let rows: Vec<_> = state
                    .extras
                    .gutter_decorations(0..usize::MAX)
                    .into_iter()
                    .map(|decoration| {
                        decoration_rows(&state.text, &state.display_map, decoration.range())
                    })
                    .collect();
                // A range ending at a line's start leaves that line alone, and the
                // end of a document without a final newline is below its last line.
                assert_eq!(
                    rows,
                    vec![
                        DecorationRows::Lines {
                            rows: 1..3,
                            folded_start: false
                        },
                        DecorationRows::Boundary(3),
                        DecorationRows::Boundary(4),
                    ]
                );
                let layout = state.last_layout.as_ref().unwrap();
                let line_height = layout.line_height;
                let bounds = state.input_bounds;
                let marks = TextElement::new(editor.clone())
                    .layout_gutter_decorations(&bounds, &bounds, layout, None, cx);
                assert_eq!(
                    marks[0].quad.bounds,
                    Bounds::new(
                        point(bounds.origin.x, bounds.origin.y + line_height),
                        size(px(3.), line_height * 2.)
                    )
                );
                assert_eq!(marks[0].quad.background, gpui::red().into());
                assert_eq!(
                    marks[1].quad.bounds.center().y,
                    bounds.origin.y + line_height * 3.
                );
                assert_eq!(
                    marks[2].quad.bounds.center().y,
                    bounds.origin.y + line_height * 4.
                );
            }

            collection.dispose(cx);
            window.draw(cx).clear(cx);
            assert_eq!(gutter_width(cx), without, "no collection, no strip");
        });
    }

    #[gpui::test]
    fn a_folded_line_shows_its_placeholder_right_after_the_text_and_unfolds_on_click(
        cx: &mut TestAppContext,
    ) {
        let text = "top {\nhidden\n}\nlast";
        let (editor, window) = decoration_editor(cx, text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let drawn = Rc::new(std::cell::RefCell::new(Vec::new()));
        let at = cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                let drawn = drawn.clone();
                let renderer: FoldPlaceholderRenderer = Rc::new(move |line| {
                    drawn.borrow_mut().push(line);
                    div().w(px(20.)).h(px(10.)).into_any_element()
                });
                state.set_fold_placeholder_renderer(Some(renderer), cx);
                state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 3)], cx);
            });
            window.draw(cx).clear(cx);
            assert!(drawn.borrow().is_empty(), "no placeholder for an open fold");

            editor.update(cx, |state, _| state.display_map.set_folded(0, true));
            window.draw(cx).clear(cx);
            assert_eq!(*drawn.borrow(), vec![0]);

            let state = editor.read(cx);
            let layout = state.last_layout.as_ref().unwrap();
            let line = layout.line(0).unwrap();
            let end = state.input_bounds.origin.x
                + layout.line_number_width
                + line.wrapped_lines[0].width;
            point(
                end + px(10.),
                state.input_bounds.origin.y + layout.line_height.half(),
            )
        });

        // The 10 px placeholder sits in the middle of the row; the row's top
        // edge above it is still text.
        let above = point(at.x, at.y - px(6.));
        cx.simulate_mouse_down(above, MouseButton::Left, gpui::Modifiers::default());
        cx.update(|_, cx| assert!(editor.read(cx).display_map.is_folded_at(0)));
        cx.simulate_mouse_down(at, MouseButton::Left, gpui::Modifiers::default());
        cx.update(|_, cx| assert!(!editor.read(cx).display_map.is_folded_at(0)));
    }

    #[gpui::test]
    fn gutter_decorations_starting_in_a_fold_mark_its_row_and_the_rest(cx: &mut TestAppContext) {
        let text = "top\nhidden one\nhidden two\nend\nlast";
        let (editor, window) = decoration_editor(cx, text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let hidden = 4..text.find("end").unwrap();
            let into_end = 4..text.find("last").unwrap();
            let boundary = text.find("hidden two").unwrap();
            editor.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 3)], cx);
                state.display_map.set_folded(0, true);
                state.create_gutter_decorations_collection(
                    vec![
                        GutterDecoration::new(hidden)
                            .with_color(gpui::red())
                            .with_folded_color(gpui::blue()),
                        GutterDecoration::new(into_end)
                            .with_color(gpui::red())
                            .with_folded_color(gpui::blue()),
                        GutterDecoration::new(boundary..boundary),
                        GutterDecoration::new(0..text.len()),
                    ],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let rows: Vec<_> = state
                .extras
                .gutter_decorations(0..usize::MAX)
                .into_iter()
                .map(|decoration| {
                    decoration_rows(&state.text, &state.display_map, decoration.range())
                })
                .collect();
            // Rows 0, 1 and 2 show "top" (the fold), "end" and "last".
            let lines =
                |rows: Range<usize>, folded_start| DecorationRows::Lines { rows, folded_start };
            assert_eq!(
                rows,
                vec![
                    lines(0..1, true),
                    lines(0..2, true),
                    lines(0..1, true),
                    lines(0..3, false),
                ]
            );
            let layout = state.last_layout.as_ref().unwrap();
            let line_height = layout.line_height;
            let bounds = state.input_bounds;
            let marks = TextElement::new(editor.clone()).layout_gutter_decorations(
                bounds.origin.x,
                &bounds,
                &bounds,
                layout,
                None,
                cx,
            );
            let colors: Vec<_> = marks.iter().map(|mark| mark.quad.background).collect();
            assert_eq!(
                colors[..3],
                [gpui::blue().into(), gpui::blue().into(), gpui::red().into()],
                "the fold's row takes the folded color and the rest of the range its own"
            );
            assert_eq!(marks[0].quad.bounds.size.height, line_height);
            assert_eq!(marks[2].quad.bounds.top(), bounds.origin.y + line_height);
            assert_eq!(marks[2].quad.bounds.size.height, line_height);
        });
    }

    #[gpui::test]
    fn gutter_decorations_only_lay_out_the_visible_rows(cx: &mut TestAppContext) {
        let text = "x\n".repeat(100);
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let line = |n: usize| n * 2;
            editor.update(cx, |state, cx| {
                let mut decorations: Vec<_> = (0..100)
                    .map(|n| GutterDecoration::new(line(n)..line(n + 1)))
                    .collect();
                decorations.push(GutterDecoration::new(line(40)..line(40)));
                state.create_gutter_decorations_collection(decorations, cx);
            });
            window.draw(cx).clear(cx);
            editor.update(cx, |state, cx| {
                let height = state.last_layout.as_ref().unwrap().line_height;
                state.set_scroll_offset(point(px(0.), -height * 40.), cx);
            });
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let layout = state.last_layout.as_ref().unwrap();
            assert_eq!(layout.visible_range.start, 40);
            let span = visible_buffer_span(&state.text, &state.display_map, &layout.visible_range);
            let found = state.extras.gutter_decorations(span.start..span.end + 1);
            assert!(found.len() < 20, "queried {} of 101 marks", found.len());
            assert!(
                found
                    .iter()
                    .any(|decoration| decoration.range() == &(line(40)..line(40))),
                "a boundary at the first visible line's start is found"
            );
            assert!(
                found
                    .iter()
                    .all(|decoration| decoration.range().start >= line(39))
            );

            // Prepaint hands over the text bounds moved by the scroll offset.
            let mut scrolled = state.input_bounds;
            scrolled.origin.y -= layout.line_height * 40.;
            let marks = TextElement::new(editor.clone()).layout_gutter_decorations(
                state.input_bounds.origin.x,
                &scrolled,
                &state.input_bounds,
                layout,
                None,
                cx,
            );
            assert!(!marks.is_empty() && marks.len() <= found.len());
            assert!(marks.iter().all(|mark| {
                mark.quad.bounds.bottom() >= state.input_bounds.top()
                    && mark.quad.bounds.top() <= state.input_bounds.bottom()
            }));
        });
    }

    #[gpui::test]
    fn default_decoration_collections_address_no_editor(cx: &mut TestAppContext) {
        assert_eq!(GutterDecoration::default().range(), &(0..0));
        assert_eq!(
            OverviewRulerDecoration::default().lane(),
            OverviewRulerLane::Center
        );
        cx.update(|cx| {
            let gutter = GutterDecorationCollection::default();
            gutter.set(vec![GutterDecoration::new(0..1)], cx);
            gutter.append(vec![GutterDecoration::new(1..2)], cx);
            assert!(gutter.get_ranges(cx).is_empty());
            gutter.clear(cx);
            gutter.dispose(cx);

            let ruler = OverviewRulerDecorationCollection::default();
            ruler.set(vec![OverviewRulerDecoration::new(0..1)], cx);
            assert!(ruler.get_ranges(cx).is_empty());
            ruler.dispose(cx);
        });
    }

    #[gpui::test]
    fn overview_ruler_marks_follow_the_content_height_and_merge(cx: &mut TestAppContext) {
        let text = "x\n".repeat(99) + "x";
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let line = |n: usize| n * 2;
            let (green, red, blue) = (gpui::green(), gpui::red(), gpui::blue());
            editor.update(cx, |state, cx| {
                state.create_overview_ruler_decorations_collection(
                    vec![
                        OverviewRulerDecoration::new(line(0)..line(50))
                            .with_lane(OverviewRulerLane::Left)
                            .with_color(green),
                        OverviewRulerDecoration::new(line(80)..line(80))
                            .with_lane(OverviewRulerLane::Left)
                            .with_color(red),
                        OverviewRulerDecoration::new(line(50)..line(60))
                            .with_lane(OverviewRulerLane::Left)
                            .with_color(green),
                        OverviewRulerDecoration::new(line(10)..line(11)).with_color(blue),
                    ],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let snapshot = state.editor_scrollbar_snapshot.get().unwrap();
            let layout = &snapshot.layout;
            let content_height = layout.scroll_size.height + layout.bounds.size.height
                - layout.scroll_viewport_size.height;
            assert!(content_height > layout.bounds.size.height);
            let y = |row: usize| {
                layout.bounds.top()
                    + (snapshot.padding_top + snapshot.line_height * row as f32)
                        * (layout.bounds.size.height / content_height)
            };
            let track_left = layout.bounds.right() - Scrollbar::width();
            let third = Scrollbar::width() / 3.;

            let marks = layout_overview_ruler(state, &snapshot, Scrollbar::width());
            assert_eq!(marks.len(), 3, "touching marks of one color merge");
            // Left lane, in document order: the merged run, then the boundary.
            assert_eq!(
                marks[0].quad.bounds,
                Bounds::new(point(track_left, y(0)), size(third, y(60) - y(0)))
            );
            assert_eq!(marks[0].quad.background, green.into());
            assert_eq!(
                marks[1].quad.bounds.size.height,
                MIN_OVERVIEW_RULER_MARK_HEIGHT
            );
            assert!((marks[1].quad.bounds.center().y - y(80)).abs() < px(0.01));
            assert_eq!(marks[1].quad.background, red.into());
            // The center lane is the default.
            assert_eq!(marks[2].quad.bounds.left(), track_left + third);
            assert_eq!(
                marks[2].quad.bounds.size.height,
                MIN_OVERVIEW_RULER_MARK_HEIGHT
            );

            // A wider themed track moves and widens the lanes with it.
            let wide = layout_overview_ruler(state, &snapshot, px(21.));
            assert_eq!(wide[0].quad.bounds.left(), layout.bounds.right() - px(21.));
            assert_eq!(wide[0].quad.bounds.size.width, px(7.));
        });
    }

    #[gpui::test]
    fn overview_ruler_marks_follow_edits_folds_and_new_decorations(cx: &mut TestAppContext) {
        let text = "x\n".repeat(99) + "x";
        let (editor, window) = decoration_editor(cx, &text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let line = |n: usize| n * 2;
            let ruler = editor.update(cx, |state, cx| {
                state.create_overview_ruler_decorations_collection(
                    vec![OverviewRulerDecoration::new(line(50)..line(51))],
                    cx,
                )
            });
            let top = |window: &mut Window, cx: &mut App| {
                window.draw(cx).clear(cx);
                let state = editor.read(cx);
                let snapshot = state.editor_scrollbar_snapshot.get().unwrap();
                let marks = layout_overview_ruler(state, &snapshot, Scrollbar::width());
                assert_eq!(marks.len(), 1);
                marks[0].quad.bounds.top()
            };
            let start = top(window, cx);
            assert_eq!(top(window, cx), start, "nothing changed, nothing moves");

            editor.update(cx, |state, cx| {
                state.replace_text_in_range(Some(0..0), &"y\n".repeat(10), window, cx)
            });
            let edited = top(window, cx);
            assert!(
                edited > start,
                "ten lines inserted above move the mark down"
            );

            editor.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 30)], cx);
                state.display_map.set_folded(0, true);
                cx.notify();
            });
            let folded = top(window, cx);
            assert!(folded < edited, "folding rows above moves the mark up");

            ruler.set(vec![OverviewRulerDecoration::new(line(90)..line(91))], cx);
            assert!(
                top(window, cx) > folded,
                "new decorations replace the old marks"
            );
        });
    }

    #[gpui::test]
    fn geometric_decorations_project_folds_without_changing_tracked_ranges(
        cx: &mut TestAppContext,
    ) {
        let text = "top\nhidden one\nhidden two\nend\nlast";
        let (editor, window) = decoration_editor(cx, text, false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let hidden = 4..text.find("end").unwrap();
            let collection = editor.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 3)], cx);
                state.display_map.set_folded(0, true);
                state.create_range_decorations_collection(
                    vec![RangeDecoration::new(hidden.clone())],
                    cx,
                )
            });
            window.draw(cx).clear(cx);
            {
                let state = editor.read(cx);
                let layout = state.last_layout.as_ref().unwrap();
                assert_eq!(layout.visible_buffer_lines, vec![0, 3, 4]);
                assert!(TextElement::<EditorMode>::layout_range_corners(&hidden, layout).is_none());
                let (_, frames) = TextElement::new(editor.clone()).layout_range_decorations(
                    layout,
                    &state.input_bounds,
                    window,
                    state.input_bounds,
                    cx,
                );
                assert!(frames.is_empty());
                let spanning =
                    TextElement::<EditorMode>::layout_range_corners(&(0..text.len()), layout)
                        .unwrap();
                assert_eq!(spanning.len(), 3);
                assert_eq!(spanning[1].top_left.y, spanning[0].bottom_left.y);
            }
            assert_eq!(collection.get_ranges(cx), vec![hidden.clone()]);
            editor.update(cx, |state, cx| {
                state.display_map.set_folded(0, false);
                cx.notify();
            });
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            let layout = state.last_layout.as_ref().unwrap();
            let revealed =
                TextElement::<EditorMode>::layout_range_corners(&hidden, layout).unwrap();
            assert_eq!(revealed.len(), 2);
            assert_eq!(collection.get_ranges(cx), vec![hidden]);
        });
    }

    #[gpui::test]
    fn geometric_decorations_track_edits_history_replacement_and_owner_lifetime(
        cx: &mut TestAppContext,
    ) {
        let (editor, window) = decoration_editor(cx, "abc def", false);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let (first, second) = editor.update(cx, |state, cx| {
                (
                    state.create_range_decorations_collection(vec![RangeDecoration::new(4..7)], cx),
                    state.create_range_decorations_collection(vec![RangeDecoration::new(0..3)], cx),
                )
            });
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
                state.replace_text_in_range(None, "\n", window, cx);
            });
            assert_eq!(first.get_ranges(cx), vec![5..8]);
            editor.update(cx, |state, cx| state.undo(&Undo, window, cx));
            assert_eq!(first.get_ranges(cx), vec![4..7]);
            editor.update(cx, |state, cx| state.redo(&Redo, window, cx));
            assert_eq!(first.get_ranges(cx), vec![5..8]);
            first.clear(cx);
            assert_eq!(second.get_ranges(cx), vec![1..4]);
            first.append(vec![RangeDecoration::new(5..8)], cx);
            editor.update(cx, |state, cx| state.replace_all("formatted", window, cx));
            assert_eq!(first.get_ranges(cx), vec![0..9]);
            editor.update(cx, |state, cx| state.undo(&Undo, window, cx));
            // Annotations are transformed, not snapshotted in undo history.
            assert_eq!(first.get_ranges(cx), vec![0..8]);
            editor.update(cx, |state, cx| state.set_value("new", window, cx));
            assert_eq!(first.get_ranges(cx), vec![0..3]);
            let clone = first.clone();
            first.dispose(cx);
            clone.append(vec![RangeDecoration::new(0..1)], cx);
            assert!(clone.get_ranges(cx).is_empty());
            assert_eq!(second.get_ranges(cx), vec![0..3]);
            editor.update(cx, |state, cx| state.set_value("", window, cx));
            assert!(second.get_ranges(cx).is_empty());
            window.draw(cx).clear(cx);
        });
    }

    #[test]
    fn frame_outline_is_continuous_across_different_line_widths() {
        let corners = [
            Corners {
                top_left: point(px(2.), px(0.)),
                top_right: point(px(20.), px(0.)),
                bottom_left: point(px(2.), px(10.)),
                bottom_right: point(px(20.), px(10.)),
            },
            Corners {
                top_left: point(px(0.), px(10.)),
                top_right: point(px(12.), px(10.)),
                bottom_left: point(px(0.), px(20.)),
                bottom_right: point(px(12.), px(20.)),
            },
        ];

        assert_eq!(
            frame_outline_points(&corners),
            vec![
                point(px(2.), px(0.)),
                point(px(20.), px(0.)),
                point(px(20.), px(10.)),
                point(px(12.), px(10.)),
                point(px(12.), px(20.)),
                point(px(0.), px(20.)),
                point(px(0.), px(10.)),
                point(px(2.), px(10.)),
                point(px(2.), px(0.)),
            ]
        );
    }

    #[test]
    fn frame_outline_keeps_horizontal_space_between_the_stroke_and_text() {
        let corners = [Corners {
            top_left: point(px(2.), px(0.)),
            top_right: point(px(20.), px(0.)),
            bottom_left: point(px(2.), px(10.)),
            bottom_right: point(px(20.), px(10.)),
        }];

        assert_eq!(
            pad_frame_corners(&corners, px(1.)),
            vec![Corners {
                top_left: point(px(1.), px(0.)),
                top_right: point(px(21.), px(0.)),
                bottom_left: point(px(1.), px(10.)),
                bottom_right: point(px(21.), px(10.)),
            }]
        );

        let points = frame_outline_points(&corners);
        assert_eq!(points.first(), points.last());
    }

    #[test]
    fn frame_outline_stroke_is_aligned_to_physical_pixels_at_each_scale_factor() {
        let points = vec![point(px(0.2), px(1.8)), point(px(10.7), px(20.3))];

        for (scale_factor, expected_width, expected_points) in [
            (
                1.,
                px(1.),
                vec![point(px(0.5), px(1.5)), point(px(10.5), px(20.5))],
            ),
            (
                1.5,
                px(2. / 3.),
                vec![
                    point(px(1. / 3.), px(5. / 3.)),
                    point(px(11.), px(61. / 3.)),
                ],
            ),
            (
                2.,
                px(1.),
                vec![point(px(0.), px(2.)), point(px(10.5), px(20.5))],
            ),
        ] {
            let (width, snapped) = snap_frame_outline(&points, px(1.), scale_factor);
            assert_eq!(width, expected_width);
            assert_eq!(snapped, expected_points);
        }
    }

    #[test]
    fn frame_outline_keeps_its_vertical_edges_inside_the_content_mask() {
        let points = vec![
            point(px(9.5), px(2.5)),
            point(px(20.5), px(2.5)),
            point(px(20.5), px(10.5)),
            point(px(9.5), px(10.5)),
            point(px(9.5), px(2.5)),
        ];
        let mask = Bounds::new(point(px(10.), px(0.)), size(px(10.), px(20.)));

        assert_eq!(
            clamp_frame_to_content_mask(points, px(1.), mask),
            vec![
                point(px(10.5), px(2.5)),
                point(px(19.5), px(2.5)),
                point(px(19.5), px(10.5)),
                point(px(10.5), px(10.5)),
                point(px(10.5), px(2.5)),
            ]
        );
    }

    #[test]
    fn test_plain_text_decorations_include_unstyled_gaps() {
        let decoration = HighlightStyle {
            background_color: Some(gpui::red()),
            ..Default::default()
        };
        let styles = compose_decorations(Vec::new(), [(2..5, decoration)], 0..10).unwrap();

        assert_eq!(
            styles
                .iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            vec![0..2, 2..5, 5..10]
        );
        assert_eq!(styles[0].1, HighlightStyle::default());
        assert_eq!(styles[1].1.background_color, Some(gpui::red()));
        assert_eq!(styles[2].1, HighlightStyle::default());
    }

    #[test]
    fn test_first_decoration_collection_has_precedence() {
        let first = [TextDecoration::new(
            0..4,
            HighlightStyle {
                background_color: Some(gpui::red()),
                ..Default::default()
            },
        )];
        let second = [TextDecoration::new(
            0..4,
            HighlightStyle {
                background_color: Some(gpui::blue()),
                ..Default::default()
            },
        )];

        let styles =
            compose_decoration_collections(Vec::new(), [&first[..], &second[..]], 0..4).unwrap();

        assert_eq!(styles.len(), 1);
        assert_eq!(styles[0].1.background_color, Some(gpui::red()));
    }

    #[test]
    fn test_decorations_override_syntax_highlights() {
        let syntax = vec![(
            0..8,
            HighlightStyle {
                color: Some(gpui::blue()),
                ..Default::default()
            },
        )];
        let decoration = HighlightStyle {
            color: Some(gpui::red()),
            font_style: Some(gpui::FontStyle::Italic),
            ..Default::default()
        };

        let styles = compose_decorations(syntax, [(2..6, decoration)], 0..8).unwrap();

        assert_eq!(styles[1].0, 2..6);
        assert_eq!(styles[1].1.color, Some(gpui::red()));
        assert_eq!(styles[1].1.font_style, Some(gpui::FontStyle::Italic));
    }

    #[test]
    fn later_highlight_layer_wins_over_earlier_one() {
        let syntax = HighlightStyle {
            color: Some(gpui::blue()),
            font_weight: Some(gpui::FontWeight::BOLD),
            ..Default::default()
        };
        let decoration = HighlightStyle {
            color: Some(gpui::red()),
            ..Default::default()
        };

        let styles = combine_highlights([(0..8, syntax)], [(2..6, decoration)]);

        assert_eq!(styles.len(), 3);
        assert_eq!(styles[0], (0..2, syntax));
        assert_eq!(styles[1].0, 2..6);
        assert_eq!(styles[1].1.color, Some(gpui::red()));
        assert_eq!(styles[1].1.font_weight, Some(gpui::FontWeight::BOLD));
        assert_eq!(styles[2], (6..8, syntax));

        // Precedence follows the order layers are passed in, not where a
        // layer starts: the later, wider layer wins over the earlier one.
        let wider = HighlightStyle {
            color: Some(gpui::green()),
            ..Default::default()
        };
        let styles = combine_highlights([], [(2..6, decoration), (0..8, wider)]);
        assert!(
            styles
                .iter()
                .all(|(_, style)| style.color == Some(gpui::green()))
        );
    }

    #[test]
    fn decoration_color_is_stable_across_compositions() {
        // Each syntax run contributes an active style id, so the ids in a
        // composition change with the number of runs before the decoration.
        // GPUI folds those ids from a `HashSet`; with a syntax color and a
        // decoration color over the same bytes, the winner depends on hash
        // order. Varying the run count changes the active id pair, and an
        // identical composition must always produce the same color.
        let syntax_style = HighlightStyle {
            color: Some(gpui::blue()),
            ..Default::default()
        };
        let decoration = HighlightStyle {
            color: Some(gpui::red()),
            ..Default::default()
        };

        for run_count in 1..=512 {
            let syntax = (0..run_count)
                .map(|ix| (ix..ix + 1, syntax_style))
                .collect::<Vec<_>>();
            let decorated_at = run_count - 1;
            let styles = compose_decorations(
                syntax,
                [(decorated_at..decorated_at + 1, decoration)],
                0..run_count,
            )
            .unwrap();
            let decorated = styles
                .iter()
                .find(|(range, _)| range.contains(&decorated_at))
                .expect("decorated run");
            assert_eq!(
                decorated.1.color,
                Some(gpui::red()),
                "run_count = {run_count}"
            );
        }
    }

    #[test]
    fn test_editor_scrollbar_layout_uses_current_scroll_size() {
        let input_bounds = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(80.)));
        let paddings = Edges {
            top: px(2.),
            right: px(3.),
            bottom: px(5.),
            left: px(7.),
        };

        let layout =
            EditorScrollbarLayout::new(input_bounds, px(40.), size(px(1000.), px(200.)), paddings);

        assert_eq!(
            layout.bounds,
            Bounds::new(point(px(51.), px(18.)), size(px(262.), px(87.)))
        );
        assert_eq!(layout.scroll_size, size(px(972.), px(200.)));
        assert_eq!(layout.scroll_viewport_size, size(px(262.), px(80.)));

        let layout_without_gutter =
            EditorScrollbarLayout::new(input_bounds, px(0.), size(px(500.), px(120.)), paddings);

        assert_eq!(
            layout_without_gutter.bounds,
            Bounds::new(point(px(10.), px(18.)), size(px(303.), px(87.)))
        );
        assert_eq!(layout_without_gutter.scroll_size, size(px(513.), px(120.)));
        assert_eq!(
            layout_without_gutter.scroll_viewport_size,
            size(px(303.), px(80.))
        );
    }

    #[test]
    fn test_editor_gutter_covers_the_complete_fixed_column() {
        let input_bounds = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(80.)));

        assert_eq!(
            editor_gutter_bounds(
                input_bounds,
                px(48.),
                px(16.),
                Edges {
                    top: px(2.),
                    right: px(3.),
                    bottom: px(5.),
                    left: px(7.),
                },
            ),
            Bounds::new(point(px(3.), px(18.)), size(px(55.), px(103.)))
        );
    }

    #[test]
    fn test_vertical_scroll_offset_is_clamped_to_current_viewport() {
        assert_eq!(
            clamp_vertical_scroll_offset(px(-260.), px(340.), px(160.), px(0.)),
            px(-180.)
        );
        assert_eq!(
            clamp_vertical_scroll_offset(px(-40.), px(340.), px(160.), px(0.)),
            px(-40.)
        );
        assert_eq!(
            clamp_vertical_scroll_offset(px(20.), px(340.), px(160.), px(0.)),
            px(0.)
        );
        assert_eq!(
            clamp_vertical_scroll_offset(px(-40.), px(100.), px(160.), px(0.)),
            px(0.)
        );
        assert_eq!(
            clamp_vertical_scroll_offset(px(30.), px(340.), px(160.), px(48.)),
            px(30.)
        );
        assert_eq!(
            clamp_vertical_scroll_offset(px(64.), px(340.), px(160.), px(48.)),
            px(48.)
        );
    }

    #[test]
    fn test_runs_for_range() {
        let run = TextRun {
            len: 0,
            font: gpui::font(".SystemUIFont"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        // use hello this-is-test
        let runs = vec![
            // use
            TextRun {
                len: 3,
                ..run.clone()
            },
            // \s
            TextRun {
                len: 1,
                ..run.clone()
            },
            // hello
            TextRun {
                len: 5,
                ..run.clone()
            },
            // \s
            TextRun {
                len: 1,
                ..run.clone()
            },
            // this-is-test
            TextRun {
                len: 12,
                ..run.clone()
            },
        ];

        #[track_caller]
        fn assert_runs(actual: Vec<TextRun>, expected: &[usize]) {
            let left = actual.iter().map(|run| run.len).collect::<Vec<_>>();
            assert_eq!(left, expected);
        }

        assert_runs(runs_for_range(&runs, 0, &(0..0)), &[]);
        assert_runs(runs_for_range(&runs, 0, &(0..100)), &[3, 1, 5, 1, 12]);

        assert_runs(runs_for_range(&runs, 0, &(0..6)), &[3, 1, 2]);
        assert_runs(runs_for_range(&runs, 0, &(1..6)), &[2, 1, 2]);
        assert_runs(runs_for_range(&runs, 0, &(3..10)), &[1, 5, 1]);
        assert_runs(runs_for_range(&runs, 0, &(5..8)), &[3]);
        assert_runs(runs_for_range(&runs, 3, &(0..3)), &[1, 2]);
        assert_runs(runs_for_range(&runs, 3, &(2..10)), &[4, 1, 3]);
        assert_runs(runs_for_range(&runs, 9, &(0..8)), &[1, 7]);
    }

    #[test]
    fn test_split_runs_preserve_ime_underline_across_highlight_boundaries() {
        let underline = UnderlineStyle {
            thickness: px(1.),
            color: Some(gpui::black()),
            wavy: false,
            pattern: Default::default(),
        };

        let runs = [0..4, 4..10]
            .into_iter()
            .flat_map(|range| {
                split_run_for_ime_underline(
                    TextStyle::default().to_run(range.len()),
                    range,
                    Some(2..7),
                    Some(underline),
                )
            })
            .collect::<Vec<_>>();

        assert_eq!(
            runs.iter()
                .map(|run| (run.len, run.underline.is_some()))
                .collect::<Vec<_>>(),
            vec![(2, false), (2, true), (3, true), (3, false)]
        );
    }

    #[test]
    fn test_split_run_applies_ime_underline_without_highlighting() {
        let underline = UnderlineStyle {
            thickness: px(1.),
            color: Some(gpui::black()),
            wavy: false,
            pattern: Default::default(),
        };

        let runs = split_run_for_ime_underline(
            TextStyle::default().to_run(10),
            0..10,
            Some(2..7),
            Some(underline),
        );

        assert_eq!(
            runs.iter()
                .map(|run| (run.len, run.underline.is_some()))
                .collect::<Vec<_>>(),
            vec![(2, false), (5, true), (3, false)]
        );
        assert!(
            split_run_for_ime_underline(TextStyle::default().to_run(0), 0..0, None, None)
                .is_empty()
        );
    }

    #[test]
    fn test_masked_ime_underline_splits_on_mask_char_boundaries() {
        let underline = UnderlineStyle {
            thickness: px(1.),
            color: Some(gpui::black()),
            wavy: false,
            pattern: Default::default(),
        };
        let text = Rope::from("abcdef");
        let mask_len = MASK_CHAR.len_utf8();

        assert_eq!(
            ime_marked_display_range(&text, Some(4..6), false),
            Some(4..6)
        );
        assert_eq!(ime_marked_display_range(&text, None, true), None);
        assert_eq!(
            ime_marked_display_range(&text, Some(4..6), true),
            Some(4 * mask_len..6 * mask_len)
        );

        let display_text = MASK_CHAR.to_string().repeat(text.chars().count());
        let runs = split_run_for_ime_underline(
            TextStyle::default().to_run(display_text.len()),
            0..display_text.len(),
            ime_marked_display_range(&text, Some(4..6), true),
            Some(underline),
        );

        let mut offset = 0;
        for run in &runs {
            assert!(display_text.is_char_boundary(offset));
            offset += run.len;
        }
        assert_eq!(offset, display_text.len());
    }

    #[test]
    fn test_placeholder_line_runs() {
        let run = TextRun {
            len: 0,
            font: gpui::font(".SystemUIFont"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs = vec![
            TextRun {
                len: 2,
                ..run.clone()
            },
            TextRun {
                len: 2,
                ..run.clone()
            },
            TextRun { len: 1, ..run },
        ];

        let placeholder_runs = placeholder_line_runs("ab\n\nc", &runs);

        let lines = placeholder_runs
            .iter()
            .map(|(line, _)| *line)
            .collect::<Vec<_>>();
        assert_eq!(lines, vec!["ab", "", "c"]);

        let run_lengths = placeholder_runs
            .iter()
            .map(|(_, line_runs)| line_runs.iter().map(|run| run.len).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        assert_eq!(run_lengths, vec![vec![2], vec![], vec![1]]);
    }

    #[test]
    fn test_align_runs_to_char_boundaries() {
        let run = TextRun {
            len: 0,
            font: gpui::font(".SystemUIFont"),
            color: gpui::blue(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = |lens: &[usize]| {
            lens.iter()
                .map(|&len| TextRun { len, ..run.clone() })
                .collect::<Vec<_>>()
        };
        let lens = |runs: &[TextRun]| runs.iter().map(|run| run.len).collect::<Vec<_>>();

        // "你好，世界" is 15 bytes; boundaries at 0, 3, 6, 9, 12, 15.
        let text = "你好，世界";

        // Aligned runs pass through untouched.
        assert_eq!(align_runs_to_char_boundaries(text, &runs(&[3, 12])), None);

        // A mid-char boundary (4) snaps up to the next boundary (6).
        let aligned = align_runs_to_char_boundaries(text, &runs(&[4, 11])).unwrap();
        assert_eq!(lens(&aligned), vec![6, 9]);

        // Several boundaries inside the same char collapse into one run.
        let aligned = align_runs_to_char_boundaries(text, &runs(&[1, 1, 13])).unwrap();
        assert_eq!(lens(&aligned), vec![3, 12]);

        // Overshooting runs are capped at the text length.
        let aligned = align_runs_to_char_boundaries(text, &runs(&[3, 20])).unwrap();
        assert_eq!(lens(&aligned), vec![3, 12]);

        // Undershooting runs keep the shortfall (the tail is left unshaped,
        // matching `runs_for_range` clipping).
        assert_eq!(align_runs_to_char_boundaries(text, &runs(&[3, 3])), None);
    }

    #[test]
    fn test_clip_styles_to_ranges() {
        let style = HighlightStyle::default();
        let styles = vec![(0..4, style), (4..10, style), (12..20, style)];

        // Ranges with a gap (a folded region) drop the gap coverage and split
        // styles that span a range edge.
        let clipped = clip_styles_to_ranges(styles.clone(), &[2..6, 14..18]);
        assert_eq!(
            clipped
                .iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            vec![2..4, 4..6, 14..18]
        );

        // Styles fully inside the ranges are unchanged.
        let clipped = clip_styles_to_ranges(styles.clone(), &[0..20]);
        assert_eq!(
            clipped
                .iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            vec![0..4, 4..10, 12..20]
        );

        // A single style spanning several ranges splits into one piece per range.
        let clipped = clip_styles_to_ranges(vec![(0..30, style)], &[5..10, 20..25]);
        assert_eq!(
            clipped
                .iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            vec![5..10, 20..25]
        );

        assert!(clip_styles_to_ranges(styles, &[]).is_empty());
    }

    #[test]
    fn test_split_runs_by_bg_segments() {
        let run = TextRun {
            len: 0,
            font: gpui::font(".SystemUIFont"),
            color: gpui::blue(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs = vec![
            TextRun {
                len: 5,
                ..run.clone()
            },
            TextRun {
                len: 7,
                ..run.clone()
            },
            TextRun {
                len: 24,
                ..run.clone()
            },
        ];

        let bg_segments = vec![(8..12, gpui::red()), (12..18, gpui::blue())];
        let result = split_runs_by_bg_segments(5, &runs, &bg_segments);
        assert_eq!(
            result.iter().map(|run| run.len).collect::<Vec<_>>(),
            vec![3, 2, 2, 5, 1, 23]
        );
        assert_eq!(result[0].color, gpui::blue());
        assert_eq!(result[1].color, gpui::black());
        assert_eq!(result[2].color, gpui::black());
        assert_eq!(result[3].color, gpui::black());
        assert_eq!(result[4].color, gpui::black());
        assert_eq!(result[5].color, gpui::blue());
    }

    #[test]
    fn test_empty_bottom_height_outside_code_editor() {
        // Single-line / plain-text / auto-grow modes never reserve empty
        // bottom space, regardless of any override.
        for override_rows in [None, Some(0), Some(3), Some(99)] {
            assert_eq!(
                empty_bottom_height(false, override_rows, px(800.), px(20.)),
                px(0.),
            );
        }
    }

    #[test]
    fn test_empty_bottom_height_code_editor_default() {
        // `None`: roughly half the viewport, floored at
        // `BOTTOM_MARGIN_ROWS * line_height` so the empty area never
        // collapses to "less than a few lines" on tiny viewports.
        let line_height = px(20.);

        // Viewport much taller than the floor → half-viewport wins.
        assert_eq!(
            empty_bottom_height(true, None, px(800.), line_height),
            px(400.),
        );

        // Viewport shorter than 2 × floor → floor wins.
        let floor = BOTTOM_MARGIN_ROWS * line_height;
        assert_eq!(empty_bottom_height(true, None, px(40.), line_height), floor);
    }

    #[test]
    fn test_empty_bottom_height_explicit_row_count() {
        // `Some(n)`: exactly `n` line-heights. Caller fully controls
        // the trailing empty space; viewport size doesn't amplify it.
        let line_height = px(20.);

        for rows in [0_usize, 1, 3, 8, 64] {
            let expected = rows as f32 * line_height;
            assert_eq!(
                empty_bottom_height(true, Some(rows), px(800.), line_height),
                expected,
            );
            // Tiny viewport: still exactly `n × line_height`, no floor
            // applied when caller supplied an explicit count.
            assert_eq!(
                empty_bottom_height(true, Some(rows), px(20.), line_height),
                expected,
            );
        }
    }

    #[test]
    fn row_reveal_contains_the_whole_row_and_has_a_stable_offset() {
        let line_height = px(20.);
        let row_top = px(1000.);
        for viewport_height in [px(20.), px(30.), px(600.)] {
            for auto_grow in [false, true] {
                for surrounding in [None, Some(0), Some(50)] {
                    let padding = cursor_surrounding_padding(
                        auto_grow,
                        surrounding,
                        viewport_visible_lines(viewport_height, line_height),
                        line_height,
                    );
                    for previous in [px(-1500.), px(-1000.), px(0.)] {
                        let offset = reveal_row(
                            previous,
                            row_top,
                            line_height,
                            viewport_height,
                            px(0.),
                            padding,
                            px(0.),
                        );
                        assert!(row_top + offset >= px(0.));
                        assert!(row_top + offset + line_height <= viewport_height);
                        assert_eq!(
                            reveal_row(
                                offset,
                                row_top,
                                line_height,
                                viewport_height,
                                px(0.),
                                padding,
                                px(0.),
                            ),
                            offset,
                            "unchanged caret must not oscillate",
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn undersized_row_reveal_aligns_the_start_without_oscillating() {
        let offset = reveal_row(px(0.), px(80.), px(20.), px(10.), px(0.), px(60.), px(0.));
        assert_eq!(px(80.) + offset, px(0.));
        assert_eq!(
            reveal_row(offset, px(80.), px(20.), px(10.), px(0.), px(60.), px(0.)),
            offset
        );
    }

    #[test]
    fn reveal_row_clears_floating_top_inset_and_clamps_row_zero() {
        let line_height = px(20.);
        let top_inset = px(49.);
        let edge_padding = px(10.);

        // Row obscured by the floating bar scrolls down into top_inset + >= 2 lines clearance.
        let obscured = reveal_row(
            px(-20.),
            px(40.),
            line_height,
            px(400.),
            top_inset,
            edge_padding,
            top_inset,
        );
        assert_eq!(obscured, px(49.));
        assert!(px(40.) + obscured >= top_inset + line_height * 2.);
        assert_eq!(
            reveal_row(
                obscured,
                px(40.),
                line_height,
                px(400.),
                top_inset,
                edge_padding,
                top_inset,
            ),
            obscured,
        );

        // Row 0 clamps to max_scroll_y (top_inset) so it sits flush below the bar.
        let row_zero = reveal_row(
            px(0.),
            px(0.),
            line_height,
            px(400.),
            top_inset,
            edge_padding,
            top_inset,
        );
        assert_eq!(row_zero, top_inset);
        assert_eq!(px(0.) + row_zero, top_inset);

        // Revealing a row below the viewport never tucks its top beneath the bar.
        let below = reveal_row(
            px(0.),
            px(500.),
            line_height,
            px(120.),
            top_inset,
            edge_padding,
            top_inset,
        );
        assert!(px(500.) + below >= top_inset);
        assert!(px(500.) + below + line_height <= px(120.));
        assert_eq!(
            reveal_row(
                below,
                px(500.),
                line_height,
                px(120.),
                top_inset,
                edge_padding,
                top_inset,
            ),
            below,
        );
    }

    #[gpui::test]
    fn render_whitespace_modes_filter_spaces_tabs_inlays_and_selections(cx: &mut TestAppContext) {
        let text = "  a b  c\td \n   \nhello world ";
        let (editor, window) = decoration_editor(cx, text, true);

        let counts = |mode: RenderWhitespace,
                      selection: Option<Range<usize>>,
                      with_inlay: bool,
                      window: &gpui::WindowHandle<DecorationHarness>,
                      cx: &mut TestAppContext|
         -> Vec<(usize, usize)> {
            window
                .update(cx, |_, window, cx| {
                    editor.update(cx, |state, cx| {
                        state.set_render_whitespace(mode, window, cx);
                        if with_inlay {
                            state.set_inlay_hints(
                                vec![crate::input::InlayHint {
                                    offset: 3,
                                    label: ": int ".into(),
                                }],
                                cx,
                            );
                        } else {
                            state.set_inlay_hints(Vec::new(), cx);
                        }
                        if let Some(sel) = selection.clone() {
                            state.set_selection(sel.start, sel.end);
                        } else {
                            state.set_selection(0, 0);
                        }
                    });
                    window.draw(cx).clear(cx);
                })
                .unwrap();

            editor.read_with(cx, |state, _| {
                state
                    .last_layout
                    .as_ref()
                    .unwrap()
                    .lines
                    .iter()
                    .map(|line| {
                        let spaces = line
                            .whitespace_chars
                            .iter()
                            .filter(|(_, _, is_tab)| !*is_tab)
                            .count();
                        let tabs = line
                            .whitespace_chars
                            .iter()
                            .filter(|(_, _, is_tab)| *is_tab)
                            .count();
                        (spaces, tabs)
                    })
                    .collect()
            })
        };

        // Line 0: "  a b  c\td " -> 2 leading, 1 single inner, 2 multi inner, 1 tab, 1 trailing = (6 spaces, 1 tab)
        // Line 1: "   " -> (3 spaces, 0 tabs)
        // Line 2: "hello world " -> 1 inner, 1 trailing = (2 spaces, 0 tabs)
        assert_eq!(
            counts(RenderWhitespace::None, None, false, &window, cx),
            vec![(0, 0), (0, 0), (0, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::All, None, false, &window, cx),
            vec![(6, 1), (3, 0), (2, 0)]
        );
        // Trailing: line 0 has 1 trailing space; line 1 is all whitespace (3); line 2 has 1 trailing space.
        assert_eq!(
            counts(RenderWhitespace::Trailing, None, false, &window, cx),
            vec![(1, 0), (3, 0), (1, 0)]
        );
        // Boundary: line 0 skips only the single inner space between `a` and `b` -> 5 spaces, 1 tab;
        // line 1 has all 3; line 2 skips `hello world`'s single inner space -> 1 trailing space.
        assert_eq!(
            counts(RenderWhitespace::Boundary, None, false, &window, cx),
            vec![(5, 1), (3, 0), (1, 0)]
        );
        // Selection: select "b  c\t" (bytes 4..9) -> 2 spaces + 1 tab on line 0, 0 elsewhere.
        assert_eq!(
            counts(RenderWhitespace::Selection, Some(4..9), false, &window, cx),
            vec![(2, 1), (0, 0), (0, 0)]
        );
        // Inlay hints: an inlay with spaces at offset 3 must never render whitespace markers inside the inlay text,
        // and selection offset mapping must still align with source bytes 4..9.
        assert_eq!(
            counts(RenderWhitespace::All, None, true, &window, cx),
            vec![(6, 1), (3, 0), (2, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::Selection, Some(4..9), true, &window, cx),
            vec![(2, 1), (0, 0), (0, 0)]
        );
    }
}
