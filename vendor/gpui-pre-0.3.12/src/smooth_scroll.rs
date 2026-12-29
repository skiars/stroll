use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

use collections::FxHashMap;
use scheduler::Instant;

use crate::{App, Bounds, Pixels, Point, Window, point, px};

#[path = "scroll_navigation.rs"]
mod navigation;
use navigation::NavigationAxis;

const HALF_LIFE: Duration = Duration::from_millis(24);
// A stalled UI frame should not spend the entire scroll distance at once.
const MAX_FRAME_STEP: Duration = Duration::from_millis(25);
const SETTLE_DISTANCE: f32 = 0.5;

type ApplyScroll =
    dyn FnMut(Point<Pixels>, Point<Pixels>, &mut Window, &mut App) -> Option<Point<Pixels>>;

/// Identifies a scroll viewport across frames of wheel scrolling or navigation.
#[derive(Clone, Debug, Default)]
pub struct SmoothScroll(Rc<ScrollOwner>);

#[derive(Debug, Default)]
struct ScrollOwner {
    navigation: RefCell<Weak<Cell<bool>>>,
    pending_wheel_shift: Cell<Point<Pixels>>,
}

#[derive(Default)]
pub(crate) struct ScrollAnimations {
    active: FxHashMap<usize, ScrollAnimation>,
    frame_pending: bool,
    generation: u64,
}

impl ScrollAnimations {
    pub(crate) fn cancel(&mut self) {
        self.active.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn cancel_wheel(&mut self) {
        self.active
            .retain(|_, animation| animation.navigation.is_some());
    }

    pub(crate) fn cancel_for_scroll(&mut self, position: Point<Pixels>, keep_wheel: bool) {
        self.active
            .retain(|_, animation| match &animation.navigation {
                Some(navigation) => navigation
                    .scroll_region
                    .is_some_and(|region| !region.contains(&position)),
                None => keep_wheel,
            });
        if !keep_wheel {
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

struct ScrollAnimation {
    owner: Weak<ScrollOwner>,
    target: Point<Pixels>,
    last: Point<Pixels>,
    sampled_at: Instant,
    navigation: Option<Navigation>,
    apply: Box<ApplyScroll>,
}

struct Navigation {
    running: Rc<Cell<bool>>,
    x: NavigationAxis,
    y: NavigationAxis,
    scroll_region: Option<Bounds<Pixels>>,
}

impl SmoothScroll {
    /// Whether this viewport has an in-progress navigation scroll.
    pub fn is_navigating(&self) -> bool {
        self.0
            .navigation
            .borrow()
            .upgrade()
            .is_some_and(|running| running.get())
    }

    /// Yield control of the viewport to another operation.
    pub fn cancel_navigation(&self) {
        if let Some(running) = std::mem::take(&mut *self.0.navigation.borrow_mut()).upgrade() {
            running.set(false);
        }
    }

    /// Scroll to a resolved location using the shared navigation animation.
    /// For a distant destination, apply the start of the arrival segment in
    /// the current update, before the next frame can be painted.
    pub fn navigate(
        &self,
        current: Point<Pixels>,
        target: Point<Pixels>,
        viewport_height: Pixels,
        window: &mut Window,
        cx: &mut App,
        apply: impl FnMut(Point<Pixels>, Point<Pixels>, &mut Window, &mut App) -> Option<Point<Pixels>>
        + 'static,
    ) -> bool {
        self.navigate_in_region(current, target, viewport_height, None, window, cx, apply)
    }

    pub(crate) fn navigate_in_region(
        &self,
        current: Point<Pixels>,
        target: Point<Pixels>,
        viewport_height: Pixels,
        scroll_region: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
        mut apply: impl FnMut(
            Point<Pixels>,
            Point<Pixels>,
            &mut Window,
            &mut App,
        ) -> Option<Point<Pixels>>
        + 'static,
    ) -> bool {
        let id = Rc::as_ptr(&self.0) as usize;
        // Distance retargets can inherit the viewport of the reveal they extend.
        let scroll_region = scroll_region.or_else(|| {
            window
                .smooth_scroll
                .active
                .get(&id)?
                .navigation
                .as_ref()
                .filter(|navigation| navigation.running.get())?
                .scroll_region
        });
        let animate = cx.smooth_scrolling() && !cx.reduce_motion() && viewport_height > px(0.);
        if animate
            && current != target
            && let Some(active) = window.smooth_scroll.active.get_mut(&id)
            && let Some(navigation) = active.navigation.as_mut()
            && navigation.running.get()
            && (active.last.x - current.x).abs() <= px(SETTLE_DISTANCE)
            && (active.last.y - current.y).abs() <= px(SETTLE_DISTANCE)
        {
            navigation.x.retarget(current.x.as_f32(), target.x.as_f32());
            navigation.y.retarget(current.y.as_f32(), target.y.as_f32());
            navigation.scroll_region = scroll_region;
            active.target = target;
            // Refresh the receiver even at the same target: the caret or the
            // list anchor can change while the viewport is still arriving.
            active.apply = Box::new(apply);
            return true;
        }

        self.cancel_navigation();
        self.0.pending_wheel_shift.set(Point::default());
        window.smooth_scroll.active.remove(&id);
        if current == target {
            return false;
        }
        if !animate {
            apply(current, target, window, cx);
            return false;
        }

        let distance = target.y - current.y;
        let start = if distance.abs() > viewport_height * 2.5 {
            let y = target.y - viewport_height * (0.75 * distance.as_f32().signum());
            let Some(start) = apply(current, point(current.x, y), window, cx) else {
                return false;
            };
            start
        } else {
            current
        };
        let running = Rc::new(Cell::new(true));
        *self.0.navigation.borrow_mut() = Rc::downgrade(&running);
        window.smooth_scroll.active.insert(
            id,
            ScrollAnimation {
                owner: Rc::downgrade(&self.0),
                target,
                last: start,
                sampled_at: cx.background_executor().now(),
                navigation: Some(Navigation {
                    running,
                    x: NavigationAxis::new(start.x.as_f32(), target.x.as_f32()),
                    y: NavigationAxis::new(start.y.as_f32(), target.y.as_f32()),
                    scroll_region,
                }),
                apply: Box::new(apply),
            },
        );
        schedule_frame(window);
        true
    }

    /// Whether an active wheel scroll animation is currently moving upward
    /// (toward smaller scroll offsets / larger negative scrollbar `y`).
    pub(crate) fn is_wheel_scrolling_up(&self, window: &Window) -> bool {
        window
            .smooth_scroll
            .active
            .get(&(Rc::as_ptr(&self.0) as usize))
            .is_some_and(|animation| {
                animation.navigation.is_none() && animation.target.y > animation.last.y
            })
    }

    /// Accumulates a wheel shift when content reflows without access to `Window`.
    pub fn shift_wheel_pending(&self, delta: Point<Pixels>) {
        if delta == Point::default() {
            return;
        }
        self.0
            .pending_wheel_shift
            .set(self.0.pending_wheel_shift.get() + delta);
    }

    fn flush_pending_wheel_shift(&self, window: &mut Window) {
        let pending = self.0.pending_wheel_shift.replace(Point::default());
        if pending != Point::default() {
            self.shift_wheel(pending, window);
        }
    }

    /// Shifts an active wheel smooth-scroll animation when content reflows around the viewport.
    pub fn shift_wheel(&self, delta: Point<Pixels>, window: &mut Window) {
        let delta = delta + self.0.pending_wheel_shift.replace(Point::default());
        if delta == Point::default() {
            return;
        }
        if let Some(animation) = window
            .smooth_scroll
            .active
            .get_mut(&(Rc::as_ptr(&self.0) as usize))
            && animation.navigation.is_none()
        {
            animation.last += delta;
            animation.target += delta;
        }
    }

    /// Cancels an active wheel smooth-scroll animation for this viewport.
    pub fn cancel_wheel(&self, window: &mut Window) {
        self.0.pending_wheel_shift.set(Point::default());
        let id = Rc::as_ptr(&self.0) as usize;
        if window
            .smooth_scroll
            .active
            .get(&id)
            .is_some_and(|animation| animation.navigation.is_none())
        {
            window.smooth_scroll.active.remove(&id);
        }
    }

    /// Adds a wheel delta to any pending movement in the same direction.
    /// Reversing direction starts at the currently visible offset.
    pub fn target(
        &self,
        current: Point<Pixels>,
        delta: Point<Pixels>,
        window: &Window,
    ) -> Point<Pixels> {
        let pending = self.0.pending_wheel_shift.get();
        let Some(animation) = window
            .smooth_scroll
            .active
            .get(&(Rc::as_ptr(&self.0) as usize))
            .filter(|animation| {
                animation.navigation.is_none() && animation.last + pending == current
            })
        else {
            return current + delta;
        };
        let add = |current: Pixels, target: Pixels, delta: Pixels| {
            let remaining = (target - current).as_f32();
            if remaining * delta.as_f32() >= 0. {
                target + delta
            } else {
                current + delta
            }
        };
        point(
            add(current.x, animation.target.x + pending.x, delta.x),
            add(current.y, animation.target.y + pending.y, delta.y),
        )
    }

    /// Moves from the current offset to a clamped wheel target. Each frame
    /// receives the last applied offset and the next one. Return the actual
    /// offset after applying it, or `None` if the viewport was moved elsewhere
    /// or removed.
    pub fn animate(
        &self,
        current: Point<Pixels>,
        target: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
        mut apply: impl FnMut(
            Point<Pixels>,
            Point<Pixels>,
            &mut Window,
            &mut App,
        ) -> Option<Point<Pixels>>
        + 'static,
    ) -> bool {
        if !target.x.as_f32().is_finite() || !target.y.as_f32().is_finite() {
            return false;
        }
        let id = Rc::as_ptr(&self.0) as usize;
        if !cx.smooth_scrolling() {
            self.0.pending_wheel_shift.set(Point::default());
            window.smooth_scroll.active.remove(&id);
            return current != target && apply(current, target, window, cx).is_some();
        }
        if current == target {
            self.0.pending_wheel_shift.set(Point::default());
            window.smooth_scroll.active.remove(&id);
            return false;
        }
        self.flush_pending_wheel_shift(window);
        if let Some(active) = window.smooth_scroll.active.get_mut(&id)
            && active.navigation.is_none()
            && active.last == current
        {
            // Keep the frame clock across wheel packets so a burst can extend
            // the target without restarting interpolation between presents.
            active.target = target;
            active.apply = Box::new(apply);
            return true;
        }
        self.0.pending_wheel_shift.set(Point::default());
        window.smooth_scroll.active.insert(
            id,
            ScrollAnimation {
                owner: Rc::downgrade(&self.0),
                target,
                last: current,
                sampled_at: cx.background_executor().now(),
                navigation: None,
                apply: Box::new(apply),
            },
        );
        schedule_frame(window);
        true
    }
}

fn schedule_frame(window: &mut Window) {
    if !window.smooth_scroll.frame_pending && !window.smooth_scroll.active.is_empty() {
        window.smooth_scroll.frame_pending = true;
        window.on_next_frame(tick);
    }
}

fn tick(window: &mut Window, cx: &mut App) {
    window.smooth_scroll.frame_pending = false;
    let generation = window.smooth_scroll.generation;
    let now = cx.background_executor().now();
    for (id, mut animation) in std::mem::take(&mut window.smooth_scroll.active) {
        if window.smooth_scroll.generation != generation {
            break;
        }
        if animation.owner.strong_count() == 0 || window.smooth_scroll.active.contains_key(&id) {
            continue;
        }
        let elapsed = now
            .saturating_duration_since(animation.sampled_at)
            .min(MAX_FRAME_STEP);
        animation.sampled_at = now;
        let (next, finished) = if let Some(navigation) = &mut animation.navigation {
            if !navigation.running.get() {
                continue;
            }
            if !cx.smooth_scrolling() || cx.reduce_motion() {
                (animation.target, true)
            } else {
                let next = point(
                    px(navigation.x.advance(elapsed)),
                    px(navigation.y.advance(elapsed)),
                );
                (
                    next,
                    navigation.x.is_finished() && navigation.y.is_finished(),
                )
            }
        } else {
            if let Some(owner) = animation.owner.upgrade() {
                let pending = owner.pending_wheel_shift.replace(Point::default());
                if pending != Point::default() {
                    animation.last += pending;
                    animation.target += pending;
                }
            }
            let remaining = animation.target - animation.last;
            let finished = remaining.x.as_f32().abs().max(remaining.y.as_f32().abs())
                <= SETTLE_DISTANCE
                || !cx.smooth_scrolling();
            let next = if finished {
                animation.target
            } else {
                let weight = 1. - (-elapsed.as_secs_f32() / HALF_LIFE.as_secs_f32()).exp2();
                animation.last + remaining * weight
            };
            (next, finished)
        };
        if let Some(actual) = (animation.apply)(animation.last, next, window, cx)
            && !finished
            && actual != animation.target
            && (animation.navigation.is_some()
                || actual != animation.last
                || next == animation.last)
            && window.smooth_scroll.generation == generation
        {
            animation.last = actual;
            window.smooth_scroll.active.entry(id).or_insert(animation);
        }
    }
    schedule_frame(window);
}
