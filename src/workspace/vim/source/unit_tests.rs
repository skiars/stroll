use gpui::{
    AppContext as _, Context, Entity, Keystroke, Modifiers, Render, Styled as _, TestAppContext,
    TestDispatcher, VisualTestContext, Window, px, size,
};
use gpui_component::{
    Root,
    input::{Editor, EditorState, Rope, TabSize},
};
use lsp_types::{Diagnostic, DiagnosticSeverity, Position, Range as LspRange};

use super::{
    Action, ExAction, ExLineAddress, ExLineRange, Mode, SetOptionOp, Source, SubstituteCommand,
    advance_file_command,
    edits::{compute_substitute_edits, increment_number_in_slice},
    motion::{first_non_blank, last_non_blank, last_row, motion, text_object},
    parse_ex_command,
    surround::{
        Pair, SurroundSpec, SurroundTarget, buffer_line_ending, find_tag, matching,
        parse_tag_input, unmatched_bracket,
    },
};
use crate::workspace::vim::source::Target;

struct TestEditorView {
    editor: Entity<EditorState>,
}

impl Render for TestEditorView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        Editor::new(&self.editor).size_full()
    }
}

fn with_source(
    text: &str,
    language: Option<&str>,
    test: impl FnOnce(&mut VisualTestContext, &Entity<EditorState>, &mut Source),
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
            let mut state = EditorState::new(window, cx)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(text.to_owned());
            if let Some(lang) = language {
                state.set_highlighter(lang, cx);
            }
            state
        });
        editor = Some(state.clone());
        let view = cx.new(|_| TestEditorView { editor: state });
        Root::new(view, window, cx)
    });
    let editor = editor.unwrap();
    visual.simulate_resize(size(px(480.), px(320.)));
    visual.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.focus(window, cx);
            editor.set_modal_editing(true, cx);
        });
    });
    visual.run_until_parked();
    let mut source = Source::default();
    test(visual, &editor, &mut source);
}

fn parse_token(token: &str) -> Keystroke {
    match token {
        "escape" => Keystroke::parse("escape").unwrap(),
        "enter" => Keystroke::parse("enter").unwrap(),
        "backspace" => Keystroke::parse("backspace").unwrap(),
        "space" => Keystroke::parse("space").unwrap(),
        "tab" => Keystroke::parse("tab").unwrap(),
        "delete" => Keystroke::parse("delete").unwrap(),
        "left" => Keystroke::parse("left").unwrap(),
        "right" => Keystroke::parse("right").unwrap(),
        "up" => Keystroke::parse("up").unwrap(),
        "down" => Keystroke::parse("down").unwrap(),
        _ if token.starts_with("ctrl-") => {
            let rest = token.strip_prefix("ctrl-").unwrap();
            Keystroke {
                key: rest.to_owned(),
                key_char: None,
                modifiers: Modifiers {
                    control: true,
                    ..Default::default()
                },
            }
        }
        _ if token.starts_with("shift-") => {
            let rest = token.strip_prefix("shift-").unwrap();
            let ch = rest.chars().next().expect("shift char");
            let upper = ch.to_ascii_uppercase();
            Keystroke {
                key: ch.to_lowercase().to_string(),
                key_char: Some(upper.to_string()),
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
            }
        }
        _ => {
            let mut chars = token.chars();
            let ch = chars.next().expect("non-empty token");
            assert!(
                chars.next().is_none(),
                "unexpected multi-char token: {token}"
            );
            Keystroke {
                key: ch.to_lowercase().to_string(),
                key_char: Some(ch.to_string()),
                modifiers: Modifiers {
                    shift: ch.is_ascii_uppercase(),
                    ..Default::default()
                },
            }
        }
    }
}

/// Feeds space-separated key tokens to `Source` directly (using `simulate_input` for plain Insert typing).
fn feed(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorState>,
    source: &mut Source,
    seq: &str,
) -> Vec<Action> {
    let mut actions = Vec::new();
    for token in seq.split_whitespace() {
        let stroke = parse_token(token);
        if token == "escape" {
            visual.update(|window, cx| {
                let _ = source.escape(editor, window, cx);
            });
            continue;
        }
        let result =
            visual.update(|window, cx| source.key_down(editor, false, &stroke, false, window, cx));
        if let Some(action) = result {
            actions.push(action);
        } else if source.mode() == Mode::Insert {
            match token {
                "enter" => visual.simulate_input("\n"),
                "backspace" => {
                    visual.simulate_keystrokes("backspace");
                }
                "space" => visual.simulate_input(" "),
                _ => {
                    if let Some(text) = &stroke.key_char {
                        visual.simulate_input(text);
                    }
                }
            }
        }
    }
    visual.run_until_parked();
    actions
}

fn reset(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorState>,
    source: &mut Source,
    text: &str,
) {
    visual.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.set_value(text, window, cx);
            editor.set_modal_selection(&[(0, 0)], 0, cx);
            editor.set_modal_editing(true, cx);
            editor.close_search(cx);
        });
    });
    *source = Source::default();
    visual.run_until_parked();
}

fn state_text(visual: &mut VisualTestContext, editor: &Entity<EditorState>) -> String {
    visual.update(|_, cx| editor.read(cx).value().to_string())
}

fn caret_pos(visual: &mut VisualTestContext, editor: &Entity<EditorState>) -> (usize, usize) {
    visual.update(|_, cx| {
        let p = editor.read(cx).cursor_position();
        (p.line as usize, p.character as usize)
    })
}

fn selected_text(visual: &mut VisualTestContext, editor: &Entity<EditorState>) -> String {
    visual.update(|_, cx| {
        let e = editor.read(cx);
        let r = e.selected_range();
        e.text().slice(r).to_string()
    })
}

// =========================================================================
// 1. Pure Rule Unit Tests
// =========================================================================

#[test]
fn surround_pure_rules_forward_search_strings_padding_tags_and_crlf() {
    let sample = format!("\r\n{}中\r\n", "a".repeat(4093));
    assert_eq!(buffer_line_ending(&Rope::from(sample)), "\r\n");

    // Aliases and arbitrary punctuation
    assert_eq!(
        Pair::for_target_key('r').map(|p| (p.open, p.close, p.pad)),
        Some(('[', ']', false))
    );
    assert_eq!(
        Pair::for_target_key('b').map(|p| (p.open, p.close, p.pad)),
        Some(('(', ')', false))
    );
    assert_eq!(
        Pair::for_target_key('B').map(|p| (p.open, p.close, p.pad)),
        Some(('{', '}', false))
    );
    assert_eq!(
        Pair::for_target_key('a').map(|p| (p.open, p.close, p.pad)),
        Some(('<', '>', false))
    );
    assert_eq!(
        Pair::for_target_key('*').map(|p| (p.open, p.close, p.pad)),
        Some(('*', '*', false))
    );
    assert_eq!(
        Pair::for_target_key('~').map(|p| (p.open, p.close, p.pad)),
        Some(('~', '~', false))
    );
    assert!(matches!(
        SurroundTarget::for_key('q'),
        Some(SurroundTarget::AnyQuote)
    ));
    assert!(matches!(
        SurroundTarget::for_key('t'),
        Some(SurroundTarget::Tag)
    ));

    // Forward search on same line for quotes and brackets
    let rope = Rope::from("let s = \"hello\"; foo(bar)");
    let q = Pair::for_target_key('"')
        .unwrap()
        .enclosing(&rope, 0, 1)
        .unwrap();
    assert_eq!(rope.slice(q).to_string(), "\"hello\"");

    let paren_idx = "let s = \"hello\"; ".len();
    let p = Pair::for_target_key(')')
        .unwrap()
        .enclosing(&rope, paren_idx, 1)
        .unwrap();
    assert_eq!(rope.slice(p).to_string(), "(bar)");

    // String & comment literals do not break outer bracket matching
    let code = Rope::from("fn f() { let s = \"(\"; /* ) */ let x = (1 + 2); }");
    let x_pos = code.to_string().find("1 + 2").unwrap();
    let inner = Pair::for_target_key(')')
        .unwrap()
        .enclosing(&code, x_pos, 1)
        .unwrap();
    assert_eq!(code.slice(inner).to_string(), "(1 + 2)");
    let outer = Pair::for_target_key('}')
        .unwrap()
        .enclosing(&code, x_pos, 1)
        .unwrap();
    assert_eq!(
        code.slice(outer).to_string(),
        "{ let s = \"(\"; /* ) */ let x = (1 + 2); }"
    );

    // Apostrophe inside contraction does not break single-quote matching
    let prose = Rope::from("let a = 'don't stop';");
    let stop_pos = prose.to_string().find("stop").unwrap();
    let sq = Pair::for_target_key('\'')
        .unwrap()
        .enclosing(&prose, stop_pos, 1)
        .unwrap();
    assert_eq!(prose.slice(sq).to_string(), "'don't stop'");

    // Padding semantics: open delimiter trims adjacent spaces, close keeps them
    let spaced = Rope::from("(  hello  )");
    assert_eq!(
        Pair::for_target_key('(')
            .unwrap()
            .body(&spaced, 0..spaced.len()),
        "hello"
    );
    assert_eq!(
        Pair::for_target_key(')')
            .unwrap()
            .body(&spaced, 0..spaced.len()),
        "  hello  "
    );

    // Multibyte UTF-8 text inside quotes/brackets does not panic
    let utf8 = Rope::from("(\"你好世界\")");
    assert_eq!(
        Pair::for_target_key(')')
            .unwrap()
            .body(&utf8, 0..utf8.len()),
        "\"你好世界\""
    );

    // Tag matching: nested, void tags, comments, case-insensitive, forward search
    let html = Rope::from("<div><!-- <span> --><img><p class=\"x\">hi</P></div>");
    let hi_pos = html.to_string().find("hi").unwrap();
    let p_tag = find_tag(&html, hi_pos, 1).unwrap();
    assert_eq!(
        html.slice(p_tag.outer.clone()).to_string(),
        "<p class=\"x\">hi</P>"
    );
    assert_eq!(html.slice(p_tag.inner.clone()).to_string(), "hi");
    assert_eq!(p_tag.attrs, " class=\"x\"");
    let div_tag = find_tag(&html, hi_pos, 2).unwrap();
    assert_eq!(html.slice(div_tag.outer).to_string(), html.to_string());
    // Forward tag search from start of line
    let lead = Rope::from("prefix <span id=\"a\">ok</span>");
    let fwd = find_tag(&lead, 0, 1).unwrap();
    assert_eq!(
        lead.slice(fwd.outer).to_string(),
        "<span id=\"a\">ok</span>"
    );

    // parse_tag_input with and without preserving attributes
    assert_eq!(
        parse_tag_input("div class=\"a\"", "", false),
        Some(("<div class=\"a\">".into(), "</div>".into()))
    );
    assert_eq!(
        parse_tag_input("<span>", " id=\"x\"", true),
        Some(("<span id=\"x\">".into(), "</span>".into()))
    );
    assert_eq!(
        parse_tag_input("span", " id=\"x\"", false),
        Some(("<span>".into(), "</span>".into()))
    );

    // CRLF wrap_lines preserves CRLF and indents interior
    let tab = TabSize {
        tab_size: 2,
        hard_tabs: false,
    };
    let spec = SurroundSpec::from_add_key('{').unwrap();
    assert_eq!(
        spec.wrap_lines("  one\r\n  two\r\n", "", "  ", tab, "\r\n", true),
        "  {\r\n    one\r\n    two\r\n  }\r\n"
    );

    // % matching skips string literal brackets
    let pct = Rope::from("foo(\"(\")");
    let open_pos = pct.to_string().find('(').unwrap();
    assert_eq!(matching(&pct, open_pos), Some(pct.len() - 1));
    assert_eq!(
        unmatched_bracket(&Rope::from("{\n  x\n}"), '{', '}', false, 4, 1),
        Some(0)
    );
    assert_eq!(
        unmatched_bracket(&Rope::from("{\n  x\n}"), '{', '}', true, 4, 1),
        Some(6)
    );
}

#[test]
fn motion_and_text_object_pure_rules() {
    // WORD motions W/B/E/ge/gE
    let line_rope = Rope::from("foo::bar baz.qux   end");
    assert_eq!(
        motion(&line_rope, 0, Target::Key('W'), 1, 0),
        Some((9, false))
    );
    assert_eq!(
        motion(&line_rope, 0, Target::Key('E'), 1, 0),
        Some((7, true))
    );
    assert_eq!(
        motion(&line_rope, 9, Target::Key('B'), 1, 0),
        Some((0, false))
    );
    assert_eq!(
        motion(&line_rope, 19, Target::BackwardWordEnd(true), 1, 0),
        Some((15, true))
    );
    assert_eq!(
        motion(&line_rope, 19, Target::BackwardWordEnd(false), 1, 0),
        Some((15, true))
    );

    // w and b stop on empty lines
    let empty_lines = Rope::from("one\n\ntwo\n");
    assert_eq!(
        motion(&empty_lines, 0, Target::Key('w'), 1, 3),
        Some((4, false))
    );
    assert_eq!(
        motion(&empty_lines, 5, Target::Key('b'), 1, 3),
        Some((4, false))
    );

    // Paragraph motions { and }
    let paras = Rope::from("aaa\nbbb\n\nccc\nddd\n");
    assert_eq!(motion(&paras, 9, Target::Key('}'), 1, 4), Some((17, false)));
    assert_eq!(motion(&paras, 13, Target::Key('{'), 1, 4), Some((8, false)));
    assert_eq!(motion(&paras, 0, Target::Key('}'), 1, 4), Some((8, false)));

    // g_ last non-blank
    let indented = Rope::from("  abc   \n");
    assert_eq!(last_non_blank(&indented, 0), 4);
    assert_eq!(first_non_blank(&indented, 0), 2);
    assert_eq!(last_row(&indented), 0);

    // iW / aW
    let word_obj = Rope::from("foo::bar  baz");
    assert_eq!(text_object(&word_obj, 4, 'W', false, 1), Some(0..8));
    assert_eq!(text_object(&word_obj, 4, 'W', true, 1), Some(0..10));

    // ip / ap
    assert_eq!(text_object(&paras, 10, 'p', false, 1), Some(9..17));
    assert_eq!(text_object(&paras, 0, 'p', true, 1), Some(0..9));

    // a" trailing vs leading whitespace rule
    let q_trail = Rope::from("\"foo\"  bar");
    assert_eq!(text_object(&q_trail, 2, '"', true, 1), Some(0..7));
    let q_lead = Rope::from("bar  \"foo\"");
    assert_eq!(text_object(&q_lead, 7, '"', true, 1), Some(3..10));

    // iq / aq
    let any_q = Rope::from("x `code` y");
    assert_eq!(text_object(&any_q, 4, 'q', false, 1), Some(3..7));
    assert_eq!(text_object(&any_q, 4, 'q', true, 1), Some(2..9));
}

#[test]
fn increment_and_ex_pure_rules() {
    assert_eq!(
        increment_number_in_slice("foo 41 bar", 0, 1),
        Some((4..6, "42".into(), 5))
    );
    assert_eq!(
        increment_number_in_slice("val = -3", 0, 5),
        Some((6..8, "2".into(), 6))
    );
    assert_eq!(
        increment_number_in_slice("008", 0, 1),
        Some((0..3, "009".into(), 2))
    );
    assert_eq!(
        increment_number_in_slice("0x0f", 0, 1),
        Some((0..4, "0x10".into(), 3))
    );
    assert_eq!(
        increment_number_in_slice("0XFF", 0, 1),
        Some((0..4, "0X100".into(), 4))
    );
    assert_eq!(
        increment_number_in_slice("0b0101", 0, 2),
        Some((0..6, "0b0111".into(), 5))
    );

    assert_eq!(parse_ex_command(":42"), ExAction::GoToLine(Some(42)));
    assert_eq!(parse_ex_command(":$"), ExAction::GoToLine(None));
    assert_eq!(parse_ex_command(":noh"), ExAction::ClearSearch);
    assert_eq!(
        parse_ex_command(":q!"),
        ExAction::Workspace(Action::ForceClose)
    );
    assert_eq!(
        parse_ex_command(":x"),
        ExAction::Workspace(Action::SaveAndClose)
    );
    assert_eq!(
        parse_ex_command(":%s/foo/bar/gi"),
        ExAction::Substitute(SubstituteCommand {
            all_lines: true,
            pattern: "foo".into(),
            replacement: "bar".into(),
            global: true,
            case_insensitive: Some(true),
        })
    );

    let rope = Rope::from("Foo foo\nFOO bar\n");
    let edits = compute_substitute_edits(&rope, 0..=1, "foo", "baz", true, true).unwrap();
    assert_eq!(
        edits,
        vec![(0..7, "baz baz".into()), (8..15, "baz bar".into())]
    );
}

// =========================================================================
// 2. Direct Source + EditorState State Machine Tests
// =========================================================================

#[test]
fn surround_state_machine_fixes_and_extensions() {
    with_source("one two\n", None, |visual, editor, source| {
        // ysw) should NOT wrap trailing space (unlike dw)
        feed(visual, editor, source, "y s i w )");
        assert_eq!(state_text(visual, editor), "(one) two\n");

        reset(visual, editor, source, "one two\n");
        feed(visual, editor, source, "y s w )");
        assert_eq!(state_text(visual, editor), "(one) two\n");

        // Forward search on line: cs"' and ds" and ci"
        reset(visual, editor, source, "let s = \"hello\";\n");
        feed(visual, editor, source, "c s \" '");
        assert_eq!(state_text(visual, editor), "let s = 'hello';\n");
        feed(visual, editor, source, "0 d s '");
        assert_eq!(state_text(visual, editor), "let s = hello;\n");

        reset(visual, editor, source, "let s = \"hello\";\n");
        feed(visual, editor, source, "c i \" w o r l d escape");
        assert_eq!(state_text(visual, editor), "let s = \"world\";\n");

        // Arbitrary punctuation & aliases
        reset(visual, editor, source, "bold word\n");
        feed(visual, editor, source, "y s i w *");
        assert_eq!(state_text(visual, editor), "*bold* word\n");
        feed(visual, editor, source, "c s * _");
        assert_eq!(state_text(visual, editor), "_bold_ word\n");
        feed(visual, editor, source, "d s _");
        assert_eq!(state_text(visual, editor), "bold word\n");

        reset(visual, editor, source, "  val  \n");
        feed(visual, editor, source, "w y s i w [");
        assert_eq!(state_text(visual, editor), "  [ val ]  \n");
        // ds( / ds[ strips padding; ds] / ds r keeps padding
        feed(visual, editor, source, "d s r");
        assert_eq!(state_text(visual, editor), "   val   \n");

        reset(visual, editor, source, "( val )\n");
        feed(visual, editor, source, "d s (");
        assert_eq!(state_text(visual, editor), "val\n");

        // Multiline surround: ySS{, yS, cS, Visual gS
        reset(visual, editor, source, "  alpha\n");
        feed(visual, editor, source, "y shift-s shift-s {");
        assert_eq!(state_text(visual, editor), "  {\n      alpha\n  }\n");

        reset(visual, editor, source, "(alpha)\n");
        feed(visual, editor, source, "c shift-s ) {");
        assert_eq!(state_text(visual, editor), "{\n    alpha\n}\n");

        reset(visual, editor, source, "  one\n  two\n");
        feed(visual, editor, source, "shift-v j g shift-s {");
        assert_eq!(
            state_text(visual, editor),
            "  {\n      one\n      two\n  }\n"
        );

        // HTML/XML tag surround: ysiwt, cst", cstT, dst, and dot repeat
        reset(visual, editor, source, "hello world\n");
        feed(visual, editor, source, "y s i w t d i v enter");
        assert_eq!(state_text(visual, editor), "<div>hello</div> world\n");
        feed(visual, editor, source, "f w .");
        assert_eq!(
            state_text(visual, editor),
            "<div>hello</div> <div>world</div>\n"
        );

        reset(visual, editor, source, "<div id=\"a\">hi</div>\n");
        feed(visual, editor, source, "c s t shift-t s p a n enter");
        assert_eq!(state_text(visual, editor), "<span id=\"a\">hi</span>\n");
        feed(visual, editor, source, "c s t t p enter");
        assert_eq!(state_text(visual, editor), "<p>hi</p>\n");
        feed(visual, editor, source, "d s t");
        assert_eq!(state_text(visual, editor), "hi\n");
    });
}

#[test]
fn visual_text_object_expansion_empty_pairs_and_motions() {
    with_source("((inner))\n", None, |visual, editor, source| {
        feed(visual, editor, source, "3 l v i (");
        assert_eq!(selected_text(visual, editor), "inner");
        feed(visual, editor, source, "i (");
        assert_eq!(selected_text(visual, editor), "(inner)");
        feed(visual, editor, source, "a (");
        assert_eq!(selected_text(visual, editor), "((inner))");

        // Empty pair () in Visual mode should NOT select ')'
        reset(visual, editor, source, "()\n");
        feed(visual, editor, source, "v i (");
        assert_eq!(selected_text(visual, editor), "(");
        // While ci( enters Insert inside ()
        reset(visual, editor, source, "()\n");
        feed(visual, editor, source, "c i ( x escape");
        assert_eq!(state_text(visual, editor), "(x)\n");

        // g_ and [{ / ]}
        reset(visual, editor, source, "  hello   \n");
        feed(visual, editor, source, "g _");
        assert_eq!(caret_pos(visual, editor), (0, 6));

        reset(visual, editor, source, "{\n  a\n}\n");
        feed(visual, editor, source, "j [ {");
        assert_eq!(caret_pos(visual, editor), (0, 0));
        feed(visual, editor, source, "j ] }");
        assert_eq!(caret_pos(visual, editor), (2, 0));
    });
}

#[test]
fn replace_mode_ctrl_bracket_gv_gi_case_and_comments() {
    with_source("abcdef\n", Some("rust"), |visual, editor, source| {
        // R Replace mode + Backspace restoration + 2R + dot repeat + Ctrl+[
        feed(visual, editor, source, "R X Y backspace Z ctrl-[");
        assert_eq!(state_text(visual, editor), "XZcdef\n");
        assert_eq!(source.mode(), Mode::Normal);
        assert_eq!(caret_pos(visual, editor), (0, 1));

        feed(visual, editor, source, "2 l .");
        assert_eq!(state_text(visual, editor), "XZcXZf\n");

        reset(visual, editor, source, "123456\n");
        feed(visual, editor, source, "2 R a b escape");
        assert_eq!(state_text(visual, editor), "abab56\n");

        // gv and gi
        reset(visual, editor, source, "one two three\n");
        feed(visual, editor, source, "v e escape l l g v d");
        assert_eq!(state_text(visual, editor), " two three\n");

        reset(visual, editor, source, "one two\n");
        feed(visual, editor, source, "e a ! escape 0 g i ? escape");
        assert_eq!(state_text(visual, editor), "one!? two\n");

        // gu / gU / g~ and Visual u / U / ~
        reset(visual, editor, source, "Hello World\n");
        feed(visual, editor, source, "g u i w w g shift-u i w");
        assert_eq!(state_text(visual, editor), "hello WORLD\n");
        feed(visual, editor, source, "0 v e ~");
        assert_eq!(state_text(visual, editor), "HELLO WORLD\n");
        feed(visual, editor, source, "g ~ ~");
        assert_eq!(state_text(visual, editor), "hello world\n");

        // gc{motion}, 3gcc, Visual gc, and dot repeat
        reset(visual, editor, source, "one\ntwo\nthree\nfour\n");
        feed(visual, editor, source, "2 g c c");
        assert_eq!(state_text(visual, editor), "// one\n// two\nthree\nfour\n");
        feed(visual, editor, source, "2 j .");
        assert_eq!(
            state_text(visual, editor),
            "// one\n// two\n// three\n// four\n"
        );

        reset(visual, editor, source, "one\ntwo\nthree\n");
        feed(visual, editor, source, "v j g c");
        assert_eq!(state_text(visual, editor), "// one\n// two\nthree\n");
    });
}

#[test]
fn increment_paste_variants_repeat_count_undo_and_insert_shortcuts() {
    with_source(
        "item 1\nitem 2\nitem 3\n",
        None,
        |visual, editor, source| {
            // Ctrl+a / Ctrl+x and Visual g Ctrl+a
            feed(visual, editor, source, "4 ctrl-a");
            assert_eq!(state_text(visual, editor), "item 5\nitem 2\nitem 3\n");
            feed(visual, editor, source, "2 ctrl-x");
            assert_eq!(state_text(visual, editor), "item 3\nitem 2\nitem 3\n");

            reset(visual, editor, source, "a 0\nb 0\nc 0\n");
            feed(visual, editor, source, "shift-v 2 j g ctrl-a");
            assert_eq!(state_text(visual, editor), "a 1\nb 2\nc 3\n");

            // gp stays after pasted text; ]p matches indent
            reset(visual, editor, source, "abcdef\n");
            feed(visual, editor, source, "y 2 l l g p");
            assert_eq!(state_text(visual, editor), "ababcdef\n");
            assert_eq!(caret_pos(visual, editor), (0, 4));

            reset(visual, editor, source, "x\n  target\n");
            feed(visual, editor, source, "y y j ] p");
            assert_eq!(state_text(visual, editor), "x\n  target\n  x\n");

            // {count}. overrides previous count
            reset(visual, editor, source, "a b c d e\n");
            feed(visual, editor, source, "d w 3 .");
            assert_eq!(state_text(visual, editor), "e\n");

            // Visual Block r + .
            reset(visual, editor, source, "aaaa\nbbbb\ncccc\ndddd\n");
            feed(visual, editor, source, "ctrl-v j l r X 2 j .");
            assert_eq!(state_text(visual, editor), "XXaa\nXXbb\nXXcc\nXXdd\n");

            // {count}u and {count}ctrl-r
            reset(visual, editor, source, "one two three\n");
            feed(visual, editor, source, "d w d w d w 2 u");
            assert_eq!(state_text(visual, editor), "two three\n");
            feed(visual, editor, source, "2 ctrl-r");
            assert_eq!(state_text(visual, editor), "\n");

            // Insert mode shortcuts: Ctrl+w, Ctrl+u, Ctrl+t, Ctrl+d, Ctrl+o, Ctrl+r
            reset(visual, editor, source, "hello world\n");
            feed(
                visual,
                editor,
                source,
                "shift-a space t e s t ctrl-w escape",
            );
            assert_eq!(state_text(visual, editor), "hello world \n");

            reset(visual, editor, source, "  hello\n");
            feed(visual, editor, source, "shift-a ! ctrl-u escape");
            assert_eq!(state_text(visual, editor), "  \n");

            reset(visual, editor, source, "hello\n");
            feed(visual, editor, source, "i ctrl-t ctrl-t ctrl-d escape");
            assert_eq!(state_text(visual, editor), "    hello\n");

            reset(visual, editor, source, "one two\n");
            feed(
                visual,
                editor,
                source,
                "y i w i ctrl-o w ctrl-r 0 space escape",
            );
            assert_eq!(state_text(visual, editor), "one one two\n");
        },
    );
}

#[test]
fn registers_marks_macros_search_cgn_diagnostics_and_ex() {
    with_source("keep drop\n", None, |visual, editor, source| {
        // "0 yank register preserved across "_d and regular d
        feed(visual, editor, source, "y i w w \" _ d i w");
        assert_eq!(state_text(visual, editor), "keep \n");
        feed(visual, editor, source, "$ \" 0 p");
        assert_eq!(state_text(visual, editor), "keep keep\n");

        // Named & append registers "a and "A
        reset(visual, editor, source, "alpha beta\n");
        feed(
            visual,
            editor,
            source,
            "\" a y i w w \" shift-a y i w shift-a space escape \" a p",
        );
        assert_eq!(state_text(visual, editor), "alpha beta alphabeta\n");

        // Marks m{a-z}, `a, 'a, ``, ''
        reset(visual, editor, source, "  first\n  second\n");
        feed(visual, editor, source, "4 l m a j 0 ` a");
        assert_eq!(caret_pos(visual, editor), (0, 4));
        feed(visual, editor, source, "` `");
        assert_eq!(caret_pos(visual, editor), (1, 0));

        // Macros: q{a-z}, @{a-z}, @@, {count}@a
        reset(visual, editor, source, "one\ntwo\nthree\n");
        feed(visual, editor, source, "q a shift-a ; escape j q @ a @ @");
        assert_eq!(state_text(visual, editor), "one;\ntwo;\nthree;\n");

        // ? / # reverse direction for n / N, plus cgn + .
        reset(visual, editor, source, "foo a foo b foo\n");
        feed(visual, editor, source, "$ #");
        assert_eq!(caret_pos(visual, editor), (0, 6));
        feed(visual, editor, source, "n");
        assert_eq!(caret_pos(visual, editor), (0, 0));
        feed(visual, editor, source, "shift-n");
        assert_eq!(caret_pos(visual, editor), (0, 6));

        // cgn + .
        reset(visual, editor, source, "cat dog cat bird cat\n");
        feed(visual, editor, source, "* g g c g n f o x escape .");
        assert_eq!(state_text(visual, editor), "fox dog fox bird cat\n");

        // Visual * searches selection
        reset(visual, editor, source, "ab-cd xy ab-cd\n");
        feed(visual, editor, source, "v 4 l *");
        assert_eq!(caret_pos(visual, editor), (0, 9));

        // [d / ]d diagnostics navigation
        reset(visual, editor, source, "line0\nline1\nline2\n");
        visual.update(|_, cx| {
            editor.update(cx, |editor, _| {
                let diag = editor.diagnostics_mut().unwrap();
                diag.push(Diagnostic {
                    range: LspRange::new(Position::new(1, 1), Position::new(1, 3)),
                    severity: Some(DiagnosticSeverity::ERROR),
                    message: "e1".into(),
                    ..Default::default()
                });
                diag.push(Diagnostic {
                    range: LspRange::new(Position::new(2, 2), Position::new(2, 4)),
                    severity: Some(DiagnosticSeverity::WARNING),
                    message: "e2".into(),
                    ..Default::default()
                });
            });
        });
        feed(visual, editor, source, "] d");
        assert_eq!(caret_pos(visual, editor), (1, 1));
        feed(visual, editor, source, "] d");
        assert_eq!(caret_pos(visual, editor), (2, 2));
        feed(visual, editor, source, "[ d");
        assert_eq!(caret_pos(visual, editor), (1, 1));

        // Ex :line, :%s///g, :noh
        reset(visual, editor, source, "alpha\nbeta\nalpha\n");
        feed(visual, editor, source, ": 2 enter");
        assert_eq!(caret_pos(visual, editor), (1, 0));
        feed(
            visual,
            editor,
            source,
            ": % s / a l p h a / o m e g a / g enter",
        );
        assert_eq!(state_text(visual, editor), "omega\nbeta\nomega\n");
    });
}

#[test]
fn ex_command_parsing_covers_all_commands_and_options() {
    assert_eq!(parse_ex_command(":"), ExAction::Workspace(Action::Handled));
    assert_eq!(
        parse_ex_command(":   "),
        ExAction::Workspace(Action::Handled)
    );
    assert_eq!(parse_ex_command(":$"), ExAction::GoToLine(None));
    assert_eq!(parse_ex_command(":123"), ExAction::GoToLine(Some(123)));
    assert_eq!(parse_ex_command(":noh"), ExAction::ClearSearch);
    assert_eq!(parse_ex_command(":nohl"), ExAction::ClearSearch);
    assert_eq!(parse_ex_command(":nohlsearch"), ExAction::ClearSearch);

    for cmd in [":f", ":fi", ":fil", ":file", ":f!"] {
        assert_eq!(parse_ex_command(cmd), ExAction::Workspace(Action::FileInfo));
    }
    assert_eq!(
        parse_ex_command(":f   dir/my\\ file.rs  "),
        ExAction::Workspace(Action::RenameFile("dir/my file.rs".into()))
    );
    assert_eq!(
        parse_ex_command(":file next.txt"),
        ExAction::Workspace(Action::RenameFile("next.txt".into()))
    );

    assert_eq!(parse_ex_command(":w"), ExAction::Workspace(Action::Save));
    assert_eq!(
        parse_ex_command(":write"),
        ExAction::Workspace(Action::Save)
    );
    assert_eq!(
        parse_ex_command(":w!"),
        ExAction::Workspace(Action::SaveForce)
    );
    assert_eq!(
        parse_ex_command(":write!"),
        ExAction::Workspace(Action::SaveForce)
    );
    assert_eq!(
        parse_ex_command(":w out\\ 1.txt"),
        ExAction::Workspace(Action::SaveAs {
            path: "out 1.txt".into(),
            force: false,
            saveas: false,
        })
    );
    assert_eq!(
        parse_ex_command(":write! out.txt"),
        ExAction::Workspace(Action::SaveAs {
            path: "out.txt".into(),
            force: true,
            saveas: false,
        })
    );
    assert_eq!(
        parse_ex_command(":sav copy.txt"),
        ExAction::Workspace(Action::SaveAs {
            path: "copy.txt".into(),
            force: false,
            saveas: true,
        })
    );
    assert_eq!(
        parse_ex_command(":saveas! copy\\ 2.txt"),
        ExAction::Workspace(Action::SaveAs {
            path: "copy 2.txt".into(),
            force: true,
            saveas: true,
        })
    );
    assert_eq!(
        parse_ex_command(":sav"),
        ExAction::Workspace(Action::UnknownCommand("sav".into()))
    );

    for cmd in [":wq", ":x", ":xit"] {
        assert_eq!(
            parse_ex_command(cmd),
            ExAction::Workspace(Action::SaveAndClose)
        );
    }
    for cmd in [":wq!", ":x!", ":xit!"] {
        assert_eq!(
            parse_ex_command(cmd),
            ExAction::Workspace(Action::SaveAndCloseForce)
        );
    }
    assert_eq!(
        parse_ex_command(":wa"),
        ExAction::Workspace(Action::SaveAll)
    );
    assert_eq!(
        parse_ex_command(":wall"),
        ExAction::Workspace(Action::SaveAll)
    );
    for cmd in [":q", ":quit", ":bd", ":bdelete"] {
        assert_eq!(parse_ex_command(cmd), ExAction::Workspace(Action::Close));
    }
    for cmd in [":q!", ":quit!", ":bd!", ":bdelete!"] {
        assert_eq!(
            parse_ex_command(cmd),
            ExAction::Workspace(Action::ForceClose)
        );
    }
    assert_eq!(
        parse_ex_command(":qa"),
        ExAction::Workspace(Action::CloseAll)
    );
    assert_eq!(
        parse_ex_command(":qall"),
        ExAction::Workspace(Action::CloseAll)
    );
    assert_eq!(
        parse_ex_command(":qa!"),
        ExAction::Workspace(Action::ForceCloseAll)
    );
    assert_eq!(
        parse_ex_command(":qall!"),
        ExAction::Workspace(Action::ForceCloseAll)
    );
    for cmd in [":wqa", ":xa", ":wqall", ":xall"] {
        assert_eq!(
            parse_ex_command(cmd),
            ExAction::Workspace(Action::SaveAndCloseAll)
        );
    }
    assert_eq!(
        parse_ex_command(":bn"),
        ExAction::Workspace(Action::Tab(true))
    );
    assert_eq!(
        parse_ex_command(":bnext"),
        ExAction::Workspace(Action::Tab(true))
    );
    assert_eq!(
        parse_ex_command(":bp"),
        ExAction::Workspace(Action::Tab(false))
    );
    assert_eq!(
        parse_ex_command(":bprev"),
        ExAction::Workspace(Action::Tab(false))
    );
    assert_eq!(
        parse_ex_command(":bprevious"),
        ExAction::Workspace(Action::Tab(false))
    );

    assert_eq!(
        parse_ex_command(":e"),
        ExAction::Workspace(Action::Edit {
            path: None,
            force: false
        })
    );
    assert_eq!(
        parse_ex_command(":edit!"),
        ExAction::Workspace(Action::Edit {
            path: None,
            force: true
        })
    );
    assert_eq!(
        parse_ex_command(":e a\\ b.rs"),
        ExAction::Workspace(Action::Edit {
            path: Some("a b.rs".into()),
            force: false
        })
    );
    assert_eq!(
        parse_ex_command(":edit! c.rs"),
        ExAction::Workspace(Action::Edit {
            path: Some("c.rs".into()),
            force: true
        })
    );
    assert_eq!(
        parse_ex_command(":ene"),
        ExAction::Workspace(Action::EditNew)
    );
    assert_eq!(
        parse_ex_command(":enew"),
        ExAction::Workspace(Action::EditNew)
    );

    assert_eq!(
        parse_ex_command(":setf python"),
        ExAction::Workspace(Action::SetFileType {
            language: "python".into(),
            force: false
        })
    );
    assert_eq!(
        parse_ex_command(":setfiletype! rust"),
        ExAction::Workspace(Action::SetFileType {
            language: "rust".into(),
            force: true
        })
    );
    for cmd in [
        ":ft",
        ":filetype",
        ":ft?",
        ":filetype?",
        ":ft ?",
        ":filetype ?",
    ] {
        assert_eq!(
            parse_ex_command(cmd),
            ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeQuery]))
        );
    }
    for (cmd, expected) in [
        (":ft python", "python"),
        (":filetype rust", "rust"),
        (":ft=bash", "bash"),
        (":filetype=markdown", "markdown"),
        (":filetype= yaml", "yaml"),
        (":ft=", ""),
        (":filetype=", ""),
    ] {
        assert_eq!(
            parse_ex_command(cmd),
            ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeSet(
                expected.into()
            )]))
        );
    }
    for cmd in [":tabe", ":tabedit", ":tabnew", ":tabe!", ":tabnew!"] {
        assert_eq!(parse_ex_command(cmd), ExAction::Workspace(Action::EditNew));
    }
    assert_eq!(
        parse_ex_command(":tabe dir/foo.rs"),
        ExAction::Workspace(Action::Edit {
            path: Some("dir/foo.rs".into()),
            force: false
        })
    );
    assert_eq!(
        parse_ex_command(":tabedit! bar\\ 1.rs"),
        ExAction::Workspace(Action::Edit {
            path: Some("bar 1.rs".into()),
            force: true
        })
    );

    assert_eq!(
        parse_ex_command(
            ":set ft=rust filetype=py ft:bash filetype: ts=no ft? filetype? wrap nowrap wrap! invwrap wrap? nu number nonu nonumber nu! number! invnu invnumber nu? number?"
        ),
        ExAction::Workspace(Action::SetOption(vec![
            SetOptionOp::FileTypeSet("rust".into()),
            SetOptionOp::FileTypeSet("py".into()),
            SetOptionOp::FileTypeSet("bash".into()),
            SetOptionOp::FileTypeSet("".into()),
            SetOptionOp::InvalidOptionValue("E521: Number required after =: ts=no".into()),
            SetOptionOp::FileTypeQuery,
            SetOptionOp::FileTypeQuery,
            SetOptionOp::Wrap(Some(true)),
            SetOptionOp::Wrap(Some(false)),
            SetOptionOp::Wrap(None),
            SetOptionOp::Wrap(None),
            SetOptionOp::WrapQuery,
            SetOptionOp::LineNumbers(Some(true)),
            SetOptionOp::LineNumbers(Some(true)),
            SetOptionOp::LineNumbers(Some(false)),
            SetOptionOp::LineNumbers(Some(false)),
            SetOptionOp::LineNumbers(None),
            SetOptionOp::LineNumbers(None),
            SetOptionOp::LineNumbers(None),
            SetOptionOp::LineNumbers(None),
            SetOptionOp::LineNumbersQuery,
            SetOptionOp::LineNumbersQuery,
        ]))
    );
    assert_eq!(
        parse_ex_command(":setlocal ft="),
        ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeSet(
            String::new()
        )]))
    );
    assert_eq!(
        parse_ex_command(":se wrap?"),
        ExAction::Workspace(Action::SetOption(vec![SetOptionOp::WrapQuery]))
    );
    assert_eq!(
        parse_ex_command(":foobar arg"),
        ExAction::Workspace(Action::UnknownCommand("foobar arg".into()))
    );

    // Ex command cap is 256 bytes (up from 64).
    let mut pending = ":".to_owned();
    let long_name = "a".repeat(120);
    for ch in format!("f {long_name}").chars() {
        let stroke = Keystroke {
            key: ch.to_string(),
            key_char: Some(ch.to_string()),
            modifiers: Modifiers::none(),
        };
        assert_eq!(advance_file_command(&mut pending, &stroke, Some(ch)), None);
    }
    assert_eq!(pending.len(), 123);
    let enter = Keystroke {
        key: "enter".into(),
        key_char: None,
        modifiers: Modifiers::none(),
    };
    assert_eq!(
        advance_file_command(&mut pending, &enter, None),
        Some(Action::RenameFile(long_name))
    );
}

#[test]
fn parses_ex_indentation_options_and_retab_commands() {
    assert_eq!(
        parse_ex_command(
            ":set ts=4 ts:2 tabstop=8 tabstop:16 ts? tabstop? ts tabstop sw=4 sw:2 shiftwidth=1 shiftwidth:12 sw? shiftwidth? sw shiftwidth et expandtab noet noexpandtab et! expandtab! invet invexpandtab et? expandtab?"
        ),
        ExAction::Workspace(Action::SetOption(vec![
            SetOptionOp::TabStopSet(4),
            SetOptionOp::TabStopSet(2),
            SetOptionOp::TabStopSet(8),
            SetOptionOp::TabStopSet(16),
            SetOptionOp::TabStopQuery,
            SetOptionOp::TabStopQuery,
            SetOptionOp::TabStopQuery,
            SetOptionOp::TabStopQuery,
            SetOptionOp::ShiftWidthSet(4),
            SetOptionOp::ShiftWidthSet(2),
            SetOptionOp::ShiftWidthSet(1),
            SetOptionOp::ShiftWidthSet(12),
            SetOptionOp::ShiftWidthQuery,
            SetOptionOp::ShiftWidthQuery,
            SetOptionOp::ShiftWidthQuery,
            SetOptionOp::ShiftWidthQuery,
            SetOptionOp::ExpandTab(Some(true)),
            SetOptionOp::ExpandTab(Some(true)),
            SetOptionOp::ExpandTab(Some(false)),
            SetOptionOp::ExpandTab(Some(false)),
            SetOptionOp::ExpandTab(None),
            SetOptionOp::ExpandTab(None),
            SetOptionOp::ExpandTab(None),
            SetOptionOp::ExpandTab(None),
            SetOptionOp::ExpandTabQuery,
            SetOptionOp::ExpandTabQuery,
        ]))
    );

    for invalid in ["ts=no", "ts=0", "ts=17", "ts=", "sw=0", "sw=99", "sw=-2"] {
        let ExAction::Workspace(Action::SetOption(ops)) =
            parse_ex_command(&format!(":set {invalid}"))
        else {
            panic!("expected SetOption for {invalid}");
        };
        assert!(
            matches!(ops.as_slice(), [SetOptionOp::InvalidOptionValue(_)]),
            "expected InvalidOptionValue for {invalid}, got {ops:?}"
        );
    }

    assert_eq!(
        parse_ex_command(":retab"),
        ExAction::Workspace(Action::Retab {
            range: None,
            bang: false,
            tab_size: None,
        })
    );
    assert_eq!(
        parse_ex_command(":ret"),
        ExAction::Workspace(Action::Retab {
            range: None,
            bang: false,
            tab_size: None,
        })
    );
    assert_eq!(
        parse_ex_command(":retab!"),
        ExAction::Workspace(Action::Retab {
            range: None,
            bang: true,
            tab_size: None,
        })
    );
    assert_eq!(
        parse_ex_command(":ret! 2"),
        ExAction::Workspace(Action::Retab {
            range: None,
            bang: true,
            tab_size: Some(2),
        })
    );
    assert_eq!(
        parse_ex_command(":%retab 4"),
        ExAction::Workspace(Action::Retab {
            range: Some(ExLineRange::All),
            bang: false,
            tab_size: Some(4),
        })
    );
    assert_eq!(
        parse_ex_command(":'<,'>retab! 4"),
        ExAction::Workspace(Action::Retab {
            range: Some(ExLineRange::Span(
                ExLineAddress::VisualStart,
                ExLineAddress::VisualEnd,
            )),
            bang: true,
            tab_size: Some(4),
        })
    );
    assert_eq!(
        parse_ex_command(":1,3retab"),
        ExAction::Workspace(Action::Retab {
            range: Some(ExLineRange::Span(
                ExLineAddress::Line(1),
                ExLineAddress::Line(3),
            )),
            bang: false,
            tab_size: None,
        })
    );
    assert_eq!(
        parse_ex_command(":.,$retab!"),
        ExAction::Workspace(Action::Retab {
            range: Some(ExLineRange::Span(
                ExLineAddress::Current,
                ExLineAddress::Last,
            )),
            bang: true,
            tab_size: None,
        })
    );
    assert_eq!(
        parse_ex_command(":2retab"),
        ExAction::Workspace(Action::Retab {
            range: Some(ExLineRange::Single(ExLineAddress::Line(2))),
            bang: false,
            tab_size: None,
        })
    );

    for bad in [":retab 0", ":retab 17", ":retab abc", ":retab 4 2"] {
        assert!(
            matches!(
                parse_ex_command(bad),
                ExAction::Workspace(Action::CommandError(_))
            ),
            "expected CommandError for {bad}"
        );
    }
    assert_eq!(
        parse_ex_command(":1,retab"),
        ExAction::Workspace(Action::UnknownCommand("1,retab".into()))
    );
}

#[test]
fn insert_ctrl_h_uses_soft_tab_backspace_range() {
    with_source(
        "      foo\n\t\tbar\n",
        Some("rust"),
        |visual, editor, source| {
            visual.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    editor.set_tab_size(
                        TabSize {
                            tab_size: 4,
                            hard_tabs: false,
                        },
                        cx,
                    );
                });
            });

            // Six spaces -> Ctrl-H removes 2 spaces back to column 4, then 4 spaces back to column 0.
            feed(visual, editor, source, "6 l i ctrl-h");
            assert_eq!(state_text(visual, editor), "    foo\n\t\tbar\n");
            assert_eq!(caret_pos(visual, editor), (0, 4));

            feed(visual, editor, source, "ctrl-h");
            assert_eq!(state_text(visual, editor), "foo\n\t\tbar\n");
            assert_eq!(caret_pos(visual, editor), (0, 0));

            // After non-whitespace on the same line, Ctrl-H deletes only one char.
            feed(visual, editor, source, "escape l i ctrl-h escape");
            assert_eq!(state_text(visual, editor), "oo\n\t\tbar\n");

            // With hard_tabs = true, Ctrl-H deletes a single literal tab.
            visual.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    editor.set_tab_size(
                        TabSize {
                            tab_size: 4,
                            hard_tabs: true,
                        },
                        cx,
                    );
                });
            });
            feed(visual, editor, source, "j l l i ctrl-h escape");
            assert_eq!(state_text(visual, editor), "oo\n\tbar\n");
        },
    );
}
