use super::{format_binary_size, language_for, language_for_source};
use gpui_component::{
    Rope,
    highlighter::{HighlightTheme, SyntaxHighlighter},
};
use std::path::Path;

#[::core::prelude::v1::test]
fn format_binary_size_uses_non_localized_iec_units() {
    assert_eq!(format_binary_size(0), "0 B");
    assert_eq!(format_binary_size(512), "512 B");
    assert_eq!(format_binary_size(1023), "1023 B");
    assert_eq!(format_binary_size(1024), "1.00 KiB");
    assert_eq!(format_binary_size(1536), "1.50 KiB");
    assert_eq!(format_binary_size(1024 * 1024), "1.00 MiB");
    assert_eq!(format_binary_size(5 * 1024 * 1024 / 2), "2.50 MiB");
    assert_eq!(format_binary_size(5 * 1024 * 1024 * 1024 / 2), "2.50 GiB");
    assert_eq!(
        format_binary_size(5 * 1024 * 1024 * 1024 * 1024 / 4),
        "1.25 TiB"
    );
}

#[gpui::test]
fn file_tree_edge_paints_inside_the_resize_band(cx: &mut gpui::TestAppContext) {
    use super::*;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    let repository = Arc::new(Repository::open(&root).unwrap());
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(move |window, cx| {
        let mut workspace =
            Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
        workspace.repository = Some(repository);
        workspace
    });
    visual.simulate_resize(size(px(800.), px(600.)));

    let black = Hsla::black();
    let gradient = linear_gradient(
        90.,
        linear_color_stop(black.opacity(0.), 0.),
        linear_color_stop(black.opacity(0.09), 1.),
    );
    let shadow = visual.update(|window, cx| {
        apply_theme(ThemeMode::Light, cx);
        window.draw(cx).clear(cx);
        window
            .painted_quads()
            .into_iter()
            .find(|quad| quad.background == gradient)
            .expect("light theme paints the file tree shadow")
            .bounds
    });
    let (drag_start, divider_x) = visual.update(|window, cx| {
        let scale = window.scale_factor();
        assert_eq!(px(shadow.size.width.0 / scale), px(4.));
        apply_theme(ThemeMode::Dark, cx);
        cx.set_reduce_motion(true);
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        assert!(quads.iter().all(|quad| quad.background != gradient));
        let line = quads
            .iter()
            .find(|quad| quad.background == Background::from(rgb(0x3d4048)))
            .expect("dark theme paints a brighter divider")
            .bounds;
        assert_eq!(px(line.size.width.0 / scale), px(1.));
        assert_eq!(shadow.right(), line.left());
        assert_eq!(shadow.top(), line.top());
        assert_eq!(shadow.bottom(), line.bottom());
        (
            point(
                px(line.right().0 / scale - 3.),
                px(line.center().y.0 / scale),
            ),
            line.center().x,
        )
    });
    let draw_thumb = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scale = window.scale_factor();
            let accent = Palette::for_mode(ThemeMode::Dark).accent;
            window.painted_quads().iter().find_map(|quad| {
                let color = quad.background.as_solid()?;
                (quad.bounds.size.width.0 == 4. * scale
                    && quad.bounds.size.height.0 == 32. * scale
                    && color == accent.opacity(color.a))
                .then_some(quad.bounds)
            })
        })
    };
    // Hovering across the seam does not engage the handle.
    visual.simulate_mouse_move(
        point(drag_start.x + px(5.), drag_start.y),
        None,
        Modifiers::default(),
    );
    visual.executor().advance_clock(Duration::from_millis(121));
    assert!(draw_thumb(visual).is_none());
    visual.simulate_mouse_move(drag_start, None, Modifiers::default());
    assert!(draw_thumb(visual).is_none());
    visual.executor().advance_clock(Duration::from_millis(121));
    let thumb = draw_thumb(visual).expect("hovering inside the four-pixel band");
    assert!((thumb.center().x.0 - divider_x.0).abs() <= 1.);
    let initial_width = visual.update(|_, cx| workspace.read(cx).editor_tree_width);
    visual.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
    for offset in [10., 40.] {
        visual.simulate_mouse_move(
            point(drag_start.x + px(offset), drag_start.y),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.simulate_mouse_up(
        point(drag_start.x + px(40.), drag_start.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    assert_eq!(
        visual.update(|_, cx| workspace.read(cx).editor_tree_width),
        initial_width + px(40.),
    );
}

#[gpui::test]
fn git_side_pane_shadows_stay_outside_the_diff(cx: &mut gpui::TestAppContext) {
    use super::*;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.join("changed.txt"), "Added line\n").unwrap();
    let repository = Arc::new(Repository::open(&root).unwrap());
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    cx.update(gpui_component::init);
    let (_, visual) = cx.add_window_view(move |window, cx| {
        let mut workspace = Workspace::with_config(store, config, WorkspaceView::Git, window, cx);
        workspace.repository = Some(repository);
        workspace.open_git_panel(window, cx);
        workspace
    });
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.run_until_parked();

    let gradient = |start, end| {
        let black = Hsla::black();
        linear_gradient(
            90.,
            linear_color_stop(black.opacity(start), 0.),
            linear_color_stop(black.opacity(end), 1.),
        )
    };
    let shadows = visual.update(|window, cx| {
        apply_theme(ThemeMode::Light, cx);
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        [gradient(0., 0.09), gradient(0.09, 0.)].map(|gradient| {
            quads
                .iter()
                .find(|quad| quad.background == gradient)
                .expect("each visible side pane paints an inward shadow")
                .bounds
        })
    });
    let divider = Background::from(rgb(0x3d4048));
    visual.update(|window, cx| {
        apply_theme(ThemeMode::Dark, cx);
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        assert!(quads.iter().all(|quad| {
            quad.background != gradient(0., 0.09) && quad.background != gradient(0.09, 0.)
        }));
        let mut lines: Vec<_> = quads
            .iter()
            .filter(|quad| quad.background == divider)
            .map(|quad| quad.bounds)
            .collect();
        lines.sort_by(|a, b| a.left().0.total_cmp(&b.left().0));
        let [history_line, tree_line] = lines.as_slice() else {
            panic!("dark theme paints two dividers");
        };
        for (shadow, line) in shadows.iter().zip(&lines) {
            let scale = window.scale_factor();
            assert_eq!(shadow.size.width.0 / scale, 4.);
            assert_eq!(line.size.width.0 / scale, 1.);
            assert_eq!(shadow.top(), line.top());
            assert_eq!(shadow.bottom(), line.bottom());
        }
        assert_eq!(shadows[0].right(), history_line.left());
        assert_eq!(shadows[1].left(), tree_line.right());
        assert!(history_line.right() < tree_line.left());
    });

    visual.simulate_resize(size(px(900.), px(800.)));
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(
            window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background == divider)
                .count(),
            1,
        );
    });
}

#[gpui::test]
fn appearance_fonts_follow_theme_changes_and_reset(cx: &mut gpui::TestAppContext) {
    use super::{Theme, ThemeMode, apply_theme, apply_theme_with_fonts, ui_code_font};
    use crate::config::{CodeContrast, CodeTheme};
    use gpui::FontFallbacks;

    cx.update(|cx| {
        gpui_component::init(cx);
        apply_theme(ThemeMode::Light, cx);
        let default_ui = Theme::global(cx).font_family.clone();
        let default_mono = Theme::global(cx).mono_font_family.clone();
        let fallbacks = FontFallbacks::from_fonts(vec!["Configured fallback".into()]);

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            apply_theme_with_fonts(
                mode,
                gpui::px(13.),
                Some("Configured UI".into()),
                Some("Configured code".into()),
                Some(fallbacks.clone()),
                CodeTheme::default(),
                CodeContrast::Enhanced,
                false,
                cx,
            );
            let theme = Theme::global(cx);
            assert_eq!(theme.font_family, "Configured UI");
            assert_eq!(theme.font_fallbacks.as_ref(), Some(&fallbacks));
            assert_eq!(theme.mono_font_family, default_mono);
            assert_eq!(ui_code_font(cx), "Configured code");
        }

        apply_theme(ThemeMode::Light, cx);
        let theme = Theme::global(cx);
        assert_eq!(theme.font_family, default_ui);
        assert!(theme.font_fallbacks.is_none());
        assert_eq!(ui_code_font(cx), default_mono);
    });
}

/// Transient messages live in the corner that never covers the buffer.
#[gpui::test]
fn toasts_stack_in_the_bottom_right(cx: &mut gpui::TestAppContext) {
    use super::{Theme, ThemeMode, apply_theme};

    cx.update(|cx| {
        gpui_component::init(cx);
        apply_theme(ThemeMode::Light, cx);
        assert_eq!(
            Theme::global(cx).notification.placement,
            super::toast::PLACEMENT
        );
    });
}

#[gpui::test]
fn code_themes_follow_the_appearance_and_reset(cx: &mut gpui::TestAppContext) {
    use super::{Theme, ThemeMode, apply_theme, apply_theme_with_fonts};
    use crate::config::{CodeContrast, CodeTheme};

    cx.update(|cx| {
        gpui_component::init(cx);
        apply_theme_with_fonts(
            ThemeMode::Light,
            gpui::px(13.),
            None,
            None,
            None,
            CodeTheme::Paper,
            CodeContrast::High,
            false,
            cx,
        );
        let theme = Theme::global(cx);
        assert_eq!(theme.highlight_theme.name, "Paper Light");
        assert_eq!(
            theme.highlight_theme.style.editor_background,
            Some(gpui::rgb(0xfbf7ef).into())
        );
        assert_eq!(
            super::code_theme::surface(CodeTheme::Paper, ThemeMode::Light),
            gpui::rgb(0xfbf7ef).into()
        );
        // The code palette is contrast-corrected against the app surfaces.
        assert!(theme.highlight_theme.style("keyword").is_some());
        assert!(theme.highlight_theme.style("comment").is_some());

        apply_theme(ThemeMode::Light, cx);
        let theme = Theme::global(cx);
        assert_eq!(theme.highlight_theme.name, "Prism Light");
        assert_eq!(
            theme.highlight_theme.style.editor_background,
            Some(gpui::rgb(0xffffff).into())
        );
    });
}

#[test]
fn detects_cmake_source_files() {
    for filename in [
        "build/CMakeLists.txt",
        "cmake/Compiler.cmake",
        "Compiler.CMAKE",
    ] {
        assert_eq!(
            language_for_source(
                Path::new(filename),
                &Rope::from("message(STATUS \"Hello\")")
            ),
            "cmake"
        );
    }
    assert_eq!(language_for(Path::new("CMakeLists.txt.bak")), "text");
}

#[test]
fn bash_files_detect_language_and_use_tree_sitter() {
    let source = "#!/usr/bin/env -S bash -eu\nfor name in world; do echo \"$name\"; done\n";
    let rope = Rope::from(source);
    let theme = HighlightTheme::default_dark();

    for filename in [
        "run.sh",
        "run.bash",
        ".bashrc",
        ".bash_profile",
        ".bash_login",
        ".bash_logout",
        ".bash_aliases",
        "run",
    ] {
        let language = language_for_source(Path::new(filename), &rope);
        assert_eq!(language, "bash", "{filename}");
        if filename != "run" {
            assert_eq!(language_for(Path::new(filename)), "bash", "{filename}");
        }
        let mut highlighter = SyntaxHighlighter::new(language);
        assert!(highlighter.update(None, &rope, None));
        let styles = highlighter.styles(&(0..source.len()), &*theme);
        let keyword = source.find("for").unwrap();
        assert!(styles.iter().any(|(range, style)| {
            range.start <= keyword
                && range.end >= keyword + 3
                && Some(*style) == theme.style("keyword")
        }));
    }
    assert_eq!(
        language_for_source(Path::new("run"), &Rope::from("#!/bin/zsh")),
        "bash"
    );
    assert_eq!(
        language_for_source(
            Path::new("run"),
            &Rope::from("#!/usr/bin/env nonexistent-interp")
        ),
        "text"
    );
    for (line, expected) in [
        ("#!/usr/bin/env python3\nprint('hi')\n", "python"),
        ("#!/usr/bin/env node\nconsole.log(1)\n", "javascript"),
        ("#!/usr/bin/env tsx\nconst x: number = 1\n", "typescript"),
        ("#!/usr/bin/env deno\nconst x: number = 1\n", "typescript"),
        ("#!/usr/bin/env -S uv run --script\nprint(1)\n", "python"),
        (
            "#!/usr/bin/env -S cargo +nightly -Zscript\nfn main() {}\n",
            "rust",
        ),
        ("#!/usr/bin/env -S KEY=1 python3.12\nprint(1)\n", "python"),
        ("#!/usr/bin/env cmake -P\nmessage(STATUS \"hi\")\n", "cmake"),
    ] {
        assert_eq!(
            language_for_source(Path::new("run"), &Rope::from(line)),
            expected,
            "{line:?}"
        );
    }
    assert_eq!(language_for_source(Path::new("run.txt"), &rope), "text");
}

#[test]
fn shebang_language_and_diff_detect_multiple_interpreters() {
    use gpui_component::highlighter::shebang_language;

    for (line, expected) in [
        ("#!/bin/sh", Some("bash")),
        ("#!/bin/zsh", Some("bash")),
        ("#!/usr/bin/env -S uv run --script", Some("python")),
        ("#!/usr/bin/env -S KEY=1 python3.12", Some("python")),
        ("#!/usr/bin/env node", Some("javascript")),
        ("#!/usr/bin/env tsx", Some("typescript")),
        ("#!/usr/bin/env deno", Some("typescript")),
        ("#!/usr/bin/env -S cargo +nightly -Zscript", Some("rust")),
        ("#!/usr/bin/env cmake -P", Some("cmake")),
        ("#!/usr/bin/env nonexistent-interp", None),
    ] {
        assert_eq!(shebang_language(line), expected, "{line:?}");
    }
}

#[test]
fn config_filenames_and_modelines_detect_language() {
    use gpui_component::{
        diff::DiffFile,
        highlighter::{
            emacs_local_variables_mode, is_bash_source, modeline_language, resolve_builtin_modeline,
        },
    };

    assert_eq!(language_for(Path::new(".clangd")), "yaml");
    assert_eq!(language_for(Path::new(".kube/config")), "yaml");
    assert_eq!(language_for(Path::new(".cargo/config")), "toml");
    assert_eq!(language_for(Path::new(".direnvrc")), "bash");
    assert_eq!(language_for(Path::new("BUILD.bazel")), "python");
    assert!(is_bash_source(".direnvrc", None));

    for (line, expected) in [
        ("# vim: ft=yaml", Some("yaml")),
        ("# vi: filetype=python", Some("python")),
        ("/* ex: syn=cpp */", Some("cpp")),
        ("// Vim: syntax=rust", Some("rust")),
        ("# vim: set ft=yaml et ts=2:", Some("yaml")),
        ("# vim: se ft=toml :", Some("toml")),
        ("# vim: set statusline=a\\:b ft=yaml:", Some("yaml")),
        ("# vim: set ft=yaml\\:extra:", None),
        ("# vim>=800: set ft=jsonc:", Some("jsonc")),
        ("# vim800: ft=bash", Some("bash")),
        ("# vim: ft=yaml.ansible", Some("yaml")),
        ("# vim: ft=typescript.tsx", Some("tsx")),
        ("# navi: ft=yaml", None),
        ("# https://vi: ft=yaml", None),
        ("# -*- yaml -*-", Some("yaml")),
        ("# -*- yaml-mode -*-", Some("yaml")),
        ("// -*- mode: c++; indent-tabs-mode: nil -*-", Some("cpp")),
        ("# -*- coding: utf-8 -*-", None),
        ("# -*- -*-", None),
    ] {
        assert_eq!(modeline_language(line), expected, "{line:?}");
    }
    let oversized = format!("# vim: ft=yaml {}", "x".repeat(520));
    assert_eq!(modeline_language(&oversized), None);

    let closed_block = [
        "# Local Variables:",
        "# mode: yaml",
        "# indent-tabs-mode: nil",
        "# End:",
    ];
    assert_eq!(
        emacs_local_variables_mode(&closed_block).and_then(resolve_builtin_modeline),
        Some("yaml")
    );
    let unclosed_block = ["# Local Variables:", "# mode: yaml"];
    assert_eq!(emacs_local_variables_mode(&unclosed_block), None);

    let clangd_diff =
        DiffFile::parse("--- a/.clangd\n+++ b/.clangd\n@@ -1 +1 @@\n-old\n+Completion:\n")
            .unwrap()
            .remove(0);
    assert_eq!(clangd_diff.language().as_str(), "yaml");

    assert_eq!(
        language_for_source(
            Path::new("customfile"),
            &Rope::from("# vim: set ft=yaml:\nCompileFlags:\n")
        ),
        "yaml"
    );
    assert_eq!(
        language_for_source(
            Path::new("settings.custom"),
            &Rope::from("# -*- mode: toml -*-\n[section]\n")
        ),
        "toml"
    );
    assert_eq!(
        language_for_source(
            Path::new("notes.rc"),
            &Rope::from(format!("{}# vim: ft=python\n", "x\n".repeat(10)))
        ),
        "python"
    );
    assert_eq!(
        language_for_source(
            Path::new("notes.inc"),
            &Rope::from(format!(
                "{}# Local Variables:\n# mode: yaml\n# End:\n",
                "x\n".repeat(10)
            ))
        ),
        "yaml"
    );
    // Shebang remains gated on extensionless paths.
    assert_eq!(
        language_for_source(Path::new("run.txt"), &Rope::from("#!/bin/bash\necho hi\n")),
        "text"
    );

    // Multi-byte UTF-8 lines in footer or modeline tokens must not panic on byte boundaries.
    let cjk_line = "012345678901234567890123通012345678901234";
    assert_eq!(cjk_line.len(), 42);
    assert!(!cjk_line.is_char_boundary(cjk_line.len() - "Local Variables:".len()));
    assert_eq!(emacs_local_variables_mode(&[cjk_line]), None);

    let non_ascii_prefix_block = [
        "# 中文 Local Variables:",
        "# 中文 mode: yaml",
        "# 中文 End:",
    ];
    assert_eq!(
        emacs_local_variables_mode(&non_ascii_prefix_block).and_then(resolve_builtin_modeline),
        Some("yaml")
    );

    let non_ascii_mode_block = ["# Local Variables:", "# mode: 中文汉字", "# End:"];
    assert_eq!(emacs_local_variables_mode(&non_ascii_mode_block), None);

    let cjk_token = "中文汉字";
    assert!(!cjk_token.is_char_boundary(cjk_token.len() - 5));
    assert_eq!(resolve_builtin_modeline(cjk_token), None);
    assert_eq!(modeline_language("# -*- 中文汉字 -*-"), None);
    assert_eq!(modeline_language("# -*- mode: 中文汉字 -*-"), None);

    let cjk_footer_source = Rope::from(format!("{}{cjk_line}\n", "x\n".repeat(10)));
    assert_eq!(
        language_for_source(Path::new("notes.txt"), &cjk_footer_source),
        "text"
    );
    assert_eq!(
        language_for_source(Path::new("notes"), &cjk_footer_source),
        "text"
    );
    assert_eq!(
        language_for_source(Path::new("notes.txt"), &Rope::from("# -*- 中文汉字 -*-\n")),
        "text"
    );
}

#[gpui::test]
fn modeline_diff_highlights_top_line_modeline(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Context, Entity, Render, Styled as _, UnderlineStyle, Window, px};
    use gpui_component::{
        Root, Theme,
        diff::{Diff, DiffFile, DiffState},
    };

    struct DiffOnly(Entity<DiffState>);
    impl Render for DiffOnly {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            Diff::new(&self.0).size_full()
        }
    }

    let (_, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let mut theme = (*HighlightTheme::default_dark()).clone();
        theme.style.syntax.keyword.as_mut().unwrap().underline = Some(UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        });
        Theme::global_mut(cx).highlight_theme = std::sync::Arc::new(theme);
        let patch = "--- a/config.custom\n+++ b/config.custom\n@@ -1,3 +1,3 @@\n # header\n # vim: set ft=python:\n-def old(): pass\n+def new(): pass\n";
        let diff = cx.new(|cx| DiffState::new(DiffFile::parse(patch).unwrap(), cx));
        Root::new(cx.new(|_| DiffOnly(diff)), window, cx)
    });
    for _ in 0..5 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    let underlines = visual.update(|window, _| window.painted_underlines());
    assert!(
        !underlines.is_empty(),
        "expected Python keyword underlines in modeline diff"
    );
}

#[gpui::test]
fn python_shebang_diff_highlights_extensionless_script(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Context, Entity, Render, Styled as _, UnderlineStyle, Window, px};
    use gpui_component::{
        Root, Theme,
        diff::{Diff, DiffFile, DiffState},
    };

    struct DiffOnly(Entity<DiffState>);
    impl Render for DiffOnly {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            Diff::new(&self.0).size_full()
        }
    }

    let (_, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        let mut theme = (*HighlightTheme::default_dark()).clone();
        theme.style.syntax.keyword.as_mut().unwrap().underline = Some(UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        });
        Theme::global_mut(cx).highlight_theme = std::sync::Arc::new(theme);
        let patch = "--- a/tool\n+++ b/tool\n@@ -1,2 +1,2 @@\n #!/usr/bin/env python3\n-def old(): pass\n+def new(): pass\n";
        let diff = cx.new(|cx| DiffState::new(DiffFile::parse(patch).unwrap(), cx));
        Root::new(cx.new(|_| DiffOnly(diff)), window, cx)
    });
    for _ in 0..5 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    let underlines = visual.update(|window, _| window.painted_underlines());
    assert!(
        !underlines.is_empty(),
        "expected Python keyword underlines in extensionless diff"
    );
}

#[test]
fn c_and_cpp_files_have_syntax_highlighting() {
    let c = "#include <stdio.h>\n// Comment\nint main(void) { puts(\"hello\"); return 0; }";
    let cpp = "#include <cstdio>\n// Comment\nnamespace demo { int run() { std::puts(\"hello\"); return 0; } }";
    let theme = HighlightTheme::default_dark();

    for (filename, language, code) in [
        ("main.c", "c", c),
        ("main.cpp", "cpp", cpp),
        ("main.c++", "cpp", cpp),
        ("main.H", "cpp", cpp),
        ("main.h++", "cpp", cpp),
    ] {
        assert_eq!(language_for(Path::new(filename)), language);
        let mut highlighter = SyntaxHighlighter::new(language);
        assert!(highlighter.update(None, &Rope::from_str(code), None));
        let styles = highlighter.styles(&(0..code.len()), &*theme);
        let mut tokens = vec![
            ("#include", "keyword"),
            ("// Comment", "comment"),
            ("int", "type"),
            ("\"hello\"", "string"),
            ("return", "keyword"),
            ("0", "number"),
        ];
        if language == "cpp" {
            tokens.push(("namespace", "keyword"));
        }
        for (token, capture) in tokens {
            let start = code.find(token).unwrap();
            let end = start + token.len();
            let expected = theme.style(capture).unwrap();
            assert!(
                styles.iter().any(|(range, style)| {
                    range.start <= start && range.end >= end && *style == expected
                }),
                "{filename}: {token:?} should be highlighted as {capture}",
            );
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod layout_tests {
    use super::super::*;
    use crate::config::ConfigFile;
    use crate::workspace::SaveFile;
    use gpui::{TestAppContext, TestDispatcher, VisualTestContext, px, size};
    use gpui_component::Root;
    use std::process::Command;

    #[::core::prelude::v1::test]
    fn centered_topbar_fits_long_repository_names_and_compacts_navigation() -> Result<()> {
        struct CenteredTopbarPreview(Entity<Workspace>);

        impl Render for CenteredTopbarPreview {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let workspace = self.0.clone();
                let colors = Palette::for_mode(cx.theme().mode);
                let actions = workspace.update(cx, |this, cx| this.topbar_actions(cx, colors));
                TitleBar::new()
                    .h(px(36.))
                    .pl(px(80.))
                    .child(centered_topbar(workspace, actions, colors))
            }
        }

        let fixture = tempfile::tempdir()?;
        let open = |name| -> Result<Arc<Repository>> {
            let root = fixture.path().join(name);
            assert!(
                Command::new("git")
                    .args([
                        "init",
                        "-qb",
                        "feature/a-long-branch-name-for-the-title-bar"
                    ])
                    .arg(&root)
                    .status()?
                    .success()
            );
            Ok(Arc::new(Repository::open(&root)?))
        };
        let short_repo = open("repo")?;
        let long_repo = open("a-much-longer-repository-name-to-test-title-bar-truncation")?;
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
            let entity = cx.new(|cx| {
                let mut workspace =
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
                workspace.repository = Some(short_repo);
                workspace
            });
            workspace = Some(entity.clone());
            let preview = cx.new(|_| CenteredTopbarPreview(entity));
            Root::new(preview, window, cx)
        });
        let workspace = workspace.unwrap();
        let check = |visual: &mut VisualTestContext, width| {
            visual.simulate_resize(size(px(width), px(480.)));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let docs = visual.debug_bounds("nav-docs").unwrap();
            let work = visual.debug_bounds("nav-workspace").unwrap();
            let git = visual.debug_bounds("nav-git").unwrap();
            let repo = visual.debug_bounds("repository-menu-trigger").unwrap();
            let actions = visual.debug_bounds("workspace-topbar-actions").unwrap();
            assert!(((docs.left() + git.right()) / 2. - px(width / 2.)).abs() <= px(1.));
            assert!(repo.left() >= px(80.) && repo.right() < docs.left());
            assert!(docs.right() < work.left() && work.right() < git.left());
            assert!(git.right() < actions.left());

            (repo.size.width, docs.size.width)
        };
        let (short_trigger, full_nav) = check(visual, 1200.);
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.repository = Some(long_repo);
                cx.notify();
            });
        });
        let (long_trigger, _) = check(visual, 1200.);
        let (narrow_trigger, _) = check(visual, 740.);
        let (_, compact_nav) = check(visual, 620.);
        assert!(short_trigger < long_trigger && narrow_trigger < long_trigger);
        assert!(compact_nav < full_nav);

        let docs = visual.debug_bounds("nav-docs").unwrap();
        visual.simulate_click(docs.center(), Modifiers::none());
        visual.update(|_, cx| assert_eq!(workspace.read(cx).view, WorkspaceView::Docs));

        let repo = visual.debug_bounds("repository-menu-trigger").unwrap();
        visual.simulate_click(repo.center(), Modifiers::none());
        visual.update(|_, cx| assert!(workspace.read(cx).repository_ui.menu_open));
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn editor_status_follows_caret_and_file_line_endings() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let lf_file = "a-long-file-name-for-checking-the-editor-status-bar-layout.txt";
        fs::write(
            root.join(lf_file),
            format!("é😀\n{}\n", "word ".repeat(100)),
        )?;
        fs::write(root.join("crlf.txt"), "first\r\nsecond\r\n")?;
        fs::write(root.join("mixed.txt"), "first\r\nsecond\n")?;
        fs::write(root.join("single-line.txt"), "first")?;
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
        visual.simulate_resize(size(px(740.), px(480.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(PathBuf::from(lf_file)),
                    },
                    window,
                    cx,
                );
            });
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(visual);
        let caret_start = visual.debug_bounds("status-file-position: Ln 1:1").unwrap();
        assert!(visual.debug_bounds("status-file-line-ending: LF").is_some());

        visual.simulate_keystrokes("right right");
        draw(visual);
        assert_eq!(
            visual.debug_bounds("status-file-position: Ln 1:3"),
            Some(caret_start)
        );
        visual.simulate_keystrokes("right");
        draw(visual);
        assert!(
            visual
                .debug_bounds("status-file-position: Ln 2:1")
                .is_some()
        );
        visual.update(|window, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| {
                assert!(editor.projected_wrap_rows(1) > 1);
                editor.set_cursor_position(
                    gpui_component::input::Position::new(1, 200),
                    window,
                    cx,
                );
            });
        });
        draw(visual);
        let position = visual
            .debug_bounds("status-file-position: Ln 2:201")
            .unwrap();
        let path = visual.debug_bounds("status-file-path").unwrap();
        let language = visual.debug_bounds("status-file-language").unwrap();
        let encoding = visual.debug_bounds("status-file-encoding").unwrap();
        let controls = visual.debug_bounds("status-file-controls").unwrap();
        for [left, right] in [path, position, language, encoding, controls].array_windows() {
            assert!(left.right() <= right.left());
        }

        let check_status_group = |visual: &mut VisualTestContext, ending| {
            let ending = visual.debug_bounds(ending).unwrap();
            let wrap_button = visual.debug_bounds("status-editor-wrap").unwrap();
            let language = visual.debug_bounds("status-file-language").unwrap();
            let lsp = visual.debug_bounds("status-language-service").unwrap();
            assert_eq!(language.size.height, wrap_button.size.height);
            assert_eq!(language.center().y, wrap_button.center().y);
            assert!((wrap_button.left() - ending.right() - px(4.)).abs() <= px(1.));
            let section_gap = visual.update(|window, _| window.rem_size() * 0.75);
            assert!((lsp.left() - wrap_button.right() - section_gap).abs() <= px(1.));
            wrap_button
        };
        let wrap_button = check_status_group(visual, "status-file-line-ending: LF");
        assert_eq!(wrap_button.size, size(px(22.), px(22.)));
        visual.simulate_click(wrap_button.center(), Modifiers::none());
        draw(visual);
        assert_eq!(visual.debug_bounds("status-editor-wrap"), Some(wrap_button));
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let file = this.active_file().unwrap();
            assert!(!file.wrap);
            assert_eq!(file.editor.read(cx).projected_wrap_rows(1), 1);
            assert_eq!(this.session.file_wraps.get(&file.path), Some(&false));
            assert!(this.config.current().editor.soft_wrap);
        });

        for (file, ending) in [
            ("crlf.txt", "status-file-line-ending: CRLF"),
            ("mixed.txt", "status-file-line-ending: CRLF"),
            ("single-line.txt", "status-file-line-ending: LF"),
        ] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from(file), false, window, cx);
                });
            });
            draw(visual);
            check_status_group(visual, ending);
            visual.update(|_, cx| assert!(workspace.read(cx).active_file().unwrap().wrap));
            assert!(
                visual
                    .debug_bounds("status-file-position: Ln 1:1")
                    .is_some()
            );
        }

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.activate_tab(Path::new(lf_file), window, cx)
            });
        });
        draw(visual);
        assert!(visual.debug_bounds("status-file-line-ending: LF").is_some());
        assert!(
            visual
                .debug_bounds("status-file-position: Ln 2:201")
                .is_some()
        );
        visual.update(|_, cx| assert!(!workspace.read(cx).active_file().unwrap().wrap));
        let wrap_menu = |visual: &mut VisualTestContext| {
            let point = visual.debug_bounds("status-editor-wrap").unwrap().center();
            visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(point, MouseButton::Right, Modifiers::none());
            draw(visual);
            assert!(visual.debug_bounds("popup-menu-surface").is_some());
        };
        wrap_menu(visual);
        visual.simulate_keystrokes("down down enter");
        draw(visual);
        let path = Path::new(lf_file);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| -> Result<()> {
                assert_eq!(this.session.file_wraps.get(path), Some(&true));
                let mut config = this.config.current().clone();
                config.editor.soft_wrap = false;
                this.commit_settings(config, window, cx)?;
                assert!(this.active_file().unwrap().wrap);
                assert!(!this.files[Path::new("crlf.txt")].wrap);
                let fresh_store = Store::new(fixture.path().join("state"))?;
                let persisted = fresh_store.session(this.repository.as_ref().unwrap())?;
                assert_eq!(persisted.file_wraps, [(path.to_owned(), true)].into());
                this.close_tabs(vec![path.to_owned()], window, cx);
                this.open_file(path.to_owned(), false, window, cx);
                Ok(())
            })
        })?;
        draw(visual);
        visual.update(|_, cx| assert!(workspace.read(cx).active_file().unwrap().wrap));

        wrap_menu(visual);
        visual.simulate_keystrokes("down enter");
        draw(visual);
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(!this.active_file().unwrap().wrap);
            assert!(this.session.file_wraps.is_empty());
            assert!(
                this.store
                    .session(this.repository.as_ref().unwrap())
                    .unwrap()
                    .file_wraps
                    .is_empty()
            );
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn definition_jump_reveals_wrapped_caret_on_open_and_at_eof() -> Result<()> {
        use gpui_component::input::RopeExt as _;
        use lsp_types::{Position, Range, ShowDocumentParams};

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let source = PathBuf::from("source.txt");
        let target = PathBuf::from("target.txt");
        let prefix = "data ".repeat(240) + "😀 ";
        let text = format!(
            "{}{prefix}definition\n{}last",
            "before\n".repeat(32),
            "after\n".repeat(48)
        );
        fs::write(root.join(&source), "definition\n")?;
        fs::write(root.join(&target), text)?;
        let uri: lsp_types::Uri = url::Url::from_file_path(root.join(&target))
            .unwrap()
            .as_str()
            .parse()?;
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
        visual.simulate_resize(size(px(920.), px(510.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(source.clone()),
                    },
                    window,
                    cx,
                );
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let workspace = workspace.read(cx);
            assert_eq!(workspace.tabs.active(), Some(source.as_path()));
            assert!(!workspace.files.contains_key(&target));
        });

        let jump = |visual: &mut VisualTestContext, line, character, animate| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let start = Position::new(line, character);
                    this.open_definition(
                        ShowDocumentParams {
                            uri: uri.clone(),
                            external: None,
                            take_focus: Some(true),
                            selection: Some(Range::new(start, start)),
                        },
                        window,
                        cx,
                    );
                });
            });
            visual.run_until_parked();
            if animate {
                crate::workspace::finish_scroll_navigation(visual);
            }
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let workspace = workspace.read(cx);
                assert_eq!(workspace.tabs.active(), Some(target.as_path()));
                let editor = workspace.files[&target].editor.read(cx);
                assert!(editor.focus_handle(cx).is_focused(window));
                let offset = editor.cursor();
                let caret = editor.range_to_bounds(&(offset..offset)).unwrap();
                let viewport = editor.input_bounds();
                assert!(caret.top() >= viewport.top() && caret.bottom() <= viewport.bottom());
                (
                    editor.text().offset_to_position(offset),
                    caret.top() - viewport.top(),
                    editor.line_height().unwrap(),
                    editor.projected_wrap_rows(line as usize),
                )
            })
        };
        let (position, inset, line_height, wrapped) =
            jump(visual, 32, prefix.encode_utf16().count() as u32, false);
        assert_eq!(position, Position::new(32, prefix.chars().count() as u32));
        assert!(wrapped > EDITOR_JUMP_CONTEXT_LINES);
        let expected = EDITOR_JUMP_CONTEXT_LINES * line_height;
        assert!(
            (inset - expected).abs() < px(1.),
            "Wrapped caret at {inset:?}, expected {expected:?}"
        );
        assert_eq!(jump(visual, 81, 4, true).0, Position::new(81, 4));
        Ok(())
    }

    /// Saving reports itself without moving the buffer.
    ///
    /// The workspace used to print the save notice in a strip between the tab
    /// bar and the editor, so every save pushed the text down and the editor
    /// jumped. Nothing a routine action reports may take part in this layout.
    #[::core::prelude::v1::test]
    fn saving_keeps_the_editor_in_place() -> Result<()> {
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
        let file = root.join("notes.txt");
        fs::write(&file, "first line\nsecond line\n")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1150.), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("notes.txt")),
                    },
                    window,
                    cx,
                );
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        let editor_bounds = |visual: &mut VisualTestContext| {
            let tabs = visual
                .debug_bounds("workspace-tab-bar")
                .expect("tab bar bounds");
            let editor = visual
                .debug_bounds("workspace-editor")
                .expect("editor viewport bounds");
            assert_eq!(
                editor.top(),
                tabs.bottom(),
                "something is laid out between the tab bar and the editor"
            );
            editor
        };
        let before = editor_bounds(visual);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.active_file().expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("rewritten\n");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.save(&SaveFile, window, cx));
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(fs::read_to_string(&file)?, "rewritten\n");
        let after = editor_bounds(visual);
        assert_eq!(before, after, "the editor moved after saving");
        Ok(())
    }

    /// A draft that conflicts with the file on disk asks before it saves.
    ///
    /// The question is a prompt, and the report is a toast; neither inserts a
    /// row between the tab bar and the editor.
    #[::core::prelude::v1::test]
    fn a_conflicted_draft_asks_before_it_saves() -> Result<()> {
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
        let file = root.join("notes.txt");
        fs::write(&file, "first line\n")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1150.), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("notes.txt")),
                    },
                    window,
                    cx,
                );
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.files.get(Path::new("notes.txt")).expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("draft text\n");
        fs::write(&file, "disk text\n")?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                // What the repository watcher does for a draft that changed on disk.
                this.files
                    .get_mut(Path::new("notes.txt"))
                    .expect("open file")
                    .document
                    .conflict = true;
                this.save(&SaveFile, window, cx);
            });
            assert!(
                window.has_active_dialog(cx),
                "saving a conflicted draft must ask"
            );
        });
        visual.run_until_parked();
        assert_eq!(
            fs::read_to_string(&file)?,
            "disk text\n",
            "the conflicted draft must not be written over the file"
        );
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.reload_from_disk(Path::new("notes.txt"), window, cx);
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let file = this.files.get(Path::new("notes.txt")).expect("open file");
            assert!(!file.document.conflict);
            assert_eq!(file.editor.read(cx).text().to_string(), "disk text\n");
        });
        Ok(())
    }

    /// The save itself finds a file that changed on disk and asks right away.
    ///
    /// Before the conflict flag is set, the first save writes through the
    /// checked baseline. Discovering the change there is the only chance to ask
    /// before the draft is lost, and the prompt is the whole message: no error
    /// toast next to it, and no toast for a state the tab badge already marks.
    #[::core::prelude::v1::test]
    fn a_save_that_finds_the_file_changed_requires_a_fresh_overwrite_confirmation() -> Result<()> {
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
        let file = root.join("notes.txt");
        fs::write(&file, "first line\n")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1150.), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("notes.txt")),
                    },
                    window,
                    cx,
                );
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.files.get(Path::new("notes.txt")).expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("draft text\n");
        fs::write(&file, "external text\n")?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.save(&SaveFile, window, cx));
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "the save that finds the change must ask"
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), "external text\n");
        });
        assert!(
            visual.debug_bounds("notification-icon").is_none(),
            "the prompt is the only message for a conflict"
        );
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let file = this.files.get(Path::new("notes.txt")).expect("open file");
            assert!(file.document.conflict);
            assert!(file.editor.read(cx).is_editable());
        });

        let overwrite = visual
            .debug_bounds("overwrite-disk")
            .expect("overwrite action is visible");
        fs::write(&file, "newer disk text\n")?;
        visual.simulate_click(overwrite.center(), Modifiers::default());
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "the newer version requires a new decision"
            );
        });
        assert_eq!(fs::read_to_string(&file)?, "newer disk text\n");

        let overwrite = visual
            .debug_bounds("overwrite-disk")
            .expect("overwrite action for the newer version is visible");
        visual.simulate_click(overwrite.center(), Modifiers::default());
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(fs::read_to_string(&file)?, "draft text\n");
        visual.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            let file = workspace
                .read(cx)
                .files
                .get(Path::new("notes.txt"))
                .unwrap();
            assert!(!file.document.conflict);
            assert!(!file.is_dirty());
        });
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    #[::core::prelude::v1::test]
    fn app_menu_trigger_renders_in_topbar_and_open_local_file_removed_from_repo_menu() -> Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture
            .path()
            .join("repository-with-a-long-name-for-the-title-bar");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(visual);
        let start_menu = visual.debug_bounds("app-menu-trigger").unwrap();
        visual.simulate_click(start_menu.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("app-menu-trigger").is_none());
        assert!(
            visual
                .debug_bounds("app-menu-item:0")
                .unwrap()
                .contains(&start_menu.center())
        );
        assert!(visual.debug_bounds("popup-menu-surface").is_some());
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("app-menu-trigger").is_some());

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(Location { root, file: None }, window, cx);
            });
        });
        visual.simulate_resize(size(px(740.), px(480.)));
        draw(visual);

        let menu = visual
            .debug_bounds("app-menu-trigger")
            .expect("compact app menu trigger must appear in title bar");
        let repo = visual
            .debug_bounds("repository-menu-trigger")
            .expect("repository trigger must appear in title bar");
        let docs = visual
            .debug_bounds("nav-docs")
            .expect("navigation switcher must appear when menu bar is collapsed");
        assert!(repo.right() < menu.left());
        assert!(menu.right() < docs.left());

        visual.simulate_click(menu.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("app-menu-trigger").is_none());
        assert_eq!(
            visual.debug_bounds("inline-app-menu-bar").unwrap().left(),
            menu.left()
        );
        assert!(visual.debug_bounds("nav-docs").is_none());
        assert!(visual.debug_bounds("nav-workspace").is_none());
        assert!(visual.debug_bounds("nav-git").is_none());

        let file_item = visual
            .debug_bounds("app-menu-item:0")
            .expect("first top-level menu item must be visible when expanded");
        assert!(file_item.contains(&menu.center()));
        assert_eq!(
            visual.read(|cx| workspace.read(cx).inline_menu_active_index()),
            Some(0)
        );
        assert!(visual.debug_bounds("popup-menu-surface").is_some());

        let edit_item = visual
            .debug_bounds("app-menu-item:1")
            .expect("second top-level menu item must be visible when expanded");
        visual.simulate_mouse_move(edit_item.center(), None, Modifiers::none());
        draw(visual);
        assert_eq!(
            visual.read(|cx| workspace.read(cx).inline_menu_active_index()),
            Some(1)
        );
        assert!(visual.debug_bounds("popup-menu-surface").is_some());

        visual.simulate_keystrokes("right");
        draw(visual);
        assert_eq!(
            visual.read(|cx| workspace.read(cx).inline_menu_active_index()),
            Some(2)
        );
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("inline-app-menu-bar").is_none());
        assert_eq!(visual.debug_bounds("app-menu-trigger"), Some(menu));
        assert!(visual.debug_bounds("nav-docs").is_some());

        visual.simulate_click(menu.center(), Modifiers::none());
        draw(visual);
        visual.simulate_click(repo.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("inline-app-menu-bar").is_none());
        assert!(visual.debug_bounds("repository-menu-lists").is_some());
        assert!(visual.debug_bounds("open-local-file-menu").is_none());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn app_menus_attach_icons_to_commands_and_keep_dynamic_windows_plain() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.update(|window, cx| {
            app_coordinator::AppCoordinator::register_window(
                window.window_handle(),
                workspace.downgrade(),
                false,
                "repo-reader".to_owned(),
                cx,
            );
        });
        visual.read(|cx| {
            let menus = app_menu::build_app_menus_for_workspace(workspace.read(cx), cx);
            for menu in &menus {
                assert!(
                    menu.icon.is_none(),
                    "top-level menubar header '{}' must stay text-only",
                    menu.name
                );
            }

            let check_icon = |item: &gpui::MenuItem, context: &str| {
                let icon = item
                    .icon_ref()
                    .unwrap_or_else(|| panic!("missing MenuIcon on {context}"));
                assert!(
                    icon.asset.as_deref().is_some_and(|p| !p.is_empty()),
                    "missing asset path on {context}"
                );
                assert!(
                    icon.sf_symbol.as_deref().is_some_and(|s| !s.is_empty()),
                    "missing sf_symbol on {context}"
                );
            };

            let file_menu = menus
                .iter()
                .find(|m| m.name.as_ref() == rust_i18n::t!("menu.file").as_ref())
                .expect("File menu");
            for item in &file_menu.items {
                if !matches!(item, gpui::MenuItem::Separator) {
                    check_icon(item, "File menu item");
                }
            }
            let recent_submenu = file_menu
                .items
                .iter()
                .find_map(|item| match item {
                    gpui::MenuItem::Submenu(sub)
                        if sub.name.as_ref() == rust_i18n::t!("menu.open_recent").as_ref() =>
                    {
                        Some(sub)
                    }
                    _ => None,
                })
                .expect("Open Recent submenu");
            assert!(recent_submenu.icon.is_some());

            for name_key in ["menu.edit", "menu.view", "menu.go"] {
                let menu = menus
                    .iter()
                    .find(|m| m.name.as_ref() == rust_i18n::t!(name_key).as_ref())
                    .unwrap_or_else(|| panic!("missing {name_key}"));
                for item in &menu.items {
                    if !matches!(item, gpui::MenuItem::Separator) {
                        check_icon(item, name_key);
                    }
                    if let gpui::MenuItem::Action { action, icon, .. } = item
                        && action.as_any().is::<ToggleInlayHints>()
                    {
                        let icon = icon.as_ref().expect("inlay hints icon");
                        assert_eq!(icon.asset.as_deref(), Some(app_menu::INLAY_HINTS_ICON_PATH));
                        assert!(
                            app_menu::AppAssets
                                .load(app_menu::INLAY_HINTS_ICON_PATH)
                                .expect("load inlay hints icon")
                                .is_some(),
                            "custom inlay hints icon must be loadable from AppAssets"
                        );
                    }
                }
            }

            let window_menu = menus
                .iter()
                .find(|m| m.name.as_ref() == rust_i18n::t!("menu.window").as_ref())
                .expect("Window menu");
            let mut saw_dynamic_window = false;
            for item in &window_menu.items {
                match item {
                    gpui::MenuItem::Action { action, icon, .. }
                        if action.as_any().is::<app_menu::FocusManagedWindow>() =>
                    {
                        saw_dynamic_window = true;
                        assert!(icon.is_none(), "dynamic window item must remain icon-free");
                    }
                    gpui::MenuItem::Separator => {}
                    other => check_icon(other, "Window menu command"),
                }
            }
            assert!(saw_dynamic_window, "expected active managed window item");
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn open_recent_menu_lists_files_before_repositories() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        let note = root.join("note.md");
        fs::write(&note, "recent note\n")?;

        let store = Arc::new(Store::new(root.join("state"))?);
        store.remember_repository(&Repository::open(&repo)?)?;
        store.record_standalone_opened(&note)?;

        let config = ConfigFile::load(Some(root.join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.read(|cx| {
            let menus = app_menu::build_app_menus_for_workspace(workspace.read(cx), cx);
            let file_menu = menus
                .iter()
                .find(|m| m.name.as_ref() == rust_i18n::t!("menu.file").as_ref())
                .expect("File menu");
            let recent_submenu = file_menu
                .items
                .iter()
                .find_map(|item| match item {
                    gpui::MenuItem::Submenu(sub)
                        if sub.name.as_ref() == rust_i18n::t!("menu.open_recent").as_ref() =>
                    {
                        Some(sub)
                    }
                    _ => None,
                })
                .expect("Open Recent submenu");
            assert_eq!(recent_submenu.items.len(), 5);
            assert!(matches!(
                &recent_submenu.items[0],
                gpui::MenuItem::Action { action, .. }
                    if action.as_any().is::<app_menu::OpenRecentFile>()
            ));
            assert!(matches!(recent_submenu.items[1], gpui::MenuItem::Separator));
            assert!(matches!(
                &recent_submenu.items[2],
                gpui::MenuItem::Action { action, .. }
                    if action.as_any().is::<app_menu::OpenRecentRepository>()
            ));
            assert!(matches!(recent_submenu.items[3], gpui::MenuItem::Separator));
            assert!(matches!(
                &recent_submenu.items[4],
                gpui::MenuItem::Action { action, .. }
                    if action.as_any().is::<app_menu::ClearRecentItems>()
            ));
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn shebang_dynamic_switching_and_overrides_in_extensionless_and_untitled_files() -> Result<()> {
        use crate::workspace::app_coordinator::AppCoordinator;
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let repo = root.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        let pack_dir = root.join("firstline-pack");
        fs::create_dir_all(&pack_dir)?;
        fs::write(
            pack_dir.join("package.json"),
            serde_json::json!({
                "contributes": {
                    "languages": [{
                        "id": "example",
                        "extensions": [".example"],
                        "aliases": ["Example Language"],
                        "firstLine": "^#!.*\\bexample\\b",
                        "configuration": "./language-configuration.json"
                    }],
                    "grammars": [{
                        "language": "example",
                        "scopeName": "source.example",
                        "path": "./example.tmLanguage.json"
                    }]
                }
            })
            .to_string(),
        )?;
        fs::write(
            pack_dir.join("language-configuration.json"),
            r##"{"comments":{"lineComment":"#"}}"##,
        )?;
        fs::write(
            pack_dir.join("example.tmLanguage.json"),
            include_str!("../../tests/fixtures/textmate/example.tmLanguage.json"),
        )?;
        fs::write(
            repo.join(".stroll.json"),
            serde_json::json!({"languageExtensionPaths": [pack_dir]}).to_string(),
        )?;
        let script_path = repo.join("script");
        fs::write(&script_path, "#!/usr/bin/env python3\nprint('hi')\n")?;

        let store = Arc::new(Store::new(root.join("state"))?);
        let config = ConfigFile::load(Some(root.join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });

        let draw = |app: &mut TestAppContext, handle: gpui::AnyWindowHandle| {
            app.run_until_parked();
            _ = app.update_window(handle, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        let workspace_entity = |app: &mut TestAppContext, handle: gpui::AnyWindowHandle| {
            app.update_window(handle, |root_view, _, cx| {
                root_view
                    .downcast::<Root>()
                    .unwrap()
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .unwrap()
            })
            .unwrap()
        };

        let repo_handle = app.update(|cx| {
            AppCoordinator::open_repository_window(
                Some(Location {
                    root: repo.clone(),
                    file: Some(PathBuf::from("script")),
                }),
                Some(WorkspaceView::Editor),
                false,
                false,
                cx,
            )
        })?;
        draw(&mut app, repo_handle);
        let repo_ws = workspace_entity(&mut app, repo_handle);
        let rel_script = PathBuf::from("script");

        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.detected_language.as_ref(), "python");
            assert_eq!(ws.effective_language_display(file), "python");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "python");
            assert_eq!(
                ws.effective_lsp_language(&rel_script, file).as_deref(),
                Some("python")
            );
        });

        let replace_text = |app: &mut TestAppContext,
                            handle: gpui::AnyWindowHandle,
                            ws: &Entity<Workspace>,
                            path: &Path,
                            text: &str| {
            _ = app.update_window(handle, |_, window, cx| {
                ws.update(cx, |this, cx| {
                    let editor = this.files[path].editor.clone();
                    editor.update(cx, |editor, cx| {
                        editor.select_all(window, cx);
                        editor.replace(text, window, cx);
                    });
                });
            });
            draw(app, handle);
        };

        // Dynamic switch on edit: python -> javascript -> TextMate firstLine -> text.
        replace_text(
            &mut app,
            repo_handle,
            &repo_ws,
            &rel_script,
            "#!/usr/bin/env node\nconsole.log(1)\n",
        );
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.detected_language.as_ref(), "javascript");
            assert_eq!(ws.effective_language_display(file), "javascript");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "javascript");
            assert_eq!(
                ws.effective_lsp_language(&rel_script, file).as_deref(),
                Some("javascript")
            );
        });

        replace_text(
            &mut app,
            repo_handle,
            &repo_ws,
            &rel_script,
            "#!/usr/bin/env example\n# comment\n",
        );
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.detected_language.as_ref(), "example");
            assert_eq!(ws.effective_language_display(file), "Example Language");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "example");
            assert_eq!(
                ws.effective_lsp_language(&rel_script, file).as_deref(),
                Some("example")
            );
        });

        replace_text(&mut app, repo_handle, &repo_ws, &rel_script, "plain text\n");
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.detected_language.as_ref(), "text");
            assert_eq!(ws.effective_language_display(file), "Plain Text");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "text");
            assert_eq!(ws.effective_lsp_language(&rel_script, file), None);
        });

        // Manual language_override takes precedence over shebang edits.
        app.update_window(repo_handle, |_, window, cx| {
            repo_ws.update(cx, |this, cx| {
                this.set_file_language(&rel_script, Some("rust".into()), window, cx);
            });
        })?;
        draw(&mut app, repo_handle);
        replace_text(
            &mut app,
            repo_handle,
            &repo_ws,
            &rel_script,
            "#!/usr/bin/env python3\nprint('still overridden')\n",
        );
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.language_override.as_deref(), Some("rust"));
            assert_eq!(ws.effective_language_display(file), "rust");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "rust");
        });

        // Reverting to Auto Detect re-enables shebang detection.
        app.update_window(repo_handle, |_, window, cx| {
            repo_ws.update(cx, |this, cx| {
                this.set_file_language(&rel_script, None, window, cx);
            });
        })?;
        draw(&mut app, repo_handle);
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.language_override, None);
            assert_eq!(file.detected_language.as_ref(), "python");
            assert_eq!(ws.effective_language_display(file), "python");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "python");
        });

        // Disk reload changing shebang updates detected language.
        fs::write(&script_path, "#!/bin/bash\necho reloaded\n")?;
        app.update_window(repo_handle, |_, window, cx| {
            repo_ws.update(cx, |this, cx| {
                this.reload_from_disk(&rel_script, window, cx);
            });
        })?;
        draw(&mut app, repo_handle);
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.files.get(&rel_script).unwrap();
            assert_eq!(file.detected_language.as_ref(), "bash");
            assert_eq!(ws.effective_language_display(file), "bash");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "bash");
        });

        // Untitled file dynamic shebang switching.
        let untitled_handle = app.update(|cx| AppCoordinator::open_new_file(false, cx))?;
        draw(&mut app, untitled_handle);
        let untitled_ws = workspace_entity(&mut app, untitled_handle);
        let untitled_path =
            app.update(|cx| untitled_ws.read(cx).tabs.active().unwrap().to_path_buf());
        app.update(|cx| {
            let ws = untitled_ws.read(cx);
            let file = ws.files.get(&untitled_path).unwrap();
            assert_eq!(ws.effective_language_display(file), "Plain Text");
        });

        replace_text(
            &mut app,
            untitled_handle,
            &untitled_ws,
            &untitled_path,
            "#!/usr/bin/env -S uv run --script\nprint(1)\n",
        );
        app.update(|cx| {
            let ws = untitled_ws.read(cx);
            let file = ws.files.get(&untitled_path).unwrap();
            assert_eq!(file.detected_language.as_ref(), "python");
            assert_eq!(ws.effective_language_display(file), "python");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "python");
        });

        replace_text(
            &mut app,
            untitled_handle,
            &untitled_ws,
            &untitled_path,
            "#!/usr/bin/env deno\nconst x: number = 1;\n",
        );
        app.update(|cx| {
            let ws = untitled_ws.read(cx);
            let file = ws.files.get(&untitled_path).unwrap();
            assert_eq!(file.detected_language.as_ref(), "typescript");
            assert_eq!(ws.effective_language_display(file), "typescript");
        });

        replace_text(&mut app, untitled_handle, &untitled_ws, &untitled_path, "");
        app.update(|cx| {
            let ws = untitled_ws.read(cx);
            let file = ws.files.get(&untitled_path).unwrap();
            assert_eq!(file.detected_language.as_ref(), "text");
            assert_eq!(ws.effective_language_display(file), "Plain Text");
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn linux_config_and_diff_integrate_editor_preview_vim_and_associations() -> anyhow::Result<()> {
        use super::*;
        use crate::workspace::app_coordinator::AppCoordinator;
        use gpui::Keystroke;
        use gpui_component::diff::{Diff, DiffFile, DiffState};
        use gpui_component::text::{TextView, TextViewState, TextViewStyle};
        use std::fs;
        use std::process::Command;

        let root_dir = tempfile::tempdir()?;
        let root = root_dir.path().canonicalize()?;
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".ssh"))?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        let conf_rel = PathBuf::from("nginx.conf");
        fs::write(repo.join(&conf_rel), "listen 443;\n")?;
        fs::write(repo.join(".ssh/config"), "Host prod\n    Port 2222\n")?;
        fs::write(repo.join("Cargo.lock"), "version = 4\n")?;
        fs::write(repo.join(".zshrc"), "export PATH=/usr/local/bin:$PATH\n")?;
        fs::write(
            repo.join("README.md"),
            "```diff\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n```\n",
        )?;

        let config_path = root.join("config.toml");
        let store = Arc::new(Store::new(root.join("state"))?);
        let config = ConfigFile::load(Some(config_path.clone()));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });

        let handle = cx.update(|cx| {
            AppCoordinator::open_repository_window(
                Some(Location {
                    root: repo.clone(),
                    file: Some(conf_rel.clone()),
                }),
                Some(WorkspaceView::Editor),
                false,
                false,
                cx,
            )
        })?;
        let draw = |app: &mut TestAppContext, handle: gpui::AnyWindowHandle| {
            app.run_until_parked();
            _ = app.update_window(handle, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(&mut cx, handle);

        let ws_entity = cx
            .update_window(handle, |root_view, _, cx| {
                root_view
                    .downcast::<Root>()
                    .unwrap()
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .unwrap()
            })
            .unwrap();

        cx.update(|cx| {
            let ws = ws_entity.read(cx);
            let file = ws.files.get(&conf_rel).unwrap();
            assert_eq!(file.detected_language.as_ref(), "conf");
            assert_eq!(ws.effective_language_display(file), "Config");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "conf");
            assert_eq!(language_for(Path::new(".zshrc")), "bash");
            assert_eq!(language_for(Path::new("Cargo.lock")), "toml");
            assert_eq!(language_for(Path::new(".ssh/config")), "conf");
        });

        // Line comment (`#`) works for built-in conf language.
        _ = cx.update_window(handle, |_, window, cx| {
            ws_entity.update(cx, |ws, cx| {
                let editor = ws.files.get(&conf_rel).unwrap().editor.clone();
                editor.update(cx, |editor, cx| editor.focus(window, cx));
            });
            window.dispatch_keystroke(Keystroke::parse("ctrl-/").unwrap(), cx);
        });
        draw(&mut cx, handle);
        cx.update(|cx| {
            let ws = ws_entity.read(cx);
            let text = ws
                .files
                .get(&conf_rel)
                .unwrap()
                .editor
                .read(cx)
                .text()
                .to_string();
            assert!(text.starts_with("# listen 443;"), "{text:?}");
        });

        // Vim `:set ft=` aliases switch languages cleanly.
        _ = cx.update_window(handle, |_, window, cx| {
            ws_entity.update(cx, |ws, cx| {
                ws.toggle_vim_mode(window, cx);
                let editor = ws.files.get(&conf_rel).unwrap().editor.clone();
                editor.update(cx, |editor, cx| editor.focus(window, cx));
            });
        });
        draw(&mut cx, handle);
        let run_ex = |app: &mut TestAppContext, cmd: &str| {
            let mut visual = gpui::VisualTestContext::from_window(handle, app);
            visual.simulate_input(cmd);
            visual.run_until_parked();
            _ = visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
            _ = visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        run_ex(&mut cx, ":set ft=dosini");
        cx.update(|cx| {
            let ws = ws_entity.read(cx);
            let file = ws.files.get(&conf_rel).unwrap();
            assert_eq!(ws.effective_language_display(file), "INI");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "ini");
        });

        run_ex(&mut cx, ":set ft=patch");
        cx.update(|cx| {
            let ws = ws_entity.read(cx);
            let file = ws.files.get(&conf_rel).unwrap();
            assert_eq!(ws.effective_language_display(file), "Diff");
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "diff");
        });

        run_ex(&mut cx, ":set ft=auto");
        cx.update(|cx| {
            let ws = ws_entity.read(cx);
            let file = ws.files.get(&conf_rel).unwrap();
            assert_eq!(ws.effective_language_display(file), "Config");
        });

        // [files.associations] overrides built-in conf detection.
        fs::write(
            &config_path,
            "[files.associations]\n\"*.conf\" = \"toml\"\n",
        )?;
        _ = cx.update_window(handle, |_, window, cx| {
            let reloaded = ConfigFile::load(Some(config_path.clone()));
            ws_entity.update(cx, |ws, cx| {
                let prev = std::mem::replace(&mut ws.config, reloaded);
                ws.apply_config(&prev, window, cx);
            });
        });
        draw(&mut cx, handle);
        cx.update(|cx| {
            let ws = ws_entity.read(cx);
            let file = ws.files.get(&conf_rel).unwrap();
            assert_eq!(file.detected_language.as_ref(), "toml");
            assert_eq!(ws.effective_language_display(file), "toml");
            // Associations swap syntax highlighting while keeping base editing language.
            assert_eq!(file.editor.read(cx).language_name().as_ref(), "conf");
        });

        // DiffState and TextViewState::markdown paint conf and diff/ini blocks.
        let patch =
            "--- a/etc/nginx.conf\n+++ b/etc/nginx.conf\n@@ -1 +1 @@\n-listen 80;\n+listen 443;\n";
        let diff_file = DiffFile::parse(patch)?.remove(0);
        assert_eq!(diff_file.language().as_str(), "conf");
        let paint_handle = cx.update(|cx| {
            let mut theme = (*HighlightTheme::default_dark()).clone();
            let underline = gpui::UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            };
            theme.style.syntax.keyword.as_mut().unwrap().underline = Some(underline);
            theme.style.syntax.title.as_mut().unwrap().underline = Some(underline);
            let mut plus_style = theme.style.syntax.string.unwrap();
            plus_style.underline = Some(underline);
            theme
                .style
                .syntax
                .additional
                .insert("string.diff.plus".into(), plus_style);
            let theme = Arc::new(theme);
            gpui_component::Theme::global_mut(cx).highlight_theme = theme.clone();

            struct PaintProbe {
                diff: Entity<DiffState>,
                markdown: Entity<TextViewState>,
                theme: Arc<HighlightTheme>,
            }
            impl Render for PaintProbe {
                fn render(
                    &mut self,
                    _: &mut Window,
                    _: &mut Context<Self>,
                ) -> impl gpui::IntoElement {
                    div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(div().h(px(120.)).child(Diff::new(&self.diff)))
                        .child(TextView::new(&self.markdown).style(TextViewStyle {
                            highlight_theme: self.theme.clone(),
                            ..Default::default()
                        }))
                }
            }

            cx.open_window(Default::default(), |window, cx| {
                let diff = cx.new(|cx| DiffState::new([diff_file], cx));
                let markdown = cx.new(|cx| {
                    TextViewState::markdown(
                        "```diff\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n```\n\n```ini\n[Unit]\nDescription=Ok\n```\n",
                        cx,
                    )
                });
                let view = cx.new(|_| PaintProbe {
                    diff,
                    markdown,
                    theme,
                });
                cx.new(|cx| Root::new(view, window, cx))
            })
        })?;
        for _ in 0..5 {
            draw(&mut cx, paint_handle.into());
        }
        cx.update_window(paint_handle.into(), |_, window, _| {
            let ys: Vec<f32> = window
                .painted_underlines()
                .into_iter()
                .map(|line| line.bounds.origin.y.0 / window.scale_factor())
                .collect();
            assert!(
                ys.iter().any(|&y| (0.0..120.0).contains(&y)),
                "expected diff paint underlines in 0..120: {ys:?}"
            );
            assert!(
                ys.iter().any(|&y| (120.0..500.0).contains(&y)),
                "expected markdown diff/ini paint underlines in 120..500: {ys:?}"
            );
        })?;
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_actions_menu_and_per_language_wrap_toggle() -> Result<()> {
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
        fs::write(root.join("alpha.rs"), "fn main() { let x = 1; }\n")?;
        fs::write(root.join("notes.md"), "# Notes\n")?;
        let config_path = fixture.path().join("config.toml");
        fs::write(&config_path, "[lsp]\nenabled = false\n")?;
        let config = ConfigFile::load(Some(config_path.clone()));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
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
        visual.simulate_resize(size(px(1000.), px(600.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("alpha.rs")),
                    },
                    window,
                    cx,
                );
            });
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        for _ in 0..50 {
            draw(visual);
            let ready = visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.repository_ui.opening.is_none() && ws.files.contains_key(Path::new("alpha.rs"))
            });
            if ready {
                break;
            }
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(PathBuf::from("notes.md"), false, window, cx);
            });
        });
        for _ in 0..50 {
            draw(visual);
            let ready =
                visual.update(|_, cx| workspace.read(cx).files.contains_key(Path::new("notes.md")));
            if ready {
                break;
            }
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.activate_tab(Path::new("alpha.rs"), window, cx);
            });
        });
        draw(visual);

        // Toggle inlay hints, line numbers, and render whitespace.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.toggle_inlay_hints(&ToggleInlayHints, window, cx);
                this.toggle_line_numbers(&ToggleLineNumbers, window, cx);
                this.toggle_render_whitespace(&ToggleRenderWhitespace, window, cx);
                let cfg = this.config.current();
                assert!(cfg.editor.inlay_hints);
                assert!(!cfg.editor.line_numbers);
                assert_eq!(
                    cfg.editor.render_whitespace,
                    crate::config::RenderWhitespace::All
                );
                let file = this.active_file().unwrap();
                assert!(file.inlay_hints.enabled());
                assert!(!file.line_numbers);
                assert_eq!(
                    file.editor.read(cx).render_whitespace_mode(),
                    gpui_component::input::RenderWhitespace::All
                );
            });
        });

        // Set a per-file wrap override on alpha.rs, then toggle wrap for Rust language:
        // per-file override must clear and Rust must persist soft_wrap = false without affecting notes.md.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.set_file_wrap(Path::new("alpha.rs"), Some(true), window, cx);
                assert_eq!(
                    this.session.file_wraps.get(Path::new("alpha.rs")),
                    Some(&true)
                );
                this.toggle_language_wrap(&ToggleLanguageWrap, window, cx);
                assert!(!this.session.file_wraps.contains_key(Path::new("alpha.rs")));
                assert!(!this.config.current().editor.effective_soft_wrap("rust"));
                assert!(!this.files[Path::new("alpha.rs")].wrap);
                assert!(this.files[Path::new("notes.md")].wrap);
            });
        });
        assert!(fs::read_to_string(&config_path)?.contains("[editor.languages.rust]"));

        // Toggling language wrap back to global default removes the redundant override.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.toggle_language_wrap(&ToggleLanguageWrap, window, cx);
                assert!(this.config.current().editor.effective_soft_wrap("rust"));
                assert!(this.files[Path::new("alpha.rs")].wrap);
                assert!(!this.config.current().editor.languages.contains_key("rust"));
            });
        });

        // LSP popover no longer includes the Inlay Hints toggle row.
        draw(visual);
        let lsp_trigger = visual
            .debug_bounds("status-language-service")
            .expect("LSP status button");
        visual.simulate_click(lsp_trigger.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("language-service-memory-bar").is_some());
        assert!(
            visual
                .debug_bounds("language-service-inlay-hints-row")
                .is_none()
        );
        Ok(())
    }
}
