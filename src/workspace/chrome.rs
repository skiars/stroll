use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, FocusableExt as _, Icon, Selectable as _, Sizable as _,
    ThemeMode,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    h_flex,
    input::{EditorState, Input, InputState},
    resizable::HandleEdge,
    scroll::{Scrollbar, ScrollbarHandle, thin_scrollbar},
    window_corner_radii, window_paddings,
};
use gpui_kit_assets::IconName;

#[cfg(not(target_os = "macos"))]
use super::app_menu;
use super::{Palette, Workspace, project_gradient::ProjectGradient};

#[derive(Clone)]
pub(crate) struct PaneDrag {
    pub(crate) edge: HandleEdge,
    offset: Rc<Cell<Pixels>>,
}

impl PaneDrag {
    pub(crate) fn offset(&self) -> Pixels {
        self.offset.get()
    }
}

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(super) struct TopbarView(pub(super) WeakEntity<Workspace>);

impl Render for TopbarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |workspace, cx| {
                let mode = cx.theme().mode;
                let colors = Palette::for_mode(mode);
                let gradient = workspace.project_gradient(mode, colors);
                div()
                    .relative()
                    .size_full()
                    .children(gradient.map(|gradient| gradient.titlebar(TOPBAR_HEIGHT)))
                    .child(if workspace.standalone_state.standalone {
                        workspace
                            .standalone_topbar(window, cx, colors)
                            .into_any_element()
                    } else {
                        let topbar_colors = if gradient.is_some() {
                            ProjectGradient::controls(colors, mode)
                        } else {
                            colors
                        };
                        workspace
                            .topbar(window, cx, topbar_colors, gradient.is_some())
                            .into_any_element()
                    })
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

pub(super) const TOPBAR_HEIGHT: Pixels = px(36.);
pub(super) const FILE_TOOLBAR_HEIGHT: Pixels = px(36.);
pub(super) const TAB_BAR_BUTTON_SIZE: Pixels = px(22.);
pub(super) const TAB_CLOSE_BUTTON_SIZE: Pixels = px(20.);
pub(super) const TAB_CLOSE_ICON_SIZE: Pixels = px(14.);
pub(super) const STATUS_BUTTON_HEIGHT: Pixels = px(22.);
pub(super) const FILE_TREE_MIN_WIDTH: Pixels = px(160.);
pub(super) const PANE_RESIZE_GUTTER: Pixels = px(5.);
pub(super) const PANE_RESIZE_HIT_WIDTH: Pixels = px(4.);
pub(super) const PANE_SHADOW_OPACITY: f32 = 0.09;
pub(super) const DARK_PANE_DIVIDER: u32 = 0x3d4048;

pub(super) fn pane_resize_handle<T: 'static, E: 'static + Render>(
    id: &'static str,
    axis: Axis,
    draw_divider: bool,
) -> gpui_base::ResizeHandle<T, E> {
    gpui_base::resize_handle(id, axis)
        .with_hover_delay(Duration::from_millis(120))
        .with_scroll_passthrough()
        .with_appearance(Rc::new(move |handle, window, cx| {
            use gpui_base::{ResizeHandleState, Transition, transition};

            let (length, opacity) = match handle.state() {
                ResizeHandleState::Idle => (px(0.), 0.),
                ResizeHandleState::Hovered => (px(32.), 0.7),
                ResizeHandleState::Pressed => (px(44.), 0.9),
                ResizeHandleState::Dragging => (px(52.), 1.),
            };
            let theme = cx.theme();
            let (border, accent, radius) = (theme.border, theme.accent, theme.radius_full());
            let motion = theme.motion_tokens();
            let policy = Transition::new(motion.duration_fast).easing(motion.easing_move.clone());
            let length = transition("pane-thumb-length", length, policy.clone(), window, cx);
            let opacity =
                transition("pane-thumb-opacity", opacity, policy, window, cx).clamp(0., 1.);
            let thickness = px(4.);
            let offset = (px(1.) - thickness) * 0.5;

            Some(
                div()
                    .flex_none()
                    .flex()
                    .when(draw_divider, |line| line.bg(border))
                    .map(|line| match axis {
                        Axis::Horizontal => line.w(px(1.)).h_full().items_center(),
                        Axis::Vertical => line.h(px(1.)).w_full().items_start().justify_center(),
                    })
                    .when(length > px(0.5), |line| {
                        // Draw above both panes and their borders, below popups.
                        line.child(deferred(
                            div()
                                .flex_none()
                                .rounded(radius)
                                .bg(accent)
                                .opacity(opacity)
                                .map(|pill| match axis {
                                    Axis::Horizontal => pill.w(thickness).h(length).ml(offset),
                                    Axis::Vertical => pill.h(thickness).w(length).mt(offset),
                                }),
                        ))
                    })
                    .into_any_element(),
            )
        }))
}

pub(super) fn corner_resize_handle(
    id: &'static str,
    label: impl Into<SharedString>,
    color: Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .aria_label(label)
        .group(id)
        .absolute()
        .right_0()
        .bottom_0()
        .size(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::ResizeUpLeftDownRight)
        .child(
            div()
                .flex()
                .opacity(0.)
                .group_hover(id, |icon| icon.opacity(1.))
                .child(icon(IconName::MoveDiagonal2, color, 11.)),
        )
}

pub(super) fn resize_from_corner(
    start: Bounds<Pixels>,
    delta: Point<Pixels>,
    limit: Point<Pixels>,
    minimum: Size<Pixels>,
) -> Size<Pixels> {
    let max_width = (limit.x - start.left()).max(px(0.));
    let max_height = (limit.y - start.top()).max(px(0.));
    let min_width = minimum.width.min(start.size.width).min(max_width);
    let min_height = minimum.height.min(start.size.height).min(max_height);
    size(
        (start.size.width + delta.x).clamp(min_width, max_width),
        (start.size.height + delta.y).clamp(min_height, max_height),
    )
}

#[track_caller]
pub(crate) fn pane_scrollbar<H: ScrollbarHandle + Clone>(handle: &H) -> Scrollbar {
    thin_scrollbar(handle).styles(|styles| styles.thumb(|thumb| thumb.inset(px(4.))))
}

pub(crate) fn scroll_row_with_context(
    scroll: &ScrollHandle,
    row: std::ops::Range<Pixels>,
    viewport_height: Pixels,
    max_scroll: Pixels,
    top_inset: Pixels,
    context: (Pixels, Pixels),
) {
    let (before, after) = context;
    let available = (viewport_height - (row.end - row.start) - top_inset).max(px(0.));
    let context_height = before + after;
    let scale = if context_height > available {
        available / context_height
    } else {
        1.
    };
    let min_top = row.end + after * scale - viewport_height;
    let max_top = row.start - top_inset - before * scale;
    let offset = scroll.offset();
    let target = (-offset.y)
        .clamp(min_top.min(max_top), max_top)
        .clamp(px(0.), max_scroll);
    if -target != offset.y {
        scroll.set_offset(point(offset.x, -target));
    }
}

pub(crate) fn panel_resize(id: &'static str, edge: HandleEdge, top: Pixels) -> impl IntoElement {
    div()
        .absolute()
        .top(top)
        .bottom_0()
        .w(PANE_RESIZE_HIT_WIDTH)
        .map(|band| match edge {
            HandleEdge::Leading => band.left_0(),
            HandleEdge::Trailing => band.right_0(),
        })
        .child(
            pane_resize_handle(id, Axis::Horizontal, true)
                .inside(edge)
                .with_hit_padding(
                    PANE_RESIZE_HIT_WIDTH - px(1.),
                    PANE_RESIZE_HIT_WIDTH - px(1.),
                )
                .on_drag_from_press(
                    PaneDrag {
                        edge,
                        offset: Rc::new(Cell::new(px(0.))),
                    },
                    |drag, position, _, cx| {
                        let offset = match drag.edge {
                            HandleEdge::Leading => position.x,
                            HandleEdge::Trailing => position.x - PANE_RESIZE_HIT_WIDTH,
                        };
                        // GPUI retains the payload separately from the drag view.
                        drag.offset.set(offset);
                        cx.new(|_| drag.clone())
                    },
                ),
        )
}

pub(super) fn pane_edge(edge: HandleEdge, top: Pixels, mode: ThemeMode) -> impl IntoElement {
    let line = px(1.);
    let (inset, width, background) = if mode.is_dark() {
        (px(0.), line, rgb(DARK_PANE_DIVIDER).into())
    } else {
        let black = Hsla::black();
        let (start, end) = match edge {
            HandleEdge::Leading => (black.opacity(PANE_SHADOW_OPACITY), black.opacity(0.)),
            HandleEdge::Trailing => (black.opacity(0.), black.opacity(PANE_SHADOW_OPACITY)),
        };
        (
            line,
            PANE_RESIZE_GUTTER - line,
            linear_gradient(
                90.,
                linear_color_stop(start, 0.),
                linear_color_stop(end, 1.),
            ),
        )
    };
    // Paint inside the resize band without inserting a hitbox over the handle.
    let edge_paint = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| window.paint_quad(fill(bounds, background)),
    )
    .absolute()
    .top(top)
    .bottom_0()
    .w(width);
    match edge {
        HandleEdge::Leading => edge_paint.left(inset),
        HandleEdge::Trailing => edge_paint.right(inset),
    }
}

pub(super) fn editor_scroll_viewport(
    state: &Entity<EditorState>,
    background: Hsla,
    enabled: bool,
) -> Div {
    div()
        .relative()
        .when(enabled && background.is_opaque(), |viewport| {
            let state = state.clone();
            viewport
                .partial_scroll(move |cx| state.read(cx).scroll_offset().y)
                .child(scroll_viewport_background(background))
        })
}

pub(super) fn editor_row_at_point(editor: &EditorState, point: Point<Pixels>) -> Option<usize> {
    if !editor.input_bounds().contains(&point) {
        return None;
    }
    editor.visible_row_range()?.find(|&row| {
        editor
            .projected_line_bounds(row)
            .is_some_and(|bounds| point.y >= bounds.top() && point.y < bounds.bottom())
    })
}

pub(crate) fn scroll_viewport_background(background: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let radii = window_corner_radii(window, cx);
            let padding = window_paddings(window);
            let viewport = window.viewport_size();
            let frame_right = viewport.width - padding.right;
            let frame_bottom = viewport.height - padding.bottom;
            let near_bottom = frame_bottom - bounds.bottom();
            let left = bounds.left() - padding.left;
            let right = frame_right - bounds.right();
            let frame_radius = cx.theme().window_radius;
            let round_left =
                radii.bottom_left > px(0.) && left < frame_radius && near_bottom < frame_radius;
            let round_right =
                radii.bottom_right > px(0.) && right < frame_radius && near_bottom < frame_radius;
            if !round_left && !round_right {
                window.paint_quad(fill(bounds, background));
                return;
            }

            // Align the arcs with the frame, even when the viewport only covers part of a corner.
            let border_width = frame_radius - radii.bottom_left.max(radii.bottom_right);
            let mut origin = bounds.origin;
            let mut end = bounds.bottom_right();
            end.y = frame_bottom - border_width;
            let mut corners = Corners::default();
            if round_left {
                origin.x = padding.left + border_width;
                corners.bottom_left = radii.bottom_left;
            }
            if round_right {
                end.x = frame_right - border_width;
                corners.bottom_right = radii.bottom_right;
            }
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(PaintQuad {
                    corner_radii: corners,
                    ..fill(Bounds::from_corners(origin, end), background)
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn centered_topbar(
    workspace: Entity<Workspace>,
    actions: Div,
    colors: Palette,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            // The title bar has already reserved space for the window controls.
            // Center on the visible frame, accounting for asymmetric shadow padding.
            let padding = window_paddings(window);
            let center = (padding.left + window.viewport_size().width - padding.right) / 2.;
            let gap = window.rem_size() * 0.5;
            let available = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
            let mut actions = actions.into_any_element();
            let actions_size = actions.layout_as_root(available, window, cx);
            let actions_left = bounds.right() - gap - actions_size.width;
            let origin = |x, height| point(x, bounds.center().y - height / 2.);

            #[cfg(not(target_os = "macos"))]
            {
                let menu_gap = px(4.);
                let menu_span = app_menu::APP_MENU_TRIGGER_WIDTH + menu_gap;
                let mut menu_el =
                    workspace.update(cx, |this, cx| this.titlebar_app_menu(cx, colors));
                let menu_size = menu_el.layout_as_root(available, window, cx);
                let menu_bar_open = workspace.read(cx).inline_menu_bar_open();

                let navigation = |subtitles, window: &Window, cx: &mut App| {
                    workspace.update(cx, |this, cx| {
                        this.topbar_navigation(window, cx, colors, subtitles)
                            .into_any_element()
                    })
                };
                let mut nav = navigation(true, window, cx);
                let mut nav_size = nav.layout_as_root(available, window, cx);

                // Allow long repository labels to truncate before dropping navigation subtitles.
                let repo_label_space = px(120.) + menu_span;
                if center - nav_size.width / 2. < bounds.left() + repo_label_space + gap
                    || center + nav_size.width / 2. + gap > actions_left
                {
                    nav = navigation(false, window, cx);
                    nav_size = nav.layout_as_root(available, window, cx);
                }

                let nav_left = (center - nav_size.width / 2.)
                    .min(actions_left - gap - nav_size.width)
                    .max(bounds.left() + menu_span + gap);
                // Keep the repository label width stable when the menu replaces its icon.
                let repo_max_width = (nav_left - gap - menu_span - bounds.left()).max(px(0.));
                let mut repo = workspace.update(cx, |this, cx| {
                    this.repository_trigger(window, cx, colors, Some(repo_max_width))
                });
                let repo_size = repo.layout_as_root(available, window, cx);
                let menu_x = bounds.left() + repo_size.width + menu_gap;

                repo.prepaint_at(origin(bounds.left(), repo_size.height), window, cx);
                menu_el.prepaint_at(origin(menu_x, menu_size.height), window, cx);
                let mut row = vec![repo, menu_el];
                if !menu_bar_open {
                    nav.prepaint_at(origin(nav_left, nav_size.height), window, cx);
                    row.push(nav);
                }
                actions.prepaint_at(origin(actions_left, actions_size.height), window, cx);
                row.push(actions);
                row
            }
            #[cfg(target_os = "macos")]
            {
                let navigation = |subtitles, window: &Window, cx: &mut App| {
                    workspace.update(cx, |this, cx| {
                        this.topbar_navigation(window, cx, colors, subtitles)
                            .into_any_element()
                    })
                };
                let mut nav = navigation(true, window, cx);
                let mut nav_size = nav.layout_as_root(available, window, cx);

                // Allow long repository labels to truncate before dropping navigation subtitles.
                let repo_label_space = px(120.);
                if center - nav_size.width / 2. < bounds.left() + repo_label_space + gap
                    || center + nav_size.width / 2. + gap > actions_left
                {
                    nav = navigation(false, window, cx);
                    nav_size = nav.layout_as_root(available, window, cx);
                }

                let nav_left = (center - nav_size.width / 2.)
                    .min(actions_left - gap - nav_size.width)
                    .max(bounds.left() + gap);
                let repo_width = (nav_left - gap - bounds.left()).max(px(0.));
                let mut repo = workspace.update(cx, |this, cx| {
                    this.repository_trigger(window, cx, colors, Some(repo_width))
                });
                let repo_size = repo.layout_as_root(available, window, cx);

                repo.prepaint_at(origin(bounds.left(), repo_size.height), window, cx);
                nav.prepaint_at(origin(nav_left, nav_size.height), window, cx);
                actions.prepaint_at(origin(actions_left, actions_size.height), window, cx);
                vec![repo, nav, actions]
            }
        },
        |_, row, window, cx| {
            for mut element in row {
                element.paint(window, cx);
            }
        },
    )
    .size_full()
    .min_w_0()
}

pub(super) fn topbar_segments(colors: Palette) -> Div {
    h_flex()
        .gap(px(4.))
        .p(px(3.))
        .rounded(px(8.))
        .bg(colors.nav_track)
}

pub(super) fn topbar_segment(id: &'static str, active: bool, colors: Palette) -> Button {
    quiet_button(id)
        .debug_selector(move || id.into())
        .with_size(px(20.))
        .rounded(px(6.))
        .h(px(24.))
        .px_3()
        .selected(active)
        .when(active, |button| {
            button
                .bg(colors.nav_selected)
                .text_color(colors.accent)
                .shadow_xs()
        })
}

pub(super) fn nav_item(
    id: &'static str,
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    active: bool,
    window: &Window,
    cx: &App,
    colors: Palette,
) -> Button {
    let label = label.into();
    let label_size = px(text_base_size(cx));
    let description_size = px(11.);
    let mut ui_font = font(cx.theme().font_family.clone());
    ui_font.fallbacks = cx.theme().font_fallbacks.clone();
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&ui_font);
    let cap_height = text_system.cap_height(font_id, label_size);
    // Center the visible capitals around the row midpoint on a shared baseline.
    let baseline_offset = if cap_height > px(0.) {
        cap_height / 2.
    } else {
        text_system.ascent(font_id, label_size) / 2.
    };
    let text_run = |len, weight| TextRun {
        font: Font {
            weight,
            ..ui_font.clone()
        },
        ..TextStyle::default().to_run(len)
    };
    let regular = text_run(label.len(), FontWeight::NORMAL);
    let semibold = text_run(label.len(), FontWeight::SEMIBOLD);
    let text_width = |value: &str, size, run: &TextRun| {
        text_system
            .layout_line(value, size, std::slice::from_ref(run), None)
            .width
            .ceil()
    };
    let label_width =
        text_width(&label, label_size, &regular).max(text_width(&label, label_size, &semibold));
    let text = |value: SharedString, size, run, width, color: Option<Hsla>| {
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let run = TextRun {
                    color: color.unwrap_or_else(|| window.text_style().color),
                    ..run
                };
                let line = window.text_system().shape_line(value, size, &[run], None);
                // Both canvases fill the button's content row. Snap its shared
                // baseline here, after layout has snapped the row itself.
                let baseline = window.pixel_snap(bounds.center().y + baseline_offset);
                let origin = point(bounds.left(), baseline - line.ascent);
                if let Err(error) = line.paint(
                    origin,
                    line.ascent + line.descent,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                ) {
                    eprintln!("{error:#}");
                }
            },
        )
        .w(width)
        .h_full()
        .flex_shrink_0()
    };

    topbar_segment(id, active, colors)
        .when_some(colors.nav_hover.filter(|_| !active), |button, hover| {
            button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(colors.muted)
                        .hover(hover)
                        .active(hover.alpha(hover.a + 0.10)),
                )
                .cursor_pointer()
        })
        .accessibility_label(label.clone())
        .child(text(
            label,
            label_size,
            if active { semibold } else { regular },
            label_width,
            None,
        ))
        .when_some(description, |button, description| {
            let subtitle = text_run(description.len(), FontWeight::NORMAL);
            let width = text_width(&description, description_size, &subtitle);
            button.child(text(
                description,
                description_size,
                subtitle,
                width,
                Some(colors.muted),
            ))
        })
}

/// The vertical distance from a text baseline to the center of its line box is
/// `(ascent - descent) / 2`. A row using `items_center` therefore puts text of
/// different sizes on different baselines. Shift the smaller run by the
/// difference so it shares the reference run's baseline without changing its
/// font size.
pub(crate) fn baseline_shift(cx: &App, size: f32, reference: f32) -> Pixels {
    let text_system = cx.text_system();
    let font_id = text_system.resolve_font(&font(cx.theme().font_family.clone()));
    let half_offset = |size: f32| {
        (text_system.ascent(font_id, px(size)) - text_system.descent(font_id, px(size))) / 2.
    };
    half_offset(reference) - half_offset(size)
}

/// Wrap an element whose text baseline should follow `reference` while keeping
/// `size` unchanged. The element must be vertically centered in its row.
pub(crate) fn baseline_aligned(
    cx: &App,
    size: f32,
    reference: f32,
    element: impl IntoElement,
) -> Div {
    div()
        .relative()
        .top(baseline_shift(cx, size, reference))
        .child(element)
}

pub(crate) fn text_base_size(cx: &App) -> f32 {
    cx.theme().font_size.as_f32()
}

/// Font size for file and directory names in the document, workspace and Git
/// file trees, and for the file title/path in the Git diff header. Keep it just
/// below the UI text size so dense trees stay readable.
pub(crate) fn file_name_font_size(cx: &App) -> f32 {
    text_base_size(cx) - 0.5
}

pub(crate) fn icon(name: IconName, color: Hsla, size: f32) -> Icon {
    Icon::default()
        .path(name.path())
        .size(px(size))
        .text_color(color)
        .flex_shrink_0()
}

pub(super) fn worktree_marker(starred: bool, colors: Palette) -> Div {
    let (name, color) = if starred {
        (IconName::Star, colors.warning)
    } else {
        (IconName::FolderGit2, colors.muted)
    };
    h_flex()
        .size(px(16.))
        .justify_center()
        .flex_shrink_0()
        .child(icon(name, color, 13.))
}

pub(crate) fn action_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).rounded(px(5.))
}

#[derive(IntoElement)]
pub(crate) struct DialogActionButton {
    button: Button,
    disabled: bool,
    initial_focus: bool,
    debug_selector: Option<Rc<dyn Fn() -> String>>,
    on_activate: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl DialogActionButton {
    pub(crate) fn initial_focus(mut self, initial_focus: bool) -> Self {
        self.initial_focus = initial_focus;
        self
    }

    pub(crate) fn debug_selector(mut self, f: impl Fn() -> String + 'static) -> Self {
        self.debug_selector = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for DialogActionButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = self.button.element_id().clone();
        let focus_handle = window
            .use_keyed_state((id.clone(), "dialog-action-focus"), cx, |_, cx| {
                cx.focus_handle()
            })
            .read(cx)
            .clone();
        if self.initial_focus && !self.disabled {
            let requested =
                window.use_keyed_state((id, "dialog-action-initial-focus"), cx, |_, _| false);
            if !*requested.read(cx) {
                requested.update(cx, |value, _| *value = true);
                let focus = focus_handle.clone();
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
        }
        let is_focused = !self.disabled && focus_handle.is_focused(window);
        let disabled = self.disabled;
        let activate = self.on_activate;
        let click = activate.clone();
        let mut root = div().relative();
        if let Some(selector) = self.debug_selector {
            root = root.debug_selector(move || selector());
        }
        root.on_action(move |_: &gpui_base::actions::Confirm, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            if !disabled {
                activate(window, cx);
            }
        })
        .when(is_focused, |this| {
            this.child(
                div()
                    .when(cfg!(test), |this| {
                        this.debug_selector(|| "dialog-button-focus-ring".into())
                    })
                    .absolute()
                    .top(px(-2.))
                    .left(px(-2.))
                    .right(px(-2.))
                    .bottom(px(-2.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().ring),
            )
        })
        .child(
            self.button
                .track_focus(&focus_handle)
                .focus_ring(false)
                .disabled(disabled)
                .on_click(move |_, window, cx| click(window, cx)),
        )
    }
}

pub(crate) fn dialog_action_button(
    button: Button,
    disabled: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> DialogActionButton {
    DialogActionButton {
        button,
        disabled,
        initial_focus: false,
        debug_selector: None,
        on_activate: Rc::new(on_activate),
    }
}

pub(super) fn quiet_button(id: impl Into<ElementId>) -> Button {
    action_button(id).ghost()
}

pub(super) fn titlebar_actions() -> Div {
    // Keep the title bar from handling button presses as window drags.
    h_flex().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    toolbar_icon_button(id, icon, label.clone()).tooltip(label)
}

pub(super) fn toolbar_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    quiet_button(id)
        .with_size(px(20.))
        .size(px(28.))
        .p_0()
        .icon(icon.into())
        .accessibility_label(label)
}

pub(crate) fn compact_icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    compact_icon_control(id, name, label.clone()).tooltip(label)
}

pub(super) fn compact_icon_control(
    id: impl Into<ElementId>,
    name: IconName,
    label: impl Into<SharedString>,
) -> Button {
    toolbar_icon_button(id, name, label)
        .with_size(px(16.))
        .size(px(24.))
}

/// Aligns a prefix icon or compact suffix control inside a default bordered `Input`
/// with its vertical top and bottom insets inside the 1 px border.
pub(crate) fn input_icon_inset(window: &Window, size: Pixels) -> Pixels {
    ((window.rem_size() * 2. - size) / 2. - px(1.)).max(px(0.))
}

pub(super) fn search_field_background(cx: &App) -> Hsla {
    cx.theme().background.alpha(0.48)
}

pub(super) fn search_input(
    state: &Entity<InputState>,
    selector: &'static str,
    window: &Window,
    cx: &App,
) -> Input {
    let colors = Palette::for_mode(cx.theme().mode);
    Input::new(state)
        .w_full()
        .pl(input_icon_inset(window, px(13.)))
        .bg(search_field_background(cx))
        .cleanable(true)
        .prefix(
            div()
                .flex()
                .items_center()
                .debug_selector(move || format!("{selector}-icon"))
                .child(icon(IconName::Search, colors.muted, 13.)),
        )
}

pub(super) fn tab_bar_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    tab_bar_icon_control(id, icon, label.clone()).tooltip(label)
}

pub(super) fn tab_bar_icon_control(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    toolbar_icon_button(id, icon, label)
        .size(TAB_BAR_BUTTON_SIZE)
        .icon_size(px(15.))
}

pub(super) fn status_button(id: impl Into<ElementId>) -> Button {
    quiet_button(id)
        .with_size(px(16.))
        .h(STATUS_BUTTON_HEIGHT)
        .px(px(5.))
        .content_gap(px(4.))
        .label_size(px(11.))
}
