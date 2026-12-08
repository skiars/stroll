use gpui::{App, HighlightStyle, Pixels, Point, ShapedLine, Size, Window, point, px, size};

use super::{
    EditorState, RopeExt as _,
    element::{align_runs_to_char_boundaries, combine_highlights},
    tab_stops::{expand_tabs, expand_tabs_from, tab_stop_width},
};

const PADDING: Pixels = px(16.);
const NUMBER_GAP: Pixels = px(12.);
const MAX_SHAPED_BYTES: usize = 256 * 1024;

#[doc(hidden)]
pub struct CodeSelectionLayout {
    pub size: Size<Pixels>,
    pub line_height: Pixels,
    pub lines: Vec<(Point<Pixels>, ShapedLine)>,
}

impl EditorState {
    #[doc(hidden)]
    pub fn can_capture_code_selection(&self) -> bool {
        self.last_layout.is_some()
            && !self.is_composing()
            && (self.selection_endpoints().any(|(start, end)| start != end)
                || self
                    .modal_block
                    .as_ref()
                    .is_some_and(|block| block.rows.iter().any(|(_, (left, right))| left < right)))
    }

    /// Lay out the selected source text without changing the live editor or its scroll position.
    #[doc(hidden)]
    pub fn code_selection_layout(
        &self,
        window: &Window,
        cx: &App,
        max_extent: Pixels,
    ) -> Option<CodeSelectionLayout> {
        if !self.can_capture_code_selection() {
            return None;
        }
        let layout = self.last_layout.as_ref()?;
        let text = self.text();
        let style = &layout.text_style;
        let font_size = style.font_size.to_pixels(window.rem_size());
        let tab = tab_stop_width(
            window.text_system(),
            &style.font(),
            font_size,
            self.tab_width(),
        );
        let max_rows =
            (f32::from(max_extent - PADDING * 2.) / f32::from(layout.line_height)) as usize;
        let mut selected_rows = Vec::new();
        if let Some(block) = &self.modal_block {
            if block.rows.len() > max_rows {
                return None;
            }
            selected_rows.extend(
                block
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(index, (range, offsets))| {
                        (block.first_row + index, range.clone(), *offsets)
                    }),
            );
        } else {
            let mut selections = self
                .selection_endpoints()
                .filter_map(|(a, b)| (a != b).then(|| a.min(b)..a.max(b)))
                .collect::<Vec<_>>();
            selections.sort_unstable_by_key(|range| range.start);
            for range in selections {
                let first = text.offset_to_point(range.start).row;
                let last = text.offset_to_point(range.end - 1).row;
                if last - first + 1 > max_rows.saturating_sub(selected_rows.len()) {
                    return None;
                }
                for row in first..=last {
                    let start = text.line_start_offset(row).max(range.start);
                    let end = text.line_end_offset(row).min(range.end).max(start);
                    selected_rows.push((row, start..end, (0., 0.)));
                }
            }
        }
        if selected_rows
            .iter()
            .map(|(_, range, _)| range.len())
            .sum::<usize>()
            > MAX_SHAPED_BYTES
        {
            return None;
        }

        let mut rows = Vec::new();
        let mut text_width = px(0.);
        let mut number_width = px(0.);
        let mut number_style = style.clone();
        number_style.color = self.editor_style.muted_foreground;
        for (row, selection, (leading, trailing)) in selected_rows {
            let start = text.line_start_offset(row);
            let mut end = text.line_end_offset(row);
            if text.char_at(end) == Some('\n') && text.char_at(end.saturating_sub(1)) == Some('\r')
            {
                end -= 1;
            }
            let selection = selection.start.min(end)..selection.end.min(end);
            let spans =
                self.file_highlight_styles(&selection, self.editor_style.highlight_styles.as_ref());
            let mut number = self.mode.line_number().then(|| {
                let number = (row + 1).to_string();
                let run = number_style.to_run(number.len());
                let shaped =
                    window
                        .text_system()
                        .shape_line(number.into(), font_size, &[run], None);
                number_width = number_width.max(shaped.width);
                shaped
            });

            // Use the current wrap rows for exceptional lines whose full layout is
            // deferred. A narrow excerpt can still be shaped without measuring them.
            let wrapped = if self.soft_wrap {
                if end - start <= MAX_SHAPED_BYTES {
                    self.display_map.measured_line(row, cx)
                } else {
                    self.display_map.line(row)
                }
            } else {
                None
            };
            let subrow_count = wrapped.as_ref().map_or(1, |line| line.wrapped_lines.len());
            let wrap_indent = wrapped.as_ref().map_or(px(0.), |line| {
                if line.indent == 0 || subrow_count <= 1 {
                    return px(0.);
                }
                let indent = text
                    .slice(start..end)
                    .chars()
                    .take(line.indent as usize)
                    .collect::<String>();
                let run = style.to_run(indent.len());
                let mut line =
                    window
                        .text_system()
                        .shape_line(indent.into(), font_size, &[run], None);
                expand_tabs(&mut line, tab);
                line.width
            });
            let inlays = self.display_map.inlay_line(row);
            for index in 0..subrow_count {
                let subrow = wrapped.as_ref().map_or(start..end, |line| {
                    let range = &line.wrapped_lines[index];
                    let source = |offset| inlays.map_or(offset, |line| line.source_offset(offset));
                    (start + source(range.start)).min(end)..(start + source(range.end)).min(end)
                });
                let fragment = selection.start.max(subrow.start)..selection.end.min(subrow.end);
                let final_subrow = index + 1 == subrow_count;
                if fragment.is_empty()
                    && !(selection.is_empty() && final_subrow && subrow.end == selection.start)
                {
                    continue;
                }
                if rows.len() >= max_rows {
                    return None;
                }
                let code = text.slice(fragment.clone()).to_string();
                let first = spans.partition_point(|(range, _)| range.end <= fragment.start);
                let fragment_spans = spans[first..]
                    .iter()
                    .take_while(|(range, _)| range.start < fragment.end)
                    .map(|(range, style)| {
                        (
                            range.start.max(fragment.start)..range.end.min(fragment.end),
                            *style,
                        )
                    });
                let styles = combine_highlights(
                    [(fragment.clone(), HighlightStyle::default())],
                    fragment_spans,
                );
                let runs = styles
                    .iter()
                    .map(|(range, highlight)| {
                        style.clone().highlight(*highlight).to_run(range.len())
                    })
                    .collect::<Vec<_>>();
                let aligned = align_runs_to_char_boundaries(&code, &runs);
                let has_tabs = code.contains('\t');
                let mut line = window.text_system().shape_line(
                    code.into(),
                    font_size,
                    aligned.as_deref().unwrap_or(&runs),
                    None,
                );
                if has_tabs {
                    let prefix = subrow.start..fragment.start;
                    let tab_origin = if prefix.len() <= MAX_SHAPED_BYTES {
                        let prefix = text.slice(prefix).to_string();
                        let run = style.to_run(prefix.len());
                        let mut line =
                            window
                                .text_system()
                                .shape_line(prefix.into(), font_size, &[run], None);
                        expand_tabs(&mut line, tab);
                        line.width
                    } else {
                        px(0.)
                    };
                    expand_tabs_from(&mut line, tab, tab_origin);
                }
                // Tabs and virtual columns can be sliced without painting half a glyph.
                let leading = if fragment.start == selection.start
                    && (line.text.is_empty() || line.text.starts_with('\t'))
                {
                    leading
                } else {
                    0.
                };
                let trailing = if fragment.end == selection.end
                    && (trailing >= 0. || line.text.ends_with('\t'))
                {
                    trailing
                } else {
                    0.
                };
                let indent = if index == 0 { px(0.) } else { wrap_indent };
                let x = indent - layout.space_width * leading;
                let width = (x + line.width + layout.space_width * trailing).max(px(0.));
                text_width = text_width.max(width);
                if text_width + number_width + PADDING * 2. > max_extent {
                    return None;
                }
                rows.push((number.take(), x, line));
            }
        }
        if rows.is_empty() {
            return None;
        }

        let gutter = if self.mode.line_number() {
            number_width + NUMBER_GAP
        } else {
            px(0.)
        };
        let dimensions = size(
            text_width + gutter + PADDING * 2.,
            layout.line_height * rows.len() as f32 + PADDING * 2.,
        );
        let mut lines = Vec::with_capacity(2 * rows.len());
        for (index, (number, x, line)) in rows.into_iter().enumerate() {
            let y = PADDING + layout.line_height * index as f32;
            if let Some(number) = number {
                lines.push((point(PADDING + number_width - number.width, y), number));
            }
            lines.push((point(PADDING + gutter + x, y), line));
        }
        Some(CodeSelectionLayout {
            size: dimensions,
            line_height: layout.line_height,
            lines,
        })
    }
}
