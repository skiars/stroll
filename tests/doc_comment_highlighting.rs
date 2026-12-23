#![cfg(target_os = "linux")]

use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::{
    AppContext as _, Context, DevicePixels, Entity, HeadlessAppContext, HighlightStyle, Hsla,
    ParentElement as _, PlatformAtlas, PlatformHeadlessRenderer, Render, Scene, Size, Styled as _,
    Window, div, px, rgb, size,
};
use gpui_component::{
    ActiveTheme as _, Root, ThemeMode,
    diff::{Diff, DiffFile, DiffState},
    highlighter::{SyntaxColors, SyntaxHighlighter},
    input::{Editor, EditorState, HighlightStyleResolver, Rope},
};
use gpui_wgpu::WgpuHeadlessRenderer;
use stroll::workspace::{apply_theme, initialize_builtin_languages};
use tree_sitter::{InputEdit, Point};

const EDITOR_HEIGHT: f32 = 280.;

const CPP_SOURCE: &str = "\
// plain comment prose
/// plain doc prose
/// # Heading
/// @param count Items `val`
/// ```cpp
/// return 7;
/// ```
int f(int count);
";

const CPP_PATCH: &str = concat!(
    "--- a/demo.cpp\n+++ b/demo.cpp\n@@ -1,6 +1,6 @@\n",
    " // plain comment prose\n",
    "-/// @param old_arg Items `old`\n",
    "+/// @param count Items `val`\n",
    " /// ```cpp\n",
    "-/// return 1;\n",
    "+/// return 7;\n",
    " /// ```\n",
    " int f(int count);\n",
);

const LEAN_SOURCE: &str = "\
-- plain lean comment
/-- plain lean doc
# Section
Uses `Nat.add_comm`
```lean
theorem ok : True := by
  sorry
```
-/
";

const LEAN_PATCH: &str = concat!(
    "--- a/Demo.lean\n+++ b/Demo.lean\n@@ -1,7 +1,7 @@\n",
    " -- plain lean comment\n",
    "-/-- Uses `Nat.zero`\n",
    "+/-- Uses `Nat.add_comm`\n",
    " ```lean\n",
    "-theorem old_ok : True := by\n",
    "+theorem ok : True := by\n",
    "   sorry\n",
    " ```\n",
    " -/\n",
);

struct DocCommentSurfaces {
    editor: Entity<EditorState>,
    diff: Entity<DiffState>,
}

impl Render for DocCommentSurfaces {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .child(
                div()
                    .h(px(EDITOR_HEIGHT))
                    .flex_none()
                    .child(Editor::new(&self.editor).text_size(px(16.)).size_full()),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Diff::new(&self.diff)
                        .line_number(false)
                        .code_font_size(px(16.))
                        .size_full(),
                ),
            )
    }
}

type GlyphColors = Rc<RefCell<Vec<(f32, Hsla)>>>;

struct Renderer {
    wgpu: WgpuHeadlessRenderer,
    glyphs: GlyphColors,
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
                .map(|sprite| (sprite.bounds.origin.y.0, sprite.color))
                .chain(
                    scene
                        .subpixel_sprites
                        .iter()
                        .map(|sprite| (sprite.bounds.origin.y.0, sprite.color)),
                )
                .collect(),
        );
        self.wgpu.render_scene_to_image(scene, viewport)
    }

    fn render_scene(&mut self, scene: &Scene, viewport: Size<DevicePixels>) -> anyhow::Result<()> {
        self.wgpu.render_scene(scene, viewport)
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.wgpu.sprite_atlas()
    }
}

fn color(syntax: &SyntaxColors, capture: &str) -> Hsla {
    syntax.style(capture).unwrap().color.unwrap()
}

fn verify_language_surfaces(
    language: &str,
    source: &str,
    patch: &str,
    expected_editor: &[(&str, usize)],
    expected_diff: &[(&str, usize)],
) -> anyhow::Result<()> {
    let glyphs = GlyphColors::default();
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
        initialize_builtin_languages(cx);
        apply_theme(ThemeMode::Light, cx);
    });
    let window = app.open_window(size(px(820.), px(720.)), |window, cx| {
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .line_number(false)
                .default_file_text(Rope::from(source));
            state.ensure_highlighter_factory(
                gpui_component::highlighter::input_highlighter_factory(),
            );
            state.prepare_language(window, cx);
            state
        });
        let diff = cx.new(|cx| {
            let files = DiffFile::parse(patch)
                .unwrap()
                .into_iter()
                .map(|file| file.with_syntax_line_limit(64 * 1024));
            DiffState::new(files, cx).with_syntax_max_line_length(0)
        });
        let scene = cx.new(|_| DocCommentSurfaces { editor, diff });
        cx.new(|cx| Root::new(scene, window, cx))
    })?;

    for (mode, label) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        app.update(|cx| apply_theme(mode, cx));
        for _ in 0..5 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        }
        let _ = app.capture_screenshot(window.into())?;

        let (syntax, removed, added, editor_bottom) =
            app.update_window(window.into(), |_, window, cx| {
                let style = &cx.theme().highlight_theme.style;
                (
                    style.syntax.clone(),
                    style.diff_removed.clone().unwrap(),
                    style.diff_added.clone().unwrap(),
                    EDITOR_HEIGHT * window.scale_factor(),
                )
            })?;

        assert_eq!(
            syntax.style("comment.doc"),
            syntax.style("comment"),
            "{language} {label}: comment.doc must share base comment style"
        );

        let glyphs = glyphs.borrow();
        let count = |colors: &[Hsla], in_diff| {
            glyphs
                .iter()
                .filter(|(y, c)| (*y >= editor_bottom) == in_diff && colors.contains(c))
                .count()
        };

        // Both plain comment prose and plain doc prose use the identical `comment` color.
        let comment_color = color(&syntax, "comment");
        assert!(
            count(&[comment_color], false) >= 20,
            "{language} {label}: expected plain comment + doc prose glyphs"
        );

        for &(capture, min_count) in expected_editor {
            let c = color(&syntax, capture);
            assert_ne!(
                c, comment_color,
                "{language} {label}: {capture} should differ from comment"
            );
            let actual = count(&[c], false);
            assert!(
                actual >= min_count,
                "{language} {label}: editor {capture}, expected >= {min_count}, got {actual}"
            );
        }

        for &(capture, min_count) in expected_diff {
            let diff_colors = [
                color(&syntax, capture),
                color(&removed.0.syntax, capture),
                color(&removed.1.syntax, capture),
                color(&added.0.syntax, capture),
                color(&added.1.syntax, capture),
            ];
            let actual = count(&diff_colors, true);
            assert!(
                actual >= min_count,
                "{language} {label}: diff {capture}, expected >= {min_count}, got {actual}"
            );
        }
    }
    Ok(())
}

#[test]
fn paints_cpp_and_lean4_doc_comment_markup_in_editor_and_diff() -> anyhow::Result<()> {
    verify_language_surfaces(
        "cpp",
        CPP_SOURCE,
        CPP_PATCH,
        &[
            ("title.markdown", 6),
            ("variable.parameter", 4),
            ("text.code.span.doc", 3),
            ("keyword", 10),
        ],
        &[
            ("variable.parameter", 8),
            ("text.code.span.doc", 5),
            ("keyword", 12),
        ],
    )?;

    verify_language_surfaces(
        "lean4",
        LEAN_SOURCE,
        LEAN_PATCH,
        &[
            ("title.markdown", 6),
            ("text.code.span.doc", 10),
            ("keyword", 6),
            ("lean.sorry", 4),
        ],
        &[
            ("text.code.span.doc", 10),
            ("keyword", 12),
            ("lean.sorry", 4),
        ],
    )?;
    Ok(())
}

struct CaptureMatch<'a>(&'a str);

impl HighlightStyleResolver for CaptureMatch<'_> {
    fn style(&self, name: &str) -> Option<HighlightStyle> {
        (name == self.0).then_some(HighlightStyle {
            color: Some(rgb(0x112233).into()),
            ..Default::default()
        })
    }
}

fn has_capture_after(
    highlighter: &SyntaxHighlighter,
    source: &str,
    anchor: &str,
    needle: &str,
    capture: &str,
) -> bool {
    let anchor_pos = source.find(anchor).unwrap();
    let start = anchor_pos + source[anchor_pos..].find(needle).unwrap();
    let range = start..start + needle.len();
    highlighter
        .styles(&range, &CaptureMatch(capture))
        .iter()
        .any(|(span, style)| {
            span.start <= range.start && span.end >= range.end && style.color.is_some()
        })
}

fn has_capture_at(
    highlighter: &SyntaxHighlighter,
    source: &str,
    needle: &str,
    occurrence: usize,
    capture: &str,
) -> bool {
    let mut search_from = 0usize;
    let mut found = None;
    for _ in 0..=occurrence {
        let rel = source[search_from..].find(needle).unwrap();
        let pos = search_from + rel;
        found = Some(pos);
        search_from = pos + needle.len();
    }
    let start = found.unwrap();
    let range = start..start + needle.len();
    highlighter
        .styles(&range, &CaptureMatch(capture))
        .iter()
        .any(|(span, style)| {
            span.start <= range.start && span.end >= range.end && style.color.is_some()
        })
}

#[test]
fn highlights_cpp_rust_ts_doc_comments_and_preserves_across_edits() {
    let cpp_source = r#"
// plain @brief `code` # Heading
/* plain block @param x `y` */
//// decorative banner @brief
/**/
/*** banner ***/

/// @brief Computes value for `input`.
/// # Overview
/// Use @c fast_path and **bold** or *italic* with $x + y$.
/// @param[in,out] count Number of items
/// @tparam T Element type
/// @return Result value
/// @throws std::runtime_error on failure
/// @see Helper::run
/// @code{.cpp}
/// int ans = 42;
/// @endcode
/// ```cpp
/// return 7;
/// ```
int foo(int count);

/**
 * \brief Block doc comment
 * @retval nullptr When empty
 * @param ptr Pointer arg
 */
void* bar(void* ptr);

int trailing; ///< @brief Inline `member` doc
"#;
    let mut cpp_hl = SyntaxHighlighter::new("cpp");
    assert!(cpp_hl.update(None, &Rope::from(cpp_source), None));
    for (anchor, needle, capture) in [
        ("/// @brief Computes", "@brief", "keyword"),
        ("/// @brief Computes", "input", "text.code.span.doc"),
        (
            "/// # Overview",
            "#",
            "punctuation.special.markdown_heading",
        ),
        ("/// # Overview", "Overview", "title.markdown"),
        ("Use @c fast_path", "@c", "keyword"),
        ("Use @c fast_path", "fast_path", "text.code.span.doc"),
        ("Use @c fast_path", "bold", "emphasis.strong"),
        ("Use @c fast_path", "italic", "emphasis"),
        ("Use @c fast_path", "x + y", "string.special"),
        ("/// @param[in,out]", "@param", "keyword"),
        ("/// @param[in,out]", "in", "keyword.modifier"),
        ("/// @param[in,out]", "out", "keyword.modifier"),
        ("/// @param[in,out]", "count", "variable.parameter"),
        ("/// @tparam T", "@tparam", "keyword"),
        ("/// @tparam T", "T", "type.parameter"),
        ("/// @return", "@return", "keyword"),
        ("/// @throws", "@throws", "keyword"),
        ("/// @throws", "std::runtime_error", "type"),
        ("/// @see", "@see", "keyword"),
        ("/// @see", "Helper::run", "link_text"),
        ("/// @code{.cpp}", "@code", "keyword"),
        ("/// @code{.cpp}", ".cpp", "attribute"),
        ("/// int ans = 42;", "int", "type"),
        ("/// int ans = 42;", "42", "number"),
        ("/// @endcode", "@endcode", "keyword"),
        ("/// return 7;", "return", "keyword"),
        ("/// return 7;", "7", "number"),
        ("\\brief Block", "\\brief", "keyword"),
        ("@retval nullptr", "@retval", "keyword"),
        ("@retval nullptr", "nullptr", "constant"),
        ("@param ptr", "ptr", "variable.parameter"),
        ("///< @brief Inline", "@brief", "keyword"),
        ("///< @brief Inline", "member", "text.code.span.doc"),
    ] {
        assert!(
            has_capture_after(&cpp_hl, cpp_source, anchor, needle, capture),
            "cpp: missing {capture} for {needle} after {anchor}"
        );
    }
    let plain_brief = cpp_source.find("// plain @brief").unwrap() + "// plain ".len();
    assert!(
        cpp_hl
            .styles(&(plain_brief..plain_brief + 6), &CaptureMatch("keyword"))
            .iter()
            .all(|(_, s)| s.color.is_none())
    );
    let prefix_pos = cpp_source.find("/// @brief").unwrap();
    assert!(
        cpp_hl
            .styles(&(prefix_pos..prefix_pos + 3), &CaptureMatch("comment"))
            .iter()
            .any(|(r, s)| r.start <= prefix_pos && r.end >= prefix_pos + 3 && s.color.is_some())
    );

    let rust_source = r#"
//// plain banner `not_code`
//! Module doc with [`Vec::push`] and `inline`.
/// # Examples
/// ```rust,no_run
/// let x = 1;
/// ```
fn demo() {}
"#;
    let mut rust_hl = SyntaxHighlighter::new("rust");
    assert!(rust_hl.update(None, &Rope::from(rust_source), None));
    assert!(has_capture_at(
        &rust_hl,
        rust_source,
        "Vec::push",
        0,
        "link_text"
    ));
    assert!(has_capture_at(
        &rust_hl,
        rust_source,
        "inline",
        0,
        "text.code.span.doc"
    ));
    assert!(has_capture_at(
        &rust_hl,
        rust_source,
        "Examples",
        0,
        "title.markdown"
    ));
    assert!(has_capture_at(
        &rust_hl,
        rust_source,
        "rust,no_run",
        0,
        "attribute"
    ));
    assert!(has_capture_at(&rust_hl, rust_source, "let", 0, "keyword"));
    let not_code = rust_source.find("not_code").unwrap();
    assert!(
        rust_hl
            .styles(
                &(not_code..not_code + 8),
                &CaptureMatch("text.code.span.doc")
            )
            .iter()
            .all(|(_, s)| s.color.is_none())
    );

    let ts_source = r#"
/**
 * Contact user@example.com for $5 or $10 and snake_case_var.
 * @template T
 * @param {string} [name="ok"] The `name` param {@link helper}
 * @returns {Promise<void>}
 * ```ts
 * const n: number = 1;
 * ```
 */
function f(name: string) {}
"#;
    let mut ts_hl = SyntaxHighlighter::new("typescript");
    assert!(ts_hl.update(None, &Rope::from(ts_source), None));
    assert!(has_capture_at(&ts_hl, ts_source, "@template", 0, "keyword"));
    assert!(has_capture_at(&ts_hl, ts_source, "@param", 0, "keyword"));
    assert!(has_capture_at(&ts_hl, ts_source, "string", 0, "type"));
    assert!(has_capture_at(
        &ts_hl,
        ts_source,
        "name",
        0,
        "variable.parameter"
    ));
    assert!(has_capture_at(&ts_hl, ts_source, "@link", 0, "keyword"));
    assert!(has_capture_at(&ts_hl, ts_source, "helper", 0, "link_text"));
    assert!(has_capture_at(&ts_hl, ts_source, "@returns", 0, "keyword"));
    assert!(has_capture_at(
        &ts_hl,
        ts_source,
        "Promise<void>",
        0,
        "type"
    ));
    assert!(has_capture_at(&ts_hl, ts_source, "const", 0, "keyword"));
    let email = ts_source.find("example").unwrap();
    assert!(
        ts_hl
            .styles(&(email..email + 7), &CaptureMatch("keyword"))
            .iter()
            .all(|(_, s)| s.color.is_none())
    );
    let snake = ts_source.find("case").unwrap();
    assert!(
        ts_hl
            .styles(&(snake..snake + 4), &CaptureMatch("emphasis"))
            .iter()
            .all(|(_, s)| s.color.is_none())
    );

    let utf8_source = "/// 第一行 `code1` 🚀\nint a;\n\n/// 第二行 `code2` α\nint b;\n";
    let mut edit_hl = SyntaxHighlighter::new("cpp");
    assert!(edit_hl.update(None, &Rope::from(utf8_source), None));
    let edit_pos = utf8_source.find("a;").unwrap();
    let mut edited_str = utf8_source.to_string();
    edited_str.insert(edit_pos, 'x');
    let edit = InputEdit {
        start_byte: edit_pos,
        old_end_byte: edit_pos,
        new_end_byte: edit_pos + 1,
        start_position: Point::new(1, 4),
        old_end_position: Point::new(1, 4),
        new_end_position: Point::new(1, 5),
    };
    edit_hl.edit_tree(Some(edit), &Rope::from(edited_str.as_str()));
    assert!(has_capture_at(
        &edit_hl,
        &edited_str,
        "code1",
        0,
        "text.code.span.doc"
    ));
    assert!(has_capture_at(
        &edit_hl,
        &edited_str,
        "code2",
        0,
        "text.code.span.doc"
    ));
}

#[test]
fn lean_doc_comment_handles_multibyte_char_at_scan_limit() {
    let mut app = HeadlessAppContext::new(gpui_platform::current_platform(true).text_system());
    app.update(|cx| {
        gpui_component::init(cx);
        initialize_builtin_languages(cx);
    });

    const MAX_DOC_BYTES: usize = 512 * 1024;
    let mut source = String::from("/-- ");
    source.push_str(&"a".repeat(MAX_DOC_BYTES - source.len() - 1));
    source.push('∀');
    source.push_str(" -/\ntheorem ok : True := by\n  sorry\n");

    let mut hl = SyntaxHighlighter::new("lean4");
    let rope = Rope::from(source.as_str());
    assert!(!source.is_char_boundary(MAX_DOC_BYTES));
    assert!(hl.update(None, &rope, None));
}

#[test]
fn doc_comment_mismatched_backticks_with_utf8_do_not_panic() {
    let source = "/// [```中文`]\n/// [```中文`](https://example.com)\nfn f() {}\n";
    let mut hl = SyntaxHighlighter::new("rust");
    let rope = Rope::from(source);
    assert!(hl.update(None, &rope, None));
}
