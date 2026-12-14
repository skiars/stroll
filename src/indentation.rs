use std::{collections::BTreeMap, ops::Range};

use gpui_component::input::{Rope, RopeExt as _, TabSize};
use unicode_width::UnicodeWidthChar as _;

const MAX_DETECTION_LINES: usize = 1000;
const MAX_DETECTION_LINE_BYTES: usize = 4096;

/// Indicates where an editor tab/indentation configuration originated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndentationSource {
    Manual,
    Detected,
    LanguageConfig,
    LanguageDefault,
    GlobalDefault,
}

/// Effective indentation configuration paired with its resolution source.
#[derive(Clone, Copy, Debug)]
pub struct ResolvedIndentation {
    pub tab: TabSize,
    pub source: IndentationSource,
}

impl PartialEq for ResolvedIndentation {
    fn eq(&self, other: &Self) -> bool {
        self.tab.tab_size == other.tab.tab_size
            && self.tab.hard_tabs == other.tab.hard_tabs
            && self.source == other.source
    }
}

impl Eq for ResolvedIndentation {}

/// Indentation style inferred from document contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DetectedIndentation {
    HardTabs,
    Spaces(usize),
}

/// Returns built-in language default indentation settings when known.
pub fn builtin_language_default(language: &str) -> Option<TabSize> {
    match language.to_ascii_lowercase().as_str() {
        "makefile" | "go" => Some(TabSize {
            tab_size: 4,
            hard_tabs: true,
        }),
        "rust" | "python" | "c" | "cpp" | "objective-c" | "objective-cpp" | "cmake" | "java"
        | "kotlin" | "csharp" | "php" | "swift" | "zig" | "sql" => Some(TabSize {
            tab_size: 4,
            hard_tabs: false,
        }),
        "javascript" | "javascriptreact" | "typescript" | "typescriptreact" | "tsx" | "jsx"
        | "vue" | "html" | "css" | "scss" | "less" | "xml" | "json" | "jsonc" | "yaml" | "toml"
        | "markdown" | "bash" | "lean4" | "nix" | "ruby" | "lua" => Some(TabSize {
            tab_size: 2,
            hard_tabs: false,
        }),
        _ => None,
    }
}

/// Infers whether `text` uses hard tabs or spaces (and at what width).
pub fn detect_indentation(text: &Rope) -> Option<DetectedIndentation> {
    let mut scanned = 0usize;
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    let mut delta_counts = [0usize; 9];
    let mut abs_counts: BTreeMap<usize, usize> = BTreeMap::new();
    let mut prev_spaces: Option<usize> = None;

    for raw_line in text.iter_lines() {
        if scanned >= MAX_DETECTION_LINES {
            break;
        }
        let line_len = raw_line.len();
        let content_len = if line_len > 0 && raw_line.byte(line_len - 1) == b'\r' {
            line_len - 1
        } else {
            line_len
        };
        if content_len == 0 || content_len > MAX_DETECTION_LINE_BYTES {
            continue;
        }
        let line = raw_line.slice(..content_len);
        if line.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
            continue;
        }
        scanned += 1;

        let leading_tabs = line.bytes().take_while(|&byte| byte == b'\t').count();
        if leading_tabs > 0 {
            tab_lines += 1;
            prev_spaces = None;
            continue;
        }

        let leading_spaces = line.bytes().take_while(|&byte| byte == b' ').count();
        let first_non_ws = line.slice(leading_spaces..).bytes().next();
        if first_non_ws == Some(b'*')
            && (leading_spaces % 2 == 1
                || prev_spaces.is_some_and(|prev| leading_spaces == prev + 1))
        {
            continue;
        }

        if leading_spaces >= 2 {
            space_lines += 1;
            *abs_counts.entry(leading_spaces).or_insert(0) += 1;
        }
        if let Some(prev) = prev_spaces {
            let delta = leading_spaces.abs_diff(prev);
            if (2..=8).contains(&delta) {
                delta_counts[delta] += 1;
            }
        }
        prev_spaces = Some(leading_spaces);
    }

    if tab_lines > 0 && tab_lines > space_lines && (tab_lines >= 2 || space_lines == 0) {
        return Some(DetectedIndentation::HardTabs);
    }
    if space_lines == 0 {
        return None;
    }

    let mut best: Option<(usize, isize)> = None;
    for width in [4usize, 2, 3, 8, 6] {
        let direct_delta = delta_counts[width] as isize;
        let double_delta = if width * 2 <= 8 {
            delta_counts[width * 2] as isize
        } else {
            0
        };
        let bad_delta: isize = (2..=8)
            .filter(|delta| delta % width != 0)
            .map(|delta| delta_counts[delta] as isize)
            .sum();
        let good_abs: isize = abs_counts
            .iter()
            .filter(|(indent, _)| *indent % width == 0)
            .map(|(_, count)| *count as isize)
            .sum();
        let bad_abs: isize = abs_counts
            .iter()
            .filter(|(indent, _)| *indent % width != 0)
            .map(|(_, count)| *count as isize)
            .sum();

        let score = direct_delta * 4 + double_delta + good_abs - bad_delta * 4 - bad_abs * 4;
        if score > 0 && best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((width, score));
        }
    }

    best.map(|(width, _)| DetectedIndentation::Spaces(width))
}

/// Resolves the effective indentation for `language` and `text` using
/// auto-detection (when enabled), per-language config, built-in defaults, and
/// global defaults.
pub(crate) fn resolve_indentation(
    editor: &crate::config::Editor,
    language: &str,
    text: &Rope,
) -> ResolvedIndentation {
    let language_config = editor.language_settings(language);
    let builtin = builtin_language_default(language);

    let base_tab = TabSize {
        tab_size: language_config
            .and_then(|settings| settings.tab_size)
            .or_else(|| builtin.map(|tab| tab.tab_size))
            .unwrap_or(editor.tab_size)
            .max(1),
        hard_tabs: language_config
            .and_then(|settings| settings.hard_tabs)
            .or_else(|| builtin.map(|tab| tab.hard_tabs))
            .unwrap_or(editor.hard_tabs),
    };
    let base_source = if language_config
        .is_some_and(|settings| settings.tab_size.is_some() || settings.hard_tabs.is_some())
    {
        IndentationSource::LanguageConfig
    } else if builtin.is_some() {
        IndentationSource::LanguageDefault
    } else {
        IndentationSource::GlobalDefault
    };

    if editor.effective_detect_indentation(language)
        && let Some(detected) = detect_indentation(text)
    {
        let tab = match detected {
            DetectedIndentation::HardTabs => TabSize {
                tab_size: base_tab.tab_size,
                hard_tabs: true,
            },
            DetectedIndentation::Spaces(width) => TabSize {
                tab_size: width.max(1),
                hard_tabs: false,
            },
        };
        return ResolvedIndentation {
            tab,
            source: IndentationSource::Detected,
        };
    }

    ResolvedIndentation {
        tab: base_tab,
        source: base_source,
    }
}

/// Computes minimal UTF-8 byte-range edits converting indentation across `rows`
/// (or the entire document when `rows` is `None`).
pub fn convert_indentation_edits(
    text: &Rope,
    rows: Option<Range<usize>>,
    from_tab_size: usize,
    to: TabSize,
    include_inline_tabs: bool,
) -> Vec<(Range<usize>, String)> {
    let from_tab_size = from_tab_size.max(1);
    let total_rows = text.lines_len();
    let row_range = match rows {
        Some(range) => range.start.min(total_rows)..range.end.min(total_rows),
        None => 0..total_rows,
    };

    let mut edits = Vec::new();
    for row in row_range {
        let line_start = text.line_start_offset(row);
        let raw_line = text.slice_line(row);
        let line_len = raw_line.len();
        let content_len = if line_len > 0 && raw_line.byte(line_len - 1) == b'\r' {
            line_len - 1
        } else {
            line_len
        };
        let line = raw_line.slice(..content_len);

        if !include_inline_tabs {
            let leading_bytes = line
                .bytes()
                .take_while(|&byte| byte == b' ' || byte == b'\t')
                .count();
            if leading_bytes == 0 {
                continue;
            }
            let leading = line.slice(..leading_bytes);
            let col = advance_whitespace_column(0, leading.bytes(), from_tab_size).0;
            let replacement = format_whitespace_run(0, col, to);
            if leading != replacement.as_str() {
                edits.push((line_start..line_start + leading_bytes, replacement));
            }
            continue;
        }

        let mut byte_offset = 0usize;
        let mut col = 0usize;
        let mut chars = line.chars().peekable();
        while let Some(&ch) = chars.peek() {
            if matches!(ch, ' ' | '\t') {
                let run_start_byte = byte_offset;
                let run_start_col = col;
                let mut has_tab = false;
                while let Some(&ws) = chars.peek() {
                    if ws == ' ' {
                        col += 1;
                        byte_offset += 1;
                        chars.next();
                    } else if ws == '\t' {
                        col += from_tab_size - (col % from_tab_size);
                        byte_offset += 1;
                        has_tab = true;
                        chars.next();
                    } else {
                        break;
                    }
                }
                let run_len = byte_offset - run_start_byte;
                let should_convert =
                    run_start_byte == 0 || has_tab || (to.hard_tabs && run_len >= 2);
                if should_convert {
                    let replacement = format_whitespace_run(run_start_col, col, to);
                    if line.slice(run_start_byte..byte_offset) != replacement.as_str() {
                        edits.push((
                            line_start + run_start_byte..line_start + byte_offset,
                            replacement,
                        ));
                    }
                }
            } else {
                col += ch.width().unwrap_or(1);
                byte_offset += ch.len_utf8();
                chars.next();
            }
        }
    }

    edits
}

fn advance_whitespace_column(
    start_col: usize,
    bytes: impl Iterator<Item = u8>,
    tab_size: usize,
) -> (usize, bool) {
    let mut col = start_col;
    let mut has_tab = false;
    for byte in bytes {
        match byte {
            b' ' => col += 1,
            b'\t' => {
                col += tab_size - (col % tab_size);
                has_tab = true;
            }
            _ => break,
        }
    }
    (col, has_tab)
}

fn format_whitespace_run(start_col: usize, end_col: usize, to: TabSize) -> String {
    let total = end_col.saturating_sub(start_col);
    if !to.hard_tabs {
        return " ".repeat(total);
    }
    let tab_size = to.tab_size.max(1);
    let mut out = String::new();
    let mut col = start_col;
    loop {
        let next_stop = (col / tab_size + 1) * tab_size;
        if next_stop > end_col {
            break;
        }
        out.push('\t');
        col = next_stop;
    }
    for _ in col..end_col {
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Editor, LanguageEditorSettings};

    fn apply_edits(text: &Rope, edits: &[(Range<usize>, String)]) -> String {
        let mut updated = text.clone();
        for (range, replacement) in edits.iter().rev() {
            updated.replace(range.clone(), replacement);
        }
        updated.to_string()
    }

    #[test]
    fn builtin_defaults_match_language_conventions_case_insensitively() {
        assert_eq!(
            builtin_language_default("Go").map(|t| (t.tab_size, t.hard_tabs)),
            Some((4, true))
        );
        assert_eq!(
            builtin_language_default("Makefile").map(|t| (t.tab_size, t.hard_tabs)),
            Some((4, true))
        );
        assert_eq!(
            builtin_language_default("Rust").map(|t| (t.tab_size, t.hard_tabs)),
            Some((4, false))
        );
        assert_eq!(
            builtin_language_default("TypeScriptReact").map(|t| (t.tab_size, t.hard_tabs)),
            Some((2, false))
        );
        assert!(builtin_language_default("unknown-lang").is_none());
    }

    #[test]
    fn detect_indentation_distinguishes_tabs_spaces_widths_and_docblocks() {
        assert_eq!(detect_indentation(&Rope::from("")), None);
        assert_eq!(detect_indentation(&Rope::from("a\nb\nc\n")), None);
        assert_eq!(detect_indentation(&Rope::from(" single\n")), None);

        let tabs = Rope::from("func main() {\n\tif true {\n\t\tprintln()\n\t}\n}\n");
        assert_eq!(
            detect_indentation(&tabs),
            Some(DetectedIndentation::HardTabs)
        );

        let four_spaces = Rope::from(
            "fn main() {\n    /**\n     * Docblock line\n     */\n    if true {\n        work();\n    }\n}\n",
        );
        assert_eq!(
            detect_indentation(&four_spaces),
            Some(DetectedIndentation::Spaces(4))
        );

        let two_spaces = Rope::from(
            "function main() {\n  /**\n   * Docblock\n   */\n  if (a) {\n    if (b) {\n      return 1;\n    }\n  }\n}\n",
        );
        assert_eq!(
            detect_indentation(&two_spaces),
            Some(DetectedIndentation::Spaces(2))
        );

        let three_spaces = Rope::from("def f():\n   a = 1\n   if a:\n      b = 2\n");
        assert_eq!(
            detect_indentation(&three_spaces),
            Some(DetectedIndentation::Spaces(3))
        );

        let eight_spaces =
            Rope::from("start:\n        mov a, b\n                ret\n        nop\n");
        assert_eq!(
            detect_indentation(&eight_spaces),
            Some(DetectedIndentation::Spaces(8))
        );
    }

    #[test]
    fn resolve_indentation_respects_precedence_and_language_overrides() {
        let mut editor = Editor::default();
        editor.tab_size = 8;
        editor.hard_tabs = false;
        editor.detect_indentation = true;

        let flat = Rope::from("plain line\n");
        assert_eq!(
            resolve_indentation(&editor, "unknown", &flat),
            ResolvedIndentation {
                tab: TabSize {
                    tab_size: 8,
                    hard_tabs: false,
                },
                source: IndentationSource::GlobalDefault,
            }
        );
        assert_eq!(
            resolve_indentation(&editor, "rust", &flat),
            ResolvedIndentation {
                tab: TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                },
                source: IndentationSource::LanguageDefault,
            }
        );

        let two_space_rust = Rope::from("fn f() {\n  let x = 1;\n}\n");
        assert_eq!(
            resolve_indentation(&editor, "rust", &two_space_rust),
            ResolvedIndentation {
                tab: TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                },
                source: IndentationSource::Detected,
            }
        );

        editor.languages.insert(
            "rust".into(),
            LanguageEditorSettings {
                tab_size: Some(6),
                hard_tabs: Some(true),
                detect_indentation: Some(false),
                soft_wrap: None,
            },
        );
        assert_eq!(
            resolve_indentation(&editor, "rust", &two_space_rust),
            ResolvedIndentation {
                tab: TabSize {
                    tab_size: 6,
                    hard_tabs: true,
                },
                source: IndentationSource::LanguageConfig,
            }
        );

        // HardTabs detection preserves the configured base tab_size.
        editor.languages.insert(
            "go".into(),
            LanguageEditorSettings {
                tab_size: Some(8),
                hard_tabs: Some(false),
                detect_indentation: Some(true),
                soft_wrap: None,
            },
        );
        let tab_go = Rope::from("package main\nfunc f() {\n\treturn\n}\n");
        assert_eq!(
            resolve_indentation(&editor, "go", &tab_go),
            ResolvedIndentation {
                tab: TabSize {
                    tab_size: 8,
                    hard_tabs: true,
                },
                source: IndentationSource::Detected,
            }
        );
    }

    #[test]
    fn convert_indentation_edits_handles_leading_inline_crlf_and_utf8() {
        let crlf = Rope::from("\tline1\r\n    😀\tval\r\n\t\tline3\r\n");
        let leading_only = convert_indentation_edits(
            &crlf,
            None,
            4,
            TabSize {
                tab_size: 2,
                hard_tabs: false,
            },
            false,
        );
        assert_eq!(
            apply_edits(&crlf, &leading_only),
            "    line1\r\n    😀\tval\r\n        line3\r\n"
        );

        // Inline tabs with UTF-8 wide char ("😀" has width 2, at col 4 -> col 6, tab to col 8 = 2 spaces).
        let inline_spaces = convert_indentation_edits(
            &crlf,
            None,
            4,
            TabSize {
                tab_size: 4,
                hard_tabs: false,
            },
            true,
        );
        assert_eq!(
            apply_edits(&crlf, &inline_spaces),
            "    line1\r\n    😀  val\r\n        line3\r\n"
        );

        // Converting spaces/tabs to hard tabs preserves single spaces between words
        // while converting aligned runs and tabs.
        let mixed = Rope::from("    ab  cd ef\n\t\tg\n");
        let to_tabs = convert_indentation_edits(
            &mixed,
            Some(0..1),
            4,
            TabSize {
                tab_size: 4,
                hard_tabs: true,
            },
            true,
        );
        assert_eq!(apply_edits(&mixed, &to_tabs), "\tab\tcd ef\n\t\tg\n");

        // Re-tabbing inline tabs across tab_size change 8 -> 4 preserves column alignment.
        let tab8 = Rope::from("a\tb\n");
        let retab = convert_indentation_edits(
            &tab8,
            None,
            8,
            TabSize {
                tab_size: 4,
                hard_tabs: true,
            },
            true,
        );
        assert_eq!(apply_edits(&tab8, &retab), "a\t\tb\n");
    }
}
