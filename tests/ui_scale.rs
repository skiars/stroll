use gpui::{
    AppContext as _, Context, Modifiers, Render, Styled, TestAppContext, TestDispatcher, Window,
    div, point, prelude::*, px, rgb, size,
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
