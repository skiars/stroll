use std::{
    borrow::Cow,
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use fancy_regex::{Captures, Regex};
use gpui_base::input::{CompiledSearch, LineType, Rope, SearchOptions};
use rust_i18n::t;

use crate::locator::TextQuery;

const MAX_MATCHES: usize = 100_000;
const MAX_REPLACE_BYTES: usize = 128 * 1024 * 1024;
const SEARCH_BUDGET: Duration = Duration::from_millis(250);
const BACKGROUND_SEARCH_BUDGET: Duration = Duration::from_secs(10);
const LONG_LINE_SCAN_CHUNK_BYTES: usize = 512 * 1024;
const LONG_LINE_SCAN_OVERLAP_BYTES: usize = 4 * 1024;

pub(crate) fn compile(
    query: &str,
    case_insensitive: bool,
    options: SearchOptions,
) -> Result<CompiledSearch, String> {
    let normalized_query = query.replace("\r\n", "\n");
    let pattern = TextQuery {
        query: normalized_query.clone(),
        case_sensitive: !case_insensitive,
        whole_word: options.whole_word,
        regex: options.regex,
        ..TextQuery::default()
    }
    .pattern()
    .map_err(|error| format!("{error:#}"))?;
    let replacement_pattern = pattern.clone();
    let scan_pattern = pattern.clone();
    let literal_needle = (!options.regex && !options.whole_word && !case_insensitive)
        .then(|| normalized_query.clone());
    let is_multiline_pattern = options.regex
        && (normalized_query.contains('\n')
            || normalized_query.contains("\\n")
            || normalized_query.contains("\\r")
            || normalized_query.contains("(?s)"));

    let scan_pattern_rope = scan_pattern.clone();
    Ok(CompiledSearch::new(
        move |text, scope| scan(&scan_pattern, text, scope),
        move |text, ranges, replacement| {
            let replacement = if replacement.contains("\r\n") {
                Cow::Owned(replacement.replace("\r\n", "\n"))
            } else {
                Cow::Borrowed(replacement)
            };
            if !options.regex {
                if replacement.len().saturating_mul(ranges.len()) > MAX_REPLACE_BYTES {
                    return Err(t!("editor.find_limit").to_string());
                }
                return Ok(vec![replacement.into_owned(); ranges.len()]);
            }
            let template = Replacement::parse(&replacement_pattern, &replacement)?;
            let mut expanded = Vec::with_capacity(ranges.len());
            let mut bytes = 0;
            let started = Instant::now();
            for range in ranges {
                if started.elapsed() > SEARCH_BUDGET {
                    return Err(t!("locator.search_timeout").to_string());
                }
                let captures = replacement_pattern
                    .captures_from_pos(text, range.start)
                    .map_err(|_| t!("locator.search_timeout").to_string())?
                    .filter(|captures| captures.get(0).is_some_and(|hit| hit.range() == *range))
                    .ok_or_else(|| t!("locator.stale").to_string())?;
                let replacement = template.expand(&captures, MAX_REPLACE_BYTES - bytes)?;
                bytes += replacement.len();
                expanded.push(replacement);
            }
            Ok(expanded)
        },
    )
    .with_rope_scanner(
        move |rope, scope, cancel| {
            if let Some(needle) = literal_needle.as_deref() {
                return scan_literal_rope(needle, rope, scope, cancel);
            }
            scan_regex_rope(
                &scan_pattern_rope,
                &normalized_query,
                is_multiline_pattern,
                rope,
                scope,
                cancel,
            )
        },
        move |rope, ranges, replacement| {
            let replacement = if replacement.contains("\r\n") {
                Cow::Owned(replacement.replace("\r\n", "\n"))
            } else {
                Cow::Borrowed(replacement)
            };
            if !options.regex {
                if replacement.len().saturating_mul(ranges.len()) > MAX_REPLACE_BYTES {
                    return Err(t!("editor.find_limit").to_string());
                }
                return Ok(vec![replacement.into_owned(); ranges.len()]);
            }
            let template = Replacement::parse(&pattern, &replacement)?;
            let mut expanded = Vec::with_capacity(ranges.len());
            let mut bytes = 0;
            let started = Instant::now();
            for range in ranges {
                if started.elapsed() > BACKGROUND_SEARCH_BUDGET {
                    return Err(t!("locator.search_timeout").to_string());
                }
                let slice = rope.slice(range.clone()).to_string();
                let captures = pattern
                    .captures_from_pos(slice.as_str(), 0)
                    .map_err(|_| t!("locator.search_timeout").to_string())?
                    .filter(|captures| {
                        captures
                            .get(0)
                            .is_some_and(|hit| hit.start() == 0 && hit.end() == slice.len())
                    })
                    .ok_or_else(|| t!("locator.stale").to_string())?;
                let replacement = template.expand(&captures, MAX_REPLACE_BYTES - bytes)?;
                bytes += replacement.len();
                expanded.push(replacement);
            }
            Ok(expanded)
        },
    ))
}

fn scan_literal_rope(
    needle: &str,
    rope: &Rope,
    scope: Option<&Range<usize>>,
    cancel: &AtomicBool,
) -> Result<Vec<Range<usize>>, String> {
    if needle.is_empty() {
        return Err(t!("editor.find_empty_matches").to_string());
    }
    let len = rope.len();
    let base = scope.map_or(0, |r| rope.floor_char_boundary(r.start.min(len)));
    let end = scope
        .map_or(len, |r| rope.ceil_char_boundary(r.end.min(len)))
        .max(base);
    if base >= end {
        return Ok(Vec::new());
    }
    let finder = memchr::memmem::Finder::new(needle.as_bytes());
    let needle_len = needle.len();
    let overlap_len = needle_len.saturating_sub(1);
    let mut ranges = Vec::new();
    let mut overlap = Vec::<u8>::with_capacity(overlap_len);
    let mut chunk_offset = base;
    let mut next_min_start = base;

    for chunk in rope.slice(base..end).chunks() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let chunk_bytes = chunk.as_bytes();
        if !overlap.is_empty() {
            let take = chunk_bytes.len().min(overlap_len);
            let combined_len = overlap.len() + take;
            let mut bridge = Vec::with_capacity(combined_len);
            bridge.extend_from_slice(&overlap);
            bridge.extend_from_slice(&chunk_bytes[..take]);
            let bridge_base = chunk_offset - overlap.len();
            let mut pos = 0;
            while let Some(found) = finder.find(&bridge[pos..]) {
                let start = bridge_base + pos + found;
                let stop = start + needle_len;
                if start >= next_min_start && stop <= end {
                    if ranges.len() == MAX_MATCHES {
                        return Err(t!("editor.find_limit").to_string());
                    }
                    ranges.push(start..stop);
                    next_min_start = stop;
                }
                pos += found + 1;
            }
        }
        let mut pos = next_min_start.saturating_sub(chunk_offset);
        while pos + needle_len <= chunk_bytes.len() {
            let Some(found) = finder.find(&chunk_bytes[pos..]) else {
                break;
            };
            let start = chunk_offset + pos + found;
            let stop = start + needle_len;
            if start >= next_min_start {
                if ranges.len() == MAX_MATCHES {
                    return Err(t!("editor.find_limit").to_string());
                }
                ranges.push(start..stop);
                next_min_start = stop;
            }
            pos += found + needle_len.max(1);
        }
        chunk_offset += chunk_bytes.len();
        overlap.clear();
        if overlap_len > 0 {
            let start_tail = chunk_bytes.len().saturating_sub(overlap_len);
            overlap.extend_from_slice(&chunk_bytes[start_tail..]);
        }
    }
    Ok(ranges)
}

fn scan_regex_rope(
    pattern: &Regex,
    raw_query: &str,
    is_multiline_pattern: bool,
    rope: &Rope,
    scope: Option<&Range<usize>>,
    cancel: &AtomicBool,
) -> Result<Vec<Range<usize>>, String> {
    let len = rope.len();
    let base = scope.map_or(0, |r| rope.floor_char_boundary(r.start.min(len)));
    let end = scope
        .map_or(len, |r| rope.ceil_char_boundary(r.end.min(len)))
        .max(base);
    if base >= end {
        return Ok(Vec::new());
    }
    let scoped = rope.slice(base..end);
    if scoped.len() <= 64 * 1024 || (is_multiline_pattern && scoped.len() <= 32 * 1024 * 1024) {
        let text = scoped.to_string();
        return scan_with_budget(pattern, &text, base, None, BACKGROUND_SEARCH_BUDGET, cancel);
    }
    if is_multiline_pattern {
        return Err(t!("editor.find_limit").to_string());
    }

    let started = Instant::now();
    let mut ranges = Vec::new();
    let mut had_empty = false;
    let overlap = raw_query
        .len()
        .saturating_mul(4)
        .max(LONG_LINE_SCAN_OVERLAP_BYTES)
        .min(LONG_LINE_SCAN_CHUNK_BYTES / 2);
    let mut line_offset = 0usize;

    for (row, line) in scoped.lines(LineType::LF).enumerate() {
        if (row & 127) == 0 {
            if cancel.load(Ordering::Relaxed) {
                return Ok(ranges);
            }
            if started.elapsed() > BACKGROUND_SEARCH_BUDGET {
                return Err(t!("locator.search_timeout").to_string());
            }
        }
        let line_len = line.len();
        if line_len <= LONG_LINE_SCAN_CHUNK_BYTES {
            let line_str = line.to_string();
            match scan_with_budget(
                pattern,
                &line_str,
                base + line_offset,
                None,
                BACKGROUND_SEARCH_BUDGET.saturating_sub(started.elapsed()),
                cancel,
            ) {
                Ok(hits) => {
                    if ranges.len() + hits.len() > MAX_MATCHES {
                        return Err(t!("editor.find_limit").to_string());
                    }
                    ranges.extend(hits);
                }
                Err(err) if err == t!("editor.find_empty_matches").to_string() => {
                    had_empty = true;
                }
                Err(err) => return Err(err),
            }
        } else {
            let mut win_start = 0usize;
            let mut next_min_start = 0usize;
            while win_start < line_len {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(ranges);
                }
                if started.elapsed() > BACKGROUND_SEARCH_BUDGET {
                    return Err(t!("locator.search_timeout").to_string());
                }
                let win_end =
                    line.ceil_char_boundary((win_start + LONG_LINE_SCAN_CHUNK_BYTES).min(line_len));
                let chunk_str = line.slice(win_start..win_end).to_string();
                let chunk_hits = match scan_with_budget(
                    pattern,
                    &chunk_str,
                    0,
                    None,
                    BACKGROUND_SEARCH_BUDGET.saturating_sub(started.elapsed()),
                    cancel,
                ) {
                    Ok(hits) => hits,
                    Err(err) if err == t!("editor.find_empty_matches").to_string() => {
                        had_empty = true;
                        Vec::new()
                    }
                    Err(err) => return Err(err),
                };
                for hit in chunk_hits {
                    let abs_start = win_start + hit.start;
                    let abs_end = win_start + hit.end;
                    if abs_start >= next_min_start {
                        if ranges.len() == MAX_MATCHES {
                            return Err(t!("editor.find_limit").to_string());
                        }
                        ranges.push(base + line_offset + abs_start..base + line_offset + abs_end);
                        next_min_start = abs_end;
                    }
                }
                if win_end >= line_len {
                    break;
                }
                let next_start = line.floor_char_boundary(win_end.saturating_sub(overlap));
                win_start = next_start.max(line.ceil_char_boundary(win_start + 1));
            }
        }
        line_offset += line_len;
    }

    if ranges.is_empty() && had_empty {
        return Err(t!("editor.find_empty_matches").to_string());
    }
    Ok(ranges)
}

pub(super) fn scan(
    pattern: &Regex,
    text: &str,
    scope: Option<&Range<usize>>,
) -> Result<Vec<Range<usize>>, String> {
    scan_with_budget(
        pattern,
        text,
        0,
        scope,
        SEARCH_BUDGET,
        &AtomicBool::new(false),
    )
}

fn scan_with_budget(
    pattern: &Regex,
    text: &str,
    base_offset: usize,
    scope: Option<&Range<usize>>,
    budget: Duration,
    cancel: &AtomicBool,
) -> Result<Vec<Range<usize>>, String> {
    let mut ranges = Vec::new();
    let mut empty = false;
    let mut next = scope.map_or(0, |range| range.start);
    if !text.is_char_boundary(next) {
        return Err(t!("locator.stale").to_string());
    }
    let started = Instant::now();
    while let Some(hit) = pattern
        .find_from_pos(text, next)
        .map_err(|_| t!("locator.search_timeout").to_string())?
    {
        if cancel.load(Ordering::Relaxed) {
            return Ok(ranges);
        }
        if started.elapsed() > budget {
            return Err(t!("locator.search_timeout").to_string());
        }
        let range = hit.range();
        if scope.is_some_and(|scope| range.start >= scope.end) {
            break;
        }
        if range.is_empty() {
            empty = true;
            let Some(character) = text[range.end..].chars().next() else {
                break;
            };
            next = range.end + character.len_utf8();
            continue;
        }
        next = range.end;
        if scope.is_some_and(|scope| range.end > scope.end) {
            continue;
        }
        if ranges.len() == MAX_MATCHES {
            return Err(t!("editor.find_limit").to_string());
        }
        ranges.push(base_offset + range.start..base_offset + range.end);
    }
    if ranges.is_empty() && empty {
        return Err(t!("editor.find_empty_matches").to_string());
    }
    Ok(ranges)
}

enum ReplacementPart<'a> {
    Text(&'a str),
    Group(usize),
}

struct Replacement<'a>(Vec<ReplacementPart<'a>>);

impl<'a> Replacement<'a> {
    fn parse(pattern: &Regex, mut text: &'a str) -> Result<Self, String> {
        let names = pattern.capture_names().collect::<Vec<_>>();
        let mut parts = Vec::new();
        while let Some((prefix, rest)) = text.split_once('$') {
            parts.push(ReplacementPart::Text(prefix));
            if let Some(rest) = rest.strip_prefix('$') {
                parts.push(ReplacementPart::Text("$"));
                text = rest;
                continue;
            }
            let (name, remaining) = if let Some(braced) = rest.strip_prefix('{') {
                braced
                    .split_once('}')
                    .ok_or_else(|| t!("editor.find_capture", capture = rest).to_string())?
            } else {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                if digits == 0 {
                    parts.push(ReplacementPart::Text("$"));
                    text = rest;
                    continue;
                }
                rest.split_at(digits)
            };
            let index = name
                .parse::<usize>()
                .ok()
                .filter(|index| *index < names.len())
                .or_else(|| names.iter().position(|candidate| *candidate == Some(name)))
                .ok_or_else(|| t!("editor.find_capture", capture = name).to_string())?;
            parts.push(ReplacementPart::Group(index));
            text = remaining;
        }
        parts.push(ReplacementPart::Text(text));
        Ok(Self(parts))
    }

    fn expand(&self, captures: &Captures<'_, str>, remaining: usize) -> Result<String, String> {
        let mut result = String::new();
        for part in &self.0 {
            let text = match part {
                ReplacementPart::Text(text) => text,
                ReplacementPart::Group(index) => captures.get(*index).map_or("", |m| m.as_str()),
            };
            if text.len() > remaining - result.len() {
                return Err(t!("editor.find_limit").to_string());
            }
            result.push_str(text);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, process::Command, sync::Arc};

    use anyhow::Result;
    use gpui::{
        AppContext as _, Entity, EntityInputHandler as _, Focusable as _, TestAppContext,
        TestDispatcher, VisualTestContext, px, size,
    };
    use gpui_base::input::EditorState;
    use gpui_component::{ActiveTheme as _, Colorize as _, Root, ThemeMode, input::Editor};

    use super::*;
    use crate::{
        config::ConfigFile,
        repository::{Location, Store},
        workspace::{SaveFile, Workspace, WorkspaceView},
    };

    fn frame(visual: &mut VisualTestContext) {
        visual.executor().advance_clock(Duration::from_millis(20));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }

    #[track_caller]
    fn wait(visual: &mut VisualTestContext, mut ready: impl FnMut(&mut VisualTestContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            frame(visual);
            if ready(visual) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for editor update"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn with_file(
        text: impl AsRef<[u8]>,
        test: impl FnOnce(&mut VisualTestContext, &Entity<Workspace>, &Entity<EditorState>),
    ) -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(root.join("plain.txt"), text)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(980.), px(630.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(PathBuf::from("plain.txt")),
                    },
                    window,
                    cx,
                )
            });
        });
        wait(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).active_file().is_some())
        });
        let editor = visual.update(|window, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| editor.focus(window, cx));
            editor
        });
        frame(visual);
        test(visual, &workspace, &editor);
        Ok(())
    }

    #[test]
    fn malformed_utf8_edits_preserve_bytes_and_report_encoding_on_hover() -> Result<()> {
        let bytes =
            b"\xef\xbb\xbf[INFO] Request completed. Response: a\xffb\r\nLiteral: \xef\xbf\xbd\r\n";
        let display = "[INFO] Request completed. Response: a�b\nLiteral: �\n";
        let bad = display.find('�').unwrap();
        with_file(bytes, |visual, workspace, editor| {
            let tooltip = "status-file-encoding-tooltip";
            assert!(visual.debug_bounds(tooltip).is_none());
            let encoding = visual.debug_bounds("status-file-encoding").unwrap();
            visual.simulate_mouse_move(encoding.center(), None, Default::default());
            wait(visual, |visual| visual.debug_bounds(tooltip).is_some());
            visual.simulate_mouse_move(gpui::point(px(1.), px(1.)), None, Default::default());
            wait(visual, |visual| visual.debug_bounds(tooltip).is_none());
            let path = visual.update(|window, cx| {
                let workspace = workspace.read(cx);
                assert!(editor.read(cx).is_editable());
                assert_eq!(editor.read(cx).text().to_string(), display);
                assert_eq!(editor.read(cx).invalid_utf8().len(), 1);
                assert_eq!(editor.read(cx).invalid_utf8()[0].offset(), bad);
                let path = workspace
                    .repository
                    .as_ref()
                    .unwrap()
                    .root
                    .join("plain.txt");
                editor.update(cx, |editor, cx| {
                    editor.set_selected_range(bad - 1..bad - 1, cx);
                    editor.focus(window, cx);
                });
                path
            });
            visual.update(|window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.replace_text_in_range(None, "测试", window, cx);
                });
            });
            let mut edited = display.to_owned();
            edited.insert_str(bad - 1, "测试");
            visual.update(|window, cx| {
                assert_eq!(editor.read(cx).text(), edited.as_str());
                workspace.update(cx, |workspace, cx| workspace.save(&SaveFile, window, cx));
            });
            let expected = [&bytes[..bad + 2], "测试".as_bytes(), &bytes[bad + 2..]].concat();
            wait(visual, |_| fs::read(&path).unwrap() == expected);
            visual.update(|_, cx| assert_eq!(editor.read(cx).invalid_utf8()[0].offset(), bad + 6));

            visual.simulate_keystrokes("alt-down");
            visual.update(|window, cx| {
                assert!(
                    editor
                        .read(cx)
                        .text()
                        .to_string()
                        .starts_with("Literal: �\n")
                );
                workspace.update(cx, |workspace, cx| workspace.save(&SaveFile, window, cx));
            });
            let line_end = expected.iter().position(|&byte| byte == b'\n').unwrap() + 1;
            let moved = [
                &expected[..3],
                &expected[line_end..],
                &expected[3..line_end],
            ]
            .concat();
            wait(visual, |_| fs::read(&path).unwrap() == moved);
            visual.update(|window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.replay_text_history(true, window, cx)
                });
            });
            visual.update(|window, cx| {
                assert_eq!(editor.read(cx).text(), edited.as_str());
                workspace.update(cx, |workspace, cx| workspace.save(&SaveFile, window, cx));
            });
            wait(visual, |_| fs::read(&path).unwrap() == expected);

            let encoding = visual.debug_bounds("status-file-encoding").unwrap();
            visual.simulate_mouse_move(encoding.center(), None, Default::default());
            wait(visual, |visual| visual.debug_bounds(tooltip).is_some());

            // An external repair clears the byte marker and dismisses the open tooltip.
            let repaired = "[INFO] Request completed. Response: a\0b\n";
            fs::write(&path, repaired).unwrap();
            visual.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.sync_document_paths(vec!["plain.txt".into()], window, cx);
                });
            });
            wait(visual, |visual| {
                visual.update(|_, cx| editor.read(cx).text() == repaired)
            });
            visual.update(|_, cx| {
                assert!(editor.read(cx).is_editable());
                assert!(editor.read(cx).invalid_utf8().is_empty());
            });
            wait(visual, |visual| visual.debug_bounds(tooltip).is_none());
        })
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn shift_insert_pastes_into_source_and_find() -> Result<()> {
        let source = "alpha needle beta\n";
        with_file(source, |visual, _, editor| {
            for paste in ["ctrl-v", "shift-insert"] {
                visual.update(|window, cx| {
                    editor.update(cx, |editor, cx| {
                        editor.focus(window, cx);
                        editor.set_selected_range(0..5, cx);
                    });
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string("needle".into()));
                });
                visual.simulate_keystrokes(paste);
                visual.update(|_, cx| {
                    assert_eq!(editor.read(cx).text(), "needle needle beta\n");
                });
                visual.simulate_keystrokes("ctrl-z");
                visual.update(|_, cx| assert_eq!(editor.read(cx).text(), source));
            }
            visual.update(|_, cx| {
                editor.update(cx, |editor, cx| editor.set_selected_range(0..0, cx));
            });
            visual.simulate_keystrokes("ctrl-f");
            frame(visual);
            visual.update(|window, cx| assert!(Editor::search_has_focus(editor, window, cx)));
            visual.simulate_keystrokes("shift-insert");
            frame(visual);
            visual.update(|_, cx| {
                assert_eq!(editor.read(cx).search_session().query, "needle");
                assert_eq!(editor.read(cx).search_session().matcher.len(), 1);
                assert_eq!(editor.read(cx).text(), source);
            });
        })
    }

    #[test]
    fn advanced_find_multiline_fields_keep_navigation_and_replace_focus() -> Result<()> {
        let source = "foo\r\nbar\r\nfoo\r\nbar\r\n";
        with_file(source, |visual, workspace, editor| {
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-shift-f"
            } else {
                "ctrl-h"
            });
            frame(visual);
            visual.update(|window, cx| assert!(Editor::search_has_focus(editor, window, cx)));
            visual.simulate_input("foo");
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            });
            visual.simulate_input("bar");
            frame(visual);
            visual.update(|_, cx| {
                let session = editor.read(cx).search_session();
                assert_eq!(session.query, "foo\nbar");
                assert_eq!(session.matcher.len(), 2);
            });
            visual.simulate_keystrokes("enter shift-enter tab");
            frame(visual);
            visual.update(|window, cx| assert!(Editor::search_has_focus(editor, window, cx)));
            visual.simulate_input("first\r\nsecond");
            visual.update(|_, cx| assert_eq!(editor.read(cx).search_session().query, "foo\nbar"));
            visual.simulate_keystrokes("enter");
            frame(visual);
            visual.update(|_, cx| {
                let actual = editor.read(cx).text().to_string();
                assert_eq!(actual, "first\nsecond\nfoo\nbar\n");
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(
                    file.document.encode_text(&actual),
                    b"first\r\nsecond\r\nfoo\r\nbar\r\n"
                );
            });
        })
    }

    #[test]
    fn find_bar_keeps_default_field_geometry_and_folds_options_when_narrow() -> Result<()> {
        with_file("foo\nbar\n", |visual, _, editor| {
            let (find, replace) = if cfg!(target_os = "macos") {
                ("cmd-f", "cmd-shift-f")
            } else {
                ("ctrl-f", "ctrl-h")
            };
            visual.simulate_keystrokes(find);
            frame(visual);
            let collapsed = visual.debug_bounds("find-query-field").unwrap();
            let default_height = visual.update(|window, _| window.rem_size() * 2.);
            assert_eq!(collapsed.size.height, default_height);
            assert!(visual.debug_bounds("find-replacement-field").is_none());

            visual.simulate_keystrokes(replace);
            frame(visual);
            let search = visual.debug_bounds("find-query-field").unwrap();
            let replacement = visual.debug_bounds("find-replacement-field").unwrap();
            assert_eq!(search, collapsed);
            assert_eq!(search.size, replacement.size);
            assert_eq!(search.left(), replacement.left());
            assert_eq!(replacement.top() - search.bottom(), px(4.));

            visual.simulate_input("one\ntwo\nthree\nfour");
            frame(visual);
            assert_eq!(visual.debug_bounds("find-query-field"), Some(search));
            assert_eq!(
                visual.debug_bounds("find-replacement-field"),
                Some(replacement)
            );

            let window_width = visual.update(|window, _| window.viewport_size().width);
            let panel = visual.debug_bounds("find-bar").unwrap();
            visual.simulate_resize(size(window_width - panel.size.width + px(260.), px(630.)));
            frame(visual);
            frame(visual);
            let search = visual.debug_bounds("find-query-field").unwrap();
            let replacement = visual.debug_bounds("find-replacement-field").unwrap();
            assert_eq!(search.size, replacement.size);
            assert_eq!(search.size.height, default_height);
            let options = visual
                .debug_bounds("find-options-trigger")
                .expect("narrow match options");
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                for case_insensitive in [true, false] {
                    visual.update(|_, cx| {
                        crate::workspace::apply_theme(mode, cx);
                        editor.update(cx, |editor, cx| {
                            editor.set_find_query(
                                "foo",
                                case_insensitive,
                                SearchOptions::default(),
                                cx,
                            );
                        });
                    });
                    frame(visual);
                    visual.update(|window, cx| {
                        let theme = cx.theme();
                        let fill = crate::workspace::search_field_background(cx);
                        for (selector, bounds) in [
                            ("find-query-field", search),
                            ("find-replacement-field", replacement),
                        ] {
                            let scaled = bounds.scale(window.scale_factor());
                            assert!(
                                window.painted_quads().iter().any(|quad| {
                                    quad.bounds == scaled
                                        && quad.background.as_solid() == Some(fill)
                                }),
                                "missing translucent search background for {selector} in {mode:?}"
                            );
                        }
                        let center = options.center().scale(window.scale_factor());
                        let fill =
                            gpui::Background::from(theme.primary.mix_oklab(theme.popover, 0.33));
                        let selected = window
                            .painted_quads()
                            .iter()
                            .any(|quad| quad.bounds.contains(&center) && quad.background == fill);
                        assert_eq!(selected, !case_insensitive, "{mode:?}");
                    });
                }
            }
            visual.simulate_click(options.center(), gpui::Modifiers::none());
            frame(visual);
            assert!(visual.debug_bounds("find-options-actions").is_some());
        })
    }

    #[test]
    fn advanced_find_retains_regex_and_maps_the_selection_scope() -> Result<()> {
        let source = "foo1 xfoo2\nfoo3 foo4\nfoo5\n";
        with_file(source, |visual, _, editor| {
            visual.update(|window, cx| {
                editor.update(cx, |state, cx| {
                    let start = source.find("foo3").unwrap();
                    let end = source.find("\nfoo5").unwrap();
                    state.set_selected_range_with_direction(start..end, true, cx);
                    state.open_search(false, cx);
                    state.set_find_in_selection(true, cx);
                    let options = SearchOptions {
                        regex: true,
                        whole_word: true,
                    };
                    state.set_find_query(r"foo(?<n>\d)", false, options, cx);
                    assert_eq!(state.search_session().matcher.len(), 2);
                    state.next_search_match(cx);
                    assert!(state.explicit_search_selection().is_none());
                    state.edit_ranges(&[(0..0, "😀 ".to_owned())], window, cx);
                    assert_eq!(state.search_session().matcher.len(), 2);
                    assert_eq!(
                        state.replace_all_search_matches("${unknown}", window, cx),
                        0
                    );
                    assert_eq!(state.replace_all_search_matches("bar${n}$$", window, cx), 2);
                    assert_eq!(
                        state.text().to_string(),
                        format!("😀 {}", source.replace("foo3 foo4", "bar3$ bar4$"))
                    );
                    state.set_find_query("(", false, options, cx);
                    assert!(state.search_session().matcher.error().is_some());
                    assert_eq!(state.replace_all_search_matches("", window, cx), 0);
                });
            });
            frame(visual);
            visual.update(|window, cx| {
                editor.update(cx, |state, cx| {
                    state.close_search(cx);
                    state.focus(window, cx);
                })
            });
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-z"
            } else {
                "ctrl-z"
            });
            visual.update(|_, cx| {
                assert_eq!(editor.read(cx).text().to_string(), format!("😀 {source}"))
            });
        })
    }

    #[test]
    fn selection_highlight_is_literal_and_find_selection_does_not_trigger_it() -> Result<()> {
        let source = "foo Foo xfoo foo\n";
        with_file(source, |visual, workspace, editor| {
            let ranges = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .selection_highlight
                        .test_ranges(cx)
                })
            };
            visual.simulate_keystrokes("home shift-right shift-right shift-right");
            wait(visual, |visual| ranges(visual) == [9..12, 13..16]);
            visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), 0..3));
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            });
            frame(visual);
            assert!(ranges(visual).is_empty());
            visual.simulate_keystrokes("enter escape");
            frame(visual);
            assert!(ranges(visual).is_empty());
            visual.update(|_, cx| assert!(editor.read(cx).explicit_search_selection().is_none()));
            visual.simulate_keystrokes("home shift-right shift-right shift-right");
            wait(visual, |visual| ranges(visual) == [9..12, 13..16]);
            visual.deactivate_window();
            frame(visual);
            assert!(ranges(visual).is_empty());
        })
    }

    #[test]
    fn find_alt_enter_status_bar_and_selection_highlight_integrate_with_multi_cursor() -> Result<()>
    {
        let source = "foo bar foo baz foo\n";
        with_file(source, |visual, workspace, editor| {
            let ranges = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .selection_highlight
                        .test_ranges(cx)
                })
            };

            // Incremental Cmd/Ctrl+D selects 2 "foo"s while selection_highlight highlights the 3rd.
            let select_next = if cfg!(target_os = "macos") {
                "cmd-d"
            } else {
                "ctrl-d"
            };
            visual.update(|_, cx| {
                editor.update(cx, |state, cx| state.set_selected_range(1..1, cx));
            });
            visual.simulate_keystrokes(select_next);
            visual.simulate_keystrokes(select_next);
            frame(visual);
            wait(visual, |visual| ranges(visual) == [16..19]);

            let multi_status: &'static str = Box::leak(
                format!(
                    "status-file-position: {}",
                    t!("status.selections_chars", count = 2, chars = 6)
                )
                .into_boxed_str(),
            );
            assert!(visual.debug_bounds(multi_status).is_some());

            // Escape collapses to 1 cursor and restores Ln X:Y status.
            visual.simulate_keystrokes("escape");
            frame(visual);
            assert!(
                visual
                    .debug_bounds("status-file-position: Ln 1:4")
                    .is_some()
            );

            // Find Alt+Enter converts all matches into multi-cursors and leaves Find visible.
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            });
            frame(visual);
            visual.simulate_input("foo");
            frame(visual);
            visual.simulate_keystrokes("alt-enter");
            frame(visual);
            visual.update(|window, cx| {
                assert!(!Editor::search_has_focus(editor, window, cx));
                assert!(editor.read(cx).focus_handle(cx).is_focused(window));
                assert!(editor.read(cx).search_session().open);
                assert_eq!(
                    editor.read(cx).selection_endpoints().collect::<Vec<_>>(),
                    vec![(0, 3), (8, 11), (16, 19)]
                );
            });
            let all_status: &'static str = Box::leak(
                format!(
                    "status-file-position: {}",
                    t!("status.selections_chars", count = 3, chars = 9)
                )
                .into_boxed_str(),
            );
            assert!(visual.debug_bounds(all_status).is_some());

            // First Escape collapses multi-cursors (now 1 cursor, Find still open); second closes Find.
            visual.simulate_keystrokes("escape");
            frame(visual);
            visual.update(|_, cx| {
                assert_eq!(editor.read(cx).selection_endpoints().count(), 1);
                assert!(editor.read(cx).search_session().open);
            });
            visual.simulate_keystrokes("escape");
            frame(visual);
            visual.update(|_, cx| assert!(!editor.read(cx).search_session().open));

            // Collapsed multi-cursors show cursor count in status bar.
            let add_cursor = if cfg!(target_os = "macos") {
                "cmd-d"
            } else {
                "ctrl-d"
            };
            let _ = add_cursor;
            visual.update(|_, cx| {
                editor.update(cx, |state, cx| {
                    state.set_selected_range(1..1, cx);
                    state.add_selection(9..9, cx);
                });
            });
            frame(visual);
            let cursor_status: &'static str = Box::leak(
                format!("status-file-position: {}", t!("status.cursors", count = 2))
                    .into_boxed_str(),
            );
            assert!(visual.debug_bounds(cursor_status).is_some());
        })
    }

    #[test]
    fn vim_mode_keeps_ctrl_d_ctrl_u_and_ignores_alt_click_multi_cursor() -> Result<()> {
        let source = "foo\n".repeat(40);
        with_file(&source, |visual, workspace, editor| {
            visual.update(|window, cx| {
                workspace.update(cx, |ws, cx| ws.toggle_vim_mode(window, cx));
            });
            frame(visual);
            visual.update(|_, cx| {
                assert!(workspace.read(cx).config.current().keyboard.vim_mode);
            });

            visual.simulate_keystrokes("ctrl-d");
            frame(visual);
            visual.update(|_, cx| {
                let state = editor.read(cx);
                assert_eq!(state.selection_endpoints().count(), 1);
                assert!(state.cursor_position().line > 0);
            });

            visual.simulate_keystrokes("ctrl-u");
            frame(visual);
            visual.update(|_, cx| {
                let state = editor.read(cx);
                assert_eq!(state.selection_endpoints().count(), 1);
                assert_eq!(state.cursor_position().line, 0);
            });

            let target =
                visual.update(|_, cx| editor.read(cx).range_to_bounds(&(8..9)).unwrap().center());
            visual.simulate_click(
                target,
                gpui::Modifiers {
                    alt: true,
                    ..Default::default()
                },
            );
            frame(visual);
            visual.update(|_, cx| {
                assert_eq!(editor.read(cx).selection_endpoints().count(), 1);
            });
        })
    }

    #[test]
    fn editor_find_floats_over_content_with_top_inset_scroll_and_clearance() -> Result<()> {
        let source = (0..120)
            .map(|i| format!("line {i} marker_{i}\n"))
            .collect::<String>();
        with_file(&source, |visual, _, editor| {
            let find = if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            };
            let settle_frames = |visual: &mut VisualTestContext| {
                for _ in 0..20 {
                    visual.executor().advance_clock(Duration::from_millis(25));
                    visual.run_until_parked();
                    visual.update(|window, cx| {
                        window.simulate_next_frame(cx);
                        window.draw(cx).clear(cx);
                    });
                }
            };
            settle_frames(visual);

            let initial_bounds = visual.update(|_, cx| editor.read(cx).input_bounds());
            let initial_offset = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert_eq!(initial_offset, px(0.));

            // Opening at top floats over editor without shrinking it and shifts immediately.
            visual.simulate_keystrokes(find);
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let bar_bounds = visual.debug_bounds("find-bar").expect("find bar rendered");
            let open_bounds = visual.update(|_, cx| editor.read(cx).input_bounds());
            assert_eq!(open_bounds.size.height, initial_bounds.size.height);
            let open_offset = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                (open_offset - bar_bounds.size.height).abs() <= px(2.),
                "opening at top should immediately shift into positive top inset: offset={open_offset}, bar_height={}",
                bar_bounds.size.height
            );

            // Verify partial_scroll stays active with a separate overlay pass when floating Find is open.
            let partial = visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
                let mut key = gpui::PartialFrame::default();
                window.rendered_scene().partial_frame(&mut key)
            });
            assert!(
                matches!(partial, Some((_, _, Some(_)))),
                "floating editor find must keep partial_scroll active with a separate overlay, got {partial:?}"
            );

            // Jumping to line 0 leaves top clearance >= search bar height.
            visual.simulate_input("marker_0");
            settle_frames(visual);
            let match_bounds = visual
                .update(|_, cx| editor.read(cx).range_to_bounds(&(7..15)))
                .expect("marker_0 bounds");
            assert!(
                match_bounds.top() >= bar_bounds.bottom() - px(1.),
                "line 0 match must clear floating bar: match={match_bounds:?}, bar={bar_bounds:?}"
            );

            // Closing while in the top-inset region snaps immediately back to 0 without animation.
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            let closed_offset = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                closed_offset.abs() <= px(1.),
                "closing from top-inset region must immediately return to 0, got {closed_offset}"
            );

            // Closing via Escape while focus is in the Editor must also immediately reset inset to 0.
            visual.simulate_keystrokes(find);
            settle_frames(visual);
            let open_again = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(open_again > px(20.));
            visual.update(|window, cx| editor.update(cx, |ed, cx| ed.focus(window, cx)));
            frame(visual);
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            let escaped_offset = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                escaped_offset.abs() <= px(1.),
                "Escape from editor focus must immediately reset top inset to 0, got {escaped_offset}"
            );
            // Negative space is cancelled: upward scroll wheel stays clamped at 0.
            let editor_center = visual.update(|_, cx| editor.read(cx).input_bounds().center());
            visual.simulate_event(gpui::ScrollEvent {
                position: editor_center,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(120.))),
                ..Default::default()
            });
            settle_frames(visual);
            let after_up = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                after_up <= px(0.5),
                "upward scroll after close must stay clamped at 0, got {after_up}"
            );

            // Replace mode expands top inset immediately at top and closes cleanly back to 0.
            let replace = if cfg!(target_os = "macos") {
                "cmd-shift-f"
            } else {
                "ctrl-h"
            };
            visual.simulate_keystrokes(replace);
            settle_frames(visual);
            let replace_bar = visual.debug_bounds("find-bar").expect("replace bar");
            let replace_offset = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                (replace_offset - replace_bar.size.height).abs() <= px(2.),
                "replace mode at top should immediately expand inset: offset={replace_offset}, bar={replace_bar:?}"
            );
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            let after_replace_close = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                after_replace_close.abs() <= px(1.),
                "closing replace mode must immediately return to 0, got {after_replace_close}"
            );

            // Opening while scrolled down must NOT shift scroll_offset.y.
            visual.update(|_, cx| {
                editor.update(cx, |state, cx| {
                    state.set_selected_range(
                        source.find("marker_60").unwrap()..source.find("marker_60").unwrap(),
                        cx,
                    );
                });
            });
            settle_frames(visual);
            let scrolled_before = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                scrolled_before < px(-50.),
                "expected editor scrolled down, got {scrolled_before}"
            );
            visual.simulate_keystrokes(find);
            settle_frames(visual);
            let scrolled_after = visual.update(|_, cx| editor.read(cx).scroll_offset().y);
            assert!(
                (scrolled_after - scrolled_before).abs() <= px(1.),
                "opening floating find while scrolled down must not jump: before={scrolled_before}, after={scrolled_after}"
            );
        })
    }

    #[test]
    fn scan_regex_rope_long_multibyte_line_stays_on_char_boundaries() {
        let half = "中".repeat((LONG_LINE_SCAN_CHUNK_BYTES / 3) + 100);
        let line = format!("{half}needle{}{half}needle", "文".repeat(10));
        let expected_first = half.len();
        let expected_second = half.len() + "needle".len() + "文".len() * 10 + half.len();
        let rope = Rope::from(line.as_str());
        assert!(rope.len() > LONG_LINE_SCAN_CHUNK_BYTES);

        let pattern = Regex::new("needle").unwrap();
        let cancel = AtomicBool::new(false);
        let hits = scan_regex_rope(&pattern, "needle", false, &rope, None, &cancel).unwrap();
        assert_eq!(
            hits,
            vec![
                expected_first..expected_first + "needle".len(),
                expected_second..expected_second + "needle".len(),
            ]
        );

        // Large raw_query must clamp overlap to half the chunk size without stalling or panicking.
        let huge_query = "x".repeat(LONG_LINE_SCAN_CHUNK_BYTES);
        let huge_hits =
            scan_regex_rope(&pattern, &huge_query, false, &rope, None, &cancel).unwrap();
        assert_eq!(huge_hits, hits);
    }
}
