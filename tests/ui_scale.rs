#[cfg(target_os = "linux")]
use gpui::AppContext as _;
use gpui::{
    Context, Modifiers, Render, Styled, TestAppContext, TestDispatcher, Window, div, point,
    prelude::*, px, rgb, size,
};

struct ZoomProbe {
    clicks: usize,
}

impl Render for ZoomProbe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0x000000)).child(
            div()
                .id("zoom-target")
                .absolute()
                .left(px(80.))
                .top(px(60.))
                .size(px(40.))
                .bg(rgb(0xff0000))
                .on_click(cx.listener(|probe, _, _, _| probe.clicks += 1)),
        )
    }
}

#[test]
fn ui_scale_composes_with_display_dpi_and_converts_pointer_events() {
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        gpui_platform::current_platform(true).text_system(),
    );
    let (probe, visual) = app.add_window_view(|_, _| ZoomProbe { clicks: 0 });
    visual.simulate_resize(size(px(640.), px(480.)));
    visual.simulate_scale_factor_change(1.5);
    let native_bounds = visual.update(|window, cx| {
        window.set_ui_scale(1.25, cx);
        window.draw(cx).clear(cx);
        assert_eq!(window.scale_factor(), 1.875);
        assert_eq!(window.viewport_size(), size(px(512.), px(384.)));
        window.window_bounds().get_bounds()
    });
    // At 125%, the visible target is x=100..150 and y=75..125 in
    // native logical pixels. This click would miss without conversion.
    visual.simulate_click(point(px(140.), px(100.)), Modifiers::default());
    visual.update(|window, cx| {
        assert_eq!(probe.read(cx).clicks, 1);
        assert_eq!(window.mouse_position(), point(px(112.), px(80.)));
    });

    visual.simulate_scale_factor_change(2.);
    visual.update(|window, cx| {
        assert_eq!(window.scale_factor(), 2.5);
        assert_eq!(window.window_bounds().get_bounds(), native_bounds);
        assert_eq!(window.viewport_size(), size(px(512.), px(384.)));
        window.set_ui_scale(1., cx);
        assert_eq!(window.scale_factor(), 2.);
        assert_eq!(window.viewport_size(), size(px(640.), px(480.)));
    });
}

#[cfg(target_os = "linux")]
#[test]
fn ui_scale_offscreen_render_resizes_content_within_the_same_surface() -> anyhow::Result<()> {
    use gpui::{HeadlessAppContext, PlatformHeadlessRenderer};
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::sync::Arc;

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(()),
        || {
            Ok(Some(
                Box::new(WgpuHeadlessRenderer::new()?) as Box<dyn PlatformHeadlessRenderer>
            ))
        },
    );
    let window = app.open_window(size(px(320.), px(240.)), |_, cx| {
        cx.new(|_| ZoomProbe { clicks: 0 })
    })?;
    app.simulate_scale_factor_change(window.into(), 1.5)?;
    let black = [0, 0, 0, 255];
    let red = [255, 0, 0, 255];
    for (scale, (x, y), pixel) in [
        (0.5, (75, 60), red),
        (1., (210, 150), black),
        (1.25, (210, 150), red),
        (2.5, (375, 300), red),
    ] {
        app.update_window(window.into(), |_, window, cx| {
            window.set_ui_scale(scale, cx);
            window.draw(cx).clear(cx);
        })?;
        let image = app.capture_screenshot(window.into())?;
        assert_eq!(image.dimensions(), (480, 360));
        assert_eq!(image.get_pixel(x, y).0, pixel, "UI scale {scale}");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn client_window_shadow_is_wider_below_and_keeps_its_size_at_ui_zoom() -> anyhow::Result<()> {
    use gpui::{HeadlessAppContext, WindowDecorations, white};
    use gpui_component::{window_border, window_paddings};
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::sync::Arc;

    struct Frame;

    impl Render for Frame {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .bg(white())
                .child(window_border().child(div().size_full().bg(white())))
        }
    }

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(()),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(gpui_component::init);
    let window = app.open_window(size(px(320.), px(240.)), |window, cx| {
        window.request_decorations(WindowDecorations::Client);
        cx.new(|_| Frame)
    })?;
    app.simulate_scale_factor_change(window.into(), 1.5)?;

    let mut sample_shadow = |ui_scale| -> anyhow::Result<[u8; 4]> {
        let margin = app.update_window(window.into(), |_, window, cx| {
            window.set_ui_scale(ui_scale, cx);
            window.draw(cx).clear(cx);
            window_paddings(window)
                .bottom
                .scale(window.scale_factor())
                .0
                .round() as u32
        })?;
        let image = app.capture_screenshot(window.into())?;
        let x = image.width() / 2;
        let frame_bottom = image.height() - margin;
        let darkness = |y| 255 - image.get_pixel(x, y).0[0];
        Ok([
            darkness(margin - 13),
            darkness(frame_bottom + 12),
            darkness(frame_bottom + 30),
            darkness(image.height() - 1),
        ])
    };
    let [top, bottom, tail, edge] = sample_shadow(1.)?;
    assert!(
        bottom > top && bottom > tail && tail > edge,
        "{top}, {bottom}, {tail}, {edge}"
    );
    assert_eq!(edge, 0, "the shadow fades out before the surface edge");
    for (normal, zoomed) in [top, bottom, tail, edge]
        .into_iter()
        .zip(sample_shadow(1.5)?)
    {
        assert!(normal.abs_diff(zoomed) <= 1, "{normal} vs {zoomed}");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn dialog_dim_respects_rounded_window_corners_and_shadows() -> anyhow::Result<()> {
    use gpui::{
        DevicePixels, HeadlessAppContext, PlatformAtlas, PlatformHeadlessRenderer, Scene, Size,
        WindowDecorations, black, white,
    };
    use gpui_component::{Root, Theme, WindowExt as _, window_paddings};
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::{sync::Arc, time::Duration};

    struct TransparentRenderer(WgpuHeadlessRenderer);

    impl PlatformHeadlessRenderer for TransparentRenderer {
        fn render_scene_to_image(
            &mut self,
            scene: &Scene,
            size: Size<DevicePixels>,
        ) -> anyhow::Result<image::RgbaImage> {
            self.0.render_scene_to_transparent_image(scene, size)
        }

        fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
            self.0.render_scene(scene, size)
        }

        fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
            self.0.sprite_atlas()
        }
    }

    struct Frame;

    impl Render for Frame {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(white())
        }
    }

    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(()),
        || {
            Ok(Some(Box::new(TransparentRenderer(
                WgpuHeadlessRenderer::new()?,
            ))))
        },
    );
    app.update(|cx| {
        gpui_component::init(cx);
        Theme::update(cx, |theme| {
            theme.window_radius = px(28.);
            theme.overlay = black().opacity(0.5);
        });
        cx.set_reduce_motion(false);
    });
    let window = app.open_window(size(px(760.), px(560.)), |window, cx| {
        window.request_decorations(WindowDecorations::Client);
        let content = cx.new(|_| Frame);
        cx.new(|cx| Root::new(content, window, cx))
    })?;
    app.simulate_scale_factor_change(window.into(), 1.5)?;
    let capture = |app: &mut HeadlessAppContext| -> anyhow::Result<image::RgbaImage> {
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        app.capture_screenshot(window.into())
    };

    for zoom in [1., 1.25] {
        app.update_window(window.into(), |_, window, cx| window.set_ui_scale(zoom, cx))?;
        let before = capture(&mut app)?;
        let inset = app.update_window(window.into(), |_, window, _| {
            window_paddings(window)
                .left
                .scale(window.scale_factor())
                .0
                .round() as u32
        })?;
        app.update_window(window.into(), |_, window, cx| {
            window.open_dialog(cx, |dialog, _, _| dialog.title("Dialog"));
        })?;
        capture(&mut app)?;
        app.advance_clock(Duration::from_millis(200));
        let open = capture(&mut app)?;
        app.update_window(window.into(), |_, window, cx| window.close_dialog(cx))?;
        capture(&mut app)?;
        app.advance_clock(Duration::from_millis(70));
        let closing = capture(&mut app)?;

        let (width, height) = before.dimensions();
        let top_left = inset + 2;
        let right = width - inset - 3;
        let bottom = height - inset - 3;
        for (x, y) in [
            (3, 3),
            (inset - 3, height / 2),
            (top_left, top_left),
            (right, top_left),
            (top_left, bottom),
            (right, bottom),
        ] {
            assert_eq!(
                before.get_pixel(x, y),
                open.get_pixel(x, y),
                "open at ({x}, {y})"
            );
            assert_eq!(
                before.get_pixel(x, y),
                closing.get_pixel(x, y),
                "closing at ({x}, {y})"
            );
        }
        let sample = (inset + 8, height / 2);
        let before = before.get_pixel(sample.0, sample.1).0;
        let open = open.get_pixel(sample.0, sample.1).0;
        let closing = closing.get_pixel(sample.0, sample.1).0;
        assert!(open[0] < closing[0] && closing[0] < before[0]);

        app.advance_clock(Duration::from_millis(200));
        capture(&mut app)?;
    }
    Ok(())
}
