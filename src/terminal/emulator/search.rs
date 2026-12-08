use std::ops::RangeInclusive;

use alacritty_terminal::{
    grid::Dimensions as _,
    index::{Column, Line, Point},
    term::cell::LineLength as _,
};
use gpui_base::input::{Rope, SearchMatcher};

use super::{Emulator, Flags, Frame};

#[derive(Default)]
pub(crate) struct SearchMatches {
    ranges: Vec<RangeInclusive<Point>>,
    active: Option<usize>,
}

impl SearchMatches {
    pub(crate) fn set_active(&mut self, active: Option<usize>) {
        self.active = active;
    }

    pub(crate) fn highlight_row(&self, frame: &Frame, row: usize, highlights: &mut [u8]) {
        highlights.fill(0);
        let line = Line(row as i32 + frame.scroll_offset as i32 - frame.scroll_maximum() as i32);
        let first = self.ranges.partition_point(|range| range.end().line < line);
        for (offset, range) in self.ranges[first..].iter().enumerate() {
            if range.start().line > line {
                break;
            }
            let start = if range.start().line == line {
                range.start().column.0
            } else {
                0
            };
            let end = if range.end().line == line {
                range.end().column.0 + 1
            } else {
                highlights.len()
            };
            let level = if self.active == Some(first + offset) {
                2
            } else {
                1
            };
            let columns = highlights.len();
            for cell in &mut highlights[start.min(columns)..end.min(columns)] {
                *cell = (*cell).max(level);
            }
        }
    }
}

impl Emulator {
    pub(crate) fn search(
        &self,
        matcher: &mut SearchMatcher,
        changed: bool,
        update_matcher: impl FnOnce(&mut SearchMatcher, Rope),
    ) -> SearchMatches {
        let grid = self.term.grid();
        let top = Line(-(grid.display_offset() as i32));
        let mut text = String::new();
        let mut cells = Vec::new();
        let mut anchor = 0;
        for line in (grid.topmost_line().0..=grid.bottommost_line().0).map(Line) {
            if line == top {
                anchor = text.len();
            }
            let row = &grid[line];
            for column in (0..row.line_length().0).map(Column) {
                let cell = &row[column];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                cells.push((text.len(), Point::new(line, column)));
                if cell.flags.contains(Flags::HIDDEN) {
                    text.push(' ');
                } else {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().unwrap_or_default());
                }
            }
            if !row[grid.last_column()].flags.contains(Flags::WRAPLINE) {
                // Regex can match hard breaks, including a break on an empty row.
                let column = row.line_length().min(grid.last_column());
                cells.push((text.len(), Point::new(line, column)));
                text.push('\n');
            }
        }
        let previous = matcher.current();
        update_matcher(matcher, Rope::from(text.as_str()));
        let matches = matcher.matched_ranges();
        if let Some(index) = previous.filter(|_| !changed)
            && let Some(range) = matches.get(index.min(matches.len().saturating_sub(1)))
        {
            anchor = range.start;
        }
        // The shared matcher compares the end offset inclusively when choosing an anchor.
        matcher.update_cursor_by_offset(anchor + 1);

        let point_at = |byte| cells[cells.partition_point(|(offset, _)| *offset <= byte) - 1].1;
        let ranges = matches
            .iter()
            .map(|range| {
                let start = point_at(range.start);
                let mut end = point_at(range.end - 1);
                if grid[end].flags.contains(Flags::WIDE_CHAR) {
                    end.column = (end.column + 1).min(grid.last_column());
                }
                start..=end
            })
            .collect();
        SearchMatches {
            ranges,
            active: matcher.current(),
        }
    }

    pub(crate) fn reveal_search_match(&mut self, matches: &SearchMatches) {
        let Some(range) = matches.active.and_then(|index| matches.ranges.get(index)) else {
            return;
        };
        let grid = self.term.grid();
        let top = -(grid.display_offset() as i32);
        let height = grid.screen_lines() as i32;
        let start = range.start().line.0;
        let end = range.end().line.0;
        if start < top || end >= top + height {
            let row = start + grid.history_size() as i32 - height / 2;
            self.scroll_to(row.max(0) as usize);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::terminal::PtySize;

    #[test]
    fn terminal_search_maps_soft_wraps_and_wide_cells() {
        let (commands, _) = mpsc::channel();
        let mut terminal = Emulator::new(
            PtySize {
                cols: 4,
                rows: 3,
                cell_width: 8,
                cell_height: 16,
            },
            commands,
        );
        terminal.write("abe\u{301}中\r\n字".as_bytes());
        let mut matcher = SearchMatcher::new();
        let matches = terminal.search(&mut matcher, true, |matcher, text| {
            matcher.update_document(text, "e\u{301}中", true);
        });
        assert_eq!(
            matches.ranges,
            [Point::new(Line(0), Column(2))..=Point::new(Line(1), Column(1))]
        );
        let mut frame = Frame::default();
        terminal.frame(&mut frame);
        let mut highlights = [0; 4];
        matches.highlight_row(&frame, 1, &mut highlights);
        assert_eq!(highlights, [2, 2, 0, 0]);
        assert!(
            terminal
                .search(&mut matcher, true, |matcher, text| {
                    matcher.update_document(text, "中字", true);
                })
                .ranges
                .is_empty()
        );
    }
}
