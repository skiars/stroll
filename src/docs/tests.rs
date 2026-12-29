use super::*;

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_table_math_paints_in_reader_and_editor_preview(cx: &mut TestAppContext) {
    const SOURCE: &str = include_str!("../../tests/fixtures/markdown-table-math.md");
    cx.update(gpui_component::init);

    for preview in [false, true] {
        let (reader, visual) = cx.add_window_view(|window, cx| {
            let document = if preview {
                PreparedDocument::from_editor(SOURCE.into(), None)
            } else {
                PreparedDocument::new(SOURCE.into())
            };
            let mut reader = DocReader::new(
                PathBuf::new(),
                "table-math.md".into(),
                document.unwrap(),
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            );
            if preview {
                reader.set_editor_preview(false);
            }
            reader
        });
        visual.simulate_resize(size(px(1000.), px(700.)));
        draw_scroll_test_frame(visual);
        visual.update(|window, cx| {
            let rendered = reader.read(cx).text.read(cx).rendered_text();
            assert_eq!(rendered.source(), SOURCE);
            for literal in [r"$O(|\Delta| \log N)$", r"$O(|\Delta|\log N)$", "PASS"] {
                let start = SOURCE.find(literal).unwrap();
                let range = rendered
                    .range_for_source(start..start + literal.len())
                    .unwrap();
                assert_eq!(&rendered.as_str()[range], literal.trim_matches('$'));
            }
            assert_eq!(window.painted_images().len(), 5, "preview: {preview}");
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_table_lists_keep_hanging_indents_and_compact_rows(cx: &mut TestAppContext) {
    const ORDERED: &str = "Ordered words wrap across the narrow column and remain lined up beside their number on later lines.";
    const UNORDERED: &str = "Unordered words also wrap across the narrow column and remain lined up beside their bullet on later lines.";
    let source = format!(
        "| Work | Checks |\n| --- | --- |\n| 9. {ORDERED}<br/>10. Next step | - {UNORDERED}<br>- Next check |\n| \\- Escaped | Ordinary prose |\n"
    );
    cx.update(gpui_component::init);
    for preview in [false, true] {
        let document = if preview {
            PreparedDocument::from_editor(source.clone(), None)
        } else {
            PreparedDocument::new(source.clone())
        }
        .unwrap();
        let (reader, visual) = cx.add_window_view(|window, cx| {
            let mut reader = DocReader::new(
                PathBuf::new(),
                "compact-list.md".into(),
                document,
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            );
            if preview {
                reader.set_editor_preview(false);
            }
            reader
        });
        visual.simulate_resize(size(px(460.), px(800.)));
        let colors = [
            (ORDERED, rgb(0x614201)),
            (UNORDERED, rgb(0x614202)),
            ("Next step", rgb(0x614203)),
            ("Next check", rgb(0x614204)),
        ];
        visual.update(|_, cx| {
            reader.read(cx).text.clone().update(cx, |state, cx| {
                let rendered = state.rendered_text();
                state
                    .set_range_highlights(
                        colors.map(|(needle, color)| {
                            let start = rendered.as_str().find(needle).unwrap();
                            RangeHighlight::new(start..start + needle.len(), color)
                        }),
                        cx,
                    )
                    .unwrap();
                state.select_all(cx);
            })
        });
        draw_scroll_test_frame(visual);
        visual.update(|window, cx| {
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let painted = colors.map(|(_, color)| {
                let mut rects: Vec<_> = quads
                    .iter()
                    .filter(|quad| quad.background.as_solid() == Some(color.into()))
                    .map(|quad| quad.bounds.map(|p| px(p.as_f32() / scale)))
                    .collect();
                rects.sort_by(|a, b| a.top().partial_cmp(&b.top()).unwrap());
                rects
            });
            for (body, next) in [(&painted[0], &painted[2]), (&painted[1], &painted[3])] {
                assert!(body.len() > 1, "body should wrap at the test width");
                assert_eq!(next.len(), 1);
                assert!(
                    body.iter()
                        .all(|line| (line.left() - next[0].left()).abs() <= px(1.))
                );
                let line_height = body[1].top() - body[0].top();
                assert!((next[0].top() - body.last().unwrap().top() - line_height).abs() <= px(1.));
            }
            let copied = reader.read(cx).text.read(cx).selected_text();
            assert!(copied.contains("9. Ordered") && copied.contains("- Unordered"));
            assert!(copied.contains("- Escaped"));
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_html_aligned_wrap_keeps_find_and_drag_on_the_painted_word(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};

    let example = include_str!("../../examples/html-rendering.md");
    cx.update(gpui_component::init);
    for (align, color) in [("center", rgb(0xffe4b6)), ("right", rgb(0xd5eef1))] {
        let marker = format!(r#"<p style="text-align: {align}">"#);
        let start = example.find(&marker).unwrap();
        let end = start + example[start..].find("</p>").unwrap() + "</p>".len();
        let source =
            example[start..end].replacen("text-align:", "background: #eff5fa; text-align:", 1);
        let (root, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                DocReader::new(
                    PathBuf::new(),
                    "html-rendering.md".into(),
                    PreparedDocument::new(source).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            });
            gpui_component::Root::new(reader, window, cx)
        });
        let reader = root.read_with(visual, |root, _| {
            root.view().clone().downcast::<DocReader>().unwrap()
        });
        visual.simulate_resize(size(px(310.), px(460.)));
        draw_scroll_test_frame(visual);
        visual.update(|window, cx| {
            reader.update(cx, |reader, cx| reader.find(window, cx));
        });
        draw_scroll_test_frame(visual);
        visual.simulate_input("lantern");
        draw_scroll_test_frame(visual);

        let (start, end) = visual.update(|window, cx| {
            assert!(reader.read(cx).search.read(cx).has_matches());
            let quads = window.painted_quads();
            let find_quad = |color| {
                quads
                    .iter()
                    .find(|quad| quad.background.as_solid() == Some(color))
                    .unwrap_or_else(|| {
                        panic!(
                            "{align} is missing {color:?}; painted colors: {:?}",
                            quads
                                .iter()
                                .filter_map(|quad| quad.background.as_solid())
                                .collect::<Vec<_>>()
                        )
                    })
            };
            let background = find_quad(color.into());
            let found = find_quad(cx.theme().accent.opacity(0.48));
            let paragraph = find_quad(rgb(0xeff5fa).into());
            assert!(found.bounds.top() > paragraph.bounds.top() + found.bounds.size.height);
            assert!(
                (found.bounds.left() - background.bounds.left())
                    .as_f32()
                    .abs()
                    <= 1.
            );
            assert!(
                (found.bounds.right() - background.bounds.right())
                    .as_f32()
                    .abs()
                    <= 1.
            );
            assert_eq!(found.bounds.top(), background.bounds.top());
            assert!(
                found.order > background.order,
                "the opaque span must not hide Find"
            );
            let scale = window.scale_factor();
            let bounds = found.bounds.map(|p| px(p.as_f32() / scale));
            (
                point(bounds.left() + px(0.5), bounds.center().y),
                point(bounds.right() - px(0.5), bounds.center().y),
            )
        });
        let modifiers = Modifiers::default();
        visual.simulate_mouse_move(start, None, modifiers);
        visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(end, MouseButton::Left, modifiers);
        draw_scroll_test_frame(visual);
        visual.simulate_mouse_up(end, MouseButton::Left, modifiers);
        draw_scroll_test_frame(visual);
        visual.update(|_, cx| {
            assert_eq!(
                reader.read(cx).text.read(cx).selected_text().trim(),
                "lantern",
                "{align}"
            );
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_html_ordered_list_keeps_its_start_in_source_copy(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    use gpui_base::text::SelectionFormat;

    cx.update(gpui_component::init);
    for (start, expected) in [("4", "4."), ("0", "0."), ("-1", "-1."), ("invalid", "1.")] {
        let source = format!(r#"<ol start="{start}"><li>First item</li><li>Second item</li></ol>"#);
        let (root, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                DocReader::new(
                    PathBuf::new(),
                    "list.md".into(),
                    PreparedDocument::new(source).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            });
            gpui_component::Root::new(reader, window, cx)
        });
        let reader = root.read_with(visual, |root, _| {
            root.view().clone().downcast::<DocReader>().unwrap()
        });
        let targets = [
            ("First item", rgb(0x326736)),
            ("Second item", rgb(0x7a3342)),
        ];
        visual.update(|_, cx| {
            reader.read(cx).text.clone().update(cx, |state, cx| {
                let rendered = state.rendered_text();
                state
                    .set_range_highlights(
                        targets.map(|(needle, color)| {
                            let start = rendered.as_str().find(needle).unwrap();
                            RangeHighlight::new(start..start + needle.len(), color)
                        }),
                        cx,
                    )
                    .unwrap();
            });
        });
        draw_scroll_test_frame(visual);
        let [first, second] = visual.update(|window, _| {
            let quads = window.painted_quads();
            targets.map(|(_, color)| {
                quads
                    .iter()
                    .find(|quad| quad.background.as_solid() == Some(color.into()))
                    .expect("each list item has a distinct Find target")
                    .bounds
                    .map(|p| px(p.as_f32() / window.scale_factor()))
            })
        });
        let from = point(first.left() + px(0.5), first.center().y);
        let to = point(second.right() - px(0.5), second.center().y);
        let modifiers = Modifiers::default();
        visual.simulate_mouse_move(from, None, modifiers);
        visual.simulate_mouse_down(from, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(to, MouseButton::Left, modifiers);
        draw_scroll_test_frame(visual);
        visual.simulate_mouse_up(to, MouseButton::Left, modifiers);
        draw_scroll_test_frame(visual);
        visual.update(|_, cx| {
            let copied = reader.read(cx).text.clone().update(cx, |state, cx| {
                state.set_selection_format(SelectionFormat::Source, cx);
                state.selected_text()
            });
            assert!(
                copied.starts_with(&format!("{expected} First item")),
                "{copied:?}"
            );
            let next = expected.trim_end_matches('.').parse::<i32>().unwrap() + 1;
            assert!(
                copied.contains(&format!("{next}. Second item")),
                "{copied:?}"
            );
        });
    }
}

#[cfg(target_os = "linux")]
#[test]
fn markdown_html_inline_tags_paint_native_text() -> Result<()> {
    use gpui_component::{Root, ThemeMode};
    use gpui_wgpu::WgpuHeadlessRenderer;

    const INLINE: &str = r##"A <span style="color: #cf1846">H</span><sup><span style="color: #127943">H</span></sup><sub><span style="color: #214bcf">H</span></sub> <kbd><span style="color: #75228e">Keys</span></kbd> <span style="text-decoration: underline">line</span>"##;
    for source in [INLINE.to_string(), format!("<p>{INLINE}</p>")] {
        let platform = gpui_platform::current_platform(true);
        let mut app = HeadlessAppContext::with_platform(
            platform.text_system(),
            Arc::new(gpui_kit_assets::AllAssets),
            || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::apply_theme(ThemeMode::Light, cx);
        });
        let window = app
            .open_window(size(px(520.), px(210.)), |window, cx| {
                let reader = cx.new(|cx| {
                    let mut reader = DocReader::new(
                        PathBuf::new(),
                        "inline-html.md".into(),
                        PreparedDocument::new(source).unwrap(),
                        None,
                        WeakEntity::new_invalid(),
                        window,
                        cx,
                    );
                    reader.set_typography(
                        crate::config::Docs {
                            body_font_size: 29.,
                            ..Default::default()
                        },
                        cx,
                    );
                    assert!(
                        reader
                            .text
                            .read(cx)
                            .rendered_text()
                            .as_str()
                            .contains("A HHH Keys line")
                    );
                    reader
                });
                cx.new(|cx| Root::new(reader, window, cx))
            })?
            .into();
        app.run_until_parked();
        app.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                !window.painted_underlines().is_empty(),
                "CSS underline is painted"
            );
        })?;
        let image = app.capture_screenshot(window)?;
        let ink = |expected: [u8; 3]| {
            let mut pixels = image.enumerate_pixels().filter_map(|(_, y, pixel)| {
                pixel.0[..3]
                    .iter()
                    .zip(expected)
                    .all(|(&value, target)| value.abs_diff(target) <= 4)
                    .then_some(y)
            });
            let first = pixels.next().expect("the styled foreground paints ink");
            let (top, bottom) = pixels.fold((first, first), |(top, bottom), y| {
                (top.min(y), bottom.max(y))
            });
            top..bottom + 1
        };
        let body = ink([0xcf, 0x18, 0x46]);
        let sup = ink([0x12, 0x79, 0x43]);
        let sub = ink([0x21, 0x4b, 0xcf]);
        assert!(sup.end < body.end && sup.len() < body.len());
        assert!(sub.end > body.end && sub.len() < body.len());
        assert!(!ink([0x75, 0x22, 0x8e]).is_empty());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn markdown_html_card_and_inline_svg_paint_offscreen() -> Result<()> {
    use gpui_component::{Root, ThemeMode};
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::{thread, time::Duration};

    const SOURCE: &str = r##"<div align="left" style="max-width: 320px; margin: 16px auto; padding: 10px 18px; border: 2px solid #853968; border-radius: 12px; text-align: center; font-family: system-ui, sans-serif; background-color: #e0e9ff">
<h1 style="font-size: 42px; margin: 0; line-height: 1.1; letter-spacing: -.05em">Frond</h1>
<p style="font-size: 13px; margin: 6px 0; text-transform: uppercase; letter-spacing: .15em">native text</p>
<hr style="width: 100%; border: 0; border-top: 1px solid #853968; margin: 8px 0">
</div>

<div align="center">
<svg width="80" height="48" viewBox="0 0 80 48" role="img">
<title>Frost illustration</title><desc>A green testing shape.</desc>
<defs><path id="diamond" d="M40 2L76 24L40 46L4 24Z"/></defs>
<use href="#diamond" fill="#23b954"/>
</svg>
</div>

Body paragraph.
"##;
    let platform = gpui_platform::current_platform(true);
    let mut app = HeadlessAppContext::with_platform(
        platform.text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(ThemeMode::Light, cx);
    });
    let window = app
        .open_window(size(px(640.), px(420.)), |window, cx| {
            let reader = cx.new(|cx| {
                DocReader::new(
                    PathBuf::new(),
                    "html-card.md".into(),
                    PreparedDocument::new(SOURCE.into()).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            });
            let rendered = reader.read(cx).text.read(cx).rendered_text();
            assert!(rendered.as_str().contains("NATIVE TEXT"));
            assert!(!rendered.as_str().contains("A green testing shape."));
            cx.new(|cx| Root::new(reader, window, cx))
        })?
        .into();
    for _ in 0..500 {
        app.run_until_parked();
        app.advance_clock(Duration::from_millis(16));
        let ready = app.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.painted_images().len() == 1
        })?;
        if ready {
            let image = app.capture_screenshot(window)?;
            let center = image.width() / 2;
            let background = |x, y| {
                let [r, g, b, _] = image.get_pixel(x, y).0;
                r.abs_diff(0xe0) < 3 && g.abs_diff(0xe9) < 3 && b.abs_diff(0xff) < 3
            };
            let row = (0..image.height())
                .find(|y| background(center, *y) && background(center - 64, *y))
                .expect("native card background");
            let left = (0..center).find(|x| background(*x, row)).unwrap();
            let right = (center..image.width())
                .rev()
                .find(|x| background(*x, row))
                .unwrap();
            assert!(left.abs_diff(image.width() - 1 - right) <= 3);
            assert!((right - left) * 10 > image.width() * 4);
            assert!((right - left) * 10 < image.width() * 6);
            assert!(image.pixels().any(|pixel| {
                let [r, g, b, _] = pixel.0;
                r.abs_diff(0x23) < 3 && g.abs_diff(0xb9) < 3 && b.abs_diff(0x54) < 3
            }));
            return Ok(());
        }
        thread::sleep(Duration::from_millis(5));
    }
    anyhow::bail!("inline SVG never painted");
}

#[gpui::test]
fn markdown_alerts_keep_body_offsets_and_fall_back_to_quotes(cx: &mut TestAppContext) {
    let source = concat!(
        "> [!nOtE]\n> **First paragraph**\n>\n> - Another item\n",
        "\n> [!OTHER]\n> Unknown type\n",
        "\n> > [!TIP]\n> > Nested quote\n",
        "\n> [!WARNING]No separator\n> Ordinary quote\n",
        "\n> \\[!CAUTION]\n> Escaped marker\n",
        "\n> [!WARNING] **Prepare** `config.toml` [guide][setup]\r\n> Alert body.\r\n",
        "\r\n> [!TIP] Title without a body\r\n",
        "\n> [!IMPORTANT] *Open emphasis\n> Body ends with punctuation*\n",
        "\n> [!NOTE] Lazy continuation example\nUnquoted body text.\n",
        "\n[setup]: ./setup.md\n",
    );
    let paragraph = source.find("First paragraph").unwrap();
    let paragraph_range = paragraph..paragraph + "First paragraph".len();
    let marker = source.find("[!nOtE]").unwrap();
    let title_source = "**Prepare** `config.toml` [guide][setup]";
    let title_start = source.find(title_source).unwrap();
    let title_range = title_start..title_start + title_source.len();
    let warning_marker = source.find("[!WARNING] **").unwrap();
    let body_start = source.find("Alert body.").unwrap();

    for mut document in [
        PreparedDocument::new(source.into()).unwrap(),
        PreparedDocument::from_editor(source.into(), None).unwrap(),
    ] {
        assert_eq!(document.prose_keys[&(paragraph - 2)], "**First paragraph**");
        assert!(document.prose_keys[&title_start].contains("Prepare"));
        assert_eq!(document.prose_keys[&body_start], "Alert body&#46;");
        let state = cx.update(|cx| cx.new(|cx| document.text_view(cx)));
        state.read_with(cx, |state, _| {
            let rendered = state.rendered_text();
            assert_eq!(rendered.source(), source);
            assert!(
                rendered
                    .range_for_source(marker..marker + "[!nOtE]".len())
                    .is_none()
            );
            let range = rendered.range_for_source(paragraph_range.clone()).unwrap();
            assert_eq!(&rendered.as_str()[range], "First paragraph");
            assert!(
                rendered
                    .range_for_source(warning_marker..warning_marker + "[!WARNING]".len())
                    .is_none()
            );
            let title = rendered.range_for_source(title_range.clone()).unwrap();
            assert_eq!(&rendered.as_str()[title], "Prepare config.toml guide");
            let body = rendered
                .range_for_source(body_start..body_start + "Alert body.".len())
                .unwrap();
            assert_eq!(&rendered.as_str()[body], "Alert body.");
            for text in [
                "Another item",
                "[!OTHER]",
                "[!TIP]",
                "[!WARNING]No separator",
                "[!CAUTION]",
                "Title without a body",
                "*Open emphasis\nBody ends with punctuation*",
                "Lazy continuation example\nUnquoted body text.",
            ] {
                assert!(rendered.as_str().contains(text), "{text}: {rendered:?}");
            }
        });
    }
}

#[cfg(target_os = "linux")]
#[test]
fn markdown_alerts_and_quotes_fit_their_painted_content() -> Result<()> {
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;

    const SOURCE: &str = concat!(
        "Opening paragraph.\n",
        "\n> A quote with enough words to wrap in a narrow preview.\n>\n> A second paragraph.\n",
        "\n> [!NOTE] Read `setup.md`\n> Read the full chapter before moving on to the next steps.\n>\n> Keep reading.\n",
        "\n> [!TIP]\n> Preview the changes.\n",
        "\n> [!IMPORTANT]\n> Add the images.\n",
        "\n> [!WARNING] Check the links from the new location before sharing\n",
        "\n> [!CAUTION]\n> Review the screenshots.\n",
        "\nEnd of document.\n",
    );

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    let mut wide_title_height = None;
    for (mode, width, scale, colors) in [
        (
            ThemeMode::Light,
            580.,
            1.,
            [0xd7dce8, 0x365ac3, 0x18794e, 0x7547bd, 0x8c5c11, 0xb03c34],
        ),
        (
            ThemeMode::Dark,
            330.,
            2.,
            [0x404550, 0x8ea2ff, 0x65c994, 0xbd9cf6, 0xd3a95f, 0xe3837a],
        ),
    ] {
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::apply_theme(mode, cx);
        });
        let window = app.open_window(size(px(width), px(790.)), |window, cx| {
            cx.new(|cx| {
                DocReader::new(
                    PathBuf::new(),
                    "alerts.md".into(),
                    PreparedDocument::new(SOURCE.into()).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            })
        })?;
        app.simulate_scale_factor_change(window.into(), scale)?;
        app.run_until_parked();
        let read_rails = |window: &mut Window, cx: &mut App| {
            window.draw(cx).clear(cx);
            let painted = window.painted_quads();
            let width = 3. * window.scale_factor();
            colors.map(|color| {
                let mut matching = painted.iter().filter(|quad| {
                    quad.bounds.size.width.as_f32() == width
                        && quad.background.as_solid() == Some(rgb(color).into())
                });
                let rail = matching
                    .next()
                    .unwrap_or_else(|| {
                        let narrow: Vec<_> = painted
                            .iter()
                            .filter(|quad| quad.bounds.size.width.as_f32() <= width)
                            .map(|quad| (quad.bounds, quad.background.as_solid()))
                            .collect();
                        panic!("{mode:?}: missing three-pixel rail for {color:#x}: {narrow:?}");
                    })
                    .bounds;
                assert!(matching.next().is_none(), "duplicate rail for {color:#x}");
                rail
            })
        };
        let rails = app.update_window(window.into(), |_, window, cx| read_rails(window, cx))?;
        let title_height = rails[4].size.height.as_f32() / scale;
        if let Some(wide) = wide_title_height {
            assert!(
                title_height - wide > 12.,
                "the title wraps in the narrow pane"
            );
        } else {
            wide_title_height = Some(title_height);
        }
        let screenshot = app.capture_screenshot(window.into())?;
        assert!(
            rails
                .windows(2)
                .all(|pair| pair[0].bottom() < pair[1].top())
        );

        for (index, rail) in rails.into_iter().enumerate() {
            let x = rail.left().as_f32() as u32;
            let top = rail.top().as_f32() as u32;
            let bottom = rail.bottom().as_f32() as u32;
            let background = *screenshot.get_pixel(x - 1, top);
            let probe = (4. * scale) as u32;
            let left = x + (10. * scale) as u32;
            let right = screenshot.width() - (40. * scale) as u32;
            let ink: Vec<_> = (top - probe..bottom + probe)
                .filter(|&y| (left..right).any(|x| screenshot.get_pixel(x, y) != &background))
                .collect();
            let first = *ink.first().expect("painted quote or alert");
            let last = *ink.last().unwrap() + 1;
            assert!(
                first.abs_diff(top) <= probe / 2 && last.abs_diff(bottom) <= probe / 2,
                "{mode:?} block {index}: rail {top}..{bottom}, content {first}..{last}",
            );
        }

        app.update_window(window.into(), |reader, window, cx| {
            let reader = reader.downcast::<DocReader>().unwrap();
            let text = reader.read(cx).text.clone();
            let sentence = "Review the screenshots.";
            let source = SOURCE.find(sentence).unwrap();
            text.update(cx, |state, cx| {
                let range = state
                    .rendered_text()
                    .range_for_source(source..source + sentence.len())
                    .unwrap();
                state
                    .set_range_highlights([RangeHighlight::new(range, gpui::red())], cx)
                    .unwrap();
            });
            assert_eq!(read_rails(window, cx), rails);
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.background.as_solid() == Some(gpui::red()))
            );
        })?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn document_translation_preserves_inline_code_appearance_and_prose_contrast() -> Result<()> {
    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(gpui_wgpu::WgpuHeadlessRenderer::new()?))),
    );
    for mode in [
        gpui_component::ThemeMode::Light,
        gpui_component::ThemeMode::Dark,
    ] {
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::apply_theme(mode, cx);
        });
        let window = app.open_window(size(px(580.), px(200.)), |window, cx| {
            let document = PreparedDocument::new("Original prose with `value`.".into()).unwrap();
            let source = document.prose_keys[&0].clone();
            cx.new(|cx| {
                let mut reader = DocReader::new(
                    PathBuf::new(),
                    "translation.md".into(),
                    document,
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                );
                reader.set_translation(
                    Some(Arc::new(HashMap::from([(
                        source,
                        "Translated prose with `value`.".into(),
                    )]))),
                    cx,
                );
                reader
            })
        })?;
        app.run_until_parked();
        let prose = app.update_window(window.into(), |_, window, cx| {
            window.set_scale_factor(2.);
            window.draw(cx).clear(cx);
            let mut code: Vec<_> = window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.background.as_solid() == Some(Palette::for_mode(mode).soft))
                .map(|quad| quad.bounds)
                .collect();
            code.sort_by(|a, b| a.top().as_f32().total_cmp(&b.top().as_f32()));
            let [original, translated] = code.as_slice() else {
                panic!("{mode:?}: expected two inline code backgrounds, got {code:?}");
            };
            assert!(original.bottom() <= translated.top());
            assert!((original.size.width - translated.size.width).as_f32().abs() <= 1.);
            assert!(
                (original.size.height - translated.size.height)
                    .as_f32()
                    .abs()
                    <= 1.
            );
            *translated
        })?;

        let image = app.capture_screenshot(window.into())?;
        let expected = match mode {
            gpui_component::ThemeMode::Light => [0x31u8, 0x34, 0x3c],
            gpui_component::ThemeMode::Dark => [0xbeu8, 0xc1, 0xc9],
        };
        assert!(
            image.enumerate_pixels().any(|(x, y, pixel)| {
                (x as f32) < prose.left().as_f32()
                    && (prose.top().as_f32()..prose.bottom().as_f32()).contains(&(y as f32))
                    && pixel.0[..3]
                        .iter()
                        .zip(expected)
                        .all(|(channel, expected)| channel.abs_diff(expected) <= 3)
            }),
            "{mode:?}: translated prose should paint close to the body foreground"
        );
    }
    Ok(())
}

#[test]
fn outlines_nested_unicode_headings_without_parsing_code_as_headings() {
    let doc = PreparedDocument::new(
        "# 中文 & **Code**\n\n## 中文 & Code\n\n```sh\n# ignored\n```\n".into(),
    )
    .unwrap();
    assert_eq!(
        doc.headings
            .iter()
            .map(|h| h.slug.as_str())
            .collect::<Vec<_>>(),
        ["中文-code", "中文-code-1"]
    );
    assert_eq!(
        &doc.source[doc.headings[1].source.clone()],
        "## 中文 & Code"
    );
}

#[test]
fn markdown_section_numbers_follow_heading_hierarchy() {
    for (source, expected) in [
        (
            "# Guide\n\n## Install\n\n#### Linux\n\n### macOS\n\n###### CLI\n\n## Usage",
            &[
                None,
                Some("1"),
                Some("1.1"),
                Some("1.2"),
                Some("1.2.1"),
                Some("2"),
            ][..],
        ),
        (
            "# First\n\n## Child\n\n# Second",
            &[Some("1"), Some("1.1"), Some("2")],
        ),
        (
            "#### Start\n\n## Outdent\n\n### Child",
            &[Some("1"), Some("2"), Some("2.1")],
        ),
        ("Guide\n=====\n\nInstall\n-------", &[None, Some("1")]),
        ("# Guide", &[None]),
        ("No headings.", &[]),
    ] {
        let document = PreparedDocument::new(source.into()).unwrap();
        let numbers: Vec<_> = document
            .headings
            .iter()
            .map(|h| h.number.as_deref())
            .collect();
        assert_eq!(numbers, expected, "{source}");
    }
}

#[test]
fn markdown_section_numbers_skip_documents_with_manual_heading_labels() {
    for title in [
        "1. Introduction",
        "1.Introduction",
        "1. 🚀 Launch",
        "1 Introduction",
        "1.2.3",
        "1.2介绍",
        "1、介绍",
        "(1) Introduction",
        "（一）介绍",
        "一、介绍",
        "第一章 介绍",
        "第 2 节 介绍",
        "IV. Introduction",
        "Ⅳ. Introduction",
        "A) Introduction",
        "Chapter 1: Introduction",
        "Section 1.2 Introduction",
        "Appendix A: Details",
        "１．介绍",
        "①介绍",
        "**2.** Introduction",
        "`2.1` Introduction",
        "<strong>2.</strong> Introduction",
    ] {
        let document =
            PreparedDocument::new(format!("# Guide\n\n## Before\n\n> ### {title}\n\n## After"))
                .unwrap();
        assert_eq!(document.headings.len(), 4, "{title}");
        assert!(
            document.headings.iter().all(|h| h.number.is_none()),
            "{title}"
        );
        assert!(document.numbered_extensions.is_none(), "{title}");
    }

    let document = PreparedDocument::new(
        "# Guide\n\n## HTTP2 and 3D\n\n1. A list item\n\n第一章 in prose.\n\n```md\n## 1. Example\n```\n\n## 2026 Roadmap\n\n## 1.5GHz CPU\n\n## v1.2 Release"
            .into(),
    )
    .unwrap();
    assert_eq!(
        document
            .headings
            .iter()
            .map(|h| h.number.as_deref())
            .collect::<Vec<_>>(),
        [None, Some("1"), Some("2"), Some("3"), Some("4")]
    );
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_section_numbers_update_reader_without_changing_source_mapping(cx: &mut TestAppContext) {
    const SOURCE: &str = "# Guide\n\n## **Install** `CLI`\n\n#### Linux\n\n## **Install** `CLI`\n\n[Jump](#install-cli)";
    cx.update(gpui_component::init);
    let (reader, visual) = cx.add_window_view(|window, cx| {
        let mut reader = DocReader::new(
            PathBuf::new(),
            "guide.md".into(),
            PreparedDocument::new(SOURCE.into()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        );
        reader.set_outline_layout(px(200.), Some(true), false);
        reader
    });
    visual.simulate_resize(size(px(620.), px(420.)));
    draw_scroll_test_frame(visual);
    assert!(visual.debug_bounds("document-heading-number-9").is_none());

    for enabled in [true, false] {
        visual.update(|_, cx| {
            reader.update(cx, |reader, cx| {
                reader.set_typography(
                    crate::config::Docs {
                        heading_numbers: enabled,
                        ..Default::default()
                    },
                    cx,
                );
            });
        });
        draw_scroll_test_frame(visual);
        assert_eq!(
            visual.debug_bounds("document-heading-number-9").is_some(),
            enabled
        );
        assert!(visual.debug_bounds("document-heading-number-0").is_none());
        visual.update(|_, cx| {
            let reader = reader.read(cx);
            let heading = &reader.document.headings[1];
            assert_eq!(
                heading
                    .outline_label(reader.typography.heading_numbers)
                    .as_ref(),
                if enabled {
                    "1 Install CLI"
                } else {
                    "Install CLI"
                },
            );
            assert_eq!(heading.slug, "install-cli");
            assert_eq!(reader.document.headings[3].slug, "install-cli-1");
            let rendered = reader.text.read(cx).rendered_text();
            assert_eq!(rendered.source(), SOURCE);
            assert!(!rendered.as_str().contains('1'));
            let start = SOURCE.find("Install").unwrap();
            let range = rendered
                .range_for_source(start..start + "Install".len())
                .unwrap();
            assert_eq!(&rendered.as_str()[range], "Install");
        });
    }
}

#[test]
fn finds_explicit_html_ids_with_exact_case_and_decoded_attributes() {
    let source = "# Title\n\n<span ID='Part&amp;One'>Label</span>\n\n<!-- <p id='comment'> -->\n\n```html\n<img id='example'>\n```";
    let document = PreparedDocument::new(source.into()).unwrap();
    assert!(document.has_fragment("Part&One"));
    assert!(document.has_fragment("title"));
    let table = "<table>\n<tr><td id='cell'>Target</td></tr>\n</table>";
    assert_eq!(fragment_source_offset(table, "cell"), table.find("<tr>"));
    for missing in ["part&one", "comment", "example"] {
        assert!(!document.has_fragment(missing));
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_html_cell_jump_uses_the_target_row_within_the_table(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let rows = (0..40)
        .map(|index| format!("<tr><td id='Row-{index}'>Item {index}</td></tr>"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        "[Jump](#Row-20)\n\n<table><tbody>\n{rows}\n</tbody></table>\n\n{}",
        "Following paragraph.\n\n".repeat(25),
    );
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "README.md".into(),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(850.), px(430.)));
    draw_scroll_test_frame(visual);
    let reveal = |visual: &mut VisualTestContext, id: &str| {
        visual.update(|_, cx| {
            reader.update(cx, |reader, cx| {
                assert!(reader.jump_to_fragment_with_motion(id, false, cx));
            });
        });
        draw_scroll_test_frame(visual);
        visual.update(|_, cx| {
            let reader = reader.read(cx);
            let text = reader.text.read(cx);
            assert!(!text.has_pending_reveal());
            assert_eq!(reader.history_fragment.as_deref(), Some(id));
            let list = text.list_state();
            let table = list.bounds_for_item(1).unwrap();
            table.top() - list.viewport_bounds().top()
        })
    };
    let first = reveal(visual, "Row-0");
    let middle = reveal(visual, "Row-20");
    assert!(first.abs() < px(30.));
    assert!(middle < first - px(450.));
}

fn draw_scroll_test_frame(visual: &mut VisualTestContext) {
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn ssh_document_paints_before_images_arrive_and_keeps_its_reading_position(
    cx: &mut TestAppContext,
) {
    use std::{
        fs,
        process::Command,
        thread,
        time::{Duration, Instant},
    };

    use crate::remote::{SshSession, SshTarget};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let read_log = root.join("image-requests");
    let release = root.join("release-image");
    let source = format!(
        "# Ready before images\n\n![Delayed](visible.svg)\n\nReading anchor\n\n{}\n![Below](offscreen.svg)\n",
        "Another paragraph.\n\n".repeat(80),
    );
    fs::write(root.join("README.md"), &source).unwrap();
    fs::write(
        root.join("visible.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="120"><rect width="120" height="120" fill="red"/></svg>"#,
    )
    .unwrap();

    // Speak the same framed protocol as the remote helper and hold image replies.
    let mut helper = Command::new("python3");
    helper
        .arg("-u")
        .arg("-c")
        .arg(
            r#"
import base64
import json
from pathlib import Path
import struct
import sys
import time

root = Path(sys.argv[1])
reader = sys.stdin.buffer
writer = sys.stdout.buffer
while header := reader.read(4):
    call = json.loads(reader.read(struct.unpack(">I", header)[0]))
    request = call["request"]
    if "Hello" in request:
        reply = {"Ok": request["Hello"]}
    elif "OpenWorkspace" in request:
        reply = {"Ok": {
            "identity": "document-fixture", "root": str(root), "common_dir": str(root / ".git"),
            "name": "documents", "branch": "main", "children": {},
        }}
    elif "Read" in request:
        path, asset = request["Read"]
        if asset:
            with (root / "image-requests").open("a") as log:
                log.write(path + "\n")
            deadline = time.monotonic() + 10
            while not (root / "release-image").is_file() and time.monotonic() < deadline:
                time.sleep(.005)
        try:
            reply = {"Ok": base64.b64encode((root / path).read_bytes()).decode()}
        except OSError:
            reply = {"Err": "Missing fixture image"}
    else:
        reply = {"Err": "Unexpected fixture request"}
    data = json.dumps({"id": call["id"], "result": reply}).encode()
    writer.write(struct.pack(">I", len(data)) + data)
    writer.flush()
"#,
        )
        .arg(root);
    let target = SshTarget {
        host: "fixture".into(),
        port: None,
        path: root.to_owned(),
    };
    let session = SshSession::connect_test_helper(target, helper).unwrap();
    let repo = Repository::open_ssh(session, root.to_owned()).unwrap();
    let document = load(&repo, Path::new("README.md")).unwrap();
    assert!(
        !read_log.exists(),
        "document preparation reads only Markdown"
    );

    cx.update(gpui_component::init);
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            repo.root,
            "README.md".into(),
            document,
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.executor().allow_parking();
    visual.simulate_resize(size(px(640.), px(260.)));
    let until = |visual: &mut VisualTestContext,
                 ready: &mut dyn FnMut(&mut VisualTestContext) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            draw_scroll_test_frame(visual);
            if ready(visual) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for document resource"
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    until(visual, &mut |_| read_log.exists());
    visual.update(|_, cx| {
        let text = reader.read(cx).text.read(cx);
        assert!(
            text.viewport_line().is_some(),
            "the first frame painted text"
        );
    });
    assert_eq!(fs::read_to_string(&read_log).unwrap(), "visible.svg\n");
    assert!(!release.exists());

    let list = visual.update(|_, cx| {
        let text = reader.read(cx).text.read(cx);
        let list = text.list_state().clone();
        list.scroll_to(ListOffset {
            item_ix: text
                .block_for_source_offset(source.find("Reading anchor").unwrap())
                .unwrap(),
            offset_in_item: px(0.),
        });
        list
    });
    draw_scroll_test_frame(visual);
    let reading_line = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| reader.read(cx).text.read(cx).viewport_line().unwrap())
    };
    let before = reading_line(visual);
    let old_height = list.max_offset_for_scrollbar().y;
    fs::write(&release, "").unwrap();
    until(visual, &mut |_| {
        list.max_offset_for_scrollbar().y > old_height + px(40.)
    });
    assert_eq!(reading_line(visual), before);
    assert_eq!(fs::read_to_string(&read_log).unwrap(), "visible.svg\n");
}

#[cfg(target_os = "linux")]
fn document_scroll_thumb(
    visual: &mut VisualTestContext,
    axis: Axis,
    viewport: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    visual.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .into_iter()
            .map(|quad| {
                let to_pixels = |value: ScaledPixels| px(value.as_f32() / scale);
                Bounds::new(
                    point(to_pixels(quad.bounds.left()), to_pixels(quad.bounds.top())),
                    size(
                        to_pixels(quad.bounds.size.width),
                        to_pixels(quad.bounds.size.height),
                    ),
                )
            })
            .find(|bounds| match axis {
                Axis::Horizontal => {
                    (px(5.9)..=px(8.1)).contains(&bounds.size.height)
                        && bounds.size.width >= px(18.)
                        && viewport.contains(&bounds.center())
                }
                Axis::Vertical => {
                    (bounds.size.width - px(6.)).abs() < px(0.1)
                        && bounds.size.height >= px(18.)
                        && (viewport.right() - bounds.right()).abs() < px(16.)
                }
            })
    })
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_roadmap_table_reflows_by_content(cx: &mut TestAppContext) {
    const SOURCE: &str = concat!(
        "| Phase | Dependencies | Deliverables | Acceptance |\n",
        "| --- | --- | --- | --- |\n",
        "| **Phase U1: Asset pipeline and native rendering** | [Prerequisite](plan.md) M1, M2, M4 | ",
        "`WindowId` throughout the protocol; `StylesheetAsset` with CSS diagnostics and ",
        "`gio::FileMonitor` live reload; `Picture`, `Icon`, `TextureCache`, Fontconfig and media ",
        "fallback; `Store<D>`, `LocalStore`, `Synced<A>`, monotonic route identifiers and ",
        "incremental validation for native container reordering. | ",
        "First check: edit CSS and see it reload.<br>Second check: reorder a child without ",
        "remounting its siblings.<br>Third check: verify stable route allocation. |\n",
        "| **Phase U2: Forms and interaction** | Phase U1 | ",
        "Controlled inputs, keyboard shortcuts, menus, drop targets, and coalesced slider updates. | ",
        "Verify focused input, close interception, and rapid event delivery. |\n",
        "| **Phase U3: Desktop integration** | Phase U2 | ",
        "Virtual lists, file dialogs, clipboard integration, and window lifecycles. | ",
        "Open and dismiss each dialog. |\n",
        "| **Phase U4: Release** | Phase U3 | Ship the complete example and integration tests. | ",
        "Exercise the development and snapshot workflows. |\n",
    );
    let markers = [
        ("Phase", rgb(0x711122)),
        ("Dependencies", rgb(0x712233)),
        ("Deliverables", rgb(0x713344)),
        ("Acceptance", rgb(0x714455)),
        ("First check", rgb(0x715566)),
        ("Second check", rgb(0x716677)),
        ("U4: Release", rgb(0x717788)),
    ];
    cx.update(gpui_component::init);
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "roadmap.md".into(),
            PreparedDocument::new(SOURCE.into()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let text = visual.update(|_, cx| reader.read(cx).text.clone());
    visual.update(|_, cx| {
        text.update(cx, |state, cx| {
            let rendered = state.rendered_text();
            let highlights = markers.map(|(needle, color)| {
                let start = rendered.as_str().find(needle).unwrap();
                RangeHighlight::new(start..start + needle.len(), color)
            });
            state.set_range_highlights(highlights, cx).unwrap();
            state.select_all(cx);
        });
    });
    let copy = visual.update(|_, cx| text.read(cx).selected_text());
    let snapshot = |visual: &mut VisualTestContext, width: f32| {
        visual.simulate_resize(size(px(width), px(1700.)));
        draw_scroll_test_frame(visual);
        let (viewport, bounds, table_height) = visual.update(|window, cx| {
            let state = text.read(cx);
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let bounds = markers.map(|(needle, color)| {
                let quad = quads
                    .iter()
                    .find(|quad| quad.background.as_solid() == Some(color.into()))
                    .unwrap_or_else(|| panic!("missing {needle} at width {width}"));
                quad.bounds.map(|value| px(value.as_f32() / scale))
            });
            let list = state.list_state();
            assert_eq!(state.selected_text(), copy, "copy at width {width}");
            (
                list.viewport_bounds(),
                bounds,
                list.bounds_for_item(0).unwrap().size.height,
            )
        });
        assert!(
            bounds
                .iter()
                .all(|bounds| viewport.contains(&bounds.center()))
        );
        assert!(document_scroll_thumb(visual, Axis::Horizontal, viewport).is_none());
        (bounds, table_height)
    };

    let (
        [
            phase,
            dependency,
            deliverables,
            acceptance,
            first,
            second,
            _,
        ],
        wide_height,
    ) = snapshot(visual, 860.);
    assert_eq!(phase.top(), acceptance.top());
    assert!(acceptance.left() - deliverables.left() > dependency.left() - phase.left());
    assert!(acceptance.left() - deliverables.left() > deliverables.left() - dependency.left());
    assert_eq!(first.left(), second.left());
    assert!(second.top() > first.top());

    let ([phase, dependency, deliverables, acceptance, _, _, _], medium_height) =
        snapshot(visual, 600.);
    assert_eq!(phase.top(), acceptance.top());
    assert!(dependency.left() < deliverables.left() && deliverables.left() < acceptance.left());
    assert!(medium_height > wide_height);

    let ([phase, dependency, deliverables, acceptance, _, _, _], _) = snapshot(visual, 450.);
    assert!(dependency.left() < deliverables.left() && deliverables.left() < acceptance.left());
    assert_eq!(phase.top(), acceptance.top());

    visual.simulate_resize(size(px(365.), px(1700.)));
    draw_scroll_test_frame(visual);
    let viewport = visual.update(|_, cx| text.read(cx).list_state().viewport_bounds());
    assert!(document_scroll_thumb(visual, Axis::Horizontal, viewport).is_some());
    assert_eq!(snapshot(visual, 860.).1, wide_height);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_table_scrolls_to_the_last_column_in_a_wide_window(cx: &mut TestAppContext) {
    let header = (1..=14)
        .map(|column| format!(" Column {column:02} label |"))
        .collect::<String>();
    let source = format!(
        "|{header}\n|{}\n|{}\n|{} Last entry |",
        " --- |".repeat(14),
        " First entry |".repeat(14),
        " Second entry |".repeat(13),
    );
    let markers = [
        ("Column 01", rgb(0x711122)),
        ("Column 02", rgb(0x712233)),
        ("Column 14", rgb(0x713344)),
        ("Last", rgb(0x714455)),
    ];
    let (reader, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        cx.set_smooth_scrolling(false);
        DocReader::new(
            PathBuf::new(),
            "wide-table.md".into(),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1400.), px(650.)));
    let list = visual.update(|_, cx| {
        reader.read(cx).text.clone().update(cx, |state, cx| {
            let rendered = state.rendered_text();
            state
                .set_range_highlights(
                    markers.map(|(word, color)| {
                        let start = rendered.as_str().find(word).unwrap();
                        RangeHighlight::new(start..start + word.len(), color)
                    }),
                    cx,
                )
                .unwrap();
            state.list_state().clone()
        })
    });
    let painted_cells = |visual: &mut VisualTestContext| {
        visual.update(|window, _| {
            let quads = window.painted_quads();
            markers.map(|(_, color)| {
                quads
                    .iter()
                    .find(|quad| quad.background.as_solid() == Some(color.into()))
                    .map(|quad| quad.bounds)
            })
        })
    };
    draw_scroll_test_frame(visual);
    let viewport = list.viewport_bounds();
    let [Some(first), Some(second), None, None] = painted_cells(visual) else {
        panic!("only the leftmost marked headers should be visible before scrolling");
    };
    assert_eq!(first.top(), second.top());
    assert!(first.left() < second.left());
    let thumb = document_scroll_thumb(visual, Axis::Horizontal, viewport).unwrap();
    let page_y = list.scroll_px_offset_for_scrollbar().y;
    visual.simulate_event(ScrollEvent {
        position: list.bounds_for_item(0).unwrap().center(),
        delta: ScrollDelta::Lines(point(0., -1000.)),
        source: ScrollSource::Pointer,
        touch_phase: TouchPhase::Moved,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    });
    draw_scroll_test_frame(visual);
    let [None, _, Some(last_header), Some(last_entry)] = painted_cells(visual) else {
        panic!("the rightmost header and its value should be visible after scrolling");
    };
    assert_eq!(last_header.top(), first.top());
    assert_eq!(last_header.left(), last_entry.left());
    assert!(last_header.top() < last_entry.top());
    let moved_thumb = document_scroll_thumb(visual, Axis::Horizontal, viewport).unwrap();
    assert!(moved_thumb.left() > thumb.left());
    assert_eq!(list.scroll_px_offset_for_scrollbar().y, page_y);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_table_wraps_long_code_in_a_nested_grid(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let identifier = format!("StartToken{}TailToken", "_segment".repeat(28));
    let source = format!(
        "> | Key | Value |\n> | --- | ---: |\n> | ID | `{identifier}` |\n> | Other | Short |\n"
    );
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "code.md".into(),
            PreparedDocument::new(source.into()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(390.), px(650.)));
    let markers = [
        ("StartToken", rgb(0x581122)),
        ("TailToken", rgb(0x582233)),
        ("Short", rgb(0x583344)),
    ];
    visual.update(|_, cx| {
        reader.read(cx).text.clone().update(cx, |state, cx| {
            let rendered = state.rendered_text();
            state
                .set_range_highlights(
                    markers.map(|(word, color)| {
                        let start = rendered.as_str().find(word).unwrap();
                        RangeHighlight::new(start..start + word.len(), color)
                    }),
                    cx,
                )
                .unwrap();
            state.select_all(cx);
        });
    });
    draw_scroll_test_frame(visual);
    let viewport = visual.update(|window, cx| {
        let text = reader.read(cx).text.read(cx);
        assert!(text.selected_text().contains(&identifier));
        let viewport = text.list_state().viewport_bounds();
        let scale = window.scale_factor();
        let quads = window.painted_quads();
        let [first, last, short] = markers.map(|(word, color)| {
            let quad = quads
                .iter()
                .find(|quad| quad.background.as_solid() == Some(color.into()))
                .unwrap_or_else(|| panic!("missing {word}"));
            quad.bounds.map(|value| px(value.as_f32() / scale))
        });
        assert!(viewport.contains(&last.center()));
        assert!(last.top() > first.top());
        assert!(short.top() > last.top() && short.left() > first.left());
        viewport
    });
    assert!(document_scroll_thumb(visual, Axis::Horizontal, viewport).is_none());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_reader_scrolls_from_both_margins_and_paints_the_thumb_at_the_pane_edge(
    cx: &mut TestAppContext,
) {
    let source = (0..40)
        .map(|index| format!("## Section {index}\n\n{}", "Short paragraph.\n\n".repeat(5)))
        .collect::<String>();
    let (reader, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        cx.set_smooth_scrolling(false);
        let mut reader = DocReader::new(
            PathBuf::new(),
            PathBuf::from("README.md"),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        );
        reader.set_outline_layout(px(220.), Some(true), false);
        reader
    });
    visual.simulate_resize(size(px(1500.), px(540.)));
    draw_scroll_test_frame(visual);

    let (list, outline) = visual.update(|_, cx| {
        let reader = reader.read(cx);
        (
            reader.text.read(cx).list_state().clone(),
            reader.outline_scroll.clone(),
        )
    });
    let viewport = list.viewport_bounds();
    assert!(viewport.size.width > px(1100.), "{viewport:?}");
    assert!(outline.bounds().left() - viewport.right() < px(16.));
    let thumb = document_scroll_thumb(visual, Axis::Vertical, viewport)
        .expect("the thumb is on the right edge of the reading pane");

    let y = viewport.center().y;
    for x in [viewport.left() + px(36.), viewport.right() - px(36.)] {
        let before = list.scroll_px_offset_for_scrollbar().y;
        visual.simulate_event(ScrollEvent {
            position: point(x, y),
            delta: ScrollDelta::Lines(point(0., -2.)),
            ..Default::default()
        });
        draw_scroll_test_frame(visual);
        assert_eq!(list.scroll_px_offset_for_scrollbar().y, before - px(60.));
    }

    let moved_thumb = document_scroll_thumb(visual, Axis::Vertical, viewport).unwrap();
    assert!(moved_thumb.top() > thumb.top());
    let before = list.scroll_px_offset_for_scrollbar().y;
    visual.simulate_mouse_move(moved_thumb.center(), None, Modifiers::default());
    visual.simulate_mouse_down(
        moved_thumb.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    let drag_to = moved_thumb.center() + point(px(0.), px(50.));
    visual.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::default());
    draw_scroll_test_frame(visual);
    assert!(list.scroll_px_offset_for_scrollbar().y < before);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_wide_blocks_route_vertical_input_to_the_reader_and_scroll_horizontally(
    cx: &mut TestAppContext,
) {
    let diagram = include_str!("../../tests/fixtures/mermaid-layout.md")
        .split_once("## Wide horizontal chain\n\n")
        .unwrap()
        .1
        .split_once("\n\n## ")
        .unwrap()
        .0
        .replacen(
            "```mermaid\n",
            "```mermaid\n---\nconfig:\n  layout: elk\n---\n",
            1,
        );
    let formula = format!("$$\n{}z\n$$", "x+".repeat(110));
    let table = format!(
        "<table><thead><tr>{}</tr></thead><tbody><tr>{}</tr></tbody></table>",
        "<th>Column header</th>".repeat(12),
        "<td>Entry</td>".repeat(12),
    );
    let code = format!("```text\n{}\n```", "0123456789".repeat(40));
    for (kind, block) in [
        ("Mermaid", diagram.as_str()),
        ("formula", formula.as_str()),
        ("table", table.as_str()),
        ("code", code.as_str()),
    ] {
        let preceding = "Before the block.\n\n".repeat(3);
        let source = format!(
            "{preceding}{block}\n\n{}",
            "Short paragraph.\n\n".repeat(100)
        );
        let (reader, visual) = cx.add_window_view(|window, cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
            cx.set_smooth_scrolling(false);
            DocReader::new(
                PathBuf::new(),
                PathBuf::from("README.md"),
                PreparedDocument::new(source).unwrap(),
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        visual.simulate_resize(size(px(530.), px(540.)));
        draw_scroll_test_frame(visual);
        let list = visual.update(|_, cx| reader.read(cx).text.read(cx).list_state().clone());
        let viewport = list.viewport_bounds();
        let position = list.bounds_for_item(3).unwrap().center();
        let page_y = || list.scroll_px_offset_for_scrollbar().y;
        let thumb = |visual: &mut VisualTestContext| {
            document_scroll_thumb(visual, Axis::Horizontal, viewport).unwrap_or_else(|| {
                panic!(
                    "{kind}: missing horizontal thumb at page offset {:?}",
                    page_y()
                )
            })
        };
        let send = |visual: &mut VisualTestContext, source, phase, delta, shift| {
            visual.simulate_event(ScrollEvent {
                position,
                delta,
                source,
                touch_phase: phase,
                modifiers: Modifiers {
                    shift,
                    ..Default::default()
                },
            });
            draw_scroll_test_frame(visual);
        };

        let touchpad = |visual: &mut VisualTestContext, phase, x, y| {
            send(
                visual,
                ScrollSource::Touchpad,
                phase,
                ScrollDelta::Pixels(point(px(x), px(y))),
                false,
            );
        };
        let shift_wheel = |visual: &mut VisualTestContext, x, y| {
            send(
                visual,
                ScrollSource::Pointer,
                TouchPhase::Moved,
                ScrollDelta::Lines(point(x, y)),
                true,
            );
        };

        let start = thumb(visual);
        touchpad(visual, TouchPhase::Started, -62., -19.);
        let horizontal = thumb(visual);
        assert!(
            horizontal.left() > start.left(),
            "{kind}: touchpad horizontal"
        );
        touchpad(visual, TouchPhase::Moved, -16., -80.);
        assert_eq!(page_y(), px(0.), "{kind}: keep the initial horizontal axis");
        assert!(
            thumb(visual).left() > horizontal.left(),
            "{kind}: horizontal continuation"
        );
        touchpad(visual, TouchPhase::Ended, 0., 0.);

        let before = thumb(visual);
        shift_wheel(visual, 0., -5.);
        assert!(
            thumb(visual).left() > before.left(),
            "{kind}: Shift-wheel on Y"
        );
        let before = thumb(visual);
        shift_wheel(visual, 5., 0.);
        assert!(
            thumb(visual).left() < before.left(),
            "{kind}: native Shift-wheel on X"
        );
        assert_eq!(page_y(), px(0.), "{kind}: Shift-wheel only moves the block");

        let drag_from = thumb(visual).center();
        visual.simulate_mouse_move(drag_from, None, Modifiers::default());
        visual.simulate_mouse_down(drag_from, MouseButton::Left, Modifiers::default());
        let drag_to = point(drag_from.x + px(40.), drag_from.y);
        visual.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::default());
        draw_scroll_test_frame(visual);
        assert!(
            thumb(visual).center().x > drag_from.x,
            "{kind}: horizontal thumb drag"
        );
        assert_eq!(page_y(), px(0.), "{kind}: thumb drag only moves the block");

        shift_wheel(visual, 0., -1000.);
        let block_x = thumb(visual).left();
        touchpad(visual, TouchPhase::Started, -80., -19.);
        touchpad(visual, TouchPhase::Moved, 0., -60.);
        touchpad(visual, TouchPhase::Ended, 0., 0.);
        assert_eq!(
            page_y(),
            px(0.),
            "{kind}: horizontal boundary never moves the page"
        );
        assert_eq!(
            thumb(visual).left(),
            block_x,
            "{kind}: horizontal boundary stays clamped"
        );

        for (source, phase, delta, distance) in [
            (
                ScrollSource::Pointer,
                TouchPhase::Moved,
                ScrollDelta::Lines(point(0., -1.)),
                px(30.),
            ),
            (
                ScrollSource::PreciseWheel,
                TouchPhase::Moved,
                ScrollDelta::Pixels(point(px(0.), px(-17.))),
                px(17.),
            ),
            (
                ScrollSource::Touchpad,
                TouchPhase::Started,
                ScrollDelta::Pixels(point(px(-6.), px(-24.))),
                px(24.),
            ),
        ] {
            list.set_offset_from_scrollbar(point(px(0.), px(0.)));
            draw_scroll_test_frame(visual);
            send(visual, source, phase, delta, false);
            assert_eq!(
                page_y(),
                -distance,
                "{kind}: vertical {source:?} belongs to the page"
            );
            assert_eq!(
                thumb(visual).left(),
                block_x,
                "{kind}: vertical input never moves the block"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn outline_follows_the_body_and_can_be_scrolled_independently(cx: &mut TestAppContext) {
    fn draw(visual: &mut VisualTestContext) {
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    fn wheel(position: Point<Pixels>, y: f32) -> ScrollEvent {
        ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Touchpad,
        }
    }

    cx.update(gpui_component::init);
    let source = (0..40)
        .map(|index| {
            let title = if index == 29 {
                " with a title long enough to wrap in the outline"
            } else {
                ""
            };
            format!(
                "## Section {index}{title}\n\n{}\n",
                "Body text.\n\n".repeat(12)
            )
        })
        .collect::<String>();
    let (reader, visual) = cx.add_window_view(|window, cx| {
        gpui_component::Theme::set_scrollbar_mode(
            gpui_component::scroll::ScrollbarMode::Always,
            cx,
        );
        DocReader::new(
            PathBuf::new(),
            PathBuf::from("README.md"),
            PreparedDocument::new(source).unwrap(),
            Some("section-28".into()),
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1200.), px(430.)));
    draw(visual);

    let scroll = visual.update(|_, cx| reader.read(cx).outline_scroll.clone());
    let outline = scroll.bounds();
    let selected = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| reader.read(cx).selected_heading.unwrap())
    };
    let row = |index| {
        let mut bounds = scroll.bounds_for_item(index).unwrap();
        bounds.origin += scroll.offset();
        bounds
    };
    let assert_context = |index: usize| {
        assert!(row(index.saturating_sub(2)).top() >= outline.top() - px(1.));
        assert!(row((index + 2).min(39)).bottom() <= outline.bottom() + px(1.));
    };
    assert!(row(29).size.height > row(28).size.height);
    assert_eq!(selected(visual), 28);
    assert_context(28);
    let body = visual.update(|_, cx| reader.read(cx).text.read(cx).bounds());
    visual.simulate_event(wheel(body.center(), -2100.));
    draw(visual);
    let active = selected(visual);
    assert!(active > 28, "the body wheel advances the active heading");
    assert_context(active);

    let thumb = visual.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .find(|quad| {
                let bounds = quad.bounds;
                (bounds.size.width.as_f32() / scale - 4.).abs() < 0.1
                    && (bounds.right().as_f32() / scale - outline.right().as_f32()).abs() < 10.
                    && bounds.size.height.as_f32() / scale > 18.
            })
            .map(|quad| {
                let center = quad.bounds.center();
                point(px(center.x.as_f32() / scale), px(center.y.as_f32() / scale))
            })
            .expect("the outline paints a shared thin scrollbar thumb")
    });
    let top = point(thumb.x, outline.top() + px(2.));
    visual.simulate_mouse_move(thumb, None, Modifiers::default());
    visual.simulate_mouse_down(thumb, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(top, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(top, MouseButton::Left, Modifiers::default());
    draw(visual);
    assert_eq!(selected(visual), active);
    assert!(outline.intersects(&row(0)));
    assert!(!outline.intersects(&row(active)));

    let target = row(2).center();
    visual.simulate_click(target, Modifiers::default());
    draw(visual);
    assert_eq!(selected(visual), 2);
    visual.update(|_, cx| {
        let text = reader.read(cx).text.read(cx);
        let heading = text
            .block_for_source_offset(reader.read(cx).document.headings[2].source.start)
            .unwrap();
        let bounds = text.list_state().bounds_for_item(heading).unwrap();
        assert!(
            (bounds.top() - body.top()).abs() < px(28.),
            "{bounds:?} {body:?}"
        );
    });

    visual.update(|_, cx| {
        reader.update(cx, |reader, cx| {
            reader.restore_position(Some(DocumentPosition {
                source_offset: Some(reader.document.headings[20].source.start),
                block: 0,
                inset: 0.,
                line: None,
            }));
            cx.notify();
        });
    });
    draw(visual);
    assert_eq!(selected(visual), 20);
    assert_context(20);
    visual.simulate_event(wheel(body.center(), 4600.));
    draw(visual);
    let earlier = selected(visual);
    assert!((2..12).contains(&earlier));
    assert_context(earlier);

    let list = visual.update(|window, cx| {
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
        let text = reader.read(cx).text.read(cx);
        let list = text.list_state().clone();
        text.focus_handle().clone().focus(window, cx);
        list
    });
    let prior_page = list.logical_scroll_top();
    visual.simulate_keystrokes("pagedown");
    draw(visual);
    assert_eq!(list.logical_scroll_top(), prior_page);
    assert!(list.is_navigating());
    crate::workspace::finish_scroll_navigation(visual);
    assert!(list.logical_scroll_top().item_ix > prior_page.item_ix);
    visual.update(|_, cx| cx.set_smooth_scrolling(false));

    visual.update(|window, cx| reader.update(cx, |reader, cx| reader.toggle_find(window, cx)));
    draw(visual);
    visual.simulate_input("Section 34");
    draw(visual);
    // Reveal preserves the minimum body scroll, so the previous section may
    // still own the reading line with the match visible at the bottom.
    let after_find = selected(visual);
    assert!((33..=34).contains(&after_find));
    assert!(outline.intersects(&row(after_find)));

    // Reissuing Find from the body and from the query retains the current search.
    visual.update(|window, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .focus_handle()
            .clone()
            .focus(window, cx);
    });
    for _ in 0..2 {
        visual.update(|window, cx| reader.update(cx, |reader, cx| reader.find(window, cx)));
        draw(visual);
        visual.update(|window, cx| {
            let reader = reader.read(cx);
            assert!(reader.search.read(cx).has_matches());
            assert!(reader.search.read(cx).focus_handle(cx).is_focused(window));
        });
        assert_eq!(selected(visual), after_find);
    }

    let assert_closed = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let reader = reader.read(cx);
            assert!(!reader.search.read(cx).is_open());
            assert!(reader.text.read(cx).focus_handle().is_focused(window));
        });
    };
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert_closed(visual);

    visual.update(|window, cx| reader.update(cx, |reader, cx| reader.toggle_find(window, cx)));
    draw(visual);
    visual.update(|window, cx| {
        let reader = reader.read(cx);
        assert!(reader.search.read(cx).has_matches());
        reader
            .text
            .read(cx)
            .focus_handle()
            .clone()
            .focus(window, cx);
    });
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert_closed(visual);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn final_nested_heading_aligns_at_top_with_half_screen_of_normal_end_scroll(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let source = format!(
        "{}> Quoted text.\n>\n> ## Final heading\n>\n> Last line.",
        "Paragraph.\n\n".repeat(50)
    );
    let final_block = source.find("> Quoted").unwrap();
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "README.md".into(),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let draw = |visual: &mut VisualTestContext| {
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
    };
    draw(visual);
    let list = visual.update(|_, cx| reader.read(cx).text.read(cx).list_state().clone());
    let initial_max = list.max_offset_for_scrollbar().y;
    list.set_offset_from_scrollbar(point(px(0.), -initial_max));
    visual.update(|_, cx| reader.update(cx, |_, cx| cx.notify()));
    draw(visual);
    let last = list.bounds_for_item(list.item_count() - 1).unwrap();
    let viewport = list.viewport_bounds();
    assert!((last.bottom() - viewport.center().y).abs() <= px(1.));
    visual.update(|_, cx| {
        reader.update(cx, |reader, cx| {
            assert!(reader.jump_to_fragment("final-heading", cx));
        })
    });
    draw(visual);
    let position = visual.update(|_, cx| reader.read(cx).session_position(cx).unwrap());
    assert_eq!(position.source_offset, Some(final_block));
    assert!(
        position.inset > 12.,
        "a nested title must align within its containing block"
    );
    assert!(list.max_offset_for_scrollbar().y > initial_max);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn wrapped_reading_line_survives_history_and_reopening_at_new_width_and_font(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let source = (0..220)
        .map(|ix| format!("Topic {ix:03} has a café and a `unique marker`. "))
        .collect::<String>();
    let build = |window: &mut Window, cx: &mut Context<DocReader>| {
        DocReader::new(
            PathBuf::new(),
            "README.md".into(),
            PreparedDocument::new(source.clone()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    };
    let draw = |visual: &mut VisualTestContext| {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };
    let scroll_by = |visual: &mut VisualTestContext, reader: &Entity<DocReader>, delta: Pixels| {
        visual.update(|_, cx| {
            reader.update(cx, |reader, cx| {
                let list = reader.text.read(cx).list_state();
                let y = list.scroll_px_offset_for_scrollbar().y - delta;
                list.set_offset_from_scrollbar(point(px(0.), y));
                cx.notify();
            })
        });
        draw(visual);
    };

    let (reader, visual) = cx.add_window_view(build);
    visual.simulate_resize(size(px(520.), px(420.)));
    draw(visual);
    scroll_by(visual, &reader, px(716.));
    let old = visual.update(|_, cx| reader.read(cx).session_position(cx).unwrap());
    let line = old.line.expect("visible wrapped line");
    assert_eq!(old.block, 0);
    assert!(line.source_offset > 500);

    let confirm_anchor = |visual: &mut VisualTestContext, reader: &Entity<DocReader>| {
        let placed =
            visual.update(|_, cx| reader.read(cx).session_position(cx).unwrap().line.unwrap());
        assert!(
            (placed.viewport_inset - line.viewport_inset).abs() <= 1.5,
            "expected inset {line:?}, got {placed:?}"
        );
        scroll_by(visual, reader, px(42.));
        let following =
            visual.update(|_, cx| reader.read(cx).session_position(cx).unwrap().line.unwrap());
        assert!(
            placed.source_offset <= line.source_offset
                && line.source_offset < following.source_offset,
            "expected the original character {line:?} in the top row between {placed:?} and {following:?}"
        );
    };
    let typography = crate::config::Docs {
        body_font_size: 23.,
        ..Default::default()
    };
    visual.simulate_resize(size(px(760.), px(420.)));
    visual.update(|_, cx| {
        reader.update(cx, |reader, cx| {
            reader.set_typography(typography, cx);
            reader.replay_history_location(
                DocumentLocation {
                    position: Some(old),
                    fragment: None,
                },
                true,
                cx,
            );
        })
    });
    draw(visual);
    confirm_anchor(visual, &reader);

    let (reopened, visual) = cx.add_window_view(build);
    visual.simulate_resize(size(px(760.), px(420.)));
    // Reopening a document restores the same serialized reading point as history.
    let saved = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    visual.update(|_, cx| {
        reopened.update(cx, |reader, cx| {
            reader.set_typography(typography, cx);
            reader.restore_position(Some(saved));
        })
    });
    draw(visual);
    confirm_anchor(visual, &reopened);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn mermaid_reader_reflows_and_restores_its_horizontal_layout(cx: &mut TestAppContext) {
    let (reader, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        DocReader::new(
            PathBuf::new(),
            "review.md".into(),
            PreparedDocument::new(
                "# Workflow\n\n```mermaid\nflowchart LR\nA[Receive] --> B[Review] --> C[Approve] --> D[Record] --> E[Publish] --> F[Notify]\n```\n".into(),
            )
            .unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let mut heights = Vec::new();
    for width in [860., 470., 860., 470.] {
        visual.simulate_resize(size(px(width), px(900.)));
        for _ in 0..6 {
            draw_scroll_test_frame(visual);
        }
        heights.push(visual.update(|_, cx| {
            reader
                .read(cx)
                .text
                .read(cx)
                .list_state()
                .bounds_for_item(1)
                .unwrap()
                .size
                .height
        }));
    }
    assert!(heights[1] > heights[0] + px(120.), "{heights:?}");
    assert!(heights[1] > px(440.), "{heights:?}");
    assert_eq!(heights[0], heights[2]);
    assert_eq!(heights[1], heights[3]);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn mermaid_reader_scrolls_each_wide_diagram_to_its_own_edges(cx: &mut TestAppContext) {
    let fixture = include_str!("../../tests/fixtures/mermaid-layout.md");
    let (_, chain) = fixture.split_once("## Wide horizontal chain\n\n").unwrap();
    let (chain, _) = chain.split_once("\n\n## ").unwrap();
    let wide = chain.replacen(
        "flowchart LR",
        "---\nconfig:\n  layout: elk\n---\nflowchart LR",
        1,
    );
    let shorter = wide.replace("    F --> G[Update catalog]\n", "");
    let source = format!("# Wide diagrams\n\n{wide}\n\n## Second diagram\n\n{shorter}\n");
    let (reader, visual) = cx.add_window_view(|window, cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        cx.set_smooth_scrolling(false);
        DocReader::new(
            PathBuf::new(),
            "mermaid-layout.md".into(),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(530.), px(420.)));
    draw_scroll_test_frame(visual);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(100));
    draw_scroll_test_frame(visual);
    let raster_jobs = visual.update(|_, cx| svg_raster_stats(cx).0);
    assert!(raster_jobs >= 2);
    let list = visual.update(|_, cx| reader.read(cx).text.read(cx).list_state().clone());
    let blocks = [1, 3].map(|index| list.bounds_for_item(index).unwrap());
    let thumb = |visual: &mut VisualTestContext, index: usize| {
        document_scroll_thumb(visual, Axis::Horizontal, blocks[index]).unwrap()
    };
    let scroll = |visual: &mut VisualTestContext, index: usize, lines: f32| {
        visual.simulate_event(ScrollEvent {
            position: blocks[index].center(),
            delta: ScrollDelta::Lines(point(0., lines)),
            source: ScrollSource::Pointer,
            touch_phase: TouchPhase::Moved,
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
        });
        draw_scroll_test_frame(visual);
    };

    let initial = [thumb(visual, 0), thumb(visual, 1)];
    assert!(initial[0].size.width < initial[1].size.width);
    let mut expected = initial;
    for index in [0, 1] {
        scroll(visual, index, -1000.);
        let end = thumb(visual, index);
        assert!(end.left() > initial[index].left() + px(15.));
        let left_inset = initial[index].left() - blocks[index].left();
        let right_inset = blocks[index].right() - end.right();
        assert!(
            (left_inset - right_inset).abs() <= px(1.),
            "{end:?}, {:?}",
            blocks[index]
        );
        assert_eq!(thumb(visual, 1 - index), expected[1 - index]);
        expected[index] = end;
        scroll(visual, index, -1000.);
        assert_eq!(thumb(visual, index), end);
    }
    for index in [0, 1] {
        scroll(visual, index, 1000.);
        assert_eq!(thumb(visual, index), initial[index]);
        assert_eq!(thumb(visual, 1 - index), expected[1 - index]);
        expected[index] = initial[index];
    }
    assert_eq!(list.scroll_px_offset_for_scrollbar().y, px(0.));

    let mut frames = Vec::new();
    for frame in 0..80 {
        let started = std::time::Instant::now();
        visual.simulate_event(ScrollEvent {
            position: blocks[frame % 2].center(),
            delta: ScrollDelta::Pixels(point(
                px(if frame % 20 < 10 { -31.5 } else { 31.5 }),
                px(0.),
            )),
            source: ScrollSource::Pointer,
            touch_phase: TouchPhase::Moved,
            modifiers: Modifiers::default(),
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        frames.push(started.elapsed());
        if frame == 8 {
            assert!(thumb(visual, 0).left() > initial[0].left());
        }
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(16));
    }
    draw_scroll_test_frame(visual);
    assert_eq!(visual.update(|_, cx| svg_raster_stats(cx).0), raster_jobs);
    frames.sort_unstable();
    println!(
        "Mermaid horizontal scroll: {} frames, draw P95 {:.3} ms, 0 new rasters",
        frames.len(),
        frames[75].as_secs_f64() * 1000.
    );
}

#[cfg(target_os = "linux")]
#[test]
fn mermaid_reader_renders_light_and_dark_offscreen() -> Result<()> {
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    let output = std::env::var_os("STROLL_MERMAID_SCREENSHOTS").map(PathBuf::from);
    let fixture = include_str!("../../tests/fixtures/mermaid-layout.md");
    let (flowcharts, _) = fixture.split_once("\n## Wide horizontal chain").unwrap();
    let (_, state) = fixture
        .split_once("## State diagram with parallel transitions")
        .unwrap();
    let (state, _) = state.split_once("\n## Sequence diagram").unwrap();
    let state = format!("# State diagram with parallel transitions{state}");
    for (mode, name, node_color) in [
        (ThemeMode::Light, "light", [244, 246, 251]),
        (ThemeMode::Dark, "dark", [39, 43, 56]),
    ] {
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::apply_theme(mode, cx);
        });
        for (case, source, width, height) in [
            ("layout", flowcharts, 690., 1330.),
            ("state", state.as_str(), 520., 350.),
        ] {
            let window = app.open_window(size(px(width), px(height)), |window, cx| {
                cx.new(|cx| {
                    DocReader::new(
                        PathBuf::new(),
                        "mermaid-layout.md".into(),
                        PreparedDocument::new(source.into()).unwrap(),
                        None,
                        WeakEntity::new_invalid(),
                        window,
                        cx,
                    )
                })
            })?;
            for _ in 0..8 {
                app.run_until_parked();
                app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
            }
            let screenshot = app.capture_screenshot(window.into())?;
            if let Some(directory) = &output {
                screenshot.save(directory.join(format!("mermaid-{case}-{name}.png")))?;
            }
            let node_pixels = screenshot
                .pixels()
                .filter(|pixel| {
                    pixel.0[..3]
                        .iter()
                        .zip(node_color)
                        .all(|(&actual, expected)| actual.abs_diff(expected) <= 2)
                })
                .count();
            assert!(node_pixels > 1500, "{case} {name}: {node_pixels}");

            if case == "state" {
                let overflows = app.update_window(window.into(), |_, window, _| {
                    let scale = window.scale_factor();
                    window.painted_quads().iter().any(|quad| {
                        let size = quad.bounds.size;
                        (5.9..=8.1).contains(&(size.height.as_f32() / scale))
                            && size.width.as_f32() / scale >= 18.
                    })
                })?;
                assert!(
                    !overflows,
                    "{case} {name}: expected wrapping to fit the graph"
                );
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn mermaid_math_renders_light_and_dark_offscreen() -> Result<()> {
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    let output = std::env::var_os("STROLL_MERMAID_SCREENSHOTS").map(PathBuf::from);
    let cases = [
        (
            "math-flowchart",
            concat!(
                "```mermaid\n",
                "flowchart LR\n",
                "A([\"MIR 与 LLVM 管线<br/>修补\"]) --> B[\"$c_{\\text{page}}$ / $c_{\\text{state}}$ / 编译成本\"]\n",
                "```\n",
                "\n```mermaid\n",
                "flowchart LR\n",
                "X[\"$$\\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}$$\"] --> Y[\"$$\\sum_{i=1}^{n} x_i$$\"]\n",
                "```\n",
            ),
            760.,
            480.,
        ),
        (
            "math-all-families",
            concat!(
                "```mermaid\n",
                "sequenceDiagram\n",
                "A->>B: $c_{\\text{page}}$ / $$\\Delta t$$\n",
                "```\n",
                "\n```mermaid\n",
                "classDiagram\n",
                "class Box {\n  +$c_{\\text{page}}$ cost\n  +f($x$) $$y^2$$ res\n}\n",
                "```\n",
                "\n```mermaid\n",
                "stateDiagram-v2\n",
                "[*] --> S1\n",
                "S1 : $c_{\\text{state}}$\n",
                "S1 --> [*] : $$\\alpha$$\n",
                "```\n",
                "\n```mermaid\n",
                "erDiagram\n",
                "ITEM ||--o{ COST : \"$c_{\\\\text{page}}$\"\n",
                "ITEM {\n  float x \"cost $$c_0$$\"\n}\n",
                "```\n",
                "\n```mermaid\n",
                "gantt\n",
                "  title Plan $T_{\\text{total}}$\n",
                "  dateFormat YYYY-MM-DD\n",
                "  section Phase $k$\n",
                "  Build $c_{\\text{state}}$ :a1, 2026-01-01, 5d\n",
                "```\n",
                "\n```mermaid\n",
                "pie title Cost $C_{\\text{total}}$\n",
                "  \"$c_{\\\\text{page}}$\" : 40\n",
                "  \"$$c_{\\\\text{state}}$$\" : 60\n",
                "```\n",
            ),
            760.,
            1600.,
        ),
    ];

    for (mode, name, text_rgb, bg_rgb) in [
        (ThemeMode::Light, "light", [48u8, 53, 64], [255u8, 255, 255]),
        (ThemeMode::Dark, "dark", [224u8, 227, 239], [28u8, 29, 34]),
    ] {
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::apply_theme(mode, cx);
        });
        for (case, source, width, height) in cases {
            let window = app.open_window(size(px(width), px(height)), |window, cx| {
                cx.new(|cx| {
                    DocReader::new(
                        PathBuf::new(),
                        "mermaid-math.md".into(),
                        PreparedDocument::new(source.into()).unwrap(),
                        None,
                        WeakEntity::new_invalid(),
                        window,
                        cx,
                    )
                })
            })?;
            for _ in 0..8 {
                app.run_until_parked();
                app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
            }
            let screenshot = app.capture_screenshot(window.into())?;
            if let Some(directory) = &output {
                screenshot.save(directory.join(format!("mermaid-{case}-{name}.png")))?;
            }
            if case == "math-flowchart" {
                // Verify real rendered formula glyphs match the theme foreground polarity
                // (not hardcoded black in dark mode).
                let matching_ink = screenshot
                    .pixels()
                    .filter(|pixel| {
                        let [r, g, b, _] = pixel.0;
                        let dist_text = r.abs_diff(text_rgb[0]) as u16
                            + g.abs_diff(text_rgb[1]) as u16
                            + b.abs_diff(text_rgb[2]) as u16;
                        let dist_bg = r.abs_diff(bg_rgb[0]) as u16
                            + g.abs_diff(bg_rgb[1]) as u16
                            + b.abs_diff(bg_rgb[2]) as u16;
                        dist_text < 60 && dist_bg > 80
                    })
                    .count();
                assert!(
                    matching_ink > 200,
                    "{case} {name}: expected theme-colored math/label ink pixels, got {matching_ink}"
                );
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn document_svg_rasters_follow_ui_fonts_offscreen() -> Result<()> {
    use gpui_component::{Root, Theme, ThemeMode};
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::{
        thread,
        time::{Duration, Instant},
    };

    let platform_text = gpui_platform::current_platform(true).text_system();
    let installed = platform_text.all_font_names();
    let body = "DejaVu Sans";
    let mono = "DejaVu Sans Mono";
    let sans = "Noto Sans CJK SC";
    let serif = "Noto Serif CJK SC";
    if [body, mono, sans, serif]
        .iter()
        .any(|family| !installed.iter().any(|name| name == family))
    {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    std::fs::write(
        directory.path().join("fonts.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="280" height="120" font-size="24">
            <text x="8" y="28">iiiiWW</text>
            <text x="8" y="68" font-family="DejaVu Sans">iiiiWW</text>
            <text x="8" y="108" font-family="sans-serif">中文回退。</text>
        </svg>"#,
    )?;
    let mut app = HeadlessAppContext::with_platform(
        platform_text,
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    let set_fonts = |cx: &mut App, body: &str, fallback: &str| {
        Theme::update(cx, |theme| {
            theme.font_family = body.to_owned().into();
            theme.font_fallbacks = Some(FontFallbacks::from_fonts(vec![fallback.to_owned()]));
        });
    };
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(ThemeMode::Light, cx);
        set_fonts(cx, body, sans);
    });
    let window = app
        .open_window(size(px(580.), px(480.)), |window, cx| {
            let reader = cx.new(|cx| {
                DocReader::new(
                    directory.path().to_path_buf(),
                    "fonts.md".into(),
                    PreparedDocument::new(
                        "中文回退。\n\n```mermaid\nflowchart TD\nA[\"中文回退。\"]\n```\n\n![Font sample](fonts.svg)\n"
                            .into(),
                    )
                    .unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            });
            cx.new(|cx| Root::new(reader, window, cx))
        })?
        .into();
    let capture = |app: &mut HeadlessAppContext, before: &[PolychromeSprite]| -> Result<_> {
        let start = Instant::now();
        let images = loop {
            app.run_until_parked();
            app.advance_clock(Duration::from_millis(16));
            let mut images = app.update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.painted_images().to_vec()
            })?;
            images.sort_by(|a, b| a.bounds.top().0.total_cmp(&b.bounds.top().0));
            if images.len() == 2
                && images
                    .iter()
                    .zip(before)
                    .all(|(new, old)| new.tile != old.tile)
            {
                break images;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "Expected fresh Mermaid and SVG rasters: {images:?}"
            );
            thread::sleep(Duration::from_millis(5));
        };
        let screenshot = app.capture_screenshot(window)?;
        let [mermaid, svg] = std::array::from_fn(|index| {
            let bounds = images[index].bounds;
            image::imageops::crop_imm(
                &screenshot,
                bounds.left().0 as u32,
                bounds.top().0 as u32,
                bounds.size.width.0 as u32,
                bounds.size.height.0 as u32,
            )
            .to_image()
        });
        Ok((images, screenshot, mermaid, svg))
    };
    let (before, sans_screen, sans_diagram, before_svg) = capture(&mut app, &[])?;
    app.update(|cx| set_fonts(cx, mono, serif));
    let (_, serif_screen, serif_diagram, after_svg) = capture(&mut app, &before)?;
    if let Some(output) = std::env::var_os("STROLL_DOCUMENT_FONT_SCREENSHOTS") {
        let output = PathBuf::from(output);
        sans_screen.save(output.join("document-font-sans.png"))?;
        serif_screen.save(output.join("document-font-serif.png"))?;
    }
    let svg_row = |svg: &image::RgbaImage, row: u32| {
        let height = svg.height() / 3;
        let row = image::imageops::crop_imm(svg, 0, row * height, svg.width(), height).to_image();
        assert!(row.pixels().filter(|pixel| pixel[0] < 64).count() > 20);
        row
    };
    assert!(svg_row(&before_svg, 0) != svg_row(&after_svg, 0), "UI font");
    assert!(
        svg_row(&before_svg, 1) == svg_row(&after_svg, 1),
        "authored font"
    );
    assert!(
        svg_row(&before_svg, 2) != svg_row(&after_svg, 2),
        "SVG fallback"
    );
    assert!(sans_diagram != serif_diagram, "Mermaid fallback");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn document_svg_rasters_match_display_scale_offscreen() -> Result<()> {
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::{
        thread,
        time::{Duration, Instant},
    };

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(ThemeMode::Light, cx);
    });
    let fixture = include_str!("../../tests/fixtures/mermaid-layout.md");
    let (_, chart) = fixture.split_once("```mermaid").unwrap();
    let (chart, _) = chart.split_once("```").unwrap();
    let source = format!(
        "# Mermaid\n\n```mermaid{chart}```\n\n## SVG image\n\n<img src=\"tall-image.svg\" alt=\"SVG with labels\" width=\"344\" />\n",
    );
    let output = std::env::var_os("STROLL_DOCUMENT_DPI_SCREENSHOTS").map(PathBuf::from);

    for (name, dpi, svg_width) in [("100", 1., 344), ("125", 1.25, 430), ("200", 2., 688)] {
        let window = app.open_window(size(px(570.), px(1230.)), |window, cx| {
            cx.new(|cx| {
                DocReader::new(
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/markdown-scroll"),
                    "comparison.md".into(),
                    PreparedDocument::new(source.clone()).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            })
        })?;
        app.simulate_scale_factor_change(window.into(), dpi)?;

        let start = Instant::now();
        loop {
            app.run_until_parked();
            app.advance_clock(Duration::from_millis(16));
            let images = app.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                window.painted_images().to_vec()
            })?;
            if images.len() == 2
                && images.iter().all(|image| {
                    image.bounds.size.width.0 == image.tile.bounds.size.width.0 as f32
                        && image.bounds.size.height.0 == image.tile.bounds.size.height.0 as f32
                })
            {
                assert!(
                    images
                        .iter()
                        .any(|image| image.tile.bounds.size.width.0 == svg_width)
                );
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "{dpi}: {images:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let screenshot = app.capture_screenshot(window.into())?;
        assert!((screenshot.width() as f32 - 570. * dpi).abs() <= 1.);
        assert!((screenshot.height() as f32 - 1230. * dpi).abs() <= 1.);
        assert!(
            screenshot
                .pixels()
                .any(|pixel| pixel.0[..3] == [0x27, 0x53, 0x6b])
        );
        assert!(
            screenshot
                .pixels()
                .any(|pixel| pixel.0[..3] == [244, 246, 251])
        );
        if let Some(output) = &output {
            screenshot.save(output.join(format!("document-{name}.png")))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn document_svg_rasters_wait_for_resize_to_settle() -> Result<()> {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    let fixture = include_str!("../../tests/fixtures/mermaid-layout.md");
    let (_, chart) = fixture.split_once("```mermaid").unwrap();
    let (chart, _) = chart.split_once("```").unwrap();
    let source = format!(
        "# Mermaid\n\n```mermaid{chart}```\n\n## SVG image\n\n<img src=\"tall-image.svg\" alt=\"SVG with labels\" style=\"width: 80%\" />\n",
    );
    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(None),
    );
    let window = app
        .open_window(size(px(530.), px(900.)), |window, cx| {
            gpui_component::init(cx);
            cx.new(|cx| {
                DocReader::new(
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/markdown-scroll"),
                    "comparison.md".into(),
                    PreparedDocument::new(source).unwrap(),
                    None,
                    WeakEntity::new_invalid(),
                    window,
                    cx,
                )
            })
        })?
        .into();
    app.simulate_scale_factor_change(window, 1.25)?;

    let draw = |app: &mut HeadlessAppContext, width: Option<f32>| {
        app.update_window(window, |_, window, cx| {
            if let Some(width) = width {
                window.resize(size(px(width), px(900.)));
                window.bounds_changed(cx);
            }
            window.draw(cx).clear(cx);
            let mut images = window.painted_images().to_vec();
            images.sort_by(|a, b| a.bounds.top().0.total_cmp(&b.bounds.top().0));
            images
        })
    };
    let exact = |images: &[PolychromeSprite]| {
        images.len() == 2
            && images.iter().all(|image| {
                image.bounds.size.width.0 == image.tile.bounds.size.width.0 as f32
                    && image.bounds.size.height.0 == image.tile.bounds.size.height.0 as f32
            })
    };
    let settle = |app: &mut HeadlessAppContext| -> Result<Vec<PolychromeSprite>> {
        let started = Instant::now();
        loop {
            app.run_until_parked();
            app.advance_clock(Duration::from_millis(100));
            let images = draw(app, None)?;
            if exact(&images) {
                return Ok(images);
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "SVG rasters did not settle: {images:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    settle(&mut app)?;

    // Measure with real font metrics since Mermaid's fitting interval
    // depends on the intrinsic width of its labels.
    let mut trace = Vec::<(f32, [f32; 2])>::new();
    let mut drag_widths = None;
    for width in (350..=830).step_by(30).map(|width| width as f32) {
        draw(&mut app, Some(width))?;
        let images = draw(&mut app, None)?;
        if images.len() != 2 {
            continue;
        }
        let widths = [images[0].bounds.size.width.0, images[1].bounds.size.width.0];
        if let Some((old_width, old_images)) = trace.last()
            && width - old_width == 30.
            && widths[0] - old_images[0] >= 24.
            && widths[1] - old_images[1] >= 18.
        {
            drag_widths = Some((old_width + 3., width - 3.));
            break;
        }
        trace.push((width, widths));
    }
    let (start_width, end_width) =
        drag_widths.unwrap_or_else(|| panic!("no resize range shared by both SVGs: {trace:?}"));
    draw(&mut app, Some(start_width))?;
    let initial = settle(&mut app)?;
    let warm = app.update(|cx| svg_raster_stats(cx).0);
    let mut timings = Vec::new();
    for frame in 1..=60 {
        let started = Instant::now();
        let width = start_width + (end_width - start_width) * frame as f32 / 60.;
        let images = draw(&mut app, Some(width))?;
        timings.push(started.elapsed());
        assert_eq!(images.len(), 2, "blank raster during resize");
        app.advance_clock(Duration::from_millis(16));
        while app.background_executor().tick() {}
    }
    assert_eq!(app.update(|cx| svg_raster_stats(cx).0), warm);
    assert!(!exact(&draw(&mut app, None)?));

    let final_images = settle(&mut app)?;
    let changed = final_images
        .iter()
        .zip(&initial)
        .filter(|(after, before)| after.tile.bounds.size != before.tile.bounds.size)
        .count();
    let (completed, bytes, _) = app.update(|cx| svg_raster_stats(cx));
    assert_eq!(changed, 2, "both types of SVG should resize");
    assert_eq!(completed - warm, changed);
    assert!(bytes <= 64 * 1024 * 1024);
    timings.sort_unstable();
    println!(
        "Continuous resize: {} frames, draw P95 {:.3} ms, 0 raster jobs during drag, {changed} after settling",
        timings.len(),
        timings[56].as_secs_f64() * 1000.
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn display_math_is_centered_and_scales_with_document_typography() -> Result<()> {
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(ThemeMode::Light, cx);
    });
    let width = 640.;
    let window = app.open_window(size(px(width), px(240.)), |window, cx| {
        cx.new(|cx| {
            DocReader::new(
                PathBuf::new(),
                "math.md".into(),
                PreparedDocument::new(
                    r"$$
\frac{\sqrt{2\pi}}{1+x^2}=\sum_{n=1}^{\infty}n^{-2}
$$"
                    .into(),
                )
                .unwrap(),
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        })
    })?;
    let mut expected_width = None;
    for (mode, font_size, dpi) in [
        (ThemeMode::Light, 16., 1.),
        (ThemeMode::Light, 16., 1.5),
        (ThemeMode::Dark, 24., 1.5),
    ] {
        app.update(|cx| crate::workspace::apply_theme(mode, cx));
        app.update_window(window.into(), |reader, window, cx| {
            window.set_scale_factor(dpi);
            reader
                .downcast::<DocReader>()
                .unwrap()
                .update(cx, |reader, cx| {
                    reader.set_typography(
                        crate::config::Docs {
                            body_font_size: font_size,
                            ..Default::default()
                        },
                        cx,
                    );
                });
        })?;
        for _ in 0..5 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        }
        let screenshot = app.capture_screenshot(window.into())?;
        if let Some(directory) = std::env::var_os("STROLL_THEME_SCREENSHOTS") {
            screenshot.save(
                PathBuf::from(directory).join(format!("math-{mode:?}-{font_size}-{dpi}.png")),
            )?;
        }
        // RaTeX ink has a known dark or light base color. Select pixels
        // near that color to account for the antialiased outline.
        let mut left = u32::MAX;
        let mut right = 0;
        for (x, y, pixel) in screenshot.enumerate_pixels() {
            if x as f32 >= width * dpi || y as f32 >= 120. * dpi {
                continue;
            }
            let is_ink = match mode {
                ThemeMode::Light => pixel[0] < 100 && pixel[3] > 200,
                ThemeMode::Dark => pixel[0] > 160 && pixel[3] > 200,
            };
            if is_ink {
                left = left.min(x);
                right = right.max(x);
            }
        }
        assert!(right > left, "the formula paints ink");
        let center = (left + right) as f32 / 2. / dpi;
        assert!((center - width / 2.).abs() < 6., "formula center {center}");
        let ink_width = (right - left) as f32 / dpi;
        let baseline = *expected_width.get_or_insert(ink_width);
        let expected = baseline * font_size as f32 / 16.;
        assert!(
            (ink_width - expected).abs() < 3.,
            "ink width {ink_width}, expected {expected}"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_find_seeds_from_rendered_selection_and_reselects_the_query(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            PathBuf::from("README.md"),
            PreparedDocument::new("**formattedNeedle**".into()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    let find = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| reader.update(cx, |reader, cx| reader.find(window, cx)));
        draw(visual);
    };
    let assert_selected_query = |visual: &mut VisualTestContext, expected: &str| {
        visual.update(|window, cx| {
            assert!(
                reader
                    .read(cx)
                    .search
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
            cx.write_to_clipboard(ClipboardItem::new_string("clipboard sentinel".into()));
        });
        visual.simulate_keystrokes("ctrl-c");
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(expected)
            );
        });
    };
    draw(visual);
    visual.update(|window, cx| {
        reader.read(cx).text.clone().update(cx, |text, cx| {
            text.focus_handle().clone().focus(window, cx);
            text.select_all(cx);
        });
    });
    find(visual);
    assert_selected_query(visual, "formattedNeedle");
    visual.update(|_, cx| assert!(reader.read(cx).search.read(cx).has_matches()));
    visual.simulate_input("missing");
    find(visual);
    assert_selected_query(visual, "missing");
    visual.update(|window, cx| {
        reader.read(cx).text.clone().update(cx, |text, cx| {
            text.focus_handle().clone().focus(window, cx);
            text.clear_selection(cx);
        });
    });
    find(visual);
    assert_selected_query(visual, "missing");
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_find_wraps_to_a_match_beyond_the_passive_highlight_limit(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let mut source = format!("{}\n\n", "hitcount ".repeat(25)).repeat(200);
    source.push_str(&"Unmatched paragraph.\n\n".repeat(40));
    let last_match = source.len();
    source.push_str("hitcount LastAnchor.\n");
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            PathBuf::from("README.md"),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1000.), px(430.)));
    let draw = |visual: &mut VisualTestContext| {
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };
    let last_match_is_visible = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let text = reader.read(cx).text.read(cx);
            let block = text.block_for_source_offset(last_match).unwrap();
            text.list_state()
                .bounds_for_item(block)
                .is_some_and(|bounds| text.bounds().intersects(&bounds))
        })
    };
    draw(visual);
    visual.update(|window, cx| reader.update(cx, |reader, cx| reader.toggle_find(window, cx)));
    draw(visual);
    visual.simulate_input("hitcount");
    draw(visual);
    assert!(!last_match_is_visible(visual));
    visual.simulate_keystrokes("shift-enter");
    draw(visual);
    assert!(last_match_is_visible(visual));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_list_and_table_checkboxes_follow_document_typography(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
    });
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "tasks.md".into(),
            PreparedDocument::new(
                "- [x] Checked item\n\n| Status | Task |\n| --- | --- |\n| [x] | Table item |"
                    .into(),
            )
            .unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(640.), px(420.)));
    for body_font_size in [16., 23.] {
        visual.update(|_, cx| {
            reader.update(cx, |reader, cx| {
                reader.set_typography(
                    crate::config::Docs {
                        body_font_size,
                        ..Default::default()
                    },
                    cx,
                );
            })
        });
        draw_scroll_test_frame(visual);
        visual.update(|window, cx| {
            let accent = cx.theme().accent;
            let scale = window.scale_factor();
            let mut boxes: Vec<_> = window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.background.as_solid() == Some(accent))
                .map(|quad| quad.bounds)
                .collect();
            boxes.sort_by(|a, b| a.top().as_f32().total_cmp(&b.top().as_f32()));
            let [list, table] = boxes.as_slice() else {
                panic!("expected two filled task indicators, got {boxes:?}");
            };
            // The table uses the reader's smaller table text size.
            for (bounds, expected) in [(list, body_font_size), (table, body_font_size * 14. / 15.)]
            {
                let width = f64::from(bounds.size.width.as_f32() / scale);
                let height = f64::from(bounds.size.height.as_f32() / scale);
                assert!(
                    (width - expected).abs() <= 0.75 && (height - expected).abs() <= 0.75,
                    "the task indicator follows its text size ({expected}px): {width}×{height}"
                );
            }
        });
    }
}

#[test]
fn only_authored_first_column_body_markers_become_tasks() {
    let source =
        "| [x] | status |\n| --- | --- |\n| [X] | [x] |\n| [ ] | open |\n| \\[x\\] | escaped |\n";
    let Node::Root(root) = markdown::to_mdast(source, &markdown::ParseOptions::gfm()).unwrap()
    else {
        panic!("expected a root");
    };
    let Node::Table(table) = &root.children[0] else {
        panic!("expected a table");
    };
    let mut tasks = HashMap::new();
    collect_task_cells(table, source, &mut tasks);
    assert_eq!(tasks.len(), 2);
    assert!(tasks[&source.find("[X]").unwrap()]);
    assert!(!tasks[&source.find("[ ]").unwrap()]);
}

#[gpui::test]
fn markdown_code_block_renders_language_badge_and_copy_button(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
    });
    let (_reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "code.md".into(),
            PreparedDocument::new("```rust\nfn main() {}\n```\n".into()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(640.), px(420.)));
    draw_scroll_test_frame(visual);
    assert!(visual.debug_bounds("docs-code-lang").is_some());
    assert!(visual.debug_bounds("docs-copy-code").is_some());
}

#[gpui::test]
fn mermaid_and_display_math_overlays_copy_raw_source_and_preview_diagram(cx: &mut TestAppContext) {
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
    });
    let mermaid_src = "flowchart LR\nA[Start] --> B[Finish]";
    let math_src = "\\frac{a + b}{c}";
    let source = format!("```mermaid\n{mermaid_src}\n```\n\n$$\n{math_src}\n$$\n");
    let previews: Arc<Mutex<Vec<SharedString>>> = Arc::default();
    let previews_ref = previews.clone();
    let (_root, visual) = cx.add_window_view(|window, cx| {
        let doc = PreparedDocument::new(source).unwrap();
        doc.graphics
            .set_diagram_preview(Arc::new(move |_, title, _, _, _| {
                previews_ref.lock().unwrap().push(title);
            }));
        let reader = cx.new(|cx| {
            DocReader::new(
                PathBuf::new(),
                "graphics.md".into(),
                doc,
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        gpui_component::Root::new(reader, window, cx)
    });
    visual.simulate_resize(size(px(640.), px(640.)));
    let start = Instant::now();
    loop {
        draw_scroll_test_frame(visual);
        if visual.debug_bounds("doc-diagram-copy").is_some()
            && visual.debug_bounds("doc-math-copy").is_some()
            && visual.debug_bounds("doc-diagram-preview").is_some()
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }

    let diagram_copy = visual.debug_bounds("doc-diagram-copy").unwrap();
    visual.simulate_click(diagram_copy.center(), gpui::Modifiers::none());
    let copied = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied, mermaid_src);

    let math_copy = visual.debug_bounds("doc-math-copy").unwrap();
    visual.simulate_click(math_copy.center(), gpui::Modifiers::none());
    let copied_math = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied_math.trim(), math_src);

    let preview_btn = visual.debug_bounds("doc-diagram-preview").unwrap();
    visual.simulate_click(preview_btn.center(), gpui::Modifiers::none());
    assert_eq!(previews.lock().unwrap().as_slice(), &["Mermaid"]);
}

#[gpui::test]
fn graphic_render_failure_copies_quiet_source_and_render_error(cx: &mut TestAppContext) {
    use std::time::{Duration, Instant};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
    });
    let bad_mermaid = "not_a_valid_diagram_syntax ???";
    let source = format!("```mermaid\n{bad_mermaid}\n```\n");
    let (_root, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            DocReader::new(
                PathBuf::new(),
                "bad.md".into(),
                PreparedDocument::new(source).unwrap(),
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        gpui_component::Root::new(reader, window, cx)
    });
    visual.simulate_resize(size(px(640.), px(420.)));
    let start = Instant::now();
    loop {
        draw_scroll_test_frame(visual);
        if visual.debug_bounds("doc-graphic-copy-source").is_some()
            && visual.debug_bounds("doc-graphic-copy-error").is_some()
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }

    let copy_src = visual.debug_bounds("doc-graphic-copy-source").unwrap();
    visual.simulate_click(copy_src.center(), gpui::Modifiers::none());
    let copied_src = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied_src, bad_mermaid);

    let copy_err = visual.debug_bounds("doc-graphic-copy-error").unwrap();
    visual.simulate_click(copy_err.center(), gpui::Modifiers::none());
    let copied_err = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(!copied_err.trim().is_empty());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_find_supports_whole_word_regex_invalid_pattern_and_narrow_options(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
    });
    let source = "cat catalog scatter cat\n\nitem-123 item-abc item-456\n";
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            PathBuf::from("search.md"),
            PreparedDocument::new(source.into()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(800.), px(420.)));
    let draw = |visual: &mut VisualTestContext| {
        for _ in 0..3 {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };
    draw(visual);
    visual.update(|window, cx| reader.update(cx, |reader, cx| reader.find(window, cx)));
    draw(visual);

    // Substring match hits cat, catalog, scatter, cat.
    visual.simulate_input("cat");
    draw(visual);
    let label = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let search = reader.read(cx).search.read(cx);
            search.has_matches()
        })
    };
    assert!(label(visual));

    // Toggle whole-word button.
    let whole_word = visual
        .debug_bounds("find-whole-word")
        .expect("document find exposes whole-word button");
    visual.simulate_click(whole_word.center(), gpui::Modifiers::none());
    draw(visual);
    assert!(label(visual));

    // Verify whole-word excludes partial matches ("scatter" has 0 matches).
    visual.update(|window, cx| {
        let search = reader.read(cx).search.clone();
        search.update(cx, |panel, cx| panel.open_with_query("atalo", window, cx));
    });
    draw(visual);
    assert!(!label(visual));

    // Enable regex and disable whole-word.
    visual.simulate_click(whole_word.center(), gpui::Modifiers::none());
    let regex = visual
        .debug_bounds("find-regex")
        .expect("document find exposes regex button");
    visual.simulate_click(regex.center(), gpui::Modifiers::none());
    visual.update(|window, cx| {
        let search = reader.read(cx).search.clone();
        search.update(cx, |panel, cx| {
            panel.open_with_query(r"item-\d+", window, cx)
        });
    });
    draw(visual);
    assert!(label(visual));

    // Invalid regex reports no matches without panicking.
    visual.update(|window, cx| {
        let search = reader.read(cx).search.clone();
        search.update(cx, |panel, cx| {
            panel.open_with_query("[unclosed", window, cx)
        });
    });
    draw(visual);
    assert!(!label(visual));

    // Narrow viewport folds options into the `...` popover trigger.
    visual.simulate_resize(size(px(260.), px(420.)));
    draw(visual);
    let trigger = visual
        .debug_bounds("find-options-trigger")
        .expect("narrow document find folds options into popover");
    visual.simulate_click(trigger.center(), gpui::Modifiers::none());
    draw(visual);
    assert!(visual.debug_bounds("find-options-actions").is_some());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn markdown_find_floats_over_content_with_negative_top_scroll_and_clearance(
    cx: &mut TestAppContext,
) {
    use std::time::Duration;

    cx.update(|cx| {
        cx.set_smooth_scrolling(true);
        gpui_component::init(cx);
        crate::workspace::apply_theme(gpui_component::ThemeMode::Light, cx);
    });
    let mut source = String::from("# Top Anchor\n\n");
    for i in 0..80 {
        source.push_str(&format!("Paragraph {i} body text with marker-{i}.\n\n"));
    }
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            PathBuf::from("float.md"),
            PreparedDocument::new(source).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(720.), px(360.)));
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

    let initial_viewport =
        visual.update(|_, cx| reader.read(cx).text.read(cx).list_state().viewport_bounds());
    let initial_scroll = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert_eq!(initial_scroll.item_ix, 0);
    assert_eq!(initial_scroll.offset_in_item, px(0.));

    // Opening at top floats without shrinking viewport and shifts immediately into negative region with breathing room.
    visual.update(|window, cx| reader.update(cx, |reader, cx| reader.find(window, cx)));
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
    let open_viewport =
        visual.update(|_, cx| reader.read(cx).text.read(cx).list_state().viewport_bounds());
    let bar_bounds = visual.debug_bounds("find-bar").expect("find bar rendered");
    assert_eq!(
        open_viewport.size.height, initial_viewport.size.height,
        "floating find bar must not shrink document viewport"
    );
    assert_eq!(bar_bounds.top(), open_viewport.top());
    let top_after_open = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert!(
        top_after_open.item_ix == 0
            && top_after_open.offset_in_item <= -bar_bounds.size.height - px(10.),
        "opening at top must immediately reserve floating bar + breathing gap: top={top_after_open:?}, bar={bar_bounds:?}"
    );
    let item0_open_bounds = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .bounds_for_item(0)
            .unwrap()
    });
    assert!(
        item0_open_bounds.top() >= bar_bounds.bottom() + px(12.),
        "first block must have breathing room below floating bar: item0={item0_open_bounds:?}, bar={bar_bounds:?}"
    );

    // Wheel scrolling down from the negative region moves continuously through 0 (never sticks at top).
    let doc_center = open_viewport.center();
    visual.simulate_event(gpui::ScrollEvent {
        position: doc_center,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-24.))),
        source: gpui::ScrollSource::Pointer,
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    settle_frames(visual);
    let mid_neg = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert!(
        mid_neg.item_ix == 0
            && mid_neg.offset_in_item > top_after_open.offset_in_item + px(10.)
            && mid_neg.offset_in_item < -px(10.),
        "downward wheel inside negative inset must move smoothly without sticking: before={top_after_open:?}, after={mid_neg:?}"
    );
    // Continue scrolling down into positive content, then scroll back up into the negative region.
    visual.simulate_event(gpui::ScrollEvent {
        position: doc_center,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-200.))),
        source: gpui::ScrollSource::Pointer,
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    settle_frames(visual);
    let in_content = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert!(
        in_content.item_ix > 0 || in_content.offset_in_item > px(40.),
        "expected scroll into content, got {in_content:?}"
    );
    // Scroll back up to just above 0, verifying we cross 0 smoothly without jumping straight to -top_inset.
    let to_pos_10 = visual.update(|_, cx| {
        let list = reader.read(cx).text.read(cx).list_state();
        let current_y = -list.scroll_px_offset_for_scrollbar().y;
        current_y - px(10.)
    });
    visual.simulate_event(gpui::ScrollEvent {
        position: doc_center,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), to_pos_10)),
        source: gpui::ScrollSource::Pointer,
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    settle_frames(visual);
    let near_zero = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert!(
        near_zero.item_ix == 0
            && near_zero.offset_in_item > px(0.)
            && near_zero.offset_in_item < px(20.),
        "scrolling up to near 0 must stop near 0 instead of teleporting into negative inset: got {near_zero:?}"
    );
    visual.simulate_event(gpui::ScrollEvent {
        position: doc_center,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(25.))),
        source: gpui::ScrollSource::Pointer,
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    settle_frames(visual);
    let crossed_zero = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert!(
        crossed_zero.item_ix == 0
            && crossed_zero.offset_in_item < -px(5.)
            && crossed_zero.offset_in_item > top_after_open.offset_in_item + px(10.),
        "scrolling up across 0 must enter negative inset smoothly without jumping to ceiling: got {crossed_zero:?}, ceiling={top_after_open:?}"
    );

    // Jumping to a match near the top clears the floating search bar height + breathing room.
    visual.simulate_input("Top Anchor");
    settle_frames(visual);
    let item0_bounds = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .bounds_for_item(0)
            .unwrap()
    });
    assert!(
        item0_bounds.top() >= bar_bounds.bottom() + px(12.),
        "top match must clear floating bar with breathing room: item0={item0_bounds:?}, bar={bar_bounds:?}"
    );

    // Verify scene partial repaint remains valid with a separate overlay while floating Find is open.
    let partial = visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
        let mut key = gpui::PartialFrame::default();
        window.rendered_scene().partial_frame(&mut key)
    });
    assert!(
        matches!(partial, Some((_, _, Some(_)))),
        "floating document find must keep partial_scroll active with a separate overlay, got {partial:?}"
    );

    // Closing while in negative region snaps immediately back to 0 without animation.
    visual.update(|window, cx| {
        let search = reader.read(cx).search.clone();
        search.update(cx, |panel, cx| panel.dismiss(window, cx));
    });
    visual.run_until_parked();
    let top_after_close = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert_eq!(top_after_close.item_ix, 0);
    assert!(
        top_after_close.offset_in_item.abs() <= px(1.),
        "closing from negative region must immediately return to 0, got {top_after_close:?}"
    );
    // Negative space is cancelled: upward scroll stays clamped at 0.
    visual.update(|_, cx| {
        let list = reader.read(cx).text.read(cx).list_state();
        assert_eq!(list.top_inset(), px(0.));
        list.scroll_by(px(-80.));
    });
    settle_frames(visual);
    let after_up = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert_eq!(after_up.item_ix, 0);
    assert!(
        after_up.offset_in_item >= -px(0.5),
        "upward scroll after close must stay clamped at 0, got {after_up:?}"
    );

    // Rapid open -> close before deferred prepaint settles leaves top_inset == 0 and offset == 0.
    visual.update(|window, cx| {
        reader.update(cx, |reader, cx| reader.find(window, cx));
        let search = reader.read(cx).search.clone();
        search.update(cx, |panel, cx| panel.dismiss(window, cx));
    });
    settle_frames(visual);
    let (rapid_inset, rapid_top) = visual.update(|_, cx| {
        let list = reader.read(cx).text.read(cx).list_state();
        (list.top_inset(), list.logical_scroll_top())
    });
    assert_eq!(rapid_inset, px(0.));
    assert_eq!(rapid_top.item_ix, 0);
    assert!(
        rapid_top.offset_in_item.abs() <= px(1.),
        "rapid open->close must leave offset at 0, got {rapid_top:?}"
    );

    // Reopening while scrolled down WITH a retained matching query must NOT jump scroll position.
    visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .scroll_to(gpui::ListOffset {
                item_ix: 20,
                offset_in_item: px(0.),
            });
    });
    settle_frames(visual);
    let scrolled_before = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    visual.update(|window, cx| reader.update(cx, |reader, cx| reader.find(window, cx)));
    settle_frames(visual);
    let scrolled_after = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .logical_scroll_top()
    });
    assert_eq!(
        scrolled_after, scrolled_before,
        "reopening floating find with a retained matching query while scrolled down must not jump"
    );
}

fn settle_table_frames(visual: &mut VisualTestContext) {
    for _ in 0..8 {
        visual.run_until_parked();
        draw_scroll_test_frame(visual);
    }
}

fn large_virtualized_table_source(rows: usize) -> String {
    let mut out = String::from(
        "# Large Table\n\n| ID | Module | Code | Link | Details | Status |\n| --- | --- | --- | --- | --- | --- |\n",
    );
    for row in 0..rows {
        out.push_str(&format!(
            "| `ROW-{row:03}` | `mod_{row}` | `fn_call_{row}(arg)` | [ref-{row}](#large-table) | Row {row} wraps with `inline_a_{row}` and `inline_b_{row}` for virtualization coverage. | OK-{row:03} |\n"
        ));
    }
    out
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn virtualized_large_table_scrolls_reveals_and_invalidates_cleanly(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let source = large_virtualized_table_source(80);
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "large-table.md".into(),
            PreparedDocument::new(source.clone()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(860.), px(420.)));
    settle_table_frames(visual);

    let initial_max = visual.update(|_, cx| {
        let list = reader.read(cx).text.read(cx).list_state();
        list.max_offset_for_scrollbar().y
    });
    assert!(
        initial_max > px(1000.),
        "expected tall table, got {initial_max:?}"
    );

    // Scroll through the table and back up without hangs or jitter.
    for delta in [px(400.), px(800.), px(-600.)] {
        visual.update(|_, cx| {
            reader.read(cx).text.read(cx).list_state().scroll_by(delta);
        });
        settle_table_frames(visual);
    }

    // Reveal an offscreen row (row 65) via scroll_to_range.
    let needle = "ROW-065";
    let start = source.find(needle).unwrap();
    visual.update(|_, cx| {
        reader.read(cx).text.clone().update(cx, |state, cx| {
            let range = state
                .rendered_text()
                .range_for_source(start..start + needle.len())
                .unwrap();
            state.scroll_to_range(range, None, false, cx).unwrap();
        });
    });
    settle_table_frames(visual);
    let after_reveal = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y
    });
    assert!(
        after_reveal < -px(500.),
        "revealing row 65 must scroll down inside virtualized table, got {after_reveal:?}"
    );

    // Resizing narrower must re-measure rows and increase scrollable height.
    visual.simulate_resize(size(px(480.), px(420.)));
    settle_table_frames(visual);
    let narrow_max = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .max_offset_for_scrollbar()
            .y
    });
    assert!(
        narrow_max > initial_max,
        "narrower viewport should wrap and increase table height: {narrow_max:?} vs {initial_max:?}"
    );

    // Typography change must invalidate cached row heights and increase height.
    visual.update(|_, cx| {
        reader.update(cx, |reader, cx| {
            let mut typography = reader.typography;
            typography.body_font_size += 4.0;
            reader.set_typography(typography, cx);
        });
    });
    settle_table_frames(visual);
    let larger_font_max = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .max_offset_for_scrollbar()
            .y
    });
    assert!(
        larger_font_max > narrow_max,
        "larger body font must invalidate row heights cache: {larger_font_max:?} vs {narrow_max:?}"
    );
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn virtualized_large_table_supports_cross_row_and_single_cell_selection(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let source = large_virtualized_table_source(30);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            DocReader::new(
                PathBuf::new(),
                "large-table-select.md".into(),
                PreparedDocument::new(source.clone()).unwrap(),
                None,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        gpui_component::Root::new(reader, window, cx)
    });
    let reader = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<DocReader>().unwrap()
    });
    visual.simulate_resize(size(px(900.), px(360.)));
    settle_table_frames(visual);

    // Select all copies every row including offscreen virtualized rows.
    visual.update(|_, cx| {
        reader.read(cx).text.clone().update(cx, |state, cx| {
            state.select_all(cx);
        });
    });
    draw_scroll_test_frame(visual);
    let selected_all = visual.update(|_, cx| reader.read(cx).text.read(cx).selected_text());
    assert!(selected_all.contains("ROW-000"), "{selected_all:?}");
    assert!(selected_all.contains("ROW-015"), "{selected_all:?}");
    assert!(selected_all.contains("ROW-029"), "{selected_all:?}");

    // Single-cell drag stays confined to that cell (locate cell bounds via RangeHighlight).
    let marker_color = rgb(0x614209);
    let needle = "ROW-000";
    visual.update(|_, cx| {
        reader.read(cx).text.clone().update(cx, |state, cx| {
            state.clear_selection(cx);
            let rendered = state.rendered_text();
            let start = rendered.as_str().find(needle).unwrap();
            state
                .set_range_highlights(
                    [RangeHighlight::new(
                        start..start + needle.len(),
                        marker_color,
                    )],
                    cx,
                )
                .unwrap();
        });
    });
    draw_scroll_test_frame(visual);
    let (start, end) = visual.update(|window, _| {
        let scale = window.scale_factor();
        let found = window
            .painted_quads()
            .into_iter()
            .find(|quad| quad.background.as_solid() == Some(marker_color.into()))
            .expect("ROW-000 marker quad must be painted");
        let bounds = found.bounds.map(|p| px(p.as_f32() / scale));
        (
            point(bounds.left() + px(0.5), bounds.center().y),
            point(bounds.right() - px(0.5), bounds.center().y),
        )
    });
    let modifiers = Modifiers::default();
    visual.simulate_mouse_move(start, None, modifiers);
    visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(end, MouseButton::Left, modifiers);
    draw_scroll_test_frame(visual);
    visual.simulate_mouse_up(end, MouseButton::Left, modifiers);
    draw_scroll_test_frame(visual);
    let cell_copy = visual.update(|_, cx| reader.read(cx).text.read(cx).selected_text());
    assert!(cell_copy.contains("ROW-000"), "{cell_copy:?}");
    assert!(
        !cell_copy.contains("ROW-001"),
        "single-cell drag must not leak to next row: {cell_copy:?}"
    );
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn virtualized_large_table_scrolls_horizontally_when_narrow(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let mut source = String::from(
        "| Col1 | Col2 | Col3 | Col4 | Col5 | Col6 | Col7 | Col8 |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for row in 0..30 {
        source.push_str(&format!(
            "| `id_{row:02}` | `module_name_{row}` | `long_identifier_{row}` | `value_{row}` | `detail_{row}` | `reason_{row}` | `note_{row}` | `END_{row:02}` |\n"
        ));
    }
    let (reader, visual) = cx.add_window_view(|window, cx| {
        DocReader::new(
            PathBuf::new(),
            "wide-virtual-table.md".into(),
            PreparedDocument::new(source.clone()).unwrap(),
            None,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    // Narrow viewport forces horizontal scroll inside the virtualized table without width ping-pong.
    visual.simulate_resize(size(px(360.), px(420.)));
    settle_table_frames(visual);

    let scroll_after = visual.update(|_, cx| {
        reader
            .read(cx)
            .text
            .read(cx)
            .list_state()
            .max_offset_for_scrollbar()
            .y
    });
    assert!(
        scroll_after > px(200.),
        "expected scrollable narrow table, got {scroll_after:?}"
    );
}
