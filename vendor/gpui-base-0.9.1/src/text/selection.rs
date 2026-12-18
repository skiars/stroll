use std::ops::Range;

use crate::text_boundary::word_range_from_chars as boundary_word_range_from_chars;

pub(crate) fn word_range_from_chars(
    offset: usize,
    c: char,
    prev_chars: impl Iterator<Item = char>,
    next_chars: impl Iterator<Item = char>,
) -> Range<usize> {
    boundary_word_range_from_chars(offset, c, prev_chars, next_chars)
}

pub(crate) fn word_range_at(text: &str, offset: usize) -> Option<Range<usize>> {
    if text.is_empty() {
        return None;
    }

    let offset = clip_offset(text, offset);
    let c = text[offset..].chars().next()?;
    Some(word_range_from_chars(
        offset,
        c,
        text[..offset].chars().rev(),
        text[offset + c.len_utf8()..].chars(),
    ))
}

fn clip_offset(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    if offset == text.len() {
        return text.char_indices().next_back().map_or(0, |(ix, _)| ix);
    }

    if text.is_char_boundary(offset) {
        offset
    } else {
        text.char_indices()
            .map(|(ix, _)| ix)
            .take_while(|ix| *ix < offset)
            .last()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_boundary::WordCharClass;

    #[test]
    fn test_word_char_class_from_char() {
        assert_eq!(WordCharClass::from('a'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('Z'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('0'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('_'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('.'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from(','), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from(';'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from('!'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from('?'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from('['), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from('{'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from('，'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from('。'), WordCharClass::Punctuation);
        assert_eq!(WordCharClass::from(' '), WordCharClass::Whitespace);
        assert_eq!(WordCharClass::from('\t'), WordCharClass::Whitespace);
        assert_eq!(WordCharClass::from('\u{00A0}'), WordCharClass::Whitespace);
        assert_eq!(WordCharClass::from('\u{3000}'), WordCharClass::Whitespace);
        assert_eq!(WordCharClass::from('\n'), WordCharClass::Newline);
        assert_eq!(WordCharClass::from('\r'), WordCharClass::Newline);
        assert_eq!(WordCharClass::from('汉'), WordCharClass::CjkHan);
        assert_eq!(WordCharClass::from('あ'), WordCharClass::CjkKana);
        assert_eq!(WordCharClass::from('ア'), WordCharClass::CjkKana);
        assert_eq!(WordCharClass::from('한'), WordCharClass::Hangul);
        assert_eq!(WordCharClass::from('é'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('ä'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('ö'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('ü'), WordCharClass::LatinWord);
        assert_eq!(WordCharClass::from('д'), WordCharClass::LatinWord);
    }

    #[test]
    fn test_word_range_at() {
        let text = "test text\nabcde 中文🎉 test\nhello[()]\ntest_connector ____\nRope\nrök\ngrande île\n今天天气很好，我们去写代码。\n修复bug问题";
        let mixed_offset = text.find("修复bug问题").unwrap();
        let cn_offset = text.find("今天天气很好，我们去写代码。").unwrap();
        let tests = [
            (0, Some("test")),
            (4, Some(" ")),
            (10, Some("abcde")),
            (15, Some(" ")),
            (16, Some("中文")),
            (19, Some("中文")),
            (22, Some("🎉")),
            (27, Some("test")),
            (37, Some("[")),
            (38, Some("(")),
            (39, Some(")")),
            (40, Some("]")),
            (42, Some("test_connector")),
            (56, Some(" ")),
            (57, Some("____")),
            (62, Some("Rope")),
            (67, Some("rök")),
            (79, Some("île")),
            (cn_offset, Some("今天天气很好")),
            (cn_offset + "今天天气很好".len(), Some("，")),
            (cn_offset + "今天天气很好，".len(), Some("我们去写代码")),
            (mixed_offset, Some("修复")),
            (mixed_offset + "修复".len(), Some("bug")),
            (mixed_offset + "修复bug".len(), Some("问题")),
        ];

        for (offset, expected) in tests {
            let actual = word_range_at(text, offset).map(|range| text[range].to_string());
            assert_eq!(actual.as_deref(), expected, "offset {offset}");
        }
    }
}
