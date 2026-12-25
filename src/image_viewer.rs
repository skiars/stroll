use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Entity,
    FocusHandle, ImageFormat, ImageSource, InteractiveElement as _, IntoElement, MouseButton,
    ObjectFit, ParentElement as _, Pixels, Point, Role, ScrollDelta, ScrollEvent, SharedString,
    Size, StatefulInteractiveElement as _, Styled as _, StyledImage as _, TouchPhase, Window,
    canvas, deferred, hsla, img, point, prelude::FluentBuilder as _, px, relative, size,
};
use gpui_component::{
    ActiveTheme as _, MODAL_POPUP_PRIORITY, PopupFrame, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    doc_graphics::{SvgCopySource, svg_copy_menu_items},
    workspace::{Palette, icon, icon_button, toast},
};

const PREVIEW_GROUP: &str = "image-preview";
const ZOOM_STOPS: [f32; 12] = [0.25, 0.5, 0.75, 1., 1.25, 1.5, 1.75, 2., 2.5, 3., 3.5, 4.];
const SCROLL_STEP: Pixels = px(48.);
const SCROLL_IDLE: Duration = Duration::from_millis(250);
const FIT_VIEWPORT_FRACTION: f32 = 0.86;
const CARD_PADDING: Pixels = px(12.);

#[derive(Clone)]
pub(crate) struct PreviewCopy {
    pub svg: SvgCopySource,
    pub mermaid_source: Option<SharedString>,
}

#[derive(Clone)]
pub(crate) struct Preview {
    pub title: SharedString,
    pub image: ImageSource,
    pub copy: Option<PreviewCopy>,
}

#[derive(Default)]
struct ZoomScroll {
    remainder: f32,
    last_event: Option<Instant>,
}

impl ZoomScroll {
    fn push(&mut self, event: &ScrollEvent, now: Instant) -> i32 {
        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            *self = Self::default();
            return 0;
        }
        if event.touch_phase == TouchPhase::Started
            || self
                .last_event
                .is_some_and(|last| now.duration_since(last) >= SCROLL_IDLE)
        {
            self.remainder = 0.;
        }
        let delta = match event.delta {
            ScrollDelta::Lines(delta) => delta.y.clamp(-1., 1.),
            ScrollDelta::Pixels(delta) => delta.y / SCROLL_STEP,
        };
        if delta == 0. || !delta.is_finite() {
            return 0;
        }
        self.last_event = Some(now);
        let total = self.remainder + delta;
        self.remainder = total.fract();
        total as i32
    }
}

fn stepped_zoom(current: f32, steps: i32) -> Option<f32> {
    if steps > 0 {
        let first = ZOOM_STOPS.partition_point(|&stop| stop <= current);
        (first < ZOOM_STOPS.len())
            .then(|| ZOOM_STOPS[(first + steps as usize - 1).min(ZOOM_STOPS.len() - 1)])
    } else if steps < 0 {
        let end = ZOOM_STOPS.partition_point(|&stop| stop < current);
        (end > 0).then(|| ZOOM_STOPS[end.saturating_sub(steps.unsigned_abs() as usize)])
    } else {
        None
    }
}

fn clamp_offset(
    offset: Point<Pixels>,
    viewport: Size<Pixels>,
    image: Size<Pixels>,
) -> Point<Pixels> {
    let horizontal = ((image.width + CARD_PADDING * 2. - viewport.width) / 2.).max(px(0.));
    let vertical = ((image.height + CARD_PADDING * 2. - viewport.height) / 2.).max(px(0.));
    point(
        offset.x.clamp(-horizontal, horizontal),
        offset.y.clamp(-vertical, vertical),
    )
}

pub(crate) struct PreviewModal {
    preview: Preview,
    focus: FocusHandle,
    on_close: Rc<dyn Fn(&mut Window, &mut App)>,
    viewport: Rc<Cell<Bounds<Pixels>>>,
    content_bounds: Rc<Cell<Bounds<Pixels>>>,
    intrinsic: Rc<Cell<Option<Size<Pixels>>>>,
    zoom: Option<f32>,
    offset: Point<Pixels>,
    drag: Option<Point<Pixels>>,
    zoom_scroll: ZoomScroll,
}

impl PreviewModal {
    pub(crate) fn new(
        preview: Preview,
        focus: FocusHandle,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            preview,
            focus,
            on_close: Rc::new(on_close),
            viewport: Rc::default(),
            content_bounds: Rc::default(),
            intrinsic: Rc::default(),
            zoom: None,
            offset: Point::default(),
            drag: None,
            zoom_scroll: ZoomScroll::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn image(&self) -> &ImageSource {
        &self.preview.image
    }

    #[cfg(test)]
    pub(crate) fn zoom(&self) -> Option<f32> {
        self.zoom
    }

    #[cfg(test)]
    pub(crate) fn offset(&self) -> Point<Pixels> {
        self.offset
    }

    fn fitted_zoom(viewport: Bounds<Pixels>, intrinsic: Size<Pixels>) -> f32 {
        if viewport.size.width <= px(0.) || viewport.size.height <= px(0.) {
            return 1.;
        }
        let available_w =
            (viewport.size.width * FIT_VIEWPORT_FRACTION - CARD_PADDING * 2.).max(px(1.));
        let available_h =
            (viewport.size.height * FIT_VIEWPORT_FRACTION - CARD_PADDING * 2.).max(px(1.));
        (available_w / intrinsic.width)
            .min(available_h / intrinsic.height)
            .clamp(0.05, 1.)
    }

    fn zoom_at(&mut self, steps: i32, anchor: Option<Point<Pixels>>) -> bool {
        let Some(intrinsic) = self.intrinsic.get() else {
            return false;
        };
        let viewport = self.viewport.get();
        let fit = Self::fitted_zoom(viewport, intrinsic);
        let old = self.zoom.unwrap_or(fit);
        let Some(new) = stepped_zoom(old, steps) else {
            return false;
        };
        let anchor = anchor.unwrap_or_else(|| viewport.center()) - viewport.center();
        let offset = clamp_offset(self.offset, viewport.size, intrinsic.map(|side| side * old));
        self.offset = clamp_offset(
            anchor + (offset - anchor) * (new / old),
            viewport.size,
            intrinsic.map(|side| side * new),
        );
        self.zoom = Some(new);
        true
    }

    fn pan_by(&mut self, delta: Point<Pixels>) -> bool {
        let Some(intrinsic) = self.intrinsic.get() else {
            return false;
        };
        let viewport = self.viewport.get();
        let zoom = self
            .zoom
            .unwrap_or_else(|| Self::fitted_zoom(viewport, intrinsic));
        let display = intrinsic.map(|side| side * zoom);
        let offset = clamp_offset(self.offset, viewport.size, display);
        self.offset = clamp_offset(offset + delta, viewport.size, display);
        self.offset != offset
    }

    fn can_pan(&self) -> bool {
        let Some(intrinsic) = self.intrinsic.get() else {
            return false;
        };
        let viewport = self.viewport.get();
        let zoom = self
            .zoom
            .unwrap_or_else(|| Self::fitted_zoom(viewport, intrinsic));
        let display = intrinsic.map(|side| side * zoom);
        display.width + CARD_PADDING * 2. > viewport.size.width + px(0.5)
            || display.height + CARD_PADDING * 2. > viewport.size.height + px(0.5)
    }

    fn effective_zoom(&self) -> Option<f32> {
        let intrinsic = self.intrinsic.get()?;
        Some(
            self.zoom
                .unwrap_or_else(|| Self::fitted_zoom(self.viewport.get(), intrinsic)),
        )
    }
}

impl gpui::Render for PreviewModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let source = self.preview.image.clone();
        let viewport_cell = self.viewport.clone();
        let content_bounds_cell = self.content_bounds.clone();
        let intrinsic_cell = self.intrinsic.clone();
        let zoom_override = self.zoom;
        let offset = self.offset;
        let card_bg = colors.bg;
        let card_border = colors.border;

        let canvas_content = canvas(
            move |bounds, window, cx| {
                viewport_cell.set(bounds);
                let mut probe = img(source.clone())
                    .limit_intrinsic_size_to_device_pixels()
                    .into_any_element();
                let measured = probe.layout_as_root(AvailableSpace::min_size(), window, cx);
                if measured.width > px(0.) && measured.height > px(0.) {
                    intrinsic_cell.set(Some(measured));
                    let fit = PreviewModal::fitted_zoom(bounds, measured);
                    let zoom = zoom_override.unwrap_or(fit);
                    let display = measured.map(|side| side * zoom);
                    let offset = clamp_offset(offset, bounds.size, display);
                    let origin =
                        bounds.center() + offset - point(display.width / 2., display.height / 2.);
                    let card_bounds = Bounds::new(
                        origin - point(CARD_PADDING, CARD_PADDING),
                        display + size(CARD_PADDING * 2., CARD_PADDING * 2.),
                    );
                    content_bounds_cell.set(card_bounds);
                    let mut card = gpui::div()
                        .id("image-preview-card")
                        .p(CARD_PADDING)
                        .rounded(px(10.))
                        .bg(card_bg)
                        .border_1()
                        .border_color(card_border)
                        .shadow_lg()
                        .child(
                            img(source)
                                .id("image-preview-content")
                                .size_full()
                                .object_fit(ObjectFit::Fill),
                        )
                        .into_any_element();
                    card.prepaint_as_root(
                        card_bounds.origin,
                        card_bounds.size.map(AvailableSpace::Definite),
                        window,
                        cx,
                    );
                    card
                } else {
                    let mut fallback = gpui::div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(source)
                                .id("image-preview-content")
                                .object_fit(ObjectFit::Contain)
                                .max_w(relative(FIT_VIEWPORT_FRACTION))
                                .max_h(relative(FIT_VIEWPORT_FRACTION)),
                        )
                        .into_any_element();
                    fallback.prepaint_as_root(
                        bounds.origin,
                        bounds.size.map(AvailableSpace::Definite),
                        window,
                        cx,
                    );
                    content_bounds_cell.set(Bounds::default());
                    fallback
                }
            },
            move |_viewport, mut element, window, cx| {
                element.paint(window, cx);
            },
        )
        .size_full();

        let zoom_percent = self
            .effective_zoom()
            .map(|zoom| format!("{}%", (zoom * 100.).round() as u32));
        let is_fit = self.zoom.is_none();
        let can_pan = self.can_pan();
        let on_close_key = self.on_close.clone();
        let on_close_button = self.on_close.clone();

        let controls = h_flex()
            .id("image-preview-controls")
            .debug_selector(|| "image-preview-controls".into())
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_full()
            .bg(colors.elevated.opacity(0.92))
            .border_1()
            .border_color(colors.border)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                icon_button(
                    "image-preview-zoom-out",
                    IconName::Minus,
                    t!("image.zoom_out"),
                )
                .debug_selector(|| "image-preview-zoom-out".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.zoom_scroll = ZoomScroll::default();
                    if this.zoom_at(-1, None) {
                        cx.notify();
                    }
                })),
            )
            .children(zoom_percent.map(|label| {
                gpui::div()
                    .px_1()
                    .text_sm()
                    .text_color(colors.muted)
                    .child(label)
            }))
            .child(
                icon_button("image-preview-zoom-in", IconName::Plus, t!("image.zoom_in"))
                    .debug_selector(|| "image-preview-zoom-in".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom_scroll = ZoomScroll::default();
                        if this.zoom_at(1, None) {
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("image-preview-actual-size")
                    .debug_selector(|| "image-preview-actual-size".into())
                    .small()
                    .ghost()
                    .label("100%")
                    .tooltip(t!("image.actual_size"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom_scroll = ZoomScroll::default();
                        this.zoom = Some(1.);
                        this.offset = Point::default();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("image-preview-fit")
                    .debug_selector(|| "image-preview-fit".into())
                    .small()
                    .ghost()
                    .label(t!("image.fit"))
                    .selected(is_fit)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom_scroll = ZoomScroll::default();
                        this.zoom = None;
                        this.offset = Point::default();
                        cx.notify();
                    })),
            );

        let mut backdrop = gpui::div()
            .id("image-preview")
            .role(Role::Dialog)
            .aria_label(self.preview.title.clone())
            .absolute()
            .inset_0()
            .occlude()
            .group(PREVIEW_GROUP)
            .bg(hsla(0., 0., 0., 0.44))
            .track_focus(&self.focus)
            .focusable()
            .when(self.drag.is_some(), |view| {
                view.cursor(CursorStyle::ClosedHand)
            })
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            window.prevent_default();
                            cx.stop_propagation();
                            on_close_key(window, cx);
                        }
                        "+" | "=" => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.zoom_scroll = ZoomScroll::default();
                            if this.zoom_at(1, None) {
                                cx.notify();
                            }
                        }
                        "-" | "_" => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.zoom_scroll = ZoomScroll::default();
                            if this.zoom_at(-1, None) {
                                cx.notify();
                            }
                        }
                        "0" => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.zoom_scroll = ZoomScroll::default();
                            this.zoom = None;
                            this.offset = Point::default();
                            cx.notify();
                        }
                        "1" => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.zoom_scroll = ZoomScroll::default();
                            this.zoom = Some(1.);
                            this.offset = Point::default();
                            cx.notify();
                        }
                        _ => {}
                    }
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                if event.modifiers.control || event.modifiers.platform {
                    let steps = this.zoom_scroll.push(event, cx.background_executor().now());
                    if steps != 0 && this.zoom_at(steps, Some(event.position)) {
                        cx.notify();
                    }
                    cx.stop_propagation();
                } else {
                    this.zoom_scroll = ZoomScroll::default();
                    let mut delta = event.delta.pixel_delta(SCROLL_STEP);
                    if event.modifiers.shift && delta.x == px(0.) {
                        delta = point(delta.y, px(0.));
                    }
                    if this.pan_by(delta) {
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    let bounds = this.content_bounds.get();
                    if bounds.size.width > px(0.)
                        && bounds.size.height > px(0.)
                        && bounds.contains(&event.position)
                    {
                        cx.stop_propagation();
                        if this.can_pan() {
                            this.drag = Some(event.position);
                            cx.notify();
                        }
                    } else {
                        (this.on_close)(window, cx);
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, _window, cx| {
                    if let Some(previous) = this.drag {
                        this.drag = Some(event.position);
                        if this.pan_by(event.position - previous) {
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    let Some(copy) = this.preview.copy.clone() else {
                        return;
                    };
                    let bounds = this.content_bounds.get();
                    if bounds.size.width > px(0.)
                        && bounds.size.height > px(0.)
                        && !bounds.contains(&event.position)
                    {
                        return;
                    }
                    cx.stop_propagation();
                    let position = event.position;
                    window.defer(cx, move |window, cx| {
                        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
                            for item in svg_copy_menu_items(copy.svg) {
                                menu = menu.item(item);
                            }
                            if let Some(raw_source) = copy.mermaid_source {
                                menu = menu.item(
                                    PopupMenuItem::new(t!("docs.copy_code"))
                                        .icon(IconName::Copy)
                                        .on_click(move |_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                raw_source.to_string(),
                                            ));
                                            toast::copied(raw_source.as_ref(), window, cx);
                                        }),
                                );
                            }
                            menu
                        });
                        if !menu.read(cx).is_empty() {
                            PopupMenu::show_at(menu, position, window, cx);
                        }
                    });
                }),
            )
            .child(
                gpui::div()
                    .absolute()
                    .inset_0()
                    .when(can_pan && self.drag.is_none(), |el| {
                        el.cursor(CursorStyle::OpenHand)
                    })
                    .child(canvas_content),
            )
            .child(
                gpui::div()
                    .absolute()
                    .bottom(px(18.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(controls),
            )
            .child(
                gpui::div()
                    .id("image-preview-close")
                    .debug_selector(|| "image-preview-close".into())
                    .role(Role::Button)
                    .aria_label(t!("common.close"))
                    .tab_index(0)
                    .absolute()
                    .top(px(48.))
                    .right(px(14.))
                    .size(px(32.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0., 0., 0., 0.32))
                    .opacity(0.)
                    .group_hover(PREVIEW_GROUP, |style| style.opacity(1.))
                    .hover(|style| style.bg(hsla(0., 0., 0., 0.52)))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| on_close_button(window, cx))
                    .child(icon(IconName::X, hsla(0., 0., 1., 1.), 16.)),
            );
        backdrop.style().backdrop_blur = Some(px(24.));
        backdrop.style().backdrop_saturation = Some(1.15);

        backdrop
    }
}

pub(crate) fn is_image(path: &Path) -> bool {
    format(path).is_some()
}

pub(crate) fn format(path: &Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        "pnm" | "ppm" | "pgm" | "pbm" => ImageFormat::Pnm,
        _ => return None,
    })
}

pub(crate) fn preview_layer(modal: &Entity<PreviewModal>) -> AnyElement {
    deferred(PopupFrame::new(modal.clone(), false))
        .with_priority(MODAL_POPUP_PRIORITY + 1)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    #[test]
    fn image_extensions_are_case_insensitive() {
        for path in ["a.png", "a.JPG", "a.jpeg", "a.webp", "a.gif", "a.svg"] {
            assert!(is_image(Path::new(path)), "{path}");
        }
        for path in ["a.rs", "a.md", "a", "a.png.txt"] {
            assert!(!is_image(Path::new(path)), "{path}");
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn preview_closes_with_escape_and_backdrop_but_not_on_the_image(cx: &mut gpui::TestAppContext) {
        use std::{
            cell::{Cell, RefCell},
            rc::Rc,
        };

        use gpui::{Context, Render, RenderImage, VisualTestContext, Window, point};
        use image::{Frame, Rgba, RgbaImage};

        struct PreviewRoot {
            modal: Entity<PreviewModal>,
        }

        impl Render for PreviewRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                preview_layer(&self.modal)
            }
        }

        cx.update(gpui_component::init);
        let closes = Rc::new(Cell::new(0));
        let root_closes = closes.clone();
        let focus = Rc::new(RefCell::new(None));
        let focus_handle = focus.clone();
        let modal_cell = Rc::new(RefCell::new(None));
        let modal_ref = modal_cell.clone();
        let source = ImageSource::Render(std::sync::Arc::new(RenderImage::new([Frame::new(
            RgbaImage::from_pixel(20, 20, Rgba([80, 140, 220, 255])),
        )])));
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let handle = cx.focus_handle();
            *focus_handle.borrow_mut() = Some(handle.clone());
            let closes = root_closes.clone();
            let modal = cx.new(|_| {
                PreviewModal::new(
                    Preview {
                        title: "preview".into(),
                        image: source,
                        copy: None,
                    },
                    handle,
                    move |_, _| closes.set(closes.get() + 1),
                )
            });
            *modal_ref.borrow_mut() = Some(modal.clone());
            PreviewRoot { modal }
        });
        let cx: &mut VisualTestContext = cx;
        let focus = focus.borrow().clone().unwrap();
        let modal = modal_cell.borrow().clone().unwrap();
        cx.update(|window, cx| {
            focus.focus(window, cx);
            let _ = window.draw(cx);
        });

        cx.simulate_keystrokes("escape");
        assert_eq!(closes.get(), 1);

        cx.simulate_click(point(px(4.), px(4.)), Default::default());
        assert_eq!(closes.get(), 2);

        let center = cx.update(|window, _| window.viewport_size() / 2.);
        cx.simulate_click(point(center.width, center.height), Default::default());
        assert_eq!(closes.get(), 2, "clicking the image should keep it open");

        let viewport = cx.update(|window, _| window.viewport_size());
        cx.simulate_click(point(viewport.width - px(30.), px(64.)), Default::default());
        assert_eq!(closes.get(), 3, "the close button should close the preview");

        // Zoom controls: zoom in via keyboard/button, 100%, and Fit.
        let zoom_in = cx
            .debug_bounds("image-preview-zoom-in")
            .expect("zoom-in button bounds");
        cx.simulate_click(zoom_in.center(), Default::default());
        cx.update(|_, cx| {
            assert!(modal.read(cx).zoom().is_some_and(|z| z > 1.));
        });
        let fit_btn = cx
            .debug_bounds("image-preview-fit")
            .expect("fit button bounds");
        cx.simulate_click(fit_btn.center(), Default::default());
        cx.update(|_, cx| {
            assert_eq!(modal.read(cx).zoom(), None);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn preview_supports_zoom_and_drag_pan_on_large_svg(cx: &mut gpui::TestAppContext) {
        use std::{cell::RefCell, rc::Rc};

        use gpui::{Context, Render, VisualTestContext, Window, point};

        struct PreviewRoot {
            modal: Entity<PreviewModal>,
        }

        impl Render for PreviewRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                preview_layer(&self.modal)
            }
        }

        cx.update(gpui_component::init);
        let focus = Rc::new(RefCell::new(None));
        let focus_handle = focus.clone();
        let modal_cell = Rc::new(RefCell::new(None));
        let modal_ref = modal_cell.clone();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="1200" viewBox="0 0 1600 1200"><rect width="1600" height="1200" fill="#4f6bed"/></svg>"##;
        let parsed = cx.update(|cx| cx.svg_renderer().parse_standalone_svg(svg).unwrap());
        let source: ImageSource = gpui::ImageContent::svg(std::sync::Arc::new(parsed)).into();

        let (_, cx) = cx.add_window_view(move |_, cx| {
            let handle = cx.focus_handle();
            *focus_handle.borrow_mut() = Some(handle.clone());
            let modal = cx.new(|_| {
                PreviewModal::new(
                    Preview {
                        title: "Mermaid".into(),
                        image: source,
                        copy: None,
                    },
                    handle,
                    move |_, _| {},
                )
            });
            *modal_ref.borrow_mut() = Some(modal.clone());
            PreviewRoot { modal }
        });
        let cx: &mut VisualTestContext = cx;
        let focus = focus.borrow().clone().unwrap();
        let modal = modal_cell.borrow().clone().unwrap();
        cx.update(|window, cx| {
            focus.focus(window, cx);
            let _ = window.draw(cx);
        });

        let actual = cx
            .debug_bounds("image-preview-actual-size")
            .expect("100% button bounds");
        cx.simulate_click(actual.center(), Default::default());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(modal.read(cx).zoom(), Some(1.));
        });

        // Dragging inside the oversized SVG pans its offset.
        let center = cx.update(|window, _| window.viewport_size() / 2.);
        let start = point(center.width, center.height);
        let end = point(center.width - px(40.), center.height - px(30.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.update(|_, cx| {
            let offset = modal.read(cx).offset();
            assert!(offset.x < px(0.) && offset.y < px(0.), "{offset:?}");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn preview_context_menu_copies_png_svg_and_source(cx: &mut gpui::TestAppContext) {
        use gpui::{ClipboardEntry, Context, Modifiers, Render, VisualTestContext, Window, point};
        use std::time::{Duration, Instant};

        struct PreviewRoot {
            modal: Entity<PreviewModal>,
        }

        impl Render for PreviewRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                preview_layer(&self.modal)
            }
        }

        cx.update(gpui_component::init);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40" viewBox="0 0 80 40"><rect width="80" height="40" fill="#4f6bed"/></svg>"##;
        let parsed = std::sync::Arc::new(
            cx.update(|cx| cx.svg_renderer().parse_standalone_svg(svg).unwrap()),
        );
        let source: ImageSource = gpui::ImageContent::svg(parsed.clone()).into();
        let mermaid_source: SharedString = "flowchart LR\nA --> B".into();
        let copy = PreviewCopy {
            svg: SvgCopySource {
                parsed: Some(parsed),
                raw_svg: svg.into(),
                png_background: Some(gpui::rgb(0xffffff)),
                png_padding: 8.,
            },
            mermaid_source: Some(mermaid_source.clone()),
        };

        let (_, cx) = cx.add_window_view(move |window, cx| {
            let handle = cx.focus_handle();
            let modal = cx.new(|_| {
                PreviewModal::new(
                    Preview {
                        title: "Mermaid".into(),
                        image: source,
                        copy: Some(copy),
                    },
                    handle,
                    move |_, _| {},
                )
            });
            let view = cx.new(|_| PreviewRoot { modal });
            gpui_component::Root::new(view, window, cx)
        });
        let cx: &mut VisualTestContext = cx;
        cx.simulate_resize(size(px(640.), px(480.)));
        crate::workspace::finish_scroll_navigation(cx);

        let center = cx.update(|window, _| {
            let s = window.viewport_size();
            point(s.width / 2., s.height / 2.)
        });
        let open_menu = |cx: &mut VisualTestContext| {
            cx.simulate_mouse_down(center, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(center, MouseButton::Right, Modifiers::none());
            crate::workspace::finish_scroll_navigation(cx);
            assert!(
                cx.debug_bounds("popup-menu-surface").is_some(),
                "expected preview context menu"
            );
        };

        open_menu(cx);
        cx.simulate_keystrokes("down enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        let png_bytes = loop {
            crate::workspace::finish_scroll_navigation(cx);
            if let Some(bytes) = cx.read_from_clipboard().and_then(|item| {
                item.entries().iter().find_map(|entry| match entry {
                    ClipboardEntry::Image(img) if img.format == ImageFormat::Png => {
                        Some(img.bytes.clone())
                    }
                    _ => None,
                })
            }) {
                break bytes;
            }
            assert!(
                Instant::now() < deadline,
                "Timed out copying preview as PNG"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let decoded = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 255, 255, 255]);

        open_menu(cx);
        cx.simulate_keystrokes("down down enter");
        crate::workspace::finish_scroll_navigation(cx);
        let svg_item = cx.read_from_clipboard().expect("SVG clipboard item");
        assert!(svg_item.entries().iter().any(|entry| matches!(
            entry,
            ClipboardEntry::Image(img) if img.format == ImageFormat::Svg
        )));
        assert_eq!(svg_item.text().as_deref(), Some(svg));

        open_menu(cx);
        cx.simulate_keystrokes("down down down enter");
        crate::workspace::finish_scroll_navigation(cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(mermaid_source.to_string())
        );
    }
}
