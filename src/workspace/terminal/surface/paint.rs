use std::{collections::HashMap, ops::Range};

use gpui::*;
use gpui_component::ActiveTheme;

use crate::terminal::{Cell, Rgb};

use super::{Geometry, Session};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Appearance {
    pub(super) foreground: Rgb,
    pub(super) background: Rgb,
    pub(super) ansi: [Rgb; 16],
    pub(super) dark: bool,
}

impl Appearance {
    pub(super) fn new(dark: bool) -> Self {
        let (foreground, background, ansi) = if dark {
            (
                0xd9dee8,
                0x17191f,
                [
                    0x7e899b, 0xe68a8c, 0x9ac78d, 0xd7b978, 0x8fb2e2, 0xbd9fd7, 0x86c5cc, 0xc4cad5,
                    0x969fac, 0xf1a2a3, 0xb0d8a2, 0xe5cb92, 0xa5c6ef, 0xd1b4e6, 0x9dd8de, 0xe3e7ee,
                ],
            )
        } else {
            (
                0x303540,
                0xffffff,
                [
                    0x252a34, 0xb43b43, 0x28734a, 0x875f20, 0x3566b8, 0x8955a2, 0x227681, 0x596273,
                    0x676f7d, 0xc43943, 0x278047, 0x94651b, 0x386bc4, 0x9553af, 0x247985, 0x384150,
                ],
            )
        };
        Self {
            foreground: foreground.into(),
            background: background.into(),
            ansi: ansi.map(Rgb::from),
            dark,
        }
    }

    fn selection(self, focused: bool) -> (Rgb, Rgb) {
        match (self.dark, focused) {
            (true, true) => (0xe3e7ee.into(), 0x35465e.into()),
            (true, false) => (0xe3e7ee.into(), 0x303943.into()),
            (false, true) => (0x252a34.into(), 0xdce5f5.into()),
            (false, false) => (0x252a34.into(), 0xe8ebf0.into()),
        }
    }
}

impl Session {
    pub(super) fn paint_grid(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = window.is_window_active() && self.focus.is_focused(window);
        let handles_text = focused
            && matches!(
                self.status,
                super::Status::Starting | super::Status::Running
            );
        let ime_bounds = if handles_text {
            window.handle_input(
                &self.focus,
                ElementInputHandler::new(bounds, cx.entity()),
                cx,
            );
            self.ime_bounds()
        } else {
            None
        };
        if self.ime_anchor != ime_bounds {
            self.ime_anchor = ime_bounds;
            if ime_bounds.is_some() {
                window.invalidate_character_coordinates();
            }
        }
        let Some(appearance) = self.appearance else {
            return;
        };
        let geometry = self.geometry;
        if geometry.rows == 0 {
            return;
        }
        let frame = &self.frame;
        let (base, font_size) = Self::grid_font(window);
        let font_features = window.text_style().font_features;
        let ligatures = font_features.is_calt_enabled() == Some(true);
        let mut wide_font = base.clone();
        // Wide text uses the font's contextual forms even with code ligatures off.
        wide_font.features = if ligatures {
            font_features.clone()
        } else {
            FontFeatures(vec![("calt".into(), 1), ("liga".into(), 0), ("clig".into(), 0)].into())
        };
        let physical_scale = window.scale_factor();
        let font_id = window.text_system().resolve_font(&base);
        let ascent = window.text_system().ascent(font_id, font_size);
        let descent = window.text_system().descent(font_id, font_size).abs();
        let baseline = (geometry.cell.height + ascent - descent) / 2.;
        let underline_offset = underline_y_offset(geometry.cell.height, ascent, descent);
        let blink_visible = (self.blink.elapsed().as_millis() / 600).is_multiple_of(2);
        let visible_cursor = frame.cursor.filter(|cursor| cursor.visible);
        let cursor = visible_cursor
            .filter(|cursor| !focused || !cursor.blinking || blink_visible || self.composing());
        if focused && visible_cursor.is_some_and(|cursor| cursor.blinking) {
            self.schedule_blink(cx);
        }
        if self.dragging_selection
            && self
                .emulator
                .as_ref()
                .is_some_and(|e| e.selection_autoscroll())
        {
            self.schedule_autoscroll(cx);
        }
        let frame = &self.frame;
        let hovered_link = self.hovered_link(window.modifiers(), cx);
        let link_color = cx.theme().link;
        let search_color = cx.theme().accent;
        let (selection_fg, selection_bg) = appearance.selection(focused);
        if frame.background != appearance.background {
            window.paint_quad(fill(bounds, rgb(frame.background.hex())));
        }
        let mut contrast_cache = HashMap::new();
        let mut shaped_cells = HashMap::new();
        let mut underlines = Vec::new();
        let mut highlights = Vec::new();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for (y, row) in frame.rows.iter().enumerate() {
                highlights.resize(row.len(), 0);
                self.find.matches.highlight_row(frame, y, &mut highlights);
                let mut background_run: Option<(usize, usize, Rgb)> = None;
                let block_column = visible_cursor
                    .filter(|cursor| focused && cursor.y == y && cursor.style == 1)
                    .map(|cursor| cursor.x);
                let mut painted_until = 0;
                let mut shaped_until = 0;
                for (x, (cell, text)) in row.iter().enumerate() {
                    if x < painted_until || cell.width == 0 {
                        continue;
                    }
                    let cells = usize::from(cell.width);
                    let underline_style = cell.underline_style();
                    let mut fg = cell.foreground;
                    let mut bg = cell.background;
                    if cell.flags & Cell::INVERSE != 0 {
                        (fg, bg) = (bg, fg);
                    }
                    let highlight = highlights[x];
                    if cell.selected {
                        (fg, bg) = (selection_fg, selection_bg);
                    } else if highlight != 0 {
                        let opacity = if highlight == 2 { 0.48 } else { 0.22 };
                        let color =
                            Rgba::from(rgb(bg.hex())).blend(search_color.opacity(opacity).into());
                        bg = Rgb::from(u32::from(color) >> 8);
                    }
                    let block_cursor = cursor.filter(|cursor| {
                        focused && cursor.x == x && cursor.y == y && cursor.style == 1
                    });
                    if let Some(cursor) = block_cursor {
                        (fg, bg) = (frame.background, cursor.color);
                    }
                    let width = geometry.cell.width * cells as f32;
                    let origin = geometry.origin(x, y);
                    let cell_bounds = Bounds::new(origin, size(width, geometry.cell.height));
                    let paint_bg = bg != frame.background;
                    if let Some((start, end, color)) = background_run
                        && (end != x || color != bg || !paint_bg)
                    {
                        let bounds = Bounds::new(
                            geometry.origin(start, y),
                            size(
                                geometry.cell.width * (end - start) as f32,
                                geometry.cell.height,
                            ),
                        );
                        window.paint_quad(fill(bounds, rgb(color.hex())));
                        background_run = None;
                    }
                    if paint_bg {
                        // Paint this cell before its glyph. Blank backgrounds can be combined.
                        if text.is_empty() && underline_style == 0 && cell.flags & Cell::STRIKE == 0
                        {
                            let start = background_run.map_or(x, |(start, _, _)| start);
                            background_run = Some((start, x + cells, bg));
                            continue;
                        }
                        if let Some((start, end, color)) = background_run.take() {
                            let bounds = Bounds::new(
                                geometry.origin(start, y),
                                size(
                                    geometry.cell.width * (end - start) as f32,
                                    geometry.cell.height,
                                ),
                            );
                            window.paint_quad(fill(bounds, rgb(color.hex())));
                        }
                        window.paint_quad(fill(cell_bounds, rgb(bg.hex())));
                    }
                    if cell.flags & Cell::INVISIBLE != 0
                        || (text.is_empty()
                            && underline_style == 0
                            && cell.flags & Cell::STRIKE == 0)
                    {
                        continue;
                    }
                    let faint =
                        cell.flags & Cell::FAINT != 0 && !cell.selected && block_cursor.is_none();
                    let graphic = text.chars().all(is_grid_graphic);
                    if !graphic && block_cursor.is_none() {
                        fg = *contrast_cache
                            .entry((fg, bg, faint))
                            .or_insert_with(|| readable(fg, bg, faint));
                    }
                    let underline = (underline_style != 0).then(|| {
                        let color = if cell.has_underline {
                            cell.underline
                        } else {
                            fg
                        };
                        UnderlineStyle {
                            thickness: px(1.),
                            color: Some(rgb(color.hex()).into()),
                            wavy: underline_style == 3,
                            ..Default::default()
                        }
                    });
                    let faint_weight = faint && physical_scale >= 2.;
                    let cell_font = if cells > 1 { &wide_font } else { &base };
                    if (ligatures || cells > 1) && x >= shaped_until && block_column != Some(x) {
                        let count = row[x..]
                            .chunks_exact(cells)
                            .enumerate()
                            .take_while(|(offset, columns)| {
                                let (next, text) = &columns[0];
                                next == cell
                                    && highlights[x + offset * cells] == highlight
                                    && block_column != Some(x + offset * cells)
                                    && run_character(text)
                            })
                            .count();
                        shaped_until = x + count * cells;
                        if count > 1 {
                            let text: SharedString = row[x..shaped_until]
                                .iter()
                                .step_by(cells)
                                .map(|(_, text)| text.as_str())
                                .collect::<String>()
                                .into();
                            let mut run = text_run(cell_font, *cell, fg, faint_weight, text.len());
                            if cells == 1 {
                                run.font.features = font_features.clone();
                            }
                            let line =
                                window
                                    .text_system()
                                    .shape_line(text, font_size, &[run], None);
                            if let Some(segments) =
                                grid_segments(&line.text, &line, geometry.cell.width, cells)
                            {
                                if paint_bg {
                                    window.paint_quad(fill(
                                        grid_bounds(geometry, x + cells, shaped_until, y),
                                        rgb(bg.hex()),
                                    ));
                                }
                                // Contextual substitutes can draw across neighboring cells,
                                // even when the shaper gives each glyph its own cluster.
                                let bounds = grid_bounds(geometry, x, shaped_until, y);
                                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                                    let height = geometry.cell.height;
                                    if segments.len() == 1 {
                                        paint_grid_line(
                                            &line,
                                            bounds.origin,
                                            height,
                                            baseline,
                                            window,
                                            cx,
                                        );
                                        return;
                                    }
                                    let mut cursor = line.cursor();
                                    let mut start = x;
                                    for (byte, column) in segments {
                                        paint_grid_line(
                                            &cursor.take_until(byte),
                                            geometry.origin(start, y),
                                            height,
                                            baseline,
                                            window,
                                            cx,
                                        );
                                        start = x + column;
                                    }
                                });
                                extend_underline(&mut underlines, x..shaped_until, underline);
                                painted_until = shaped_until;
                                continue;
                            }
                        }
                    }
                    extend_underline(&mut underlines, x..x + cells, underline);
                    if text.is_empty() && cell.flags & Cell::STRIKE == 0 {
                        continue;
                    }
                    let text = if text.is_empty() { " " } else { text.as_str() };
                    let line = shaped_cells
                        .entry((text, *cell, fg, faint))
                        .or_insert_with(|| {
                            window.text_system().shape_line(
                                SharedString::from(text.to_owned()),
                                font_size,
                                &[text_run(cell_font, *cell, fg, faint_weight, text.len())],
                                None,
                            )
                        });
                    window.with_content_mask(
                        Some(ContentMask {
                            bounds: cell_bounds,
                        }),
                        |window| {
                            paint_grid_line(
                                line,
                                origin,
                                geometry.cell.height,
                                baseline,
                                window,
                                cx,
                            );
                        },
                    );
                }
                if let Some((start, end, color)) = background_run {
                    let bounds = Bounds::new(
                        geometry.origin(start, y),
                        size(
                            geometry.cell.width * (end - start) as f32,
                            geometry.cell.height,
                        ),
                    );
                    window.paint_quad(fill(bounds, rgb(color.hex())));
                }
                let hovered_columns = hovered_link.and_then(|link| link.columns(y, row.len()));
                let mut paint_underline = |columns, style| {
                    paint_grid_underline(geometry, y, columns, underline_offset, style, window);
                };
                for (columns, style) in underlines.drain(..) {
                    if let Some(hovered) = &hovered_columns {
                        paint_underline(columns.start..columns.end.min(hovered.start), style);
                        paint_underline(columns.start.max(hovered.end)..columns.end, style);
                    } else {
                        paint_underline(columns, style);
                    }
                }
                if let Some(columns) = hovered_columns {
                    paint_underline(
                        columns,
                        UnderlineStyle {
                            thickness: px(1.),
                            color: Some(link_color),
                            ..Default::default()
                        },
                    );
                }
            }
            if let Some(cursor) = cursor {
                let origin = geometry.origin(cursor.x, cursor.y);
                let wide = frame
                    .rows
                    .get(cursor.y)
                    .and_then(|row| row.get(cursor.x))
                    .map_or(1., |(cell, _)| cell.width.max(1) as f32);
                let cursor_bounds = Bounds::new(
                    origin,
                    size(geometry.cell.width * wide, geometry.cell.height),
                );
                let color = rgb(cursor.color.hex());
                if !focused || cursor.style == 3 {
                    window.paint_quad(outline(cursor_bounds, color, BorderStyle::default()));
                } else if cursor.style == 0 {
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(1.), geometry.cell.height)),
                        color,
                    ));
                } else if cursor.style == 2 {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(origin.x, cursor_bounds.bottom() - px(1.)),
                            size(cursor_bounds.size.width, px(1.)),
                        ),
                        color,
                    ));
                }
            }
            if let Some(anchor) = ime_bounds.filter(|_| self.composing()) {
                let text = SharedString::from(self.marked.clone());
                let run = TextRun {
                    len: text.len(),
                    font: base,
                    color: rgb(frame.foreground.hex()).into(),
                    background_color: Some(rgb(selection_bg.hex()).into()),
                    underline: Some(UnderlineStyle {
                        thickness: px(1.),
                        color: None,
                        wavy: false,
                        pattern: Default::default(),
                    }),
                    strikethrough: None,
                };
                let preedit = window
                    .text_system()
                    .shape_line(text, font_size, &[run], None);
                _ = preedit.paint(
                    anchor.origin,
                    geometry.cell.height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        });
    }

    fn schedule_blink(&mut self, cx: &Context<Self>) {
        if self.blink_task.is_some() {
            return;
        }
        let delay = 600 - self.blink.elapsed().as_millis() % 600;
        self.blink_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay as u64))
                .await;
            _ = view.update(cx, |this, cx| {
                this.blink_task = None;
                cx.notify();
            });
        }));
    }

    fn schedule_autoscroll(&mut self, cx: &Context<Self>) {
        if self.selection_task.is_some() {
            return;
        }
        self.selection_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(35))
                .await;
            _ = view.update(cx, |this, cx| {
                this.selection_task = None;
                if this.dragging_selection {
                    this.select(
                        crate::terminal::SelectionAction::AutoScroll,
                        this.selection_pointer,
                        0,
                        cx,
                    );
                }
            });
        }));
    }
}

fn extend_underline(
    underlines: &mut Vec<(Range<usize>, UnderlineStyle)>,
    columns: Range<usize>,
    style: Option<UnderlineStyle>,
) {
    let Some(style) = style else {
        return;
    };
    if let Some((previous, previous_style)) = underlines.last_mut()
        && previous.end == columns.start
        && *previous_style == style
    {
        previous.end = columns.end;
    } else {
        underlines.push((columns, style));
    }
}

fn paint_grid_underline(
    geometry: Geometry,
    row: usize,
    columns: Range<usize>,
    offset: Pixels,
    style: UnderlineStyle,
    window: &mut Window,
) {
    if columns.is_empty() {
        return;
    }
    // Snap shared column edges before computing the width so adjacent strokes meet.
    let start = geometry.origin(columns.start, row);
    let left = window.pixel_snap(start.x);
    let right = window.pixel_snap(geometry.origin(columns.end, row).x);
    let thickness = window
        .pixel_snap(style.thickness)
        .max(px(1. / window.scale_factor()));
    // The curl is three stroke widths tall. Center it on the straight underline.
    let wave = if style.wavy { thickness } else { px(0.) };
    let top = window.pixel_snap(start.y);
    let bottom = window.pixel_snap(geometry.origin(columns.start, row + 1).y);
    let y = (window.pixel_snap(start.y + offset) - wave)
        .min(bottom - thickness - wave * 2.)
        .max(top);
    window.paint_underline(point(left, y), right - left, &style);
}

fn text_run(base: &Font, cell: Cell, fg: Rgb, faint_weight: bool, len: usize) -> TextRun {
    let mut font = base.clone();
    font.weight = match (cell.flags & Cell::BOLD != 0, faint_weight) {
        (true, _) => FontWeight::SEMIBOLD,
        (false, true) => FontWeight::LIGHT,
        (false, false) => FontWeight::NORMAL,
    };
    if cell.flags & Cell::ITALIC != 0 {
        font.style = FontStyle::Italic;
    }
    let fg = rgb(fg.hex()).into();
    TextRun {
        len,
        font,
        color: fg,
        background_color: None,
        underline: None,
        strikethrough: (cell.flags & Cell::STRIKE != 0).then_some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(fg),
        }),
    }
}

fn is_grid_graphic(ch: char) -> bool {
    ch.is_whitespace() || ('\u{2500}'..='\u{259f}').contains(&ch)
}

fn run_character(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|ch| !is_grid_graphic(ch) && !ch.is_control() && chars.next().is_none())
}

fn grid_segments(
    text: &str,
    layout: &LineLayout,
    cell_width: Pixels,
    columns_per_char: usize,
) -> Option<Vec<(usize, usize)>> {
    let mut glyphs = layout.runs.iter().flat_map(|run| run.glyphs.iter());
    if glyphs.next()?.index != 0 {
        return None;
    }
    // Each cluster starts at a terminal column and can occupy several columns.
    // Keep the per-cell renderer for bidirectional or otherwise reordered glyphs.
    let mut columns = text
        .char_indices()
        .enumerate()
        .skip(1)
        .map(|(index, (byte, _))| (index * columns_per_char, byte));
    let mut segments = Vec::new();
    let mut previous = 0;
    let mut start_column = 0;
    let mut start_x = px(0.);
    for glyph in glyphs {
        if glyph.index == previous {
            continue;
        }
        let (column, _) = columns
            .find(|&(_, byte)| byte >= glyph.index)
            .filter(|&(_, byte)| byte == glyph.index)?;
        let grid_x = cell_width * (column - start_column) as f32;
        // Keep clusters together when advances already match the grid.
        if (glyph.position.x - start_x - grid_x).abs() > px(0.001) {
            segments.push((glyph.index, column));
            start_column = column;
            start_x = glyph.position.x;
        }
        previous = glyph.index;
    }
    segments.push((text.len(), text.chars().count() * columns_per_char));
    Some(segments)
}

fn grid_bounds(geometry: Geometry, start: usize, end: usize, row: usize) -> Bounds<Pixels> {
    Bounds::new(
        geometry.origin(start, row),
        size(
            geometry.cell.width * (end - start) as f32,
            geometry.cell.height,
        ),
    )
}

fn paint_grid_line(
    line: &ShapedLine,
    origin: Point<Pixels>,
    line_height: Pixels,
    baseline: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let natural_baseline = (line_height + line.ascent - line.descent) / 2.;
    let draw_at = origin + point(px(0.), baseline - natural_baseline);
    _ = line.paint(draw_at, line_height, TextAlign::Left, None, window, cx);
}

fn readable(fg: Rgb, bg: Rgb, faint: bool) -> Rgb {
    let start = if faint { 128 } else { 256 };
    for step in start..=256 {
        let color = mix(fg, bg, step);
        if contrast(color, bg) >= 4.5 {
            return color;
        }
    }
    let black = Rgb(0, 0, 0);
    let white = Rgb(255, 255, 255);
    let target = if contrast(black, bg) > contrast(white, bg) {
        black
    } else {
        white
    };
    for step in 1..=256 {
        let color = mix(target, fg, step);
        if contrast(color, bg) >= 4.5 {
            return color;
        }
    }
    target
}

fn mix(fg: Rgb, bg: Rgb, alpha: u32) -> Rgb {
    let channel =
        |a: u8, b: u8| ((u32::from(a) * alpha + u32::from(b) * (256 - alpha) + 128) / 256) as u8;
    Rgb(
        channel(fg.0, bg.0),
        channel(fg.1, bg.1),
        channel(fg.2, bg.2),
    )
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let luminance = |rgb: Rgb| {
        let linear = |channel: u8| {
            let channel = f32::from(channel) / 255.;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb.0) + 0.7152 * linear(rgb.1) + 0.0722 * linear(rgb.2)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use gpui::{
        FontId, FontStyle, FontWeight, GlyphId, LineLayout, ShapedGlyph, ShapedRun, font, point, px,
    };

    use super::{Cell, Rgb, grid_segments, text_run};

    #[test]
    fn terminal_bold_uses_semibold_with_or_without_faint() {
        for faint in [false, true] {
            let cell = Cell {
                flags: Cell::BOLD | Cell::ITALIC,
                ..Cell::default()
            };
            let run = text_run(&font("monospace"), cell, Rgb(0, 0, 0), faint, 1);
            assert_eq!(run.font.weight, FontWeight::SEMIBOLD);
            assert_eq!(run.font.style, FontStyle::Italic);
        }
    }

    #[test]
    fn terminal_shaping_keeps_the_original_columns() {
        let layout = |glyphs: &[(usize, f32)]| LineLayout {
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: glyphs
                    .iter()
                    .map(|&(index, x)| ShapedGlyph {
                        id: GlyphId(0),
                        position: point(px(x), px(0.)),
                        index,
                        is_emoji: false,
                    })
                    .collect(),
            }],
            ..LineLayout::default()
        };
        let text = "é=>x";
        let width = px(8.);
        assert_eq!(
            grid_segments(text, &layout(&[(0, 0.), (2, 8.), (4, 24.)]), width, 1),
            Some(vec![(5, 4)]),
        );
        assert_eq!(
            grid_segments(
                text,
                &layout(&[(0, 0.), (2, 8.), (2, 12.), (4, 20.)]),
                width,
                1,
            ),
            Some(vec![(4, 3), (5, 4)]),
        );
        assert_eq!(
            grid_segments(text, &layout(&[(0, 0.), (4, 8.), (2, 16.)]), width, 1),
            None
        );
        assert_eq!(
            grid_segments(text, &layout(&[(0, 0.), (1, 8.)]), width, 1),
            None
        );
        assert_eq!(
            grid_segments("（中）", &layout(&[(0, 0.), (3, 13.), (6, 26.)]), width, 2),
            Some(vec![(3, 2), (6, 4), (9, 6)]),
        );
    }
}
