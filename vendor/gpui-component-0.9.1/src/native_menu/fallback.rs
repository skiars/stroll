//! Fallback popup menu for platforms without an OS-native popup (e.g. Linux).
//!
//! It renders gpui-component's drawn [`PopupMenu`] through an overlay held by
//! [`crate::Root`]. Unlike a real native menu it is clipped to the window, but it keeps
//! the [`super::NativeMenu`] API working on every platform.

use crate::root::WindowState;
use gpui::{
    App, Context, DismissEvent, Entity, FocusHandle, Focusable, IntoElement, ParentElement, Pixels,
    Point, Render, Subscription, Window, anchored, deferred, div, px,
};

use crate::menu::{PopupMenu, PopupMenuItem};

use super::NativeMenuItem;

/// Overlay held by [`crate::Root`] that renders the active fallback popup menu, if any.
pub(crate) struct FallbackMenuOverlay {
    active: Option<ActiveMenu>,
}

struct ActiveMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    priority: usize,
    deferred_context: Option<gpui_base::DeferredPopover>,
    _subscription: Subscription,
}

impl FallbackMenuOverlay {
    pub(crate) fn new() -> Self {
        Self { active: None }
    }

    /// Build a [`PopupMenu`] from `items` and show it anchored at `position`.
    ///
    /// `action_context` is the focus handle the selected action is dispatched
    /// to, matching the native backends (which dispatch to the window's focus).
    #[allow(dead_code)] // Only used where the native menu falls back (e.g. Linux).
    fn show(
        &mut self,
        items: Vec<NativeMenuItem>,
        position: Point<Pixels>,
        action_context: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = build_popup(items, action_context, window, cx);
        self.show_popup(menu, position, window, cx);
    }

    pub(crate) fn show_popup(
        &mut self,
        menu: Entity<PopupMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_focus = if let Some(active) = self.active.as_ref()
            && active.menu.focus_handle(cx).contains_focused(window, cx)
        {
            active.menu.read(cx).previous_focus_handle.clone()
        } else {
            window.focused(cx)
        };
        menu.update(cx, |menu, cx| {
            menu.set_previous_focus(previous_focus, cx);
            menu.begin_open();
        });

        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            if let Some(active) = this.active.as_mut() {
                active.deferred_context = None;
            }
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        let priority = gpui_base::MODAL_POPUP_PRIORITY + gpui_base::POPUP_PRIORITY;
        let deferred_context = Some(gpui_base::GlobalState::register_deferred_popover(cx));
        self.active = Some(ActiveMenu {
            menu,
            position,
            priority,
            deferred_context,
            _subscription: subscription,
        });
        cx.notify();
    }
}

/// Recursively build a [`PopupMenu`] entity from native menu items.
#[allow(dead_code)] // Only used where the native menu falls back (e.g. Linux).
fn build_popup(
    items: Vec<NativeMenuItem>,
    action_context: Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PopupMenu> {
    PopupMenu::build(window, cx, move |menu, window, cx| {
        let mut menu = menu.in_context_menu();
        if let Some(handle) = action_context.clone() {
            menu = menu.action_context(handle);
        }
        for item in items {
            menu = match item {
                NativeMenuItem::Separator => menu.separator(),
                NativeMenuItem::Item {
                    label,
                    disabled,
                    checked,
                    icon: Some(icon),
                    action: Some(action),
                } => menu.item(
                    PopupMenuItem::new(label)
                        .icon(*icon)
                        .action(action)
                        .disabled(disabled)
                        .checked(checked),
                ),
                NativeMenuItem::Item {
                    label,
                    disabled,
                    checked,
                    icon: None,
                    action: Some(action),
                } => menu.item(
                    PopupMenuItem::new(label)
                        .action(action)
                        .disabled(disabled)
                        .checked(checked),
                ),
                NativeMenuItem::Item { action: None, .. } => menu,
                NativeMenuItem::Submenu {
                    label,
                    disabled,
                    icon,
                    items,
                } => {
                    let submenu = build_popup(items, action_context.clone(), window, cx);
                    let mut item = PopupMenuItem::submenu(label, submenu).disabled(disabled);
                    if let Some(icon) = icon {
                        item = item.icon(*icon);
                    }
                    menu.item(item)
                }
            };
        }
        menu
    })
}

impl Render for FallbackMenuOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self
            .active
            .as_ref()
            .is_some_and(|active| !active.menu.read(cx).visible(window, cx))
        {
            self.active = None;
        }
        let mut root = div();
        if let Some(active) = self.active.as_ref() {
            root = root.child(
                deferred(
                    anchored()
                        .position(active.position)
                        .snap_to_window_with_margin(px(8.))
                        .child(active.menu.clone()),
                )
                .with_priority(active.priority),
            );
        }
        root
    }
}

/// Show the fallback popup menu through [`crate::Root`]'s overlay.
#[allow(dead_code)] // Only called where the native menu falls back (e.g. Linux).
pub(super) fn show(
    items: Vec<NativeMenuItem>,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let action_context = window.focused(cx);
    let Some(overlay) = WindowState::native_menu_overlay(window, cx) else {
        return;
    };
    overlay.update(cx, |overlay, cx| {
        overlay.show(items, position, action_context, window, cx);
    });
}
