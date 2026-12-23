#![cfg(any(target_os = "linux", target_os = "windows"))]

use gpui::{
    AppContext as _, ClipboardItem, Context, Entity, EntityInputHandler as _, Focusable as _,
    Modifiers, MouseButton, ParentElement as _, Render, Styled as _, TestAppContext,
    TestDispatcher, VisualTestContext, Window, point, px, size,
};
use gpui_component::{
    Root,
    input::{
        AddCursorBelow, Editor, EditorState, FoldRange, GutterDecoration,
        GutterDecorationPlacement, GutterIcon, GutterIconKind, InlayHint, Input, InputEvent,
        InputState, Position, RenderWhitespace, RopeExt as _, SelectNextOccurrence, Textarea,
        TextareaState,
    },
};

struct EditorView {
    editor: Entity<EditorState>,
    readonly: bool,
}

impl Render for EditorView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        Editor::new(&self.editor)
            .readonly(self.readonly)
            .size_full()
    }
}

fn with_editor(
    text: &str,
    soft_wrap: bool,
    line_clipboard: bool,
    readonly: bool,
    test: impl FnOnce(&mut VisualTestContext, &Entity<EditorState>),
) {
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let mut editor = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| {
            let state = EditorState::new(window, cx)
                .progressive_wrap()
                .soft_wrap(soft_wrap)
                .default_value(text.to_owned());
            if line_clipboard {
                state.line_clipboard().line_commands()
            } else {
                state
            }
        });
        editor = Some(state.clone());
        let root = cx.new(|_| EditorView {
            editor: state,
            readonly,
        });
        Root::new(root, window, cx)
    });
    let editor = editor.unwrap();
    visual.simulate_resize(size(px(360.), px(520.)));
    visual.update(|window, cx| editor.update(cx, |editor, cx| editor.focus(window, cx)));
    draw(visual);
    test(visual, &editor);
}

fn draw(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn text(visual: &mut VisualTestContext, editor: &Entity<EditorState>) -> String {
    visual.update(|_, cx| editor.read(cx).text().to_string())
}

fn clipboard(visual: &mut VisualTestContext) -> String {
    visual.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap()
    })
}

fn select(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorState>,
    range: std::ops::Range<usize>,
) {
    visual.update(|_, cx| editor.update(cx, |editor, cx| editor.set_selected_range(range, cx)));
    draw(visual);
}

#[test]
fn code_screenshot_layout_contains_only_selected_text_including_offscreen_wraps() {
    let long_line = "long wrapped code ".repeat(10);
    let source = format!(
        "prefix 中文\r\n{long_line}\n{}last suffix",
        "\tshort\n".repeat(55)
    );
    with_editor(&source, true, false, false, |visual, editor| {
        visual.simulate_resize(size(px(250.), px(200.)));
        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| editor.set_line_number(false, window, cx));
        });
        let start = "prefix ".len();
        let end = source.len() - " suffix".len();
        select(visual, editor, start..end);
        visual.update(|window, cx| {
            let editor = editor.read(cx);
            let screenshot = editor.code_selection_layout(window, cx, px(4096.)).unwrap();
            let fragments = screenshot
                .lines
                .iter()
                .map(|(_, line)| line.text.as_str())
                .collect::<Vec<_>>();
            assert_eq!(fragments.first(), Some(&"中文"));
            assert_eq!(fragments.last(), Some(&"last"));
            assert!(fragments.len() > 58);
            assert_eq!(
                fragments.concat(),
                format!("中文{long_line}{}last", "\tshort".repeat(55))
            );
            assert_eq!(editor.selected_range(), start..end);
            assert!(editor.code_selection_layout(window, cx, px(100.)).is_none());
        });
    });
}

#[test]
fn code_screenshot_layout_keeps_rectangular_tab_columns_and_blank_rows() {
    with_editor("\tfoo\n\txx\n\n", false, false, false, |visual, editor| {
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_modal_selection(&[(0, 2), (5, 7), (9, 9)], 0, cx);
                editor.set_modal_block(
                    0,
                    vec![(0..2, (2., 0.)), (5..7, (2., 0.)), (9..9, (2., 5.))],
                    0,
                    cx,
                );
            });
        });
        draw(visual);
        visual.update(|window, cx| {
            let editor = editor.read(cx);
            let screenshot = editor.code_selection_layout(window, cx, px(4096.)).unwrap();
            assert_eq!(screenshot.lines.len(), 6);
            for (row, (lines, expected)) in screenshot
                .lines
                .chunks_exact(2)
                .zip(["\tf", "\tx", ""])
                .enumerate()
            {
                assert_eq!(lines[0].1.text.as_str(), (row + 1).to_string());
                assert_eq!(lines[1].1.text.as_str(), expected);
                assert_eq!(lines[1].0.x, screenshot.lines[1].0.x);
            }
            assert_eq!(
                screenshot.lines[5].0.y - screenshot.lines[3].0.y,
                screenshot.line_height
            );
        });
    });
}

#[test]
fn backward_word_delete_removes_one_whitespace_line() {
    for (source, caret, expected, destination) in [
        ("prev  \n \t\nnext", 8, "prev  \nnext", 6),
        ("prev  \r\n \t\r\nnext", 10, "prev  \r\nnext", 6),
        ("prev\n\n\nnext", 6, "prev\n\nnext", 5),
        ("prev\n", 5, "prev", 4),
        ("  \nnext", 1, "\nnext", 0),
    ] {
        with_editor(source, false, false, false, |visual, editor| {
            select(visual, editor, caret..caret);
            visual.simulate_keystrokes("ctrl-backspace");
            assert_eq!(text(visual, editor), expected);
            visual.update(|_, cx| assert_eq!(editor.read(cx).cursor(), destination));
            visual.simulate_keystrokes("ctrl-z");
            assert_eq!(text(visual, editor), source);
            visual.update(|_, cx| assert_eq!(editor.read(cx).cursor(), caret));
        });
    }
    let source = "first\n \nsecond\n\t\nthird";
    with_editor(source, false, false, false, |visual, editor| {
        select(visual, editor, 6..6);
        visual.update(|_, cx| editor.update(cx, |state, cx| state.add_selection(15..15, cx)));
        visual.simulate_keystrokes("ctrl-backspace");
        assert_eq!(text(visual, editor), "first\nsecond\nthird");
        visual.simulate_keystrokes("ctrl-z");
        assert_eq!(text(visual, editor), source);
    });
}

#[test]
fn escape_from_editor_dismisses_find_and_preserves_selection() {
    with_editor("alpha beta alpha", false, false, false, |visual, editor| {
        visual.update(|_, cx| editor.update(cx, |state, cx| state.set_searchable(true, cx)));
        select(visual, editor, 0..5);
        visual.simulate_keystrokes("ctrl-f");
        draw(visual);
        visual.update(|window, cx| {
            assert!(Editor::search_has_focus(editor, window, cx));
            editor.update(cx, |state, cx| state.focus(window, cx));
        });
        visual.simulate_keystrokes("escape");
        draw(visual);
        visual.update(|window, cx| {
            let state = editor.read(cx);
            assert!(!state.search_session().is_active());
            assert!(state.focus_handle(cx).is_focused(window));
            assert_eq!(state.selected_range(), 0..5);
        });
    });
}

#[test]
fn enter_replaces_only_when_the_replacement_field_has_focus() {
    let source = include_str!("fixtures/editor-interactions.ts");
    with_editor(source, false, false, false, |visual, editor| {
        visual.update(|_, cx| editor.update(cx, |state, cx| state.set_searchable(true, cx)));
        visual.simulate_keystrokes("ctrl-h");
        draw(visual);
        visual.simulate_input("auditNeedle");
        draw(visual);
        visual.simulate_keystrokes("enter");
        draw(visual);
        assert_eq!(text(visual, editor), source);
        visual.simulate_keystrokes("shift-enter tab");
        draw(visual);
        visual.simulate_input("FIRST");
        visual.simulate_keystrokes("enter");
        draw(visual);
        assert_eq!(
            text(visual, editor),
            source.replacen("auditNeedle", "FIRST", 1)
        );
        visual.simulate_keystrokes("enter");
        assert_eq!(text(visual, editor), source.replace("auditNeedle", "FIRST"));
    });
}

#[test]
fn find_navigation_keeps_the_selected_match_for_editing_after_escape() {
    let source = format!("// StartAnchor\n{}// EndAnchor", "// filler\n".repeat(105));
    let start = source.find("EndAnchor").unwrap();
    let hit = start..source.len();
    with_editor(&source, false, false, false, |visual, editor| {
        visual.update(|_, cx| editor.update(cx, |state, cx| state.set_searchable(true, cx)));
        select(visual, editor, 0..0);
        visual.simulate_keystrokes("ctrl-f");
        draw(visual);
        visual.simulate_input("EndAnchor");
        draw(visual);
        visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), 0..0));

        visual.simulate_keystrokes("shift-enter");
        draw(visual);
        visual.update(|window, cx| {
            assert!(Editor::search_has_focus(editor, window, cx));
            assert_eq!(editor.read(cx).selected_range(), hit);
            assert_eq!(editor.read(cx).cursor(), start);
        });
        visual.simulate_keystrokes("enter");
        draw(visual);
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor(), hit.end));

        visual.simulate_keystrokes("escape");
        draw(visual);
        visual.update(|window, cx| {
            let state = editor.read(cx);
            assert!(state.focus_handle(cx).is_focused(window));
            assert_eq!(state.selected_range(), hit);
        });
        visual.simulate_keystrokes("right");
        visual.simulate_input("PROBEMARK");
        assert_eq!(text(visual, editor), format!("{source}PROBEMARK"));
    });
}

#[test]
fn single_find_replacement_advances_past_the_inserted_text() {
    let source = include_str!("fixtures/editor-interactions.ts");
    with_editor(source, false, false, false, |visual, editor| {
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.set_search_query("auditNeedle", true, cx);
                assert!(state.replace_current_search_match("auditNeedleX", window, cx));
                assert_eq!(state.search_session().matcher.label(), "2/2");
                assert!(state.replace_current_search_match("auditNeedleX", window, cx));
                assert_eq!(state.search_session().matcher.label(), "1/2");
            });
        });
        assert_eq!(
            text(visual, editor),
            source.replace("auditNeedle", "auditNeedleX")
        );
    });

    for (replacement, expected, next) in [
        ("", "foo", 0..3),
        ("foo", "foofoo", 3..6),
        ("foofoo", "foofoofoo", 6..9),
    ] {
        with_editor("foofoo", false, false, false, |visual, editor| {
            visual.update(|window, cx| {
                editor.update(cx, |state, cx| {
                    state.set_search_query("foo", false, cx);
                    assert!(state.replace_current_search_match(replacement, window, cx));
                    let matcher = &state.search_session().matcher;
                    assert_eq!(matcher.matched_ranges()[matcher.current().unwrap()], next);
                });
            });
            assert_eq!(text(visual, editor), expected);
        });
    }
}

#[test]
fn literal_find_honors_unicode_case_matching() {
    let source = "CAFÉ café K K a.b axb";
    with_editor(source, false, false, false, |visual, editor| {
        visual.update(|_, cx| {
            editor.update(cx, |state, cx| {
                for (query, ignore_case, expected) in [
                    ("café", true, &["CAFÉ", "café"][..]),
                    ("café", false, &["café"][..]),
                    ("k", true, &["K", "K"][..]),
                    ("a.b", true, &["a.b"][..]),
                ] {
                    state.set_search_query(query, ignore_case, cx);
                    let ranges = state.search_session().matcher.matched_ranges();
                    let hits: Vec<_> = ranges.iter().map(|range| &source[range.clone()]).collect();
                    assert_eq!(hits, expected);
                }
            });
        });
    });
}

#[test]
fn caret_and_deletion_respect_graphemes_across_rope_chunks() {
    let across_chunks = format!("a{}", "\u{301}".repeat(1200));
    for cluster in ["👩‍💻", "e\u{301}", "🇨🇳", across_chunks.as_str()] {
        let source = format!("x{cluster}y");
        let before = 1;
        let after = before + cluster.len();
        with_editor(&source, false, false, false, |visual, editor| {
            select(visual, editor, before..before);
            visual.simulate_keystrokes("shift-right");
            visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), before..after));

            select(visual, editor, after..after);
            visual.simulate_keystrokes("left");
            visual.update(|_, cx| assert_eq!(editor.read(cx).cursor(), before));
            visual.simulate_keystrokes("delete");
            assert_eq!(text(visual, editor), "xy");
            visual.simulate_keystrokes("ctrl-z");
            assert_eq!(text(visual, editor), source);

            select(visual, editor, after..after);
            visual.simulate_keystrokes("backspace");
            assert_eq!(text(visual, editor), "xy");
        });
    }
}

#[test]
fn word_edits_stop_at_member_access_and_keep_decimal_segments() {
    with_editor(
        "beta_gamma.delta 12.34",
        false,
        false,
        false,
        |visual, editor| {
            let member_end = "beta_gamma.delta".len();
            select(visual, editor, member_end..member_end);
            visual.simulate_keystrokes("ctrl-backspace");
            assert_eq!(text(visual, editor), "beta_gamma. 12.34");
            visual.simulate_keystrokes("end ctrl-backspace");
            assert_eq!(text(visual, editor), "beta_gamma. ");
        },
    );
    with_editor("beta_gamma.delta", false, false, false, |visual, editor| {
        visual.simulate_keystrokes("ctrl-right");
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor(), "beta_gamma".len()));
    });
}

#[test]
fn vertical_arrows_reach_the_document_edges() {
    let source = "source row\nsource row";
    let last_row = source.find('\n').unwrap() + 1;
    with_editor(source, false, false, false, |visual, editor| {
        select(visual, editor, 3..3);
        visual.simulate_keystrokes("down");
        assert_eq!(visual.update(|_, cx| editor.read(cx).cursor()), 14);
        visual.simulate_keystrokes("down");
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).cursor()),
            source.len()
        );

        select(visual, editor, last_row + 3..last_row + 3);
        visual.simulate_keystrokes("up");
        assert_eq!(visual.update(|_, cx| editor.read(cx).cursor()), 3);
        visual.simulate_keystrokes("up");
        assert_eq!(visual.update(|_, cx| editor.read(cx).cursor()), 0);
    });
}

#[test]
fn edits_track_surviving_diagnostics_until_the_next_reply() {
    let source = "edit me\n😀 error\n";
    with_editor(source, true, false, false, |visual, editor| {
        visual.update(|_, cx| {
            editor.update(cx, |editor, _| {
                let diagnostics = editor.diagnostics_mut().unwrap();
                for (line, start, end, message) in [(0, 0, 4, "edited"), (1, 2, 7, "untouched")] {
                    diagnostics.push(lsp_types::Diagnostic {
                        range: lsp_types::Range::new(
                            lsp_types::Position::new(line, start),
                            lsp_types::Position::new(line, end),
                        ),
                        message: message.into(),
                        ..Default::default()
                    });
                }
            });
        });
        select(visual, editor, 2..2);
        visual.simulate_input("\n");
        draw(visual);
        visual.update(|_, cx| {
            let state = editor.read(cx);
            let diagnostics = state.diagnostics().unwrap();
            assert_eq!(diagnostics.len(), 2);
            let mut entries = diagnostics.iter();
            let edited = entries.next().unwrap();
            assert_eq!(edited.message.as_str(), "edited");
            assert_eq!(state.text().slice(edited.range.clone()), "ed\nit");
            let untouched = entries.next().unwrap();
            assert_eq!(untouched.message.as_str(), "untouched");
            assert_eq!(
                untouched.diagnostic.range,
                Position::new(2, 2)..Position::new(2, 7)
            );
            assert_eq!(state.text().slice(untouched.range.clone()), "error");
        });
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| state.replay_text_history(true, window, cx));
        });
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                let diagnostics = state.diagnostics().unwrap();
                let untouched = diagnostics.iter().nth(1).unwrap();
                assert_eq!(
                    untouched.diagnostic.range,
                    Position::new(1, 2)..Position::new(1, 7)
                );
                state.edit_ranges(&[(0..4, "new".into())], window, cx);
                let mut remaining = state.diagnostics().unwrap().iter();
                assert_eq!(remaining.next().unwrap().message.as_str(), "untouched");
                assert!(remaining.next().is_none());
            });
        });
    });
}

#[test]
fn inlay_hints_keep_their_wrap_rows_after_line_insertion_and_undo() {
    let source = "before\nstable line\nafter";
    let row_start = source.find("stable").unwrap();
    let offset = source.find("line").unwrap();
    with_editor(source, true, false, false, |visual, editor| {
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_inlay_hints(
                    vec![InlayHint {
                        offset,
                        label: "long_type ".repeat(30).into(),
                    }],
                    cx,
                );
            })
        });
        select(visual, editor, row_start..row_start);
        let wrapped = visual.update(|_, cx| editor.read(cx).projected_wrap_rows(1));
        assert!(wrapped > 1);

        visual.simulate_keystrokes("enter");
        draw(visual);
        visual.update(|_, cx| {
            let state = editor.read(cx);
            assert_eq!(state.text().to_string(), "before\n\nstable line\nafter");
            assert_eq!(state.projected_wrap_rows(1), 1);
            assert_eq!(state.projected_wrap_rows(2), wrapped);
        });

        visual.simulate_keystrokes("ctrl-z");
        draw(visual);
        visual.update(|_, cx| {
            let state = editor.read(cx);
            assert_eq!(state.text().to_string(), source);
            assert_eq!(state.projected_wrap_rows(1), wrapped);
        });
    });
}

#[test]
fn line_clipboard_uses_logical_lines_and_plain_clipboard_uses_the_selection() {
    let long_line = "wrapped line with Unicode 🦀 ".repeat(20);
    let source = format!("before\n{long_line}\nafter");
    with_editor(&source, true, true, false, |visual, editor| {
        let caret = 7 + "wrapped line with Unicode 🦀 ".len() * 10;
        select(visual, editor, caret..caret);
        visual.simulate_keystrokes("ctrl-c");
        assert_eq!(clipboard(visual), format!("{long_line}\n"));
        assert_eq!(text(visual, editor), source);

        visual.simulate_keystrokes("ctrl-x");
        assert_eq!(text(visual, editor), "before\nafter");
        visual.simulate_keystrokes("ctrl-z");
        assert_eq!(text(visual, editor), source);
        visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), caret..caret));

        select(visual, editor, 2..2);
        visual.simulate_keystrokes("ctrl-v");
        assert_eq!(text(visual, editor), format!("{long_line}\n{source}"));
        visual.update(|_, cx| {
            assert_eq!(
                editor.read(cx).cursor_position(),
                Position::new(1, 2),
                "whole-line paste keeps the cursor in the original line"
            );
        });
        visual.simulate_keystrokes("ctrl-z");
        assert_eq!(text(visual, editor), source);

        select(visual, editor, 0..6);
        visual.simulate_keystrokes("ctrl-v");
        assert_eq!(
            text(visual, editor),
            format!("{long_line}\n\n{long_line}\nafter")
        );
        visual.simulate_keystrokes("ctrl-z");
        select(visual, editor, 0..2);
        visual.simulate_keystrokes("ctrl-x");
        assert_eq!(clipboard(visual), "be");
        assert_eq!(text(visual, editor), format!("fore\n{long_line}\nafter"));

        visual.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("plain\n".into())));
        select(visual, editor, 2..2);
        visual.simulate_keystrokes("ctrl-v");
        assert_eq!(
            text(visual, editor),
            format!("foplain\nre\n{long_line}\nafter")
        );
    });
}

#[test]
fn line_clipboard_deduplicates_cursors_and_cuts_a_final_crlf_line_atomically() {
    with_editor(
        "first\r\nmiddle\r\n末行",
        true,
        true,
        false,
        |visual, editor| {
            let (middle, last) = visual.update(|_, cx| {
                let text = editor.read(cx).text();
                (text.line_start_offset(1), text.line_start_offset(2))
            });
            select(visual, editor, middle..middle);
            visual.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    editor.add_selection(middle + 2..middle + 2, cx);
                    editor.add_selection(last..last, cx);
                });
            });
            visual.simulate_keystrokes("ctrl-c");
            assert_eq!(clipboard(visual), "middle\r\n末行\r\n");
            visual.simulate_keystrokes("ctrl-x");
            assert_eq!(clipboard(visual), "middle\r\n末行\r\n");
            assert_eq!(text(visual, editor), "first");
            visual.simulate_keystrokes("ctrl-z");
            assert_eq!(text(visual, editor), "first\r\nmiddle\r\n末行");
            visual.simulate_keystrokes("ctrl-c");
            assert_eq!(clipboard(visual), "middle\r\n末行\r\n");

            visual.simulate_keystrokes("ctrl-v");
            assert_eq!(
                text(visual, editor),
                "first\r\nmiddle\r\nmiddle\r\n末行\r\n末行"
            );
            visual.simulate_keystrokes("ctrl-z");
            assert_eq!(text(visual, editor), "first\r\nmiddle\r\n末行");
            select(visual, editor, last..last);
            visual.simulate_keystrokes("ctrl-x");
            assert_eq!(clipboard(visual), "末行\r\n");
            assert_eq!(text(visual, editor), "first\r\nmiddle");
        },
    );
}

#[test]
fn whole_line_clipboard_requires_an_editable_opted_in_editor() {
    for (enabled, readonly) in [(false, false), (true, true)] {
        with_editor("abc\ndef", true, enabled, readonly, |visual, editor| {
            visual.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()))
            });
            select(visual, editor, 1..1);
            visual.simulate_keystrokes("ctrl-c ctrl-x ctrl-shift-k alt-down");
            assert_eq!(clipboard(visual), "sentinel");
            assert_eq!(text(visual, editor), "abc\ndef");
        });
    }
}

#[test]
fn typing_keeps_a_visible_caret_at_the_edge_and_reveals_an_offscreen_caret() {
    let line = format!("{}\n", "abcdefghi ".repeat(8));
    let source = line.repeat(100);
    with_editor(&source, true, false, false, |visual, editor| {
        let caret = 40 * line.len() + 62;
        select(visual, editor, caret..caret);
        visual.run_until_parked();
        draw(visual);
        let edge = visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                let geometry = editor.prepaint_caret_geometry().unwrap();
                let offset = point(
                    px(0.),
                    geometry.input_bounds().top() + geometry.line_height()
                        - geometry.cursor_bounds().top(),
                );
                editor.set_scroll_offset(offset, cx);
                offset
            })
        });
        draw(visual);
        visual.simulate_keystrokes("x");
        draw(visual);
        visual.update(|_, cx| assert_eq!(editor.read(cx).scroll_offset(), edge));
        assert_eq!(&text(visual, editor)[caret..caret + 1], "x");

        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.replace_and_mark_text_in_range(None, "n", Some(1..1), window, cx);
            });
        });
        draw(visual);
        visual.update(|_, cx| assert_eq!(editor.read(cx).scroll_offset(), edge));
        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "你", window, cx);
            });
        });
        draw(visual);
        visual.update(|_, cx| assert_eq!(editor.read(cx).scroll_offset(), edge));
        assert_eq!(&text(visual, editor)[caret + 1..caret + 4], "你");

        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_scroll_offset(point(px(0.), px(-100.)), cx)
            });
        });
        draw(visual);
        visual.simulate_keystrokes("y");
        draw(visual);
        visual.update(|_, cx| {
            let editor = editor.read(cx);
            let geometry = editor.prepaint_caret_geometry().unwrap();
            let caret_bottom = geometry.cursor_bounds().bottom() + editor.scroll_offset().y;
            assert!((caret_bottom - geometry.input_bounds().bottom()).abs() < px(0.01));
            assert!(editor.visible_row_range().unwrap().contains(&40));
        });
    });
}

#[test]
fn typing_keeps_horizontal_scroll_if_the_caret_still_fits() {
    let source = "m".repeat(200);
    with_editor(&source, false, false, false, |visual, editor| {
        select(visual, editor, 100..100);
        let offset = visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                let geometry = editor.prepaint_caret_geometry().unwrap();
                let caret_right = geometry.cursor_bounds().right();
                let viewport_right = geometry.input_bounds().right();
                let offset = point(
                    editor.scroll_offset().x + viewport_right - caret_right - px(17.),
                    px(0.),
                );
                editor.set_scroll_offset(offset, cx);
                offset
            })
        });
        draw(visual);
        visual.simulate_keystrokes("i");
        draw(visual);
        visual.update(|_, cx| assert_eq!(editor.read(cx).scroll_offset(), offset));
        visual.simulate_keystrokes("m m m m");
        draw(visual);
        visual.update(|_, cx| {
            let editor = editor.read(cx);
            let geometry = editor.prepaint_caret_geometry().unwrap();
            assert!(editor.scroll_offset().x < offset.x);
            assert!(
                (geometry.cursor_bounds().right() - geometry.input_bounds().right()).abs()
                    < px(0.01)
            );
        });
    });
}

#[test]
fn deletes_selected_lines_without_touching_the_clipboard_and_restores_the_selection() {
    let source = "one\r\n二 line\r\nthree\r\nfour";
    with_editor(source, true, true, false, |visual, editor| {
        let start = source.find(" line").unwrap();
        let end = source.find("four").unwrap();
        select(visual, editor, start..end);
        visual.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
        });

        visual.simulate_keystrokes("ctrl-shift-k");
        assert_eq!(text(visual, editor), "one\r\nfour");
        assert_eq!(clipboard(visual), "sentinel");
        visual.simulate_keystrokes("ctrl-z");
        assert_eq!(text(visual, editor), source);
        visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), start..end));

        select(visual, editor, end..end);
        visual.simulate_keystrokes("ctrl-shift-k");
        assert_eq!(text(visual, editor), "one\r\n二 line\r\nthree");
    });
}

#[test]
fn moving_and_duplicating_selected_lines_tracks_the_selection_and_line_endings() {
    let source = "top\r\n二\r\nthree\r\nbottom";
    #[cfg(target_os = "windows")]
    let (copy_up, copy_down) = ("alt-shift-up", "alt-shift-down");
    #[cfg(not(target_os = "windows"))]
    let (copy_up, copy_down) = ("ctrl-shift-up", "ctrl-shift-down");

    with_editor(source, true, true, false, |visual, editor| {
        let block = source.find('二').unwrap()..source.find("bottom").unwrap();
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_selected_range_with_direction(block.clone(), true, cx);
            });
        });
        draw(visual);
        visual.simulate_keystrokes("alt-up");
        assert_eq!(text(visual, editor), "二\r\nthree\r\ntop\r\nbottom");
        visual.update(|_, cx| {
            let editor = editor.read(cx);
            assert_eq!(editor.selected_range(), 0.."二\r\nthree\r\n".len());
            assert!(editor.is_selection_reversed());
        });
        visual.simulate_keystrokes("alt-up");
        assert_eq!(text(visual, editor), "二\r\nthree\r\ntop\r\nbottom");
        visual.simulate_keystrokes("alt-down");
        assert_eq!(text(visual, editor), source);
        visual.simulate_keystrokes("alt-down");
        assert_eq!(text(visual, editor), "top\r\nbottom\r\n二\r\nthree");
        visual.simulate_keystrokes("ctrl-z");
        assert_eq!(text(visual, editor), source);

        visual.simulate_keystrokes(copy_up);
        assert_eq!(
            text(visual, editor),
            "top\r\n二\r\nthree\r\n二\r\nthree\r\nbottom"
        );
        visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), block));
        visual.simulate_keystrokes("ctrl-z");
        visual.simulate_keystrokes(copy_down);
        assert_eq!(
            text(visual, editor),
            "top\r\n二\r\nthree\r\n二\r\nthree\r\nbottom"
        );
        visual.update(|_, cx| {
            let shift = block.len();
            assert_eq!(
                editor.read(cx).selected_range(),
                block.start + shift..block.end + shift
            );
        });

        let caret = text(visual, editor).len();
        select(visual, editor, caret..caret);
        visual.simulate_keystrokes(copy_down);
        assert!(text(visual, editor).ends_with("bottom\r\nbottom"));
    });
}

#[test]
fn moving_disjoint_cursor_lines_keeps_the_active_row_and_final_newline() {
    with_editor("a\nb\nc\nd\ne\n", true, true, false, |visual, editor| {
        select(visual, editor, 2..2);
        visual.update(|_, cx| editor.update(cx, |editor, cx| editor.add_selection(6..6, cx)));
        visual.simulate_keystrokes("alt-down");
        assert_eq!(text(visual, editor), "a\nc\nb\ne\nd\n");
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor_position().line, 2));
        visual.simulate_keystrokes("alt-down");
        assert_eq!(text(visual, editor), "a\nc\ne\nb\nd\n");
        visual.simulate_keystrokes("ctrl-z");
        assert_eq!(text(visual, editor), "a\nc\nb\ne\nd\n");
    });
}

#[test]
fn toggles_line_comments_using_the_language_and_keeps_blank_lines() {
    let source = "  first\r\n\r\n\tsecond\r\nlast";
    for (language, marker) in [
        ("rust", Some("//")),
        ("python", Some("#")),
        ("jsonc", Some("//")),
        ("custom", Some("--")),
        ("json", None),
        ("markdown", None),
    ] {
        with_editor(source, true, true, false, |visual, editor| {
            visual.update(|_, cx| {
                if language == "custom" {
                    gpui_component::input::set_language_config(
                        language,
                        gpui_component::input::language_config::LanguageConfig::default()
                            .line_comment("--"),
                        cx,
                    );
                }
                editor.update(cx, |editor, cx| editor.set_highlighter(language, cx));
            });
            let end = source.find("last").unwrap();
            select(visual, editor, 0..end);
            visual.simulate_keystrokes("ctrl-/");
            if let Some(marker) = marker {
                assert_eq!(
                    text(visual, editor),
                    format!("  {marker} first\r\n\r\n\t{marker} second\r\nlast"),
                    "{language}"
                );
                visual.simulate_keystrokes("ctrl-/");
                assert_eq!(text(visual, editor), source, "{language}");
                visual.simulate_keystrokes("ctrl-z");
                assert!(text(visual, editor).contains(marker));
                visual.simulate_keystrokes("ctrl-z");
            }
            assert_eq!(text(visual, editor), source, "{language}");
            visual.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), 0..end));
        });
    }
}

#[test]
fn programmatic_replacement_and_undo_redo_keep_the_existing_scroll_margin() {
    let source = "abcdefghi\n".repeat(100);
    with_editor(&source, true, true, false, |visual, editor| {
        let caret = 40 * "abcdefghi\n".len() + 2;
        select(visual, editor, caret..caret);
        let place_caret_near_top = |visual: &mut VisualTestContext| {
            let edge = visual.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    let offset = point(px(0.), -39. * editor.line_height().unwrap());
                    editor.set_scroll_offset(offset, cx);
                    offset
                })
            });
            draw(visual);
            edge
        };
        let assert_margin = |visual: &mut VisualTestContext, edge| {
            draw(visual);
            visual.update(|_, cx| {
                let editor = editor.read(cx);
                assert_eq!(
                    editor.scroll_offset(),
                    edge + point(px(0.), editor.line_height().unwrap() * 2.)
                );
            });
        };
        let edge = place_caret_near_top(visual);
        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.edit_ranges(&[(caret..caret, "x".into())], window, cx);
            });
        });
        assert_margin(visual, edge);

        let edge = place_caret_near_top(visual);
        visual.simulate_keystrokes("ctrl-z");
        assert_margin(visual, edge);
        assert_eq!(text(visual, editor), source);

        let edge = place_caret_near_top(visual);
        visual.simulate_keystrokes("ctrl-y");
        assert_margin(visual, edge);
        assert_eq!(&text(visual, editor)[caret..caret + 1], "x");
    });
}

#[gpui::test]
fn fold_candidates_survive_edits_while_the_highlighter_reparses(cx: &mut TestAppContext) {
    use std::time::Duration;

    const SOURCE: &str = "fn main() {\n    let number = 1;\n    println!(\"{number}\");\n}\n";

    let mut editor = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("rust")
                .folding(true)
                .default_value(SOURCE);
            state.ensure_highlighter_factory(
                gpui_component::highlighter::input_highlighter_factory(),
            );
            state.prepare_language(window, cx);
            state
        });
        editor = Some(state.clone());
        let root = cx.new(|_| EditorView {
            editor: state,
            readonly: false,
        });
        Root::new(root, window, cx)
    });
    let editor = editor.unwrap();
    let finish_parse = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        draw(visual);
    };
    let is_candidate = |visual: &mut VisualTestContext, row| {
        visual.update(|_, cx| editor.read(cx).display_map().is_fold_candidate(row))
    };

    finish_parse(visual);
    assert!(is_candidate(visual, 0));

    let number = SOURCE.find("1;").unwrap();
    visual.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(Some(number..number + 1), "42", window, cx);
            assert!(state.display_map().is_fold_candidate(0));
            state.replace_text_in_range(Some(0..0), "\n", window, cx);
            assert!(!state.display_map().is_fold_candidate(0));
            assert!(state.display_map().is_fold_candidate(1));
            state.replace_text_in_range(Some(0..1), "", window, cx);
            assert!(state.display_map().is_fold_candidate(0));
        });
    });
    finish_parse(visual);
    assert!(is_candidate(visual, 0));

    visual.update(|window, cx| {
        editor.update(cx, |state, cx| {
            let end = state.text().len();
            state.replace_text_in_range(Some(0..end), "fn main() {}\n", window, cx);
        });
    });
    finish_parse(visual);
    assert!(!is_candidate(visual, 0));
}

#[gpui::test]
fn fold_icon_is_centered_in_gutter_slot_and_clamped_to_line_height(cx: &mut TestAppContext) {
    use gpui::relative;
    use std::time::Duration;

    const SOURCE: &str = "fn main() {\n    let number = 1;\n    println!(\"{number}\");\n}\n";

    struct SizedEditorView {
        editor: Entity<EditorState>,
        font_size: f32,
        line_height: f32,
    }

    impl Render for SizedEditorView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            Editor::new(&self.editor)
                .text_size(px(self.font_size))
                .line_height(relative(self.line_height))
                .appearance(false)
                .bordered(false)
                .size_full()
        }
    }

    let check_case = |font_size: f32,
                      line_height_ratio: f32,
                      expected_button: f32,
                      test_clicks: bool| {
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            gpui_platform::current_platform(true).text_system(),
        );
        let mut editor = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            gpui_component::init(cx);
            let state = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language("rust")
                    .folding(true)
                    .default_value(SOURCE);
                state.ensure_highlighter_factory(
                    gpui_component::highlighter::input_highlighter_factory(),
                );
                state.prepare_language(window, cx);
                state
            });
            editor = Some(state.clone());
            let root = cx.new(|_| SizedEditorView {
                editor: state,
                font_size,
                line_height: line_height_ratio,
            });
            Root::new(root, window, cx)
        });
        let editor = editor.unwrap();
        visual.simulate_resize(size(px(400.), px(240.)));
        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
                editor.set_selected_range(0..0, cx);
            });
        });
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        draw(visual);

        let (caret_bounds, line_height) = visual
            .update(|_, cx| editor.read(cx).cursor_layout())
            .expect("editor should have cursor layout");
        let slot = visual
            .debug_bounds("fold-slot-0")
            .expect("fold slot 0 should be painted");
        let icon = visual
            .debug_bounds("fold-icon-0")
            .expect("fold icon 0 should be painted");

        assert!(
            (f32::from(slot.size.width) - 24.).abs() < 0.5,
            "fold slot width should span the full 24 px channel, got {:?}",
            slot.size.width
        );
        assert!(
            (f32::from(slot.size.height) - f32::from(line_height)).abs() < 0.5,
            "fold slot height {:?} should match line height {:?}",
            slot.size.height,
            line_height
        );
        assert!(
            (f32::from(slot.right()) - f32::from(caret_bounds.left())).abs() < 1.5,
            "fold slot right {:?} should meet code start {:?}",
            slot.right(),
            caret_bounds.left()
        );
        assert!(
            (f32::from(icon.size.width) - expected_button).abs() < 0.5
                && (f32::from(icon.size.height) - expected_button).abs() < 0.5,
            "fold button size {:?} should be {expected_button} px for line height {:?}",
            icon.size,
            line_height
        );
        assert!(
            f32::from(icon.size.height) <= f32::from(line_height) + 0.01,
            "fold button height {:?} must not exceed 1.0x line height {:?}",
            icon.size.height,
            line_height
        );
        let left_margin = f32::from(icon.left() - slot.left());
        let right_margin = f32::from(slot.right() - icon.right());
        assert!(
            (left_margin - right_margin).abs() < 0.5,
            "fold button should be horizontally centered in slot: left={left_margin}, right={right_margin}"
        );
        assert!(
            (f32::from(icon.center().y - slot.center().y)).abs() < 0.5,
            "fold button should be vertically centered in slot: icon_y={:?}, slot_y={:?}",
            icon.center().y,
            slot.center().y
        );

        if test_clicks {
            let is_folded = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| editor.read(cx).display_map().is_folded_at(0))
            };
            assert!(!is_folded(visual));

            // Click inside the outer left margin of the 24 px slot.
            visual.simulate_mouse_down(
                point(slot.left() + px(1.5), slot.center().y),
                MouseButton::Left,
                Modifiers::none(),
            );
            visual.simulate_mouse_up(
                point(slot.left() + px(1.5), slot.center().y),
                MouseButton::Left,
                Modifiers::none(),
            );
            draw(visual);
            assert!(
                is_folded(visual),
                "clicking left edge of fold slot should fold"
            );

            // Click inside the outer right margin of the 24 px slot.
            visual.simulate_mouse_down(
                point(slot.right() - px(1.5), slot.center().y),
                MouseButton::Left,
                Modifiers::none(),
            );
            visual.simulate_mouse_up(
                point(slot.right() - px(1.5), slot.center().y),
                MouseButton::Left,
                Modifiers::none(),
            );
            draw(visual);
            assert!(
                !is_folded(visual),
                "clicking right edge of fold slot should unfold"
            );

            // Click the button center itself.
            visual.simulate_mouse_down(icon.center(), MouseButton::Left, Modifiers::none());
            visual.simulate_mouse_up(icon.center(), MouseButton::Left, Modifiers::none());
            draw(visual);
            assert!(is_folded(visual), "clicking fold icon center should fold");
        }
    };

    let _ = cx;
    check_case(13.5, 1.5, 18., true);
    check_case(12., 1.0, 12., false);
    check_case(15., 1.0, 15., false);
    check_case(24., 1.5, 18., false);
}

fn selections(visual: &mut VisualTestContext, editor: &Entity<EditorState>) -> Vec<(usize, usize)> {
    visual.update(|_, cx| editor.read(cx).selection_endpoints().collect())
}

#[test]
fn multi_cursor_occurrence_selection_skip_all_and_cursor_undo_redo() {
    let source = "foo foobar foo bar foo\n";
    with_editor(source, false, true, false, |visual, editor| {
        let select_next = if cfg!(target_os = "macos") {
            "cmd-d"
        } else {
            "ctrl-d"
        };
        let skip_next = if cfg!(target_os = "macos") {
            "cmd-shift-d"
        } else {
            "ctrl-shift-d"
        };
        let select_all = if cfg!(target_os = "macos") {
            "cmd-shift-l"
        } else {
            "ctrl-shift-l"
        };
        let undo_cursor = if cfg!(target_os = "macos") {
            "cmd-u"
        } else {
            "ctrl-u"
        };
        let redo_cursor = if cfg!(target_os = "macos") {
            "cmd-shift-u"
        } else {
            "ctrl-shift-u"
        };

        // Cursor at end of first "foo" (whole-word mode skips "foobar").
        select(visual, editor, 3..3);
        visual.simulate_keystrokes(select_next);
        assert_eq!(selections(visual, editor), vec![(0, 3)]);

        visual.simulate_keystrokes(select_next);
        assert_eq!(selections(visual, editor), vec![(0, 3), (11, 14)]);

        // Skip second match and advance it to the third whole-word "foo".
        visual.simulate_keystrokes(skip_next);
        assert_eq!(selections(visual, editor), vec![(0, 3), (19, 22)]);

        // Undo cursor jumps back to (0..3, 11..14), redo returns to (0..3, 19..22).
        visual.simulate_keystrokes(undo_cursor);
        assert_eq!(selections(visual, editor), vec![(0, 3), (11, 14)]);
        visual.simulate_keystrokes(redo_cursor);
        assert_eq!(selections(visual, editor), vec![(0, 3), (19, 22)]);

        // Typing replaces all selected matches atomically.
        visual.simulate_input("baz");
        assert_eq!(text(visual, editor), "baz foobar foo bar baz\n");
        let undo_edit = if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        visual.simulate_keystrokes(undo_edit);
        assert_eq!(text(visual, editor), "b foobar foo bar b\n");
        visual.simulate_keystrokes(undo_edit);
        assert_eq!(text(visual, editor), source);

        // Manual substring selection (not whole-word) matches inside "foobar" too.
        select(visual, editor, 0..3);
        visual.simulate_keystrokes(select_all);
        assert_eq!(
            selections(visual, editor),
            vec![(0, 3), (4, 7), (11, 14), (19, 22)]
        );
    });
}

#[test]
fn multi_cursor_zed_vertical_shrink_and_line_ends_respect_crlf() {
    let source = "alpha\r\nb\r\ncharlie\r\ndelta\r\n";
    with_editor(source, false, true, false, |visual, editor| {
        let add_above = if cfg!(target_os = "macos") {
            "cmd-alt-up"
        } else if cfg!(target_os = "windows") {
            "ctrl-alt-up"
        } else {
            "shift-alt-up"
        };
        let add_below = if cfg!(target_os = "macos") {
            "cmd-alt-down"
        } else if cfg!(target_os = "windows") {
            "ctrl-alt-down"
        } else {
            "shift-alt-down"
        };

        // Start at row 1 col 1 ("b|") and extend down twice, then reverse upward to shrink.
        let line1_col1 = source.find('b').unwrap() + 1;
        select(visual, editor, line1_col1..line1_col1);
        visual.simulate_keystrokes(add_below);
        visual.simulate_keystrokes(add_below);
        assert_eq!(selections(visual, editor).len(), 3);

        visual.simulate_keystrokes(add_above);
        assert_eq!(selections(visual, editor).len(), 2);
        visual.simulate_keystrokes(add_above);
        assert_eq!(selections(visual, editor), vec![(line1_col1, line1_col1)]);

        // Reversing again once back at anchor extends upward.
        visual.simulate_keystrokes(add_above);
        assert_eq!(selections(visual, editor), vec![(8, 8), (1, 1)]);

        // Select from row 0 col 2 to row 2 col 0 (col-0 end row excluded) and split to line ends.
        let row2_start = source.find("charlie").unwrap();
        select(visual, editor, 2..row2_start);
        visual.simulate_keystrokes("alt-shift-i");
        // Row 0 ends before \r\n (5), row 1 ends before \r\n (8).
        assert_eq!(selections(visual, editor), vec![(5, 5), (8, 8)]);
        visual.simulate_input("!");
        assert_eq!(text(visual, editor), "alpha!\r\nb!\r\ncharlie\r\ndelta\r\n");
    });
}

#[test]
fn multi_cursor_mouse_alt_gestures_middle_columnar_and_right_click() {
    let source = "abcd efgh\nijkl mnop\nqrst uvwx\n";
    with_editor(source, false, true, false, |visual, editor| {
        let bounds_of = |visual: &mut VisualTestContext, range: std::ops::Range<usize>| {
            visual.update(|_, cx| editor.read(cx).range_to_bounds(&range).unwrap())
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };

        // Alt+Click adds cursor, Alt+Click again removes it.
        select(visual, editor, 1..1);
        let second_row_b = bounds_of(visual, 11..12).left_center();
        visual.simulate_click(second_row_b, alt);
        assert_eq!(selections(visual, editor), vec![(1, 1), (11, 11)]);
        visual.simulate_click(second_row_b, alt);
        assert_eq!(selections(visual, editor), vec![(1, 1)]);

        // Alt+Drag adds a free incremental range without clearing the first cursor.
        let drag_start = bounds_of(visual, 11..12).left_center();
        let drag_end = bounds_of(visual, 13..14).left_center();
        visual.simulate_mouse_down(drag_start, MouseButton::Left, alt);
        visual.simulate_mouse_move(drag_end, MouseButton::Left, alt);
        visual.simulate_mouse_up(drag_end, MouseButton::Left, alt);
        assert_eq!(selections(visual, editor), vec![(1, 1), (11, 13)]);

        // Right-clicking inside the secondary selection preserves both cursors.
        let in_secondary = bounds_of(visual, 11..13).center();
        visual.simulate_mouse_down(in_secondary, MouseButton::Right, Modifiers::none());
        visual.simulate_mouse_up(in_secondary, MouseButton::Right, Modifiers::none());
        assert_eq!(selections(visual, editor), vec![(1, 1), (11, 13)]);

        // Middle-click drag performs columnar selection.
        let col_start = bounds_of(visual, 1..2).left_center();
        let col_end = bounds_of(visual, 23..24).left_center();
        visual.simulate_mouse_down(col_start, MouseButton::Middle, Modifiers::none());
        visual.simulate_mouse_move(col_end, MouseButton::Middle, Modifiers::none());
        visual.simulate_mouse_up(col_end, MouseButton::Middle, Modifiers::none());
        assert_eq!(selections(visual, editor), vec![(1, 3), (11, 13), (21, 23)]);

        // Alt+DoubleClick adds a word selection incrementally.
        select(visual, editor, 0..4);
        let word2 = bounds_of(visual, 15..19).center();
        visual.simulate_mouse_down(word2, MouseButton::Left, alt);
        visual.simulate_mouse_up(word2, MouseButton::Left, alt);
        visual.update(|window, cx| {
            let click_count = 2;
            let event = gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: word2,
                modifiers: alt,
                click_count,
                first_mouse: false,
            };
            window.dispatch_event(gpui::PlatformInput::MouseDown(event), cx);
        });
        visual.simulate_mouse_up(word2, MouseButton::Left, alt);
        assert_eq!(selections(visual, editor), vec![(0, 4), (15, 19)]);

        // Shift+Alt+Click creates multi-line cursors from the current cursor without dragging,
        // and repeated Shift+Alt+Clicks adjust from the same anchor.
        let shift_alt = Modifiers {
            shift: true,
            alt: true,
            ..Default::default()
        };
        select(visual, editor, 1..1);
        let row2_col1 = bounds_of(visual, 21..22).left_center();
        visual.simulate_click(row2_col1, shift_alt);
        assert_eq!(selections(visual, editor), vec![(1, 1), (11, 11), (21, 21)]);
        let row1_col3 = bounds_of(visual, 13..14).left_center();
        visual.simulate_click(row1_col3, shift_alt);
        assert_eq!(selections(visual, editor), vec![(1, 3), (11, 13)]);

        // Right-to-left Shift+Alt+Drag preserves horizontal direction as reversed selections.
        select(visual, editor, 3..3);
        let rtl_start = bounds_of(visual, 3..4).left_center();
        let rtl_end = bounds_of(visual, 21..22).left_center();
        visual.simulate_mouse_down(rtl_start, MouseButton::Left, shift_alt);
        visual.simulate_mouse_move(rtl_end, MouseButton::Left, shift_alt);
        visual.simulate_mouse_up(rtl_end, MouseButton::Left, shift_alt);
        assert_eq!(selections(visual, editor), vec![(3, 1), (13, 11), (23, 21)]);

        // Plain Shift+Click collapses multi-cursor back to a single selection.
        let row0_col4 = bounds_of(visual, 4..5).left_center();
        visual.simulate_click(
            row0_col4,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(selections(visual, editor), vec![(3, 4)]);
    });
}

#[test]
fn multi_cursor_ime_composition_broadcasts_and_cancels_cleanly() {
    let source = "a1 b2 c3\n";
    with_editor(source, false, true, false, |visual, editor| {
        select(visual, editor, 1..1);
        visual.update(|_, cx| {
            editor.update(cx, |state, cx| {
                state.add_selection(4..4, cx);
                state.add_selection(7..7, cx);
            });
        });
        draw(visual);

        // Preedit on active cursor shifts secondary selections and cancels cleanly.
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                assert_eq!(state.text().to_string(), "anihao1 b2 c3\n");
                state.replace_and_mark_text_in_range(None, "", None, window, cx);
                assert_eq!(state.text().to_string(), source);
            });
        });
        assert_eq!(selections(visual, editor), vec![(1, 1), (4, 4), (7, 7)]);

        // Preedit followed by commit broadcasts Chinese text to every cursor in one undo step.
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                state.replace_text_in_range(None, "你好", window, cx);
            });
        });
        assert_eq!(text(visual, editor), "a你好1 b你好2 c你好3\n");
        let after_commit = selections(visual, editor);
        assert_eq!(after_commit.len(), 3);

        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        });
        assert_eq!(text(visual, editor), source);
        assert_eq!(selections(visual, editor), vec![(1, 1), (4, 4), (7, 7)]);
    });
}

#[test]
fn multi_cursor_auto_close_skip_over_pair_delete_bracket_split_and_clipboard() {
    with_editor("fn a\nfn b\n", false, true, false, |visual, editor| {
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.set_highlighter("rust", cx);
                state.set_selected_range(4..4, cx);
                state.add_selection(9..9, cx);
                let _ = window;
            });
        });
        draw(visual);

        // Auto-close `(` at all cursors, type inside, then skip-over `)`.
        visual.simulate_input("(");
        assert_eq!(text(visual, editor), "fn a()\nfn b()\n");
        assert_eq!(selections(visual, editor), vec![(5, 5), (12, 12)]);

        visual.simulate_input(")");
        assert_eq!(text(visual, editor), "fn a()\nfn b()\n");
        assert_eq!(selections(visual, editor), vec![(6, 6), (13, 13)]);

        // Backspace inside `()` deletes both pairs atomically.
        visual.simulate_keystrokes("left backspace");
        assert_eq!(text(visual, editor), "fn a\nfn b\n");
        assert_eq!(selections(visual, editor), vec![(4, 4), (9, 9)]);

        // Bracket split `{|}` on Enter expands every cursor into its indented block.
        visual.simulate_input(" {");
        assert_eq!(text(visual, editor), "fn a {}\nfn b {}\n");
        visual.simulate_keystrokes("enter");
        assert_eq!(text(visual, editor), "fn a {\n  \n}\nfn b {\n  \n}\n");
        assert_eq!(selections(visual, editor), vec![(9, 9), (21, 21)]);
    });

    // Multi-line per-cursor clipboard metadata preserves multi-line segments 1:1.
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    let paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    with_editor(
        "a1\na2|b1\nb2|target1|target2",
        false,
        true,
        false,
        |visual, editor| {
            let source = "a1\na2\nb1\nb2\ntarget1\ntarget2\n";
            visual.update(|window, cx| {
                editor.update(cx, |state, cx| {
                    state.set_value(source, window, cx);
                    state.set_selected_range(0..5, cx); // "a1\na2"
                    state.add_selection(6..11, cx); // "b1\nb2"
                });
            });
            visual.simulate_keystrokes(copy);
            let t1 = source.find("target1").unwrap();
            let t2 = source.find("target2").unwrap();
            visual.update(|_, cx| {
                editor.update(cx, |state, cx| {
                    state.set_selected_range(t1..t1 + 7, cx);
                    state.add_selection(t2..t2 + 7, cx);
                });
            });
            visual.simulate_keystrokes(paste);
            assert_eq!(text(visual, editor), "a1\na2\nb1\nb2\na1\na2\nb1\nb2\n");
        },
    );
}

#[test]
fn non_editor_inputs_and_textareas_do_not_create_multiple_cursors() {
    struct InputsView {
        single: Entity<InputState>,
        textarea: Entity<TextareaState>,
    }

    impl Render for InputsView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::div()
                .size_full()
                .child(Input::new(&self.single))
                .child(Textarea::new(&self.textarea))
        }
    }

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let mut single = None;
    let mut textarea = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let s = cx.new(|cx| InputState::new(window, cx).default_value("foo foo"));
        let t = cx.new(|cx| TextareaState::new(window, cx).default_value("foo\nfoo\nfoo"));
        single = Some(s.clone());
        textarea = Some(t.clone());
        let root = cx.new(|_| InputsView {
            single: s,
            textarea: t,
        });
        Root::new(root, window, cx)
    });
    let single = single.unwrap();
    let textarea = textarea.unwrap();
    draw(visual);

    visual.update(|window, cx| {
        single.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(0..3, cx);
            cx.dispatch_action(&SelectNextOccurrence);
            cx.dispatch_action(&AddCursorBelow);
            assert_eq!(state.selection_endpoints().count(), 1);
        });
        textarea.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(0..3, cx);
            cx.dispatch_action(&SelectNextOccurrence);
            cx.dispatch_action(&AddCursorBelow);
            assert_eq!(state.selection_endpoints().count(), 1);
        });
    });

    // Also verify simulated keyboard shortcuts & Alt+Click on Textarea stay single-cursor.
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-d cmd-alt-down"
    } else if cfg!(target_os = "windows") {
        "ctrl-d ctrl-alt-down"
    } else {
        "ctrl-d shift-alt-down"
    });
    let target =
        visual.update(|_, cx| textarea.read(cx).range_to_bounds(&(4..5)).unwrap().center());
    visual.simulate_click(
        target,
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    visual.update(|_, cx| {
        assert_eq!(textarea.read(cx).selection_endpoints().count(), 1);
    });
}

#[gpui::test]
fn lsp_fold_candidates_override_highlighter_and_restore_on_clear(_cx: &mut TestAppContext) {
    use std::time::Duration;

    const SOURCE: &str = "fn a() {\n    let x = {\n        1\n    };\n}\n";

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let mut editor = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("rust")
                .folding(true)
                .default_value(SOURCE);
            state.ensure_highlighter_factory(
                gpui_component::highlighter::input_highlighter_factory(),
            );
            state.prepare_language(window, cx);
            state
        });
        editor = Some(state.clone());
        let root = cx.new(|_| EditorView {
            editor: state,
            readonly: false,
        });
        Root::new(root, window, cx)
    });
    let editor = editor.unwrap();
    visual.simulate_resize(size(px(400.), px(240.)));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    draw(visual);

    visual.update(|_, cx| {
        assert!(editor.read(cx).display_map().is_fold_candidate(0));
        editor.update(cx, |state, cx| {
            state.set_lsp_fold_candidates(Some(vec![FoldRange::new(2, 4)]), cx);
        });
    });
    draw(visual);
    visual.update(|_, cx| {
        let map = editor.read(cx).display_map();
        assert!(!map.is_fold_candidate(0));
        assert!(map.is_fold_candidate(2));

        // Subsequent empty/highlighter updates must not clobber LSP fold candidates.
        editor.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 4)], cx);
        });
        let map = editor.read(cx).display_map();
        assert!(!map.is_fold_candidate(0));
        assert!(map.is_fold_candidate(2));

        // Clearing LSP fold candidates restores the highlighter's ranges.
        editor.update(cx, |state, cx| {
            state.set_lsp_fold_candidates(None, cx);
        });
        let map = editor.read(cx).display_map();
        assert!(map.is_fold_candidate(0));
        assert!(!map.is_fold_candidate(2));
    });
}

#[gpui::test]
fn gutter_icons_share_fold_column_and_emit_clicks_and_fold_edge_bars(_cx: &mut TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    const SOURCE: &str =
        "theorem a := by\n  trivial\nexample : True := trivial\ntheorem b := by\n  trivial\n";

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let mut editor = None;
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let clicks_sub = clicks.clone();
    let (_, visual) = app.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .folding(true)
                .default_value(SOURCE)
        });
        cx.subscribe(&state, move |_, _, event: &InputEvent, _| {
            if let InputEvent::GutterIconClick(action) = event {
                clicks_sub.borrow_mut().push(*action);
            }
        })
        .detach();
        editor = Some(state.clone());
        let root = cx.new(|_| EditorView {
            editor: state,
            readonly: false,
        });
        Root::new(root, window, cx)
    });
    let editor = editor.unwrap();
    visual.simulate_resize(size(px(480.), px(240.)));

    let (icons, _progress) = visual.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_lsp_fold_candidates(
                Some(vec![FoldRange::new(0, 1), FoldRange::new(3, 4)]),
                cx,
            );
            let l0 = state.text().line_start_offset(0);
            let l2 = state.text().line_start_offset(2);
            let l3 = state.text().line_start_offset(3);
            let icons = state.create_gutter_icons_collection(
                vec![
                    GutterIcon::new(l0..l0, GutterIconKind::Check, gpui::green()).with_action(0),
                    GutterIcon::new(l2..l2, GutterIconKind::Warning, gpui::yellow()).with_action(1),
                    GutterIcon::new(l3..l3, GutterIconKind::Error, gpui::red()).with_action(2),
                ],
                cx,
            );
            let progress = state.create_gutter_decorations_collection(
                vec![
                    GutterDecoration::new(l0..state.text().line_end_offset(1))
                        .with_color(gpui::blue())
                        .with_placement(GutterDecorationPlacement::FoldEdge)
                        .without_overview_marker(),
                ],
                cx,
            );
            (icons, progress)
        })
    });
    draw(visual);

    assert!(visual.debug_bounds("gutter-icon-check-0").is_some());
    assert!(visual.debug_bounds("gutter-icon-warning-2").is_some());
    assert!(visual.debug_bounds("gutter-icon-error-3").is_some());
    // Current line (0) keeps its status icon when mouse is not hovering its fold slot.
    assert!(visual.debug_bounds("fold-slot-0").is_none());

    // Hovering foldable line 0 switches ONLY line 0 to fold-slot-0; sibling icons stay visible.
    let slot0 = visual.debug_bounds("gutter-icon-0").unwrap();
    visual.simulate_mouse_move(slot0.center(), None, Modifiers::default());
    draw(visual);
    assert!(visual.debug_bounds("fold-slot-0").is_some());
    assert!(visual.debug_bounds("gutter-icon-warning-2").is_some());
    assert!(visual.debug_bounds("gutter-icon-error-3").is_some());

    // Clicking line 0 folds it, and moving the pointer out keeps the unfolded/folded chevron.
    let fold0 = visual.debug_bounds("fold-slot-0").unwrap();
    visual.simulate_click(fold0.center(), Modifiers::default());
    visual.simulate_mouse_move(gpui::point(px(300.), px(200.)), None, Modifiers::default());
    draw(visual);
    visual.update(|_, cx| assert!(editor.read(cx).display_map().is_folded_at(0)));
    assert!(visual.debug_bounds("fold-slot-0").is_some());

    // Clicking non-foldable line 2 icon emits GutterIconClick(1).
    let icon2 = visual.debug_bounds("gutter-icon-2").unwrap();
    visual.simulate_click(icon2.center(), Modifiers::default());
    assert_eq!(*clicks.borrow(), vec![1]);

    // Unfold line 0 and verify GutterIconCollection tracks edits at the start of the buffer.
    let fold0 = visual.debug_bounds("fold-slot-0").unwrap();
    visual.simulate_click(fold0.center(), Modifiers::default());
    draw(visual);
    visual.update(|window, cx| {
        let shifted_l2 = editor.update(cx, |state, cx| {
            assert!(!state.display_map().is_folded_at(0));
            state.set_selected_range(0..0, cx);
            state.replace("\n", window, cx);
            state.text().line_start_offset(3)
        });
        assert_eq!(icons.get_ranges(cx)[1], shifted_l2..shifted_l2);
    });
}

#[gpui::test]
fn render_whitespace_modes_filter_spaces_tabs_inlays_and_selections() {
    let text = "  a b  c\td \n   \nhello world ";
    with_editor(text, true, false, false, |visual, editor| {
        let mut counts = |mode: RenderWhitespace,
                          selection: Option<std::ops::Range<usize>>,
                          with_inlay: bool|
         -> Vec<(usize, usize)> {
            visual.update(|window, cx| {
                editor.update(cx, |state, cx| {
                    state.set_render_whitespace(mode, window, cx);
                    if with_inlay {
                        state.set_inlay_hints(
                            vec![InlayHint {
                                offset: 3,
                                label: ": int ".into(),
                            }],
                            cx,
                        );
                    } else {
                        state.set_inlay_hints(Vec::new(), cx);
                    }
                    if let Some(sel) = selection.clone() {
                        state.set_selected_range(sel, cx);
                    } else {
                        state.set_selected_range(0..0, cx);
                    }
                });
            });
            draw(visual);
            visual.update(|_, cx| editor.read(cx).rendered_whitespace_counts())
        };

        assert_eq!(
            counts(RenderWhitespace::None, None, false),
            vec![(0, 0), (0, 0), (0, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::All, None, false),
            vec![(6, 1), (3, 0), (2, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::Trailing, None, false),
            vec![(1, 0), (3, 0), (1, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::Boundary, None, false),
            vec![(5, 1), (3, 0), (1, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::Selection, Some(4..9), false),
            vec![(2, 1), (0, 0), (0, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::All, None, true),
            vec![(6, 1), (3, 0), (2, 0)]
        );
        assert_eq!(
            counts(RenderWhitespace::Selection, Some(4..9), true),
            vec![(2, 1), (0, 0), (0, 0)]
        );
    });
}

fn with_textarea(
    build: impl FnOnce(&mut Window, &mut Context<TextareaState>) -> TextareaState + 'static,
    test: impl FnOnce(&mut VisualTestContext, &Entity<TextareaState>),
) {
    struct TextareaView {
        textarea: Entity<TextareaState>,
    }

    impl Render for TextareaView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            Textarea::new(&self.textarea).size_full()
        }
    }

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let mut textarea = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| build(window, cx));
        textarea = Some(state.clone());
        let root = cx.new(|_| TextareaView { textarea: state });
        Root::new(root, window, cx)
    });
    let textarea = textarea.unwrap();
    visual.simulate_resize(size(px(220.), px(320.)));
    visual.update(|window, cx| textarea.update(cx, |state, cx| state.focus(window, cx)));
    draw(visual);
    test(visual, &textarea);
}

#[test]
fn cjk_and_punctuation_word_navigation_and_double_click_selection() {
    let sample =
        "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+左/右键\n12.34 beta_gamma.delta";
    let (word_left, word_right, word_del_prev, word_del_next) = if cfg!(target_os = "macos") {
        ("alt-left", "alt-right", "alt-backspace", "alt-delete")
    } else {
        ("ctrl-left", "ctrl-right", "ctrl-backspace", "ctrl-delete")
    };

    with_editor(sample, false, false, false, |visual, editor| {
        select(visual, editor, 0..0);
        let mut stops = vec![0];
        for _ in 0..24 {
            visual.simulate_keystrokes(word_right);
            let cur = visual.update(|_, cx| editor.read(cx).cursor());
            stops.push(cur);
            if cur == sample.len() {
                break;
            }
        }
        let expected_stops = vec![
            0,
            "今天天气很好".len(),
            "今天天气很好，".len(),
            "今天天气很好，我们去写代码".len(),
            "今天天气很好，我们去写代码。".len(),
            "今天天气很好，我们去写代码。\n".len(),
            "今天天气很好，我们去写代码。\n修复".len(),
            "今天天气很好，我们去写代码。\n修复bug".len(),
            "今天天气很好，我们去写代码。\n修复bug问题".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+左".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+左/".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+左/右键".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+左/右键\n".len(),
            "今天天气很好，我们去写代码。\n修复bug问题，支持Ctrl+左/右键\n12.34".len(),
        ];
        assert_eq!(&stops[..expected_stops.len()], expected_stops.as_slice());

        // Stepping back across a newline only crosses the newline, then steps clause by clause.
        let line2_start = "今天天气很好，我们去写代码。\n".len();
        select(visual, editor, line2_start..line2_start);
        visual.simulate_keystrokes(word_left);
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).cursor()),
            "今天天气很好，我们去写代码。".len()
        );
        visual.simulate_keystrokes(word_left);
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).cursor()),
            "今天天气很好，我们去写代码".len()
        );
        visual.simulate_keystrokes(word_left);
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).cursor()),
            "今天天气很好，".len()
        );
        visual.simulate_keystrokes(word_left);
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).cursor()),
            "今天天气很好".len()
        );
        visual.simulate_keystrokes(word_left);
        assert_eq!(visual.update(|_, cx| editor.read(cx).cursor()), 0);

        // Double-clicking a Chinese character selects the whole contiguous Han run.
        let han_pos = visual.update(|_, cx| {
            editor
                .read(cx)
                .range_to_bounds(&(3..6))
                .expect("bounds for 天")
                .center()
        });
        visual.update(|window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: han_pos,
                    modifiers: Modifiers::none(),
                    click_count: 2,
                    first_mouse: false,
                }),
                cx,
            );
        });
        visual.simulate_mouse_up(han_pos, MouseButton::Left, Modifiers::none());
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).selected_range()),
            0.."今天天气很好".len()
        );
    });

    // Verify the exact same word jumping and deletion inside TextareaState.
    with_textarea(
        |window, cx| TextareaState::new(window, cx).default_value("今天天气很好，我们去写代码。"),
        |visual, textarea| {
            let end = "今天天气很好，我们去写代码。".len();
            visual.update(|_, cx| {
                textarea.update(cx, |state, cx| state.set_selected_range(end..end, cx));
            });
            visual.simulate_keystrokes(word_del_prev);
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "今天天气很好，我们去写代码"
            );
            visual.simulate_keystrokes(word_del_prev);
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "今天天气很好，"
            );
            visual.update(|_, cx| {
                textarea.update(cx, |state, cx| state.set_selected_range(0..0, cx));
            });
            visual.simulate_keystrokes(word_del_next);
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "，"
            );
        },
    );
}

#[test]
fn textarea_editing_parity_newline_edit_and_line_commands() {
    // 1. Up/Down reach document edges, and soft-wrap Home/End steps visual row then logical row.
    let long_first = "alpha bravo charlie delta echo foxtrot golf hotel india juliet";
    let doc = format!("{long_first}\nsecond");
    with_textarea(
        move |window, cx| TextareaState::new(window, cx).default_value(doc),
        |visual, textarea| {
            let end_of_first = long_first.len();
            visual.update(|_, cx| {
                textarea.update(cx, |state, cx| {
                    state.set_selected_range(end_of_first..end_of_first, cx);
                });
            });
            draw(visual);
            assert!(!visual.update(|_, cx| textarea.read(cx).is_on_first_visual_row()));

            // First Home moves to visual row start (not 0), second Home moves to 0.
            visual.simulate_keystrokes("home");
            let visual_start = visual.update(|_, cx| textarea.read(cx).cursor());
            assert!(visual_start > 0 && visual_start < end_of_first);
            visual.simulate_keystrokes("home");
            assert_eq!(visual.update(|_, cx| textarea.read(cx).cursor()), 0);

            // Pressing Up on row 0 keeps 0; from mid-first-row moves to 0.
            visual.update(|_, cx| {
                textarea.update(cx, |state, cx| state.set_selected_range(5..5, cx));
            });
            visual.simulate_keystrokes("up");
            assert_eq!(visual.update(|_, cx| textarea.read(cx).cursor()), 0);

            // Pressing Down on the last visual row moves to document end.
            let second_start = end_of_first + 1;
            visual.update(|_, cx| {
                textarea.update(cx, |state, cx| {
                    state.set_selected_range(second_start + 2..second_start + 2, cx);
                });
            });
            draw(visual);
            assert!(visual.update(|_, cx| textarea.read(cx).is_on_last_visual_row()));
            visual.simulate_keystrokes("down");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).cursor()),
                end_of_first + 1 + "second".len()
            );
        },
    );

    // 2. AutoGrow indent/outdent, soft-tab Backspace, whitespace-line Ctrl+Backspace,
    //    submit_on_enter + Shift+Enter newline_edit_handler, and opt-in line_commands.
    with_textarea(
        |window, cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .line_commands()
                .default_value("- item");
            state.set_newline_edit_handler(|text, offset| {
                let point = text.offset_to_point(offset);
                let line = text.slice_line(point.row).to_string();
                if let Some(rest) = line.strip_prefix("  - ") {
                    if rest.trim().is_empty() {
                        let start = offset - point.column;
                        return Some(gpui_base::input::NewlineEdit {
                            continuation: String::new(),
                            empty_marker: Some(start..start + line.len()),
                        });
                    }
                    return Some(gpui_base::input::NewlineEdit {
                        continuation: "  - ".into(),
                        empty_marker: None,
                    });
                }
                if let Some(rest) = line.strip_prefix("- ") {
                    if rest.trim().is_empty() {
                        let start = offset - point.column;
                        return Some(gpui_base::input::NewlineEdit {
                            continuation: String::new(),
                            empty_marker: Some(start..start + line.len()),
                        });
                    }
                    return Some(gpui_base::input::NewlineEdit {
                        continuation: "- ".into(),
                        empty_marker: None,
                    });
                }
                None
            });
            state
        },
        |visual, textarea| {
            let end = "- item".len();
            visual.update(|_, cx| {
                textarea.update(cx, |state, cx| state.set_selected_range(end..end, cx));
            });
            // Shift+Enter triggers newline_edit_handler when submit_on_enter is true.
            visual.simulate_keystrokes("shift-enter");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item\n- "
            );
            // Tab on empty marker `- |` indents the whole line to `  - |`.
            visual.simulate_keystrokes("tab");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item\n  - "
            );
            // Shift+Tab outdents back to `- |`.
            visual.simulate_keystrokes("shift-tab");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item\n- "
            );
            // Shift+Enter again on empty marker clears the marker.
            visual.simulate_keystrokes("shift-enter");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item\n"
            );

            // AutoGrow Tab/Backspace soft-tab & whitespace-line Ctrl+Backspace.
            visual.simulate_keystrokes("tab");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item\n  "
            );
            visual.simulate_keystrokes("backspace");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item\n"
            );
            visual.simulate_keystrokes("tab");
            let del_prev_word = if cfg!(target_os = "macos") {
                "alt-backspace"
            } else {
                "ctrl-backspace"
            };
            visual.simulate_keystrokes(del_prev_word);
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "- item"
            );

            // Opt-in line_commands: Alt+Up moves current line up, Ctrl/Cmd+Shift+K deletes line.
            visual.update(|window, cx| {
                textarea.update(cx, |state, cx| {
                    state.set_value("first\nsecond", window, cx);
                    state.set_selected_range(8..8, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("alt-up");
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "second\nfirst"
            );
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-shift-k"
            } else {
                "ctrl-shift-k"
            });
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).value().to_string()),
                "first"
            );
            // Textarea stays single-cursor even with line_commands enabled.
            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-d"
            } else {
                "ctrl-d"
            });
            assert_eq!(
                visual.update(|_, cx| textarea.read(cx).selection_endpoints().count()),
                1
            );
        },
    );
}

#[test]
fn auto_outdent_closing_bracket_handles_multibyte_opener_line() {
    use gpui::EntityInputHandler as _;
    use gpui_component::input::TabSize;

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let mut editor = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        gpui_component::init(cx);
        stroll::workspace::initialize_builtin_languages(cx);
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("rust")
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .default_value("fn main() { // 中文\n    ".to_owned());
            state.ensure_highlighter_factory(
                gpui_component::highlighter::input_highlighter_factory(),
            );
            state.prepare_language(window, cx);
            state
        });
        editor = Some(state.clone());
        let root = cx.new(|_| EditorView {
            editor: state,
            readonly: false,
        });
        Root::new(root, window, cx)
    });
    let editor = editor.unwrap();
    visual.simulate_resize(size(px(360.), px(520.)));
    visual.update(|window, cx| {
        editor.update(cx, |state, cx| {
            let end = state.text().len();
            state.set_selected_range(end..end, cx);
            state.focus(window, cx);
        });
    });
    draw(visual);
    visual.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(None, "}", window, cx);
        });
    });
    assert_eq!(text(visual, &editor), "fn main() { // 中文\n}");

    // Empty row ranges on RopeExt::slice_lines must return an empty slice.
    let rope = gpui_component::input::Rope::from("a\nb\nc");
    assert_eq!(rope.slice_lines(2..2).to_string(), "");
}
