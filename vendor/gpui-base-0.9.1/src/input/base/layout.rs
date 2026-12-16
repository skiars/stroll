use std::{ops::Range, rc::Rc};

use gpui::{Bounds, Half, Pixels, ShapedLine, TextAlign, TextStyle, px};
use smallvec::SmallVec;

use super::{WrappingIndent, display_map::LineLayout};

/// Which whitespace characters to render with subtle indicators.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RenderWhitespace {
    #[default]
    None,
    Selection,
    Boundary,
    Trailing,
    All,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum WhitespaceFilter {
    #[default]
    All,
    Selection(SmallVec<[Range<usize>; 2]>),
    Boundary {
        leading_end: usize,
        trailing_start: usize,
        multi_space_ranges: SmallVec<[Range<usize>; 4]>,
    },
    Trailing {
        trailing_start: usize,
    },
}

impl WhitespaceFilter {
    pub(crate) fn matches(&self, ch: char, source_offset: usize) -> bool {
        match self {
            Self::All => true,
            Self::Selection(ranges) => ranges.iter().any(|r| r.contains(&source_offset)),
            Self::Trailing { trailing_start } => source_offset >= *trailing_start,
            Self::Boundary {
                leading_end,
                trailing_start,
                multi_space_ranges,
            } => {
                ch == '\t'
                    || source_offset < *leading_end
                    || source_offset >= *trailing_start
                    || multi_space_ranges
                        .iter()
                        .any(|r| r.contains(&source_offset))
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct WhitespaceIndicators {
    pub(crate) space: ShapedLine,
    pub(crate) tab: ShapedLine,
}

#[derive(Clone)]
pub(super) struct LastLayout {
    pub(super) visible_range: Range<usize>,
    pub(super) visible_buffer_lines: Vec<usize>,
    pub(super) visible_line_byte_offsets: Vec<usize>,
    pub(super) visible_top: Pixels,
    pub(super) visible_line_tops: Vec<Pixels>,
    pub(super) visible_range_offset: Range<usize>,
    pub(super) lines: Rc<Vec<Rc<LineLayout>>>,
    pub(super) line_height: Pixels,
    pub(super) wrap_width: Option<Pixels>,
    pub(super) wrapping_indent: WrappingIndent,
    pub(super) line_number_width: Pixels,
    /// Width of one space in the editor font.
    ///
    /// Past the end of a line there are no glyphs to hit-test against, so this is the
    /// step used to measure how far past the end a pointer sits.
    pub(super) space_width: Pixels,
    pub(super) cursor_bounds: Option<Bounds<Pixels>>,
    pub(super) text_align: TextAlign,
    pub(super) content_width: Pixels,
    pub(super) text_style: TextStyle,
}

impl LastLayout {
    pub(crate) fn line_top(&self, visible_index: usize) -> Pixels {
        self.visible_line_tops[visible_index]
    }

    pub(crate) fn line(&self, row: usize) -> Option<&LineLayout> {
        let pos = self.visible_buffer_lines.binary_search(&row).ok()?;
        self.lines.get(pos).map(Rc::as_ref)
    }

    pub(super) fn alignment_offset(&self, line_width: Pixels) -> Pixels {
        match self.text_align {
            TextAlign::Left => px(0.),
            TextAlign::Center => (self.content_width - line_width).half().max(px(0.)),
            TextAlign::Right => (self.content_width - line_width).max(px(0.)),
        }
    }
}
