use gpui::{HighlightStyle, Hsla, rgb};
use gpui_component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_component::input::{HighlightStyleResolver, Rope};
use tree_sitter::{InputEdit, Point};

struct TestBracketResolver;

impl HighlightStyleResolver for TestBracketResolver {
    fn style(&self, name: &str) -> Option<HighlightStyle> {
        let color = match name {
            "bracket.depth0" => Hsla::from(rgb(0xb06d00)),
            "bracket.depth1" => Hsla::from(rgb(0x1565c0)),
            "bracket.depth2" => Hsla::from(rgb(0x0d7d5f)),
            "bracket.depth3" => Hsla::from(rgb(0x9c2790)),
            "bracket.unmatched" => Hsla::from(rgb(0xb52e3d)),
            _ => return None,
        };
        Some(HighlightStyle {
            color: Some(color),
            ..Default::default()
        })
    }
}

#[test]
fn scanner_cycles_four_colors_recovers_mismatches_and_skips_literals() {
    let resolver = TestBracketResolver;

    // 1. 4-color cycle, strings, raw strings, char literals, comments, and matching pairs.
    let rust_src = r##"fn f() { let c = '('; let s = "(["; let r = r#"("#; /* { */ // ]
    let v = [a(b{c()})];
}"##;
    let rope = Rope::from_str(rust_src);
    let mut rust_hl = SyntaxHighlighter::new("rust").with_bracket_colorization(true);
    rust_hl.update(None, &rope, None);
    let styles = rust_hl.bracket_styles(&(0..rust_src.len()), &resolver);
    let color_at = |offset: usize| {
        styles
            .iter()
            .find(|(range, _)| range.start == offset)
            .map(|(_, style)| style.color.unwrap())
    };
    let d0 = resolver.style("bracket.depth0").unwrap().color.unwrap();
    let d1 = resolver.style("bracket.depth1").unwrap().color.unwrap();
    let d2 = resolver.style("bracket.depth2").unwrap().color.unwrap();
    let d3 = resolver.style("bracket.depth3").unwrap().color.unwrap();
    let unmatched = resolver.style("bracket.unmatched").unwrap().color.unwrap();

    // `fn f()` -> depth 0; `{` -> depth 0; `[` -> depth 1; `(` -> depth 2; `{` -> depth 3; `()` -> depth 0.
    assert_eq!(color_at(4), Some(d0));
    assert_eq!(color_at(5), Some(d0));
    assert_eq!(color_at(7), Some(d0));
    let sq_open = rust_src.find("[a(b{c()})]").unwrap();
    assert_eq!(color_at(sq_open), Some(d1));
    assert_eq!(color_at(sq_open + 2), Some(d2));
    assert_eq!(color_at(sq_open + 4), Some(d3));
    assert_eq!(color_at(sq_open + 6), Some(d0));
    assert_eq!(color_at(sq_open + 7), Some(d0));
    assert_eq!(color_at(sq_open + 8), Some(d3));
    assert_eq!(color_at(sq_open + 9), Some(d2));
    assert_eq!(color_at(sq_open + 10), Some(d1));
    assert_eq!(color_at(rust_src.len() - 1), Some(d0));
    // Char literal, string, raw string, and comments must not be styled.
    assert_eq!(color_at(rust_src.find("'('").unwrap() + 1), None);
    assert_eq!(color_at(rust_src.find("\"([\"").unwrap() + 1), None);
    assert_eq!(color_at(rust_src.find("r#\"(\"").unwrap() + 3), None);
    assert_eq!(color_at(rust_src.find("/* {").unwrap() + 3), None);
    assert_eq!(color_at(rust_src.find("// ]").unwrap() + 3), None);

    // Matching pair lookup respects check_before and returns the depth capture.
    assert_eq!(
        rust_hl.matching_bracket_pair(sq_open + 2, false),
        Some((
            sq_open + 2..sq_open + 3,
            sq_open + 9..sq_open + 10,
            "bracket.depth2"
        ))
    );
    assert_eq!(
        rust_hl.matching_bracket_pair(sq_open + 3, true),
        Some((
            sq_open + 2..sq_open + 3,
            sq_open + 9..sq_open + 10,
            "bracket.depth2"
        ))
    );
    assert_eq!(rust_hl.matching_bracket_pair(sq_open + 3, false), None);

    // 2. Mismatch recovery: inner unmatched `(` / `]` does not break outer `{}` matching.
    let mismatch_src = "fn m() { let x = (1; } fn n() { let y = 1]; }";
    let mut mismatch_hl = SyntaxHighlighter::new("rust").with_bracket_colorization(true);
    mismatch_hl.update(None, &Rope::from_str(mismatch_src), None);
    let mismatch_styles = mismatch_hl.bracket_styles(&(0..mismatch_src.len()), &resolver);
    let unclosed_open = mismatch_src.find("(1").unwrap();
    let stray_close = mismatch_src.find("];").unwrap();
    assert!(
        mismatch_styles
            .iter()
            .any(|(r, s)| r.start == unclosed_open && s.color == Some(unmatched))
    );
    assert!(
        mismatch_styles
            .iter()
            .any(|(r, s)| r.start == stray_close && s.color == Some(unmatched))
    );
    let first_brace = mismatch_src.find("{ let x").unwrap();
    let first_brace_end = mismatch_src.find("} fn n").unwrap();
    assert_eq!(
        mismatch_hl.matching_bracket_pair(first_brace, false),
        Some((
            first_brace..first_brace + 1,
            first_brace_end..first_brace_end + 1,
            "bracket.depth0"
        ))
    );

    // 3. `edit_tree` shifts surviving bracket offsets and drops deleted ones before reparse.
    let edit_src = "fn a() { (x) }";
    let mut edit_hl = SyntaxHighlighter::new("rust").with_bracket_colorization(true);
    edit_hl.update(None, &Rope::from_str(edit_src), None);
    let edited_rope = Rope::from_str("fn a() { x) }");
    edit_hl.edit_tree(
        Some(InputEdit {
            start_byte: 9,
            old_end_byte: 10,
            new_end_byte: 9,
            start_position: Point::new(0, 9),
            old_end_position: Point::new(0, 10),
            new_end_position: Point::new(0, 9),
        }),
        &edited_rope,
    );
    assert_eq!(
        edit_hl.matching_bracket_pair(7, false),
        Some((7..8, 12..13, "bracket.depth0"))
    );
    assert_eq!(edit_hl.matching_bracket_pair(10, false), None);

    // 4. JS template interpolation vs regex exclusion.
    let js_src = "const s = `a ${foo(bar)} )`; const re = /\\(/;";
    let mut js_hl = SyntaxHighlighter::new("javascript").with_bracket_colorization(true);
    js_hl.update(None, &Rope::from_str(js_src), None);
    let js_styles = js_hl.bracket_styles(&(0..js_src.len()), &resolver);
    let js_interp = js_src.find("${").unwrap() + 1;
    let js_call = js_src.find("(bar").unwrap();
    assert!(
        js_styles
            .iter()
            .any(|(r, s)| r.start == js_interp && s.color == Some(d0))
    );
    assert!(
        js_styles
            .iter()
            .any(|(r, s)| r.start == js_call && s.color == Some(d1))
    );
    assert!(
        !js_styles
            .iter()
            .any(|(r, _)| r.start == js_src.find(" )`").unwrap() + 1)
    );
    assert!(
        !js_styles
            .iter()
            .any(|(r, _)| r.start == js_src.find("/\\(").unwrap() + 2)
    );

    // 5. Python f-string interpolation.
    let py_src = "x = f\"({items[0]})\"";
    let mut py_hl = SyntaxHighlighter::new("python").with_bracket_colorization(true);
    py_hl.update(None, &Rope::from_str(py_src), None);
    let py_styles = py_hl.bracket_styles(&(0..py_src.len()), &resolver);
    assert!(
        py_styles
            .iter()
            .any(|(r, s)| r.start == py_src.find('{').unwrap() && s.color == Some(d0))
    );
    assert!(
        py_styles
            .iter()
            .any(|(r, s)| r.start == py_src.find('[').unwrap() && s.color == Some(d1))
    );

    // 6. HTML excludes prose text brackets while keeping script brackets.
    let html_src = "<script>fn(a[0])</script><p>prose (not code)</p>";
    let mut html_hl = SyntaxHighlighter::new("html").with_bracket_colorization(true);
    html_hl.update(None, &Rope::from_str(html_src), None);
    let html_styles = html_hl.bracket_styles(&(0..html_src.len()), &resolver);
    assert!(
        html_styles
            .iter()
            .any(|(r, _)| r.start == html_src.find("(a").unwrap())
    );
    assert!(
        !html_styles
            .iter()
            .any(|(r, _)| r.start == html_src.find("(not").unwrap())
    );

    // 7. Markdown and plain text never emit rainbow brackets, and default highlighter opts out.
    for lang in ["markdown", "markdown_inline", "text", "plaintext", ""] {
        let mut hl = SyntaxHighlighter::new(lang).with_bracket_colorization(true);
        let md_rope = Rope::from_str("```rust\nfn main() {}\n```\n(a)");
        hl.update(None, &md_rope, None);
        assert!(hl.bracket_styles(&(0..md_rope.len()), &resolver).is_empty());
        assert_eq!(hl.matching_bracket_pair(15, true), None);
    }
    let mut default_rust = SyntaxHighlighter::new("rust");
    default_rust.update(None, &Rope::from_str("fn a() {}"), None);
    assert!(default_rust.bracket_styles(&(0..9), &resolver).is_empty());

    // Without bracket captures in theme, bracket_styles returns empty.
    struct EmptyResolver;
    impl HighlightStyleResolver for EmptyResolver {
        fn style(&self, _: &str) -> Option<HighlightStyle> {
            None
        }
    }
    assert!(
        rust_hl
            .bracket_styles(&(0..rust_src.len()), &EmptyResolver)
            .is_empty()
    );

    // Sanity check HighlightTheme::default_light doesn't define rainbow brackets by default.
    assert!(
        HighlightTheme::default_light()
            .style("bracket.depth0")
            .is_none()
    );
}

#[cfg(target_os = "linux")]
mod headless_gpu {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use gpui::{
        App, AppContext as _, Bounds, Context, DevicePixels, Entity, HeadlessAppContext, Hsla,
        ParentElement as _, PlatformAtlas, PlatformHeadlessRenderer, Render, ScaledPixels, Scene,
        Size, Styled as _, Task, Window, px, rgb, size,
    };
    use gpui_component::{
        ActiveTheme as _, Root, Theme, ThemeMode,
        diff::{Diff, DiffFile, DiffState},
        highlighter::ThemeStyle,
        input::{
            DocumentRangeSemanticTokensProvider, Editor, EditorState, Position, Rope, RopeExt as _,
        },
        text::{TextView, TextViewState},
    };
    use gpui_wgpu::WgpuHeadlessRenderer;
    use lsp_types::{SemanticToken, SemanticTokens, SemanticTokensLegend};
    use stroll::workspace::apply_theme;

    const BRACKET_HEX: [&str; 5] = ["#b06d00", "#1565c0", "#0d7d5f", "#9c2790", "#b52e3d"];

    fn bracket_colors() -> [Hsla; 5] {
        [
            Hsla::from(rgb(0xb06d00)),
            Hsla::from(rgb(0x1565c0)),
            Hsla::from(rgb(0x0d7d5f)),
            Hsla::from(rgb(0x9c2790)),
            Hsla::from(rgb(0xb52e3d)),
        ]
    }

    fn set_rainbow_theme(enabled: bool, cx: &mut App) {
        apply_theme(ThemeMode::Light, cx);
        Theme::update(cx, |theme| {
            let style = &mut Arc::make_mut(&mut theme.highlight_theme).style;
            let apply = |additional: &mut std::collections::BTreeMap<String, ThemeStyle>| {
                let keys = [
                    "bracket.depth0",
                    "bracket.depth1",
                    "bracket.depth2",
                    "bracket.depth3",
                    "bracket.unmatched",
                ];
                if enabled {
                    for (key, hex) in keys.into_iter().zip(BRACKET_HEX) {
                        let ts: ThemeStyle =
                            serde_json::from_value(serde_json::json!({ "color": hex })).unwrap();
                        additional.insert(key.into(), ts);
                    }
                } else {
                    for key in keys {
                        additional.remove(key);
                    }
                }
            };
            apply(&mut style.syntax.additional);
            if let Some(added) = style.diff_added.as_mut() {
                apply(&mut added.0.syntax.additional);
                apply(&mut added.1.syntax.additional);
            }
            if let Some(removed) = style.diff_removed.as_mut() {
                apply(&mut removed.0.syntax.additional);
                apply(&mut removed.1.syntax.additional);
            }
        });
    }

    struct PunctuationSemanticTokens;

    impl DocumentRangeSemanticTokensProvider for PunctuationSemanticTokens {
        fn legend(&self) -> SemanticTokensLegend {
            SemanticTokensLegend {
                token_types: vec!["punctuation".into()],
                ..Default::default()
            }
        }

        fn semantic_tokens(
            &self,
            text: &Rope,
            _: std::ops::Range<usize>,
            _: &mut Window,
            _: &mut App,
        ) -> Task<anyhow::Result<SemanticTokens>> {
            let mut data = Vec::new();
            let mut prev_line = 0u32;
            let mut prev_start = 0u32;
            for (line_ix, line) in text.to_string().lines().enumerate() {
                let line_ix = line_ix as u32;
                for (col, ch) in line.char_indices() {
                    if matches!(ch, '(' | ')' | '[' | ']' | '{' | '}') {
                        let col = col as u32;
                        let delta_line = line_ix - prev_line;
                        let delta_start = if delta_line == 0 {
                            col - prev_start
                        } else {
                            col
                        };
                        data.push(SemanticToken {
                            delta_line,
                            delta_start,
                            length: 1,
                            token_type: 0,
                            token_modifiers_bitset: 0,
                        });
                        prev_line = line_ix;
                        prev_start = col;
                    }
                }
            }
            Task::ready(Ok(SemanticTokens {
                result_id: None,
                data,
            }))
        }
    }

    type Glyphs = Rc<RefCell<Vec<(Bounds<ScaledPixels>, Hsla)>>>;

    struct Renderer {
        wgpu: WgpuHeadlessRenderer,
        glyphs: Glyphs,
    }

    impl PlatformHeadlessRenderer for Renderer {
        fn render_scene_to_image(
            &mut self,
            scene: &Scene,
            viewport: Size<DevicePixels>,
        ) -> anyhow::Result<image::RgbaImage> {
            self.glyphs.replace(
                scene
                    .monochrome_sprites
                    .iter()
                    .map(|sprite| (sprite.bounds, sprite.color))
                    .chain(
                        scene
                            .subpixel_sprites
                            .iter()
                            .map(|sprite| (sprite.bounds, sprite.color)),
                    )
                    .collect(),
            );
            self.wgpu.render_scene_to_image(scene, viewport)
        }

        fn render_scene(
            &mut self,
            scene: &Scene,
            viewport: Size<DevicePixels>,
        ) -> anyhow::Result<()> {
            self.wgpu.render_scene(scene, viewport)
        }

        fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
            self.wgpu.sprite_atlas()
        }
    }

    struct Surfaces {
        rust_editor: Entity<EditorState>,
        md_editor: Entity<EditorState>,
        diff: Entity<DiffState>,
        md_view: Entity<TextViewState>,
    }

    impl Render for Surfaces {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::div()
                .flex()
                .flex_col()
                .size_full()
                .bg(cx.theme().background)
                .child(
                    gpui::div().h(px(140.)).flex_none().child(
                        Editor::new(&self.rust_editor)
                            .text_size(px(16.))
                            .size_full(),
                    ),
                )
                .child(
                    gpui::div()
                        .h(px(140.))
                        .flex_none()
                        .child(Editor::new(&self.md_editor).text_size(px(16.)).size_full()),
                )
                .child(
                    gpui::div().h(px(160.)).flex_none().child(
                        Diff::new(&self.diff)
                            .line_number(false)
                            .code_font_size(px(16.))
                            .size_full(),
                    ),
                )
                .child(
                    gpui::div()
                        .h(px(160.))
                        .flex_none()
                        .child(TextView::new(&self.md_view)),
                )
        }
    }

    #[test]
    fn rainbow_brackets_render_in_source_and_diff_and_exclude_markdown() -> anyhow::Result<()> {
        let glyphs = Glyphs::default();
        let mut app = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(gpui_kit_assets::AllAssets),
            {
                let glyphs = glyphs.clone();
                move || {
                    Ok(Some(Box::new(Renderer {
                        wgpu: WgpuHeadlessRenderer::new()?,
                        glyphs: glyphs.clone(),
                    })))
                }
            },
        );
        app.update(|cx| {
            gpui_component::init(cx);
            set_rainbow_theme(true, cx);
        });

        let rust_source = "fn f() {\n    let x = [a(b{c})];\n}\n";
        let md_source = "```rust\nfn f() { let x = [a(b{c})]; }\n```\n";
        let rust_patch = "--- a/main.rs\n+++ b/main.rs\n@@ -1,1 +1,1 @@\n-fn old() {}\n+fn new() { let y = [c(d{e})]; }\n";

        let window = app.open_window(size(px(720.), px(640.)), |window, cx| {
            let rust_editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language("rust")
                    .line_number(false)
                    .default_file_text(Rope::from(rust_source));
                state.lsp_mut().semantic_tokens_provider = Some(Rc::new(PunctuationSemanticTokens));
                state.ensure_highlighter_factory(
                    gpui_component::highlighter::input_highlighter_factory(),
                );
                state.prepare_language(window, cx);
                state
            });
            let md_editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language("markdown")
                    .line_number(false)
                    .default_file_text(Rope::from(md_source));
                state.ensure_highlighter_factory(
                    gpui_component::highlighter::input_highlighter_factory(),
                );
                state.prepare_language(window, cx);
                state
            });
            let diff = cx.new(|cx| {
                DiffState::new(DiffFile::parse(rust_patch).unwrap(), cx)
                    .with_syntax_max_line_length(64 * 1024)
            });
            let md_view = cx.new(|cx| TextViewState::markdown(md_source, cx));
            let view = cx.new(|_| Surfaces {
                rust_editor,
                md_editor,
                diff,
                md_view,
            });
            cx.new(|cx| Root::new(view, window, cx))
        })?;

        for _ in 0..8 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        }
        let _ = app.capture_screenshot(window.into())?;

        let [d0, d1, d2, d3, _] = bracket_colors();
        let count_in = |y_min: f32, y_max: f32, target: Hsla| -> usize {
            glyphs
                .borrow()
                .iter()
                .filter(|(bounds, color)| {
                    let y = bounds.origin.y.0;
                    y >= y_min && y < y_max && *color == target
                })
                .count()
        };
        let scale = app.update_window(window.into(), |_, window, _| window.scale_factor())?;
        let y_rust = 0.0..140.0 * scale;
        let y_md = 140.0 * scale..280.0 * scale;
        let y_diff = 280.0 * scale..440.0 * scale;
        let y_preview = 440.0 * scale..600.0 * scale;

        // Rust source editor renders all 4 rainbow bracket colors (even with LSP punctuation semantic tokens).
        assert!(count_in(y_rust.start, y_rust.end, d0) >= 4);
        assert!(count_in(y_rust.start, y_rust.end, d1) >= 2);
        assert!(count_in(y_rust.start, y_rust.end, d2) >= 2);
        assert!(count_in(y_rust.start, y_rust.end, d3) >= 2);

        // Rust diff renders all 4 rainbow bracket colors.
        assert!(count_in(y_diff.start, y_diff.end, d0) >= 4);
        assert!(count_in(y_diff.start, y_diff.end, d1) >= 2);
        assert!(count_in(y_diff.start, y_diff.end, d2) >= 2);
        assert!(count_in(y_diff.start, y_diff.end, d3) >= 2);

        // Markdown editor & Markdown TextView preview NEVER paint rainbow bracket colors.
        for color in [d0, d1, d2, d3] {
            assert_eq!(count_in(y_md.start, y_md.end, color), 0);
            assert_eq!(count_in(y_preview.start, y_preview.end, color), 0);
        }

        // Toggle off in theme: rainbow colors vanish immediately without re-parse.
        app.update(|cx| set_rainbow_theme(false, cx));
        app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        let _ = app.capture_screenshot(window.into())?;
        for color in [d0, d1, d2, d3] {
            assert_eq!(count_in(y_rust.start, y_rust.end, color), 0);
            assert_eq!(count_in(y_diff.start, y_diff.end, color), 0);
        }
        Ok(())
    }

    struct SingleEditor(Entity<EditorState>);

    impl Render for SingleEditor {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::div()
                .size_full()
                .bg(cx.theme().background)
                .child(Editor::new(&self.0).text_size(px(16.)).size_full())
        }
    }

    #[test]
    fn cursor_matching_bracket_highlight_renders_and_respects_vim_mode() -> anyhow::Result<()> {
        let mut app = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(gpui_kit_assets::AllAssets),
            || {
                Ok(Some(
                    Box::new(WgpuHeadlessRenderer::new()?) as Box<dyn PlatformHeadlessRenderer>
                ))
            },
        );
        app.update(|cx| {
            gpui_component::init(cx);
            set_rainbow_theme(true, cx);
        });

        let source =
            "fn main() {\n    let val = (1 + 2);\n    let s = \"()\";\n    let bad = (;\n}\n";
        let mut editor_entity = None;
        let window = app.open_window(size(px(480.), px(220.)), |window, cx| {
            let editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language("rust")
                    .line_number(false)
                    .default_file_text(Rope::from(source));
                state.ensure_highlighter_factory(
                    gpui_component::highlighter::input_highlighter_factory(),
                );
                state.prepare_language(window, cx);
                state.focus(window, cx);
                state
            });
            editor_entity = Some(editor.clone());
            let view = cx.new(|_| SingleEditor(editor));
            cx.new(|cx| Root::new(view, window, cx))
        })?;
        let editor = editor_entity.unwrap();
        app.update_window(window.into(), |_, window, _| window.activate_window())?;

        for _ in 0..8 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        }

        let open_paren = source.find("(1 + 2)").unwrap();
        let close_paren = open_paren + "(1 + 2)".len() - 1;
        let val_off = source.find("val").unwrap();
        let str_paren = source.find("\"()\"").unwrap() + 1;
        let bad_paren = source.find("(;").unwrap();

        let set_cursor = |app: &mut HeadlessAppContext, offset: usize| {
            app.update_window(window.into(), |_, window, cx| {
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let pt = state.text().offset_to_point(offset);
                    state.set_cursor_position(
                        Position::new(pt.row as u32, pt.column as u32),
                        window,
                        cx,
                    );
                });
                window.draw(cx).clear(cx);
            })?;
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        };

        // 1. Collapsed cursor at `(` matches both `(` and `)`.
        set_cursor(&mut app, open_paren)?;
        app.update(|cx| {
            assert_eq!(
                editor.read(cx).matching_bracket_ranges(cx),
                vec![open_paren..open_paren + 1, close_paren..close_paren + 1]
            );
        });

        // 2. Cursor right after `)` matches both `)` and `(`.
        set_cursor(&mut app, close_paren + 1)?;
        app.update(|cx| {
            assert_eq!(
                editor.read(cx).matching_bracket_ranges(cx),
                vec![close_paren..close_paren + 1, open_paren..open_paren + 1]
            );
        });

        // 3. Vim modal block caret (`check_before = false`) does NOT match when after `)`.
        app.update(|cx| {
            editor.update(cx, |state, cx| {
                state.set_modal_editing(true, cx);
            });
            assert!(editor.read(cx).matching_bracket_ranges(cx).is_empty());
        });
        set_cursor(&mut app, close_paren)?;
        app.update(|cx| {
            assert_eq!(
                editor.read(cx).matching_bracket_ranges(cx),
                vec![close_paren..close_paren + 1, open_paren..open_paren + 1]
            );
            editor.update(cx, |state, cx| {
                state.set_modal_editing(false, cx);
            });
        });

        // 4. Unmatched bracket, string bracket, and non-empty selection all return empty.
        set_cursor(&mut app, bad_paren)?;
        app.update(|cx| assert!(editor.read(cx).matching_bracket_ranges(cx).is_empty()));
        set_cursor(&mut app, str_paren)?;
        app.update(|cx| assert!(editor.read(cx).matching_bracket_ranges(cx).is_empty()));
        app.update_window(window.into(), |_, _, cx| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(open_paren..open_paren + 1, cx);
            });
        })?;
        app.update(|cx| assert!(editor.read(cx).matching_bracket_ranges(cx).is_empty()));

        // 5. Offscreen GPU verification: partner `)` region renders bracket highlight only when enabled.
        set_cursor(&mut app, close_paren)?;
        let partner_bounds = app.update(|cx| editor.read(cx).cursor_layout().unwrap().0);
        let scale = app.update_window(window.into(), |_, window, _| window.scale_factor())?;
        let sample_region = |img: &image::RgbaImage| -> Vec<[u8; 4]> {
            let x0 = ((f32::from(partner_bounds.left()) - 4.) * scale).max(0.) as u32;
            let y0 = ((f32::from(partner_bounds.top()) - 4.) * scale).max(0.) as u32;
            let x1 = (((f32::from(partner_bounds.right()) + 16.) * scale).ceil() as u32)
                .min(img.width());
            let y1 = (((f32::from(partner_bounds.bottom()) + 4.) * scale).ceil() as u32)
                .min(img.height());
            let mut pixels = Vec::new();
            for y in y0..y1 {
                for x in x0..x1 {
                    pixels.push(img.get_pixel(x, y).0);
                }
            }
            pixels
        };

        set_cursor(&mut app, val_off)?;
        let img_no_match = app.capture_screenshot(window.into())?;
        set_cursor(&mut app, open_paren)?;
        let img_matched = app.capture_screenshot(window.into())?;
        assert_ne!(
            sample_region(&img_no_match),
            sample_region(&img_matched),
            "partner bracket should show fill/frame highlight when rainbow brackets are enabled"
        );

        app.update(|cx| set_rainbow_theme(false, cx));
        set_cursor(&mut app, val_off)?;
        let img_off_no_match = app.capture_screenshot(window.into())?;
        set_cursor(&mut app, open_paren)?;
        let img_off_matched = app.capture_screenshot(window.into())?;
        assert_eq!(
            sample_region(&img_off_no_match),
            sample_region(&img_off_matched),
            "partner bracket must not highlight when rainbow brackets are disabled"
        );

        Ok(())
    }
}
