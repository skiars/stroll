use gpui_component::input::RopeExt as _;
use unicode_segmentation::UnicodeSegmentation as _;

use super::{
    Context, EditorState, GraphemeCursor, GraphemeIncomplete, Mode, Motion, Range, Rope,
    SelectionShape, Target, surround,
};

pub(super) fn count_prefix(text: &str) -> (usize, &str) {
    let end = text.bytes().take_while(u8::is_ascii_digit).count();
    (
        text[..end]
            .parse()
            .unwrap_or(if end == 0 { 1 } else { usize::MAX }),
        &text[end..],
    )
}

pub(super) fn line(text: &Rope, at: usize) -> Range<usize> {
    let row = text.offset_to_point(at.min(text.len())).row;
    text.line_start_offset(row)..text.line_start_offset(row + 1)
}

pub(super) fn clip_to_char(text: &Rope, offset: usize) -> usize {
    if offset >= text.len() {
        return text.len();
    }
    let (chunk, start) = text.chunk(offset);
    let mut index = offset - start;
    while !chunk.is_char_boundary(index) {
        index -= 1;
    }
    start + index
}

pub(super) fn previous(text: &Rope, at: usize) -> usize {
    boundary(text, at.min(text.len()), false)
}

pub(super) fn next(text: &Rope, at: usize) -> usize {
    boundary(text, at.min(text.len()), true)
}

fn boundary(text: &Rope, at: usize, forward: bool) -> usize {
    if (forward && at == text.len()) || (!forward && at == 0) {
        return at;
    }
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    let (mut chunk, mut start) = text.chunk(if forward { at } else { at - 1 });
    loop {
        let result = if forward {
            cursor.next_boundary(chunk, start)
        } else {
            cursor.prev_boundary(chunk, start)
        };
        match result {
            Ok(boundary) => return boundary.unwrap_or(at),
            Err(GraphemeIncomplete::PreContext(end)) => {
                let (context, context_start) = text.chunk(end - 1);
                cursor.provide_context(context, context_start);
            }
            Err(GraphemeIncomplete::PrevChunk) => (chunk, start) = text.chunk(start - 1),
            Err(GraphemeIncomplete::NextChunk) => (chunk, start) = text.chunk(start + chunk.len()),
            Err(GraphemeIncomplete::InvalidOffset) => return at,
        }
    }
}

pub(super) fn line_end(text: &Rope, at: usize) -> usize {
    let range = line(text, at);
    if range.end > range.start && range.end < text.len() {
        previous(text, range.end)
    } else if range.end > range.start {
        let (chunk, start) = text.chunk(range.end - 1);
        if chunk.as_bytes()[range.end - 1 - start] == b'\n' {
            previous(text, range.end)
        } else {
            range.end
        }
    } else {
        range.end
    }
}

pub(super) fn first_non_blank(text: &Rope, at: usize) -> usize {
    let start = line(text, at).start;
    (start..line_end(text, at))
        .find(|index| !matches!(text.char_at(*index), Some(' ' | '\t')))
        .unwrap_or(start)
}

pub(super) fn last_non_blank(text: &Rope, at: usize) -> usize {
    let start = line(text, at).start;
    let end = line_end(text, at);
    let mut pos = end;
    while pos > start {
        let prev = previous(text, pos);
        if !matches!(text.char_at(prev), Some(' ' | '\t')) {
            return prev;
        }
        pos = prev;
    }
    start
}

fn is_empty_line(text: &Rope, at: usize) -> bool {
    let start = line(text, at).start;
    start == line_end(text, start)
}

fn is_blank_row(text: &Rope, row: usize) -> bool {
    let start = text.line_start_offset(row);
    let end = line_end(text, start);
    text.slice(start..end)
        .chars()
        .all(|ch| matches!(ch, ' ' | '\t'))
}

pub(super) fn move_cursor(editor: &mut EditorState, at: usize, cx: &mut Context<EditorState>) {
    let text = editor.text();
    let at = at.min(text.len());
    let end = line_end(text, at);
    let at = if at >= end && end > line(text, at).start {
        previous(text, end)
    } else {
        at
    };
    editor.set_modal_selection(&[(at, at)], at, cx);
}

pub(super) fn motion(
    text: &Rope,
    at: usize,
    target: Target,
    count: usize,
    last_row: usize,
) -> Option<(usize, bool)> {
    let row = text.offset_to_point(at).row;
    let start = line(text, at).start;
    let end = line_end(text, at);
    let row_start = |row: usize| text.line_start_offset(row.min(last_row));
    let steps = count.min(text.len().saturating_add(1));
    let to = match target {
        Target::FirstLine | Target::Key('G') => {
            first_non_blank(text, row_start(count.saturating_sub(1)))
        }
        Target::LastNonBlank => {
            return Some((
                last_non_blank(text, row_start(row.saturating_add(count.saturating_sub(1)))),
                true,
            ));
        }
        Target::BackwardWordEnd(big) => {
            return Some((backward_word_end(text, at, big, steps), true));
        }
        Target::Unmatched {
            open,
            close,
            forward,
        } => surround::unmatched_bracket(text, open, close, forward, at, count)?,
        Target::Key('j' | 'k') => {
            let to = if matches!(target, Target::Key('j')) {
                row.saturating_add(count)
            } else {
                row.saturating_sub(count)
            };
            let to = row_start(to);
            let column = text.slice(start..at).to_string().graphemes(true).count();
            let end = line_end(text, to);
            let content = text.slice(to..end).to_string();
            to + content
                .grapheme_indices(true)
                .nth(column)
                .map_or(content.len(), |(at, _)| at)
        }
        Target::Key('h') => {
            (0..steps.min(at - start)).fold(at, |at, _| previous(text, at).max(start))
        }
        Target::Key('l') => {
            (0..steps.min(end.saturating_sub(at))).fold(at, |at, _| next(text, at).min(end))
        }
        Target::Key('0') => start,
        Target::Key('^') => first_non_blank(text, at),
        Target::PercentLine if count <= 100 => {
            let total = last_row + 1;
            first_non_blank(
                text,
                row_start((total * count).div_ceil(100).saturating_sub(1)),
            )
        }
        Target::Key('%') => return surround::matching(text, at).map(|to| (to, true)),
        Target::Key('+' | '-' | '_') => {
            let dest = match target {
                Target::Key('-') => row.saturating_sub(count),
                Target::Key('_') => row.saturating_add(count.saturating_sub(1)),
                _ => row.saturating_add(count),
            };
            first_non_blank(text, row_start(dest))
        }
        Target::Key('{') => {
            let mut r = row.min(last_row);
            for _ in 0..count {
                while r > 0 && is_blank_row(text, r) {
                    r -= 1;
                }
                while r > 0 && !is_blank_row(text, r - 1) {
                    r -= 1;
                }
                if r > 0 && is_blank_row(text, r - 1) {
                    r -= 1;
                }
            }
            text.line_start_offset(r)
        }
        Target::Key('}') => {
            let max_row = text.lines_len().saturating_sub(1);
            let mut r = row.min(max_row);
            for _ in 0..count {
                while r < max_row && is_blank_row(text, r) {
                    r += 1;
                }
                while r < max_row && !is_blank_row(text, r) {
                    r += 1;
                }
            }
            if r == max_row && !is_blank_row(text, r) {
                text.len()
            } else {
                text.line_start_offset(r)
            }
        }
        Target::ChangeWord(big) => return Some((word_motion(text, at, 'w', big, steps), false)),
        Target::Key('$') => line_end(text, row_start(row.saturating_add(count.saturating_sub(1)))),
        Target::Key(key @ ('w' | 'b' | 'e')) => {
            return Some((word_motion(text, at, key, false, steps), key == 'e'));
        }
        Target::Key(key @ ('W' | 'B' | 'E')) => {
            let kind = key.to_ascii_lowercase();
            return Some((word_motion(text, at, kind, true, steps), kind == 'e'));
        }
        Target::Find(kind, ch, repeat) => {
            let content = text.slice(start..end).to_string();
            let forward = matches!(kind, 'f' | 't');
            let local = at - start;
            let skip = if repeat && kind == 't' {
                next(text, at) - start
            } else if repeat && kind == 'T' {
                previous(text, at).saturating_sub(start)
            } else {
                local
            };
            let found = if forward {
                content
                    .char_indices()
                    .filter(|(index, value)| *index > skip && *value == ch)
                    .nth(count - 1)
            } else {
                content
                    .char_indices()
                    .rev()
                    .filter(|(index, value)| *index < skip && *value == ch)
                    .nth(count - 1)
            }?;
            let to = start + found.0;
            return Some((
                match kind {
                    't' => previous(text, to),
                    'T' => next(text, to),
                    _ => to,
                },
                forward,
            ));
        }
        _ => return None,
    };
    Some((to, false))
}

fn word_class(ch: Option<char>, big: bool) -> u8 {
    match ch {
        None => 0,
        Some(ch) if ch.is_whitespace() => 0,
        Some(_) if big => 1,
        Some(ch) if ch.is_alphanumeric() || ch == '_' => 1,
        Some(_) => 2,
    }
}

fn word_motion(text: &Rope, mut at: usize, key: char, big: bool, count: usize) -> usize {
    let class = |at| word_class(text.char_at(at), big);
    for _ in 0..count {
        let from = at;
        if key == 'b' {
            at = previous(text, at);
            if !is_empty_line(text, at) {
                while at > 0 && class(at) == 0 {
                    let prev = previous(text, at);
                    if is_empty_line(text, prev) {
                        at = prev;
                        break;
                    }
                    at = prev;
                }
                if !is_empty_line(text, at) {
                    while at > 0 && class(previous(text, at)) == class(at) {
                        at = previous(text, at);
                    }
                }
            }
        } else if key == 'w' {
            let initial = class(at);
            while initial != 0 && at < text.len() && class(at) == initial {
                at = next(text, at);
            }
            while at < text.len() && class(at) == 0 {
                let stepped = next(text, at);
                let after_nl = text.char_at(at) == Some('\n') && is_empty_line(text, stepped);
                at = stepped;
                if after_nl {
                    break;
                }
            }
        } else {
            at = next(text, at);
            while at < text.len() && class(at) == 0 {
                at = next(text, at);
            }
            while at < text.len() && class(next(text, at)) == class(at) {
                at = next(text, at);
            }
        }
        if at == from {
            break;
        }
    }
    at
}

fn backward_word_end(text: &Rope, mut at: usize, big: bool, count: usize) -> usize {
    let class = |at| word_class(text.char_at(at), big);
    for _ in 0..count {
        let from = at;
        if at == 0 {
            break;
        }
        let c = class(at);
        if c != 0 {
            while at > 0 && class(previous(text, at)) == c {
                at = previous(text, at);
            }
        }
        if at > 0 {
            at = previous(text, at);
            while at > 0 && class(at) == 0 {
                at = previous(text, at);
            }
        }
        if at == from {
            break;
        }
    }
    at
}

pub(super) fn parse_target(keys: &str, last_find: Option<(char, char)>) -> Option<Target> {
    let mut keys = keys.chars();
    let key = keys.next()?;
    let second = keys.next();
    if keys.next().is_some() {
        return None;
    }
    Some(match (key, second) {
        ('g', Some('g')) => Target::FirstLine,
        ('g', Some('_')) => Target::LastNonBlank,
        ('g', Some('e')) => Target::BackwardWordEnd(false),
        ('g', Some('E')) => Target::BackwardWordEnd(true),
        ('g', Some('n')) => Target::SearchMatch { backward: false },
        ('g', Some('N')) => Target::SearchMatch { backward: true },
        ('[', Some('{')) => Target::Unmatched {
            open: '{',
            close: '}',
            forward: false,
        },
        (']', Some('}')) => Target::Unmatched {
            open: '{',
            close: '}',
            forward: true,
        },
        ('[', Some('(')) => Target::Unmatched {
            open: '(',
            close: ')',
            forward: false,
        },
        (']', Some(')')) => Target::Unmatched {
            open: '(',
            close: ')',
            forward: true,
        },
        ('\'' | '`', Some(name)) => Target::Mark {
            name,
            linewise: key == '\'',
        },
        ('f' | 'F' | 't' | 'T', Some(ch)) => Target::Find(key, ch, false),
        ('i' | 'a', Some(ch)) => Target::Object(ch, key == 'a'),
        (';' | ',', None) => {
            let (mut kind, ch) = last_find?;
            if key == ',' {
                kind = match kind {
                    'f' => 'F',
                    'F' => 'f',
                    't' => 'T',
                    _ => 't',
                };
            }
            Target::Find(kind, ch, true)
        }
        (
            'h' | 'j' | 'k' | 'l' | 'w' | 'W' | 'b' | 'B' | 'e' | 'E' | '0' | '^' | '$' | 'G' | '%'
            | '+' | '-' | '_' | '{' | '}',
            None,
        ) => Target::Key(key),
        _ => return None,
    })
}

impl Motion {
    pub(super) fn range(self, text: &Rope, at: usize) -> Option<(Range<usize>, bool)> {
        let Self {
            target,
            count,
            explicit,
        } = self;
        let count = count.max(1).min(text.len().saturating_add(1));
        let row = text.offset_to_point(at).row;
        match target {
            Target::Lines => return selection_range(text, at, SelectionShape::Lines(count)),
            Target::Selection(shape) => return selection_range(text, at, shape),
            Target::Object(key, around) => {
                let linewise = key == 'p';
                return text_object(text, at, key, around, count).map(|range| (range, linewise));
            }
            Target::ChangeWord(big) if word_class(text.char_at(at), big) != 0 => {
                let kind = 'e';
                let end = if word_class(text.char_at(next(text, at)), big)
                    == word_class(text.char_at(at), big)
                {
                    word_motion(text, at, kind, big, count)
                } else if count > 1 {
                    word_motion(text, at, kind, big, count - 1)
                } else {
                    at
                };
                return Some((at..next(text, end), false));
            }
            _ => {}
        }
        let count = if matches!(target, Target::Key('G')) && !explicit {
            usize::MAX
        } else {
            count
        };
        let (mut to, inclusive) = motion(text, at, target, count, last_row(text).max(row))?;
        if matches!(
            target,
            Target::FirstLine
                | Target::PercentLine
                | Target::Key('G' | 'j' | 'k' | '+' | '-' | '_')
        ) {
            if at == to && matches!(target, Target::Key('j' | 'k')) {
                return None;
            }
            return Some((
                line(text, at.min(to)).start..line(text, at.max(to)).end,
                true,
            ));
        }
        if matches!(target, Target::Key('{' | '}'))
            && line(text, at).start == at
            && (to == text.len() || line(text, to).start == to)
            && at != to
        {
            return Some((at.min(to)..at.max(to), true));
        }
        if matches!(target, Target::Key('w' | 'W') | Target::ChangeWord(_))
            && to > at
            && text.offset_to_point(to).row > row
        {
            let big = matches!(target, Target::Key('W') | Target::ChangeWord(true));
            let step = word_motion(text, at, 'w', big, count.saturating_sub(1));
            if text.offset_to_point(step).row < text.offset_to_point(to).row {
                to = line_end(text, step);
            }
        }
        Some((
            at.min(to)..if inclusive {
                next(text, at.max(to))
            } else {
                at.max(to)
            },
            false,
        ))
    }
}

pub(super) fn selection_motion(editor: &EditorState, mode: Mode) -> Motion {
    let text = editor.text();
    let range = editor.selected_range();
    let start = text.offset_to_point(range.start);
    let last = text.offset_to_point(previous(text, range.end).max(range.start));
    let rows = last.row - start.row;
    let shape = if mode == Mode::VisualLine {
        SelectionShape::Lines(rows + 1)
    } else if rows > 0 {
        let line_start = text.line_start_offset(last.row);
        let last_column = text
            .slice(line_start..range.end)
            .to_string()
            .graphemes(true)
            .count();
        SelectionShape::Multiline { rows, last_column }
    } else {
        SelectionShape::Characters(text.slice(range).to_string().graphemes(true).count())
    };
    Motion {
        target: Target::Selection(shape),
        count: 1,
        explicit: true,
    }
}

pub(super) fn selection_range(
    text: &Rope,
    at: usize,
    shape: SelectionShape,
) -> Option<(Range<usize>, bool)> {
    let row = text.offset_to_point(at).row;
    Some(match shape {
        SelectionShape::Lines(lines) => (
            text.line_start_offset(row)..row_boundary(text, row.saturating_add(lines)),
            true,
        ),
        SelectionShape::Characters(count) => {
            (at..advance(text, at, count).min(line(text, at).end), false)
        }
        SelectionShape::Multiline { rows, last_column } => {
            let start = row_boundary(text, row.saturating_add(rows));
            (
                at..advance(text, start, last_column).min(line(text, start).end),
                false,
            )
        }
    })
}

/// Last row counted by linewise edits. The empty row after a final newline has no bytes.
pub(super) fn last_row(text: &Rope) -> usize {
    let eof = text.offset_to_point(text.len());
    eof.row.saturating_sub(usize::from(eof.column == 0))
}

pub(super) fn row_boundary(text: &Rope, row: usize) -> usize {
    if row >= text.lines_len() {
        text.len()
    } else {
        text.line_start_offset(row)
    }
}

fn advance(text: &Rope, mut at: usize, count: usize) -> usize {
    for _ in 0..count {
        if at >= text.len() {
            break;
        }
        at = next(text, at);
    }
    at
}

pub(super) fn text_object_expanding(
    text: &Rope,
    current_selection: Option<Range<usize>>,
    at: usize,
    key: char,
    around: bool,
    count: usize,
) -> Option<Range<usize>> {
    let Some(cur) = current_selection.filter(|r| !r.is_empty()) else {
        return text_object(text, at, key, around, count);
    };
    for extra in 0..16 {
        let range = text_object(text, at, key, around, count.saturating_add(extra))?;
        if range.start < cur.start || range.end > cur.end {
            return Some(range);
        }
        if matches!(key, 'w' | 'W' | 'p') {
            return Some(range);
        }
    }
    text_object(text, at, key, around, count)
}

pub(super) fn text_object(
    text: &Rope,
    at: usize,
    key: char,
    around: bool,
    count: usize,
) -> Option<Range<usize>> {
    match key {
        'w' | 'W' => word_text_object(text, at, key == 'W', around, count),
        'p' => paragraph_text_object(text, at, around, count),
        _ => {
            let target = surround::SurroundTarget::for_key(key)?;
            let matched = target.find(text, at, count)?;
            let mut range = if around { matched.outer } else { matched.inner };
            if around && matches!(key, '"' | '\'' | '`' | 'q') {
                let row_end = line_end(text, range.end);
                let mut end = range.end;
                while end < row_end && matches!(text.char_at(end), Some(' ' | '\t')) {
                    end = next(text, end);
                }
                if end > range.end {
                    range.end = end;
                } else {
                    let row_start = line(text, range.start).start;
                    let mut start = range.start;
                    while start > row_start
                        && matches!(text.char_at(previous(text, start)), Some(' ' | '\t'))
                    {
                        start = previous(text, start);
                    }
                    range.start = start;
                }
            }
            Some(range)
        }
    }
}

fn word_text_object(
    text: &Rope,
    at: usize,
    big: bool,
    around: bool,
    count: usize,
) -> Option<Range<usize>> {
    let class = word_class(text.char_at(at), big);
    let bounds = line(text, at);
    let mut start = at;
    while start > bounds.start && word_class(text.char_at(previous(text, start)), big) == class {
        start = previous(text, start);
    }
    let mut end = at;
    for index in 0..count {
        if around && index != 0 {
            while end < text.len() && word_class(text.char_at(end), big) == 0 {
                end = next(text, end);
            }
        }
        let class = word_class(text.char_at(end), big);
        while end < text.len() && word_class(text.char_at(end), big) == class {
            if class == 0 && text.char_at(end) == Some('\n') {
                if at != end {
                    end = next(text, end);
                }
                break;
            }
            end = next(text, end);
        }
        if end == text.len() {
            break;
        }
    }
    if around {
        let before = end;
        while matches!(text.char_at(end), Some(' ' | '\t')) {
            end = next(text, end);
        }
        if before == end {
            while start > 0 && matches!(text.char_at(previous(text, start)), Some(' ' | '\t')) {
                start = previous(text, start);
            }
        }
    }
    Some(start..end)
}

fn paragraph_text_object(
    text: &Rope,
    at: usize,
    around: bool,
    count: usize,
) -> Option<Range<usize>> {
    if text.len() == 0 {
        return None;
    }
    let max_row = last_row(text);
    let row = text.offset_to_point(at.min(text.len())).row.min(max_row);
    let start_blank = is_blank_row(text, row);
    let mut first = row;
    while first > 0 && is_blank_row(text, first - 1) == start_blank {
        first -= 1;
    }
    let mut last = row;
    while last < max_row && is_blank_row(text, last + 1) == start_blank {
        last += 1;
    }
    if !around {
        for _ in 1..count {
            if last >= max_row {
                break;
            }
            last += 1;
            let b = is_blank_row(text, last);
            while last < max_row && is_blank_row(text, last + 1) == b {
                last += 1;
            }
        }
    } else {
        for _ in 0..count {
            if last < max_row {
                let next_blank = is_blank_row(text, last + 1);
                if next_blank == !start_blank {
                    last += 1;
                    while last < max_row && is_blank_row(text, last + 1) == next_blank {
                        last += 1;
                    }
                }
            } else if count == 1 && !start_blank && first > 0 && is_blank_row(text, first - 1) {
                while first > 0 && is_blank_row(text, first - 1) {
                    first -= 1;
                }
            }
        }
    }
    Some(text.line_start_offset(first)..row_boundary(text, last + 1))
}
