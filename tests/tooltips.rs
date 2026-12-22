#[path = "../src/test_support.rs"]
mod test_support;

use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, TestAppContext, VisualTestContext,
    Window, deferred, div, point, px, rgb, size,
};
use gpui_component::{
    IndexPath, Placement, Root, Theme, WindowExt as _,
    button::Button,
    menu::{DropdownMenu as _, PopupMenuItem},
    select::{SearchableVec, Select, SelectItem, SelectState},
    tooltip::{ManagedTooltipExt as _, Tooltip, label_with_overflow_tooltip},
};

// Distinct fill colors let assertions observe each tooltip in the painted
// scene without running its renderer on every frame.
const TOOLTIP_COLORS: [u32; 2] = [0x7a135e, 0x136b7a];

struct RestartingTriggers;

impl Render for RestartingTriggers {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().children((0..2).map(|index| {
            div()
                .id(("trigger", index))
                .absolute()
                .left(px(10. + index as f32 * 100.))
                .top(px(10.))
                .w(px(100.))
                .h(px(30.))
                .managed_tooltip_restarting_at(Placement::Bottom, move |_, cx| {
                    cx.new(|_| Tooltip::new("tip").bg(rgb(TOOLTIP_COLORS[index])))
                        .into()
                })
        }))
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn wait(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    draw(cx);
}

fn painted_bounds(
    cx: &mut VisualTestContext,
    index: usize,
) -> Option<gpui::Bounds<gpui::ScaledPixels>> {
    draw(cx);
    cx.update(|window, _| {
        let marker: gpui::Background = rgb(TOOLTIP_COLORS[index]).into();
        window
            .painted_quads()
            .iter()
            .find(|quad| quad.background == marker)
            .map(|quad| quad.bounds)
    })
}

fn assert_shown(cx: &mut VisualTestContext, index: usize) -> gpui::Bounds<gpui::ScaledPixels> {
    painted_bounds(cx, index).unwrap_or_else(|| panic!("tooltip {index} must be painted"))
}

fn assert_hidden(cx: &mut VisualTestContext, index: usize) {
    assert!(
        painted_bounds(cx, index).is_none(),
        "tooltip {index} must not be painted"
    );
}

fn open(cx: &mut TestAppContext) -> VisualTestContext {
    cx.update(|cx| {
        gpui_component::init(cx);
        // These tests cover the delay, not intermediate fade frames.
        cx.set_reduce_motion(true);
    });
    let probe = cx.new(|_| RestartingTriggers);
    let window = cx
        .update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| Root::new(probe.clone(), window, cx))
            })
        })
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    draw(&mut cx);
    cx
}

#[test]
fn restarting_tooltips_wait_on_every_entry() {
    let mut app = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        test_support::text_system(cfg!(target_os = "linux")),
    );
    let mut cx = open(&mut app);

    cx.simulate_mouse_move(point(px(50.), px(25.)), None, Default::default());
    wait(&mut cx);
    let tooltip = assert_shown(&mut cx, 0);
    assert!(
        tooltip.top().0 >= 40.,
        "the tooltip must sit below the trigger: {tooltip:?}"
    );

    // Entering the adjacent trigger dismisses the visible tooltip and starts
    // its own delay instead of switching immediately.
    cx.simulate_mouse_move(point(px(150.), px(25.)), None, Default::default());
    draw(&mut cx);
    assert_hidden(&mut cx, 0);
    assert_hidden(&mut cx, 1);

    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    assert_hidden(&mut cx, 1);

    wait(&mut cx);
    let tooltip = assert_shown(&mut cx, 1);
    assert!(
        tooltip.top().0 >= 40.,
        "the swapped tooltip must sit below the trigger: {tooltip:?}"
    );
    assert_hidden(&mut cx, 0);
}

#[test]
fn modal_tooltip_paints_above_the_dialog_and_clears_between_surfaces() {
    const MODAL_COLOR: u32 = 0x193457;
    let mut app = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        test_support::text_system(cfg!(target_os = "linux")),
    );
    let mut cx = open(&mut app);
    cx.simulate_mouse_move(point(px(50.), px(25.)), None, Default::default());
    wait(&mut cx);
    assert_shown(&mut cx, 0);

    cx.update(|window, cx| {
        window.open_dialog(cx, |dialog, _, _| {
            dialog
                .margin_top(px(60.))
                .width(px(320.))
                .bg(rgb(MODAL_COLOR))
                .child(
                    div().h(px(150.)).child(
                        div()
                            .id("modal-tooltip-trigger")
                            .debug_selector(|| "modal-tooltip-trigger".into())
                            .w(px(60.))
                            .h(px(25.))
                            .managed_tooltip_at(Placement::Bottom, |_, cx| {
                                cx.new(|_| Tooltip::new("modal-tip").bg(rgb(TOOLTIP_COLORS[1])))
                                    .into()
                            }),
                    ),
                )
        });
    });
    draw(&mut cx);
    assert_hidden(&mut cx, 0);
    let trigger = cx.debug_bounds("modal-tooltip-trigger").unwrap().center();
    cx.simulate_mouse_move(trigger, None, Default::default());
    wait(&mut cx);
    cx.update(|window, _| {
        let quads = window.painted_quads();
        let dialog_fill: gpui::Background = rgb(MODAL_COLOR).into();
        let tip_fill: gpui::Background = rgb(TOOLTIP_COLORS[1]).into();
        let dialog = quads
            .iter()
            .position(|quad| quad.background == dialog_fill)
            .unwrap();
        let tip = quads
            .iter()
            .position(|quad| quad.background == tip_fill)
            .unwrap();
        assert!(quads[dialog].bounds.intersects(&quads[tip].bounds));
        assert!(dialog < tip, "the modal must paint before its tooltip");
    });

    cx.update(|window, cx| window.close_dialog(cx));
    assert_hidden(&mut cx, 1);
}

#[test]
fn managed_tooltips_paint_above_custom_panels_at_both_depths() {
    const PANEL_COLORS: [u32; 2] = [0x193457, 0x356749];
    struct Panels;

    impl Render for Panels {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let trigger = |index| {
                div()
                    .id(("panel-trigger", index))
                    .debug_selector(move || format!("panel-trigger-{index}"))
                    .size(px(30.))
                    .managed_tooltip_at(Placement::Bottom, move |_, cx| {
                        cx.new(|_| Tooltip::new("Panel tip").bg(rgb(TOOLTIP_COLORS[index])))
                            .into()
                    })
            };
            div().size_full().child(
                deferred(
                    div()
                        .absolute()
                        .top(px(50.))
                        .left(px(50.))
                        .w(px(320.))
                        .h(px(180.))
                        .bg(rgb(PANEL_COLORS[0]))
                        .occlude()
                        .child(trigger(0))
                        .child(
                            deferred(
                                div()
                                    .absolute()
                                    .top(px(20.))
                                    .left(px(120.))
                                    .size(px(140.))
                                    .bg(rgb(PANEL_COLORS[1]))
                                    .occlude()
                                    .child(trigger(1)),
                            )
                            .with_priority(gpui_component::MODAL_POPUP_PRIORITY + 1),
                        ),
                )
                .with_priority(gpui_component::MODAL_POPUP_PRIORITY),
            )
        }
    }

    let mut app = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let (_, visual) = app.add_window_view(|window, cx| {
        let panels = cx.new(|_| Panels);
        Root::new(panels, window, cx)
    });
    draw(visual);
    for (index, selector) in ["panel-trigger-0", "panel-trigger-1"]
        .into_iter()
        .enumerate()
    {
        hover_label(visual, selector);
        visual.update(|window, _| {
            let quads = window.painted_quads();
            let painted = |color| {
                let background = rgb(color).into();
                quads
                    .iter()
                    .find(|quad| quad.background == background)
                    .unwrap()
            };
            let panel = painted(PANEL_COLORS[index]);
            let tooltip = painted(TOOLTIP_COLORS[index]);
            assert!(panel.bounds.intersects(&tooltip.bounds));
            assert!(panel.order < tooltip.order, "tooltip for {selector}");
        });
    }
}

const LONG_OPTION: &str = "Noto Sans Extended Display with a Long Family Name";
const LONG_LABEL: &str = "overflow-label:Noto Sans Extended Display with a Long Family Name";
const LONG_TOOLTIP: &str =
    "overflow-label-tooltip:Noto Sans Extended Display with a Long Family Name";
const SHORT_OPTION: &str = "Mono";
const SHORT_LABEL: &str = "overflow-label:Mono";
const SHORT_TOOLTIP: &str = "overflow-label-tooltip:Mono";

fn hover_label(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).unwrap();
    cx.simulate_mouse_move(bounds.center(), None, Default::default());
    wait(cx);
}

#[derive(Clone)]
struct Choice(&'static str);

impl SelectItem for Choice {
    type Value = &'static str;

    fn title(&self) -> SharedString {
        self.0.into()
    }

    fn value(&self) -> &&'static str {
        &self.0
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        label_with_overflow_tooltip(self.title())
    }
}

#[test]
fn select_overflow_tooltips_follow_popup_width_and_preserve_keyboard_selection() {
    struct Probe(Entity<SelectState<SearchableVec<Choice>>>);

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p_4().child(
                div().w(px(160.)).child(
                    Select::new(&self.0)
                        .menu_min_width(px(500.))
                        .label_tooltip_on_overflow(),
                ),
            )
        }
    }

    let mut app = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        Theme::update(cx, |theme| theme.control_font_size = px(18.));
    });
    let mut select = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            SelectState::new(
                SearchableVec::from(vec![Choice(LONG_OPTION), Choice(SHORT_OPTION)]),
                Some(IndexPath::new(0)),
                window,
                cx,
            )
            .searchable(true)
        });
        select = Some(state.clone());
        let probe = cx.new(|_| Probe(state));
        Root::new(probe, window, cx)
    });
    let select = select.unwrap();
    visual.simulate_resize(size(px(280.), px(300.)));
    draw(visual);
    hover_label(visual, LONG_LABEL);
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_some());

    let trigger = visual.debug_bounds(LONG_LABEL).unwrap();
    visual.simulate_click(trigger.center(), Default::default());
    visual.run_until_parked();
    draw(visual);
    let popup = visual.debug_bounds("select-popup-surface").unwrap();
    assert!(popup.size.width > px(160.));
    assert!(popup.left() >= px(8.) && popup.right() <= px(272.));
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_none());

    hover_label(visual, LONG_LABEL);
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_some());
    hover_label(visual, SHORT_LABEL);
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_none());
    assert!(visual.debug_bounds(SHORT_TOOLTIP).is_none());

    visual.simulate_resize(size(px(620.), px(300.)));
    draw(visual);
    let popup = visual.debug_bounds("select-popup-surface").unwrap();
    assert_eq!(popup.size.width, px(500.));
    hover_label(visual, LONG_LABEL);
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_none());

    visual.simulate_input(SHORT_OPTION);
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    draw(visual);
    assert!(visual.debug_bounds(LONG_LABEL).is_none());
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    draw(visual);
    visual.update(|_, cx| assert_eq!(select.read(cx).selected_value(), Some(&SHORT_OPTION)));
    assert!(visual.debug_bounds("select-popup-surface").is_none());
}

#[test]
fn dropdown_overflow_tooltips_preserve_option_clicks() {
    struct Probe(&'static str);

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let probe = cx.entity();
            div().size_full().p_6().child(
                Button::new("setting")
                    .w(px(140.))
                    .label(self.0)
                    .dropdown_caret(true)
                    .label_tooltip_on_overflow()
                    .dropdown_menu(move |menu, _, _| {
                        let probe = probe.clone();
                        menu.max_w(px(200.))
                            .label_tooltips_on_overflow()
                            .item(PopupMenuItem::new(LONG_OPTION).on_click(move |_, _, cx| {
                                probe.update(cx, |probe, cx| {
                                    probe.0 = LONG_OPTION;
                                    cx.notify();
                                });
                            }))
                            .item(PopupMenuItem::new(SHORT_OPTION))
                    }),
            )
        }
    }

    let mut app = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let (_, visual) = app.add_window_view(|window, cx| {
        let probe = cx.new(|_| Probe(SHORT_OPTION));
        Root::new(probe, window, cx)
    });
    draw(visual);
    hover_label(visual, SHORT_LABEL);
    assert!(visual.debug_bounds(SHORT_TOOLTIP).is_none());

    let trigger = visual.debug_bounds(SHORT_LABEL).unwrap();
    visual.simulate_click(trigger.center(), Default::default());
    visual.run_until_parked();
    draw(visual);
    hover_label(visual, LONG_LABEL);
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_some());
    let option = visual.debug_bounds(LONG_LABEL).unwrap();
    visual.simulate_click(option.center(), Default::default());
    visual.run_until_parked();
    draw(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_none());
    assert!(visual.debug_bounds(LONG_LABEL).is_some());
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_none());
    hover_label(visual, LONG_LABEL);
    assert!(visual.debug_bounds(LONG_TOOLTIP).is_some());
}

#[test]
fn refresh_trigger_updates_build_tooltip_and_preserves_interactive_lock() {
    use gpui_component::tooltip::{Positioner, TooltipRequest};
    use std::cell::Cell;
    use std::rc::Rc;

    struct MovingTrigger {
        top: Rc<Cell<f32>>,
        built_anchor_top: Rc<Cell<f32>>,
    }

    impl Render for MovingTrigger {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let y = self.top.get();
            let built_anchor_top = self.built_anchor_top.clone();
            div().size_full().child(
                div()
                    .id("moving-build-trigger")
                    .absolute()
                    .left(px(20.))
                    .top(px(y))
                    .w(px(100.))
                    .h(px(30.))
                    .managed_tooltip_request(true, move |bounds, _, _| {
                        let anchor = bounds;
                        let built_anchor_top = built_anchor_top.clone();
                        Some(
                            TooltipRequest::new(bounds, move |_, cx| {
                                built_anchor_top.set(anchor.top().as_f32());
                                cx.new(|_| {
                                    Tooltip::new("moving-tip")
                                        .bg(rgb(TOOLTIP_COLORS[0]))
                                        .w(px(80.))
                                        .h(px(24.))
                                })
                                .into()
                            })
                            .with_positioner(move || {
                                Positioner::corner(
                                    gpui::Anchor::TopLeft,
                                    point(anchor.right() + px(8.), anchor.top()),
                                )
                                .margin(px(4.))
                            })
                            .paint_only(),
                        )
                    }),
            )
        }
    }

    let mut app = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let built_anchor_top = Rc::new(Cell::new(-1.0f32));
    let built_anchor_top_cb = built_anchor_top.clone();
    let top = Rc::new(Cell::new(40.));
    let probe = app.new(|_| MovingTrigger {
        top: top.clone(),
        built_anchor_top: built_anchor_top_cb,
    });
    let window = app
        .update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| Root::new(probe.clone(), window, cx))
            })
        })
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), &mut app);
    draw(&mut cx);

    cx.simulate_mouse_move(point(px(60.), px(55.)), None, Default::default());
    wait(&mut cx);
    let scale = cx.update(|window, _| window.scale_factor());
    let initial = assert_shown(&mut cx, 0);
    assert!(
        (built_anchor_top.get() - 40.).abs() <= 0.5,
        "expected initial build anchor 40, got {}",
        built_anchor_top.get()
    );

    top.set(45.);
    cx.update(|window, cx| {
        probe.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    draw(&mut cx);
    let shifted = assert_shown(&mut cx, 0);
    assert!(
        (shifted.top().0 - initial.top().0 - 5. * scale).abs() <= 1.,
        "expected build tooltip to shift by +{} scaled px: initial={initial:?}, shifted={shifted:?}",
        5. * scale
    );
    assert!(
        (built_anchor_top.get() - 45.).abs() <= 0.5,
        "expected synchronous Build closure to refresh with moved anchor: got {}",
        built_anchor_top.get()
    );
}
