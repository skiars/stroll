use crate::{
    AbsoluteLength, AnyElement, AnyEntity, AnyWeakEntity, App, AvailableSpace, Bounds, ContentMask,
    Context, DefiniteLength, Element, ElementId, Entity, EntityId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Length, PaintIndex, Pixels, Point,
    PrepaintStateIndex, Render, RenderOnce, Size, Style, StyleRefinement, TextStyle, WeakEntity,
};
use crate::{Empty, Window};
use anyhow::Result;
use collections::FxHashSet;
use refineable::Refineable;
use std::{
    any::{TypeId, type_name},
    fmt,
    ops::Range,
};

/// A dynamically-typed view handle that can be downcast to a specific `Entity<V>`.
///
/// This is the type-erased counterpart to [`ViewElement`]: it holds an entity plus
/// a function pointer to its render, and is itself a [`View`], so embedding it as an
/// element goes through the same [`ViewElement`] machinery as any other view.
#[derive(Clone, Debug)]
pub struct AnyView {
    entity: AnyEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(value: Entity<V>) -> Self {
        AnyView {
            entity: value.into_any(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl AnyView {
    /// Embed this view as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is recycled from the previous frame unless
    /// [Context::notify] was called on the backing entity since it was rendered
    /// (or [Window::refresh] is called, which ignores caching).
    pub fn cached(self, style: StyleRefinement) -> ViewElement<AnyView> {
        self.into_element().cached(style)
    }

    /// Embed this view as a translation-invariant cached element laid out at `style`.
    ///
    /// Like [`AnyView::cached`], the rendered subtree is recycled unless the backing
    /// entity is notified or the window refreshes, and clean integer-pixel moves
    /// (such as scrolling) replay the cached prepaint and scene geometry at the new
    /// position without re-rendering or re-painting.
    #[track_caller]
    pub fn cached_movable(self, style: StyleRefinement) -> AnyElement {
        self.into_element().cached_movable(style).into_any()
    }

    /// Convert this to a weak handle.
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render: self.render,
            view_type_name: self.view_type_name,
        }
    }

    /// Convert this to a [Entity] of a specific type.
    /// If this handle does not contain a view of the specified type, returns itself in an `Err` variant.
    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        match self.entity.downcast() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render: self.render,
                view_type_name: self.view_type_name,
            }),
        }
    }

    /// Gets the [TypeId] of the underlying view.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type
    }

    /// The [`EntityId`] of this view.
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

/// `AnyView` is the type-erased [`View`]: its `render` is a function pointer rather
/// than a concrete type, but it participates in the reactive graph exactly like any
/// other view via [`ViewElement`].
impl View for AnyView {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.entity.entity_id())
    }

    #[cfg(not(gpui_hot_reload))]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        (self.render)(&self, window, cx)
    }

    // The stored function pointer was captured from the original binary, so it must be looked up
    // in the jump table to reach the patched render.
    #[cfg(gpui_hot_reload)]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        subsecond::HotFn::current(self.render).call((&self, window, cx))
    }
}

impl<V: 'static + Render> IntoElement for Entity<V> {
    type Element = ViewElement<Entity<V>>;

    fn into_element(self) -> Self::Element {
        ViewElement::with_type_name(self, type_name::<V>())
    }

    #[inline(never)]
    fn into_any_element(self) -> AnyElement {
        self.into_element().into_any()
    }
}

impl IntoElement for AnyView {
    type Element = ViewElement<AnyView>;

    fn into_element(self) -> Self::Element {
        let view_type_name = self.view_type_name;
        ViewElement::with_type_name(self, view_type_name)
    }
}

/// A weak, dynamically-typed view handle.
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl AnyWeakView {
    /// Upgrade to a strong `AnyView` handle, if the view is still alive.
    pub fn upgrade(&self) -> Option<AnyView> {
        let entity = self.entity.upgrade()?;
        Some(AnyView {
            entity,
            render: self.render,
            view_type_name: self.view_type_name,
        })
    }
}

impl<V: 'static + Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(view: WeakEntity<V>) -> Self {
        AnyWeakView {
            entity: view.into(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl std::fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity_id", &self.entity.entity_id)
            .finish_non_exhaustive()
    }
}

mod any_view {
    use crate::{AnyElement, AnyView, App, IntoElement, Render, Window};

    pub(crate) fn render<V: 'static + Render>(
        view: &AnyView,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let view = view.clone().downcast::<V>().unwrap();
        // Record the view's Render type name so the accessibility debug dump can
        // attribute nodes to the view that produced them.
        #[cfg(debug_assertions)]
        window
            .a11y
            .view_type_names
            .insert(view.entity_id(), std::any::type_name::<V>());
        view.update(cx, |view, cx| view.render(window, cx).into_any_element())
    }
}

/// A renderable that participates in GPUI's reactive graph — the unifying model
/// behind [`Render`] and [`RenderOnce`].
///
/// When `entity_id()` returns `Some`, that id becomes the view's identity: it gets
/// a unique element-id space (so internal `use_state` / `.id(..)` never collide
/// across siblings) and `cx.notify()` on that entity re-renders only this view's
/// subtree. `None` behaves like a stateless component.
///
/// You rarely implement `View` directly. `Entity<T: Render>` and any `T: RenderOnce`
/// get a blanket impl below; implement it by hand only when a component needs both
/// parent-supplied props *and* a backing entity for identity.
pub trait View: 'static + Sized {
    /// This view's identity, if it has one. A view typically holds the backing
    /// entity as a field and returns its [`EntityId`] here.
    ///
    /// The id becomes this view's [`ElementId`], so two views keyed on the same
    /// entity must not be rendered at the same position in the element tree
    /// (e.g. as siblings under the same parent): their internal element state
    /// (`use_state`, scroll offsets, etc.) would silently collide. Nesting is
    /// fine — the id is scoped by the parent path.
    fn entity_id(&self) -> Option<EntityId>;

    /// Render this view into an element tree, consuming `self`.
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// A stateless component (`RenderOnce`) is a `View` with no identity.
impl<T: RenderOnce> View for T {
    fn entity_id(&self) -> Option<EntityId> {
        None
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self, window, cx)
    }
}

/// An entity that renders itself (`Render`) is a `View` keyed on its own id.
impl<T: Render> View for Entity<T> {
    fn entity_id(&self) -> Option<EntityId> {
        Some(Entity::entity_id(self))
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.update(cx, |this, cx| {
            Render::render(this, window, cx).into_any_element()
        })
    }
}

impl<T: Render> Entity<T> {
    /// Embed this entity as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is reused until the entity is notified (or the
    /// cached bounds / text style change). Caching requires a definite size:
    /// a cached view is laid out from `style` and is *not* measured from its
    /// contents. Use [`ViewElement::new`] (or `.child(entity)`) for the
    /// uncached case.
    #[track_caller]
    pub fn cached(self, style: StyleRefinement) -> ViewElement<Entity<T>> {
        ViewElement::with_type_name(self, type_name::<T>()).cached(style)
    }

    /// Embed this entity as a translation-invariant cached element laid out at `style`.
    ///
    /// Like [`Entity::cached`], the rendered subtree is recycled unless the entity
    /// is notified, and clean integer-pixel moves (such as scrolling) replay the
    /// cached prepaint and scene geometry at the new position without re-rendering
    /// or re-painting. When `style` leaves height as `auto` and specifies a pixel
    /// width, the cached height is reused as long as the width and text context match.
    #[track_caller]
    pub fn cached_movable(self, style: StyleRefinement) -> AnyElement {
        ViewElement::with_type_name(self, type_name::<T>())
            .cached_movable(style)
            .into_any()
    }
}

/// The element type for [`View`] implementations. Wraps a `View` and hooks it
/// into layout, prepaint, and paint. Constructed via [`ViewElement::new`].
#[doc(hidden)]
pub struct ViewElement<V: View> {
    view: Option<V>,
    entity_id: Option<EntityId>,
    cached_style: Option<StyleRefinement>,
    cached_movable: bool,
    #[cfg(feature = "profiler")]
    view_type_name: &'static str,
    #[cfg(debug_assertions)]
    source: &'static core::panic::Location<'static>,
}

impl<V: View> ViewElement<V> {
    /// Wrap a [`View`] as an element.
    #[track_caller]
    pub fn new(view: V) -> Self {
        Self::with_type_name(view, type_name::<V>())
    }

    /// Wraps a view whose draw time profiling attributes to `view_type_name`,
    /// such as an entity's type rather than [`Entity`]'s.
    #[track_caller]
    #[cfg_attr(not(feature = "profiler"), expect(unused_variables))]
    pub(crate) fn with_type_name(view: V, view_type_name: &'static str) -> Self {
        let entity_id = view.entity_id();
        ViewElement {
            entity_id,
            cached_style: None,
            cached_movable: false,
            #[cfg(feature = "profiler")]
            view_type_name,
            view: Some(view),
            #[cfg(debug_assertions)]
            source: core::panic::Location::caller(),
        }
    }

    /// Enable caching of this view's rendered subtree, laid out at `style`.
    /// The composer supplies the layout style because caching skips rendering
    /// the contents to measure them.
    ///
    /// Crate-private on purpose: caching is only sound for entity-backed views,
    /// where [`Context::notify`] is the contract that busts the cache. A stateless
    /// view has no such contract, so a frozen subtree could never be invalidated.
    /// Reach this through [`Entity::cached`] or [`AnyView::cached`], which are
    /// entity-backed by construction.
    pub(crate) fn cached(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(style);
        self
    }

    pub(crate) fn cached_movable(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(style);
        self.cached_movable = true;
        self
    }
}

impl<V: View> IntoElement for ViewElement<V> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

struct PendingPrepaint {
    range: Range<PrepaintStateIndex>,
    translation: Option<(Bounds<Pixels>, ContentMask<Pixels>, bool)>,
}

struct ViewElementState {
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
    paint_content_id: u64,
    cached_chunk: Option<std::sync::Arc<crate::scene::CachedSceneChunk>>,
    last_painted_frame: Option<u64>,
    cache_key: ViewElementCacheKey,
    was_fully_unclipped: bool,
    contains_untranslatable: bool,
    pending_prepaint: Option<PendingPrepaint>,
    pending_translation: Option<(Point<Pixels>, ContentMask<Pixels>)>,
    /// The entities the view accessed while it was last drawn, in any phase,
    /// restored when its prepaint is reused so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
    /// Element states accessed during `request_layout` (which runs before
    /// `prepaint_range` begins) so cached views do not lose keyed state to GC.
    layout_accessed_element_states: Vec<(GlobalElementId, TypeId)>,
}

#[doc(hidden)]
pub struct RequestLayoutResult {
    element: AnyElement,
    accessed_entities: FxHashSet<EntityId>,
    accessed_element_states: Vec<(GlobalElementId, TypeId)>,
}

struct ViewElementCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    opacity: f32,
    scale_factor: f32,
    rem_size: Pixels,
    paint_only: bool,
    prepaint_priority: usize,
}

#[cfg(not(gpui_hot_reload))]
#[inline]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    view.render(window, cx).into_any_element()
}

/// Every view and component render passes through this hot-patchable boundary, so the
/// patched code for that render and everything it calls runs on the next frame.
#[cfg(gpui_hot_reload)]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    #[inline(never)]
    fn render_view_impl<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
        view.render(window, cx).into_any_element()
    }

    subsecond::HotFn::current(render_view_impl::<V>).call((view, window, cx))
}

impl<V: View> Element for ViewElement<V> {
    type RequestLayoutState = Option<RequestLayoutResult>;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        self.entity_id.map(ElementId::View)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        return Some(self.source);

        #[cfg(not(debug_assertions))]
        return None;
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path: create a reactive boundary.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let view = &mut self.view;
            let layout = request_layout_view(
                entity_id,
                global_id,
                self.cached_style.as_ref(),
                self.cached_movable,
                window,
                cx,
                &mut |window, cx| render_view(view.take().unwrap(), window, cx),
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::RequestLayout,
            );
            layout
        } else {
            // Stateless path: isolate subtree via type name (no entity identity).
            request_layout_component(type_name::<V>(), window, cx, &mut |window, cx| {
                render_view(self.view.take().unwrap(), window, cx)
            })
        }
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let prepainted = prepaint_view(
                entity_id,
                self.cached_style.is_some(),
                self.cached_movable,
                global_id,
                bounds,
                element,
                window,
                cx,
                &mut |window, cx| render_view(self.view.take().unwrap(), window, cx),
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Prepaint,
            );
            prepainted
        } else {
            // Stateless path: just prepaint the element.
            let mut element = element.take().map(|res| res.element);
            prepaint_component(type_name::<V>(), &mut element, window, cx)
        }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            paint_view(
                entity_id,
                self.cached_style.is_some(),
                global_id,
                element,
                window,
                cx,
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Paint,
            );
        } else {
            // Stateless path: just paint the element.
            paint_component(std::any::type_name::<V>(), element, window, cx);
        }
    }
}

/// A view that renders nothing
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[inline(never)]
fn request_layout_view(
    entity_id: EntityId,
    global_id: Option<&GlobalElementId>,
    cached_style: Option<&StyleRefinement>,
    cached_movable: bool,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<RequestLayoutResult>) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        match cached_style {
            Some(style) if !caching_disabled => {
                let mut root_style = Style::default();
                root_style.refine(style);
                if cached_movable && root_style.size.height == Length::Auto {
                    let rem_size = window.rem_size();
                    let style_width = match root_style.size.width {
                        Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(w))) => {
                            Some(w)
                        }
                        Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Rems(r))) => {
                            Some(r.to_pixels(rem_size))
                        }
                        _ => None,
                    };
                    if let Some(style_width) = style_width
                        && let Some(global_id) = global_id
                        && !window.dirty_views.contains(&entity_id)
                        && !window.refreshing
                        && let Some(prev) = window.peek_element_state::<ViewElementState>(global_id)
                        && prev
                            .last_painted_frame
                            .is_some_and(|frame| frame.wrapping_add(1) == window.frame_generation)
                        && !window.any_entity_notified(&prev.accessed_entities)
                        && style_width == prev.cache_key.bounds.size.width
                        && prev.cache_key.text_style == window.text_style()
                        && prev.cache_key.scale_factor.to_bits() == window.scale_factor().to_bits()
                        && prev.cache_key.rem_size == rem_size
                        && prev.cache_key.paint_only == window.is_paint_only()
                        && prev.cache_key.prepaint_priority == window.prepaint_priority()
                    {
                        root_style.size.height = prev.cache_key.bounds.size.height.into();
                    } else {
                        let states_start = window.accessed_element_states_len();
                        let ((element, element_layout_id), accessed_entities) = cx
                            .detect_accessed_entities(|cx| {
                                let mut element = render(window, cx);
                                let layout_id = element.request_layout(window, cx);
                                (element, layout_id)
                            });
                        let accessed_element_states =
                            window.snapshot_accessed_element_states(states_start);
                        let layout_id =
                            window.request_layout(root_style, Some(element_layout_id), cx);
                        return (
                            layout_id,
                            Some(RequestLayoutResult {
                                element,
                                accessed_entities,
                                accessed_element_states,
                            }),
                        );
                    }
                }
                let layout_id = window.request_layout(root_style, None, cx);
                (layout_id, None)
            }
            _ => {
                let mut element = render(window, cx);
                let layout_id = element.request_layout(window, cx);
                (
                    layout_id,
                    Some(RequestLayoutResult {
                        element,
                        accessed_entities: FxHashSet::default(),
                        accessed_element_states: Vec::new(),
                    }),
                )
            }
        }
    })
}

#[inline(never)]
fn request_layout_component(
    name: &'static str,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<RequestLayoutResult>) {
    window.with_id(ElementId::from(name), |window| {
        let mut element = render(window, cx);
        let layout_id = element.request_layout(window, cx);
        (
            layout_id,
            Some(RequestLayoutResult {
                element,
                accessed_entities: FxHashSet::default(),
                accessed_element_states: Vec::new(),
            }),
        )
    })
}

#[inline(never)]
fn prepaint_view(
    entity_id: EntityId,
    cached: bool,
    cached_movable: bool,
    global_id: Option<&GlobalElementId>,
    bounds: Bounds<Pixels>,
    request_layout: &mut Option<RequestLayoutResult>,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> Option<AnyElement> {
    window.set_view_id(entity_id);
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        if !cached || caching_disabled {
            if let Some(mut res) = request_layout.take() {
                res.element.prepaint(window, cx);
                return Some(res.element);
            }
            return None;
        }

        window.with_element_state::<ViewElementState, _>(
            global_id.unwrap(),
            |element_state, window| {
                let content_mask = window.content_mask();
                let text_style = window.text_style();
                let opacity = window.element_opacity();
                let scale_factor = window.scale_factor();
                let rem_size = window.rem_size();
                let paint_only = window.is_paint_only();
                let prepaint_priority = window.prepaint_priority();
                let is_unclipped = bounds.intersect(&content_mask.bounds) == bounds;

                if let Some(RequestLayoutResult {
                    mut element,
                    mut accessed_entities,
                    accessed_element_states,
                }) = request_layout.take()
                {
                    let prepaint_start = window.prepaint_index();
                    let (_, prepaint_accessed) =
                        cx.detect_accessed_entities(|cx| element.prepaint(window, cx));
                    accessed_entities.extend(prepaint_accessed);
                    let prepaint_end = window.prepaint_index();

                    return (
                        Some(element),
                        ViewElementState {
                            accessed_entities,
                            layout_accessed_element_states: accessed_element_states,
                            prepaint_range: prepaint_start..prepaint_end,
                            paint_range: PaintIndex::default()..PaintIndex::default(),
                            paint_content_id: 0,
                            cached_chunk: None,
                            last_painted_frame: None,
                            was_fully_unclipped: is_unclipped,
                            contains_untranslatable: false,
                            pending_prepaint: None,
                            pending_translation: None,
                            cache_key: ViewElementCacheKey {
                                bounds,
                                content_mask,
                                text_style,
                                opacity,
                                scale_factor,
                                rem_size,
                                paint_only,
                                prepaint_priority,
                            },
                        },
                    );
                }

                // Opacity and scale_factor are compared by bits so that NaN still matches itself
                // and the view keeps using its cache.
                if element_state.as_ref().is_some_and(|element_state| {
                    element_state
                        .last_painted_frame
                        .is_some_and(|frame| frame.wrapping_add(1) == window.frame_generation)
                        && element_state.cache_key.text_style == text_style
                        && element_state.cache_key.opacity.to_bits() == opacity.to_bits()
                        && element_state.cache_key.scale_factor.to_bits() == scale_factor.to_bits()
                        && element_state.cache_key.rem_size == rem_size
                        && element_state.cache_key.paint_only == paint_only
                        && element_state.cache_key.prepaint_priority == prepaint_priority
                        && !window.dirty_views.contains(&entity_id)
                        && !window.any_entity_notified(&element_state.accessed_entities)
                        && !window.refreshing
                }) {
                    let mut element_state = element_state.unwrap();
                    if element_state.cache_key.bounds == bounds
                        && element_state.cache_key.content_mask == content_mask
                    {
                        let prepaint_start = window.prepaint_index();
                        window.extend_accessed_element_states(
                            &element_state.layout_accessed_element_states,
                        );
                        window.reuse_prepaint(element_state.prepaint_range.clone());
                        cx.entities
                            .extend_accessed(element_state.accessed_entities.iter().copied());
                        let prepaint_end = window.prepaint_index();
                        element_state.pending_prepaint = Some(PendingPrepaint {
                            range: prepaint_start..prepaint_end,
                            translation: None,
                        });
                        element_state.pending_translation = None;

                        return (None, element_state);
                    }

                    if cached_movable
                        && !element_state.contains_untranslatable
                        && element_state.cache_key.bounds.size == bounds.size
                    {
                        let delta = bounds.origin - element_state.cache_key.bounds.origin;
                        let scaled_delta = delta.scale(scale_factor);
                        if scaled_delta.x.0.fract() == 0. && scaled_delta.y.0.fract() == 0. {
                            let mut prev_visible_shifted = element_state
                                .cache_key
                                .bounds
                                .intersect(&element_state.cache_key.content_mask.bounds);
                            prev_visible_shifted.origin += delta;
                            let new_visible = bounds.intersect(&content_mask.bounds);
                            let clip_safe = element_state.was_fully_unclipped
                                || new_visible.is_empty()
                                || (!prev_visible_shifted.is_empty()
                                    && new_visible.intersect(&prev_visible_shifted) == new_visible);
                            if clip_safe {
                                let prepaint_start = window.prepaint_index();
                                window.extend_accessed_element_states(
                                    &element_state.layout_accessed_element_states,
                                );
                                window.reuse_prepaint_translated(
                                    element_state.prepaint_range.clone(),
                                    delta,
                                    content_mask,
                                );
                                cx.entities.extend_accessed(
                                    element_state.accessed_entities.iter().copied(),
                                );
                                let prepaint_end = window.prepaint_index();
                                element_state.pending_prepaint = Some(PendingPrepaint {
                                    range: prepaint_start..prepaint_end,
                                    translation: Some((
                                        bounds,
                                        content_mask,
                                        element_state.was_fully_unclipped && is_unclipped,
                                    )),
                                });
                                element_state.pending_translation = Some((delta, content_mask));

                                return (None, element_state);
                            }
                        }
                    }
                }

                let prepaint_start = window.prepaint_index();
                let (element, accessed_entities) = cx.detect_accessed_entities(|cx| {
                    let mut element = render(window, cx);
                    element.layout_as_root(Size::<AvailableSpace>::from(bounds.size), window, cx);
                    element.prepaint_at(bounds.origin, window, cx);
                    element
                });

                let prepaint_end = window.prepaint_index();

                (
                    Some(element),
                    ViewElementState {
                        accessed_entities,
                        layout_accessed_element_states: Vec::new(),
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        paint_content_id: 0,
                        cached_chunk: None,
                        last_painted_frame: None,
                        was_fully_unclipped: is_unclipped,
                        contains_untranslatable: false,
                        pending_prepaint: None,
                        pending_translation: None,
                        cache_key: ViewElementCacheKey {
                            bounds,
                            content_mask,
                            text_style,
                            opacity,
                            scale_factor,
                            rem_size,
                            paint_only,
                            prepaint_priority,
                        },
                    },
                )
            },
        )
    })
}

#[inline(never)]
fn prepaint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    window.with_id(ElementId::from(name), |window| {
        element.as_mut().unwrap().prepaint(window, cx);
    });
    Some(element.take().unwrap())
}

#[inline(never)]
fn paint_view(
    entity_id: EntityId,
    cached: bool,
    global_id: Option<&GlobalElementId>,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        if cached && !caching_disabled {
            window.with_element_state::<ViewElementState, _>(
                global_id.unwrap(),
                |element_state, window| {
                    let mut element_state = element_state.unwrap();

                    let paint_start = window.paint_index();
                    let opacity = window.element_opacity();
                    let span_start = window.next_frame.scene.enter_cached_span();
                    let content_id;

                    // Prepaint can only predict the opacity paint applies: an ancestor's
                    // hover or drag-over style depends on this frame's hit test, which
                    // isn't known until prepaint finishes. The key records what was
                    // actually painted, and output replayed under a different opacity is
                    // redrawn on the next frame.
                    if let Some(element) = element {
                        content_id = window.allocate_paint_content_id();
                        let ((), accessed_entities) =
                            cx.detect_accessed_entities(|cx| element.paint(window, cx));
                        element_state.accessed_entities.extend(accessed_entities);
                        element_state.cache_key.opacity = opacity;
                        element_state.pending_prepaint = None;
                        element_state.pending_translation = None;
                        let paint_end = window.paint_index();
                        let paint_range = paint_start..paint_end;
                        element_state.contains_untranslatable = window
                            .has_untranslatable_in_ranges(
                                &element_state.prepaint_range,
                                &paint_range,
                            );
                        element_state.paint_range = paint_range;
                        element_state.paint_content_id = content_id;
                        element_state.cached_chunk = None;
                        element_state.last_painted_frame = Some(window.frame_generation);
                    } else {
                        if let Some((delta, content_mask)) =
                            element_state.pending_translation.take()
                        {
                            content_id = window.allocate_paint_content_id();
                            element_state.cached_chunk = None;
                            window.reuse_paint_translated(
                                element_state.paint_range.clone(),
                                delta,
                                content_mask,
                            );
                        } else {
                            content_id = if element_state.paint_content_id != 0 {
                                element_state.paint_content_id
                            } else {
                                window.allocate_paint_content_id()
                            };
                            if element_state.cached_chunk.is_none() {
                                element_state.cached_chunk = window.try_build_cached_scene_chunk(
                                    element_state.paint_range.clone(),
                                );
                            }
                            if let Some(chunk) = element_state.cached_chunk.as_ref() {
                                window.reuse_paint_with_chunk(
                                    element_state.paint_range.clone(),
                                    chunk,
                                );
                            } else {
                                window.reuse_paint(element_state.paint_range.clone());
                            }
                        }
                        if let Some(pending) = element_state.pending_prepaint.take() {
                            element_state.prepaint_range = pending.range;
                            if let Some((bounds, content_mask, was_fully_unclipped)) =
                                pending.translation
                            {
                                element_state.cache_key.bounds = bounds;
                                element_state.cache_key.content_mask = content_mask;
                                element_state.was_fully_unclipped = was_fully_unclipped;
                            }
                        }
                        if element_state.cache_key.opacity.to_bits() != opacity.to_bits() {
                            window.request_animation_frame();
                        }
                        let paint_end = window.paint_index();
                        element_state.paint_range = paint_start..paint_end;
                        element_state.paint_content_id = content_id;
                        element_state.last_painted_frame = Some(window.frame_generation);
                    }
                    window
                        .next_frame
                        .scene
                        .exit_cached_span(span_start, content_id);

                    ((), element_state)
                },
            )
        } else {
            element.as_mut().unwrap().paint(window, cx);
        }
    });
}

#[inline(never)]
fn paint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_id(ElementId::Name(name.into()), |window| {
        element.as_mut().unwrap().paint(window, cx);
    });
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::{AppContext, Context, ParentElement, Styled, TestAppContext, div, px};
    use std::{cell::Cell, rc::Rc};

    struct InputChild {
        renders: Rc<Cell<usize>>,
        height: Pixels,
        focus: crate::FocusHandle,
    }

    impl Render for InputChild {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let focus = self.focus.clone();
            let entity = cx.entity();
            div().w_full().h(self.height).child(crate::canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    window.handle_input(&focus, crate::ElementInputHandler::new(bounds, entity), cx);
                },
            ))
        }
    }

    impl crate::EntityInputHandler for InputChild {
        fn text_for_range(
            &mut self,
            _range: Range<usize>,
            _adjusted_range: &mut Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<String> {
            None
        }
        fn selected_text_range(
            &mut self,
            _ignore_disabled_input: bool,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<crate::UTF16Selection> {
            None
        }
        fn marked_text_range(
            &self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Range<usize>> {
            None
        }
        fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
        fn replace_text_in_range(
            &mut self,
            _range: Option<Range<usize>>,
            _text: &str,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn replace_and_mark_text_in_range(
            &mut self,
            _range: Option<Range<usize>>,
            _new_text: &str,
            _new_selected_range: Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn bounds_for_range(
            &mut self,
            _range_utf16: Range<usize>,
            _bounds: Bounds<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Bounds<Pixels>> {
            None
        }
        fn character_index_for_point(
            &mut self,
            _point: Point<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<usize> {
            None
        }
    }

    struct Host {
        top_height: Pixels,
        child: Entity<InputChild>,
        last_child_bounds: Rc<Cell<Bounds<Pixels>>>,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mut style = StyleRefinement::default();
            style.size.width = Some(px(240.).into());
            let bounds_out = self.last_child_bounds.clone();
            div()
                .flex()
                .flex_col()
                .w(px(240.))
                .h(px(400.))
                .child(div().w_full().h(self.top_height))
                .child(self.child.clone().cached_movable(style))
                .child(crate::canvas(
                    move |bounds, _, _| {
                        bounds_out.set(bounds);
                    },
                    |_, _, _, _| {},
                ))
        }
    }

    #[test]
    fn stationary_auto_height_cached_movable_with_input_handler_skips_rerender() {
        let mut cx = TestAppContext::single();
        let renders = Rc::new(Cell::new(0usize));
        let last_bounds = Rc::new(Cell::new(Bounds::default()));
        let child = cx.new(|cx| InputChild {
            renders: renders.clone(),
            height: px(42.),
            focus: cx.focus_handle(),
        });
        let window = cx.add_window(|_, _| Host {
            top_height: px(10.),
            child: child.clone(),
            last_child_bounds: last_bounds.clone(),
        });

        // Frame 1: initial render.
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(renders.get(), 1);
        assert_eq!(last_bounds.get().origin.y, px(52.));

        // Frame 2: parent notifies without shifting child -> reuses cached height and skips render.
        window
            .update(&mut cx, |_, _, cx| cx.notify())
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(renders.get(), 1, "stationary untranslatable child must skip re-render");
        assert_eq!(last_bounds.get().origin.y, px(52.));

        // Frame 3: origin shifts -> bails out of translation and re-renders cleanly.
        window
            .update(&mut cx, |host, _, cx| {
                host.top_height = px(28.);
                cx.notify();
            })
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(renders.get(), 2, "shifted untranslatable child must re-render cleanly");
        assert_eq!(last_bounds.get().origin.y, px(70.));

        // Frame 4: child notifies while stationary -> re-renders with new height.
        child
            .update(&mut cx, |c, cx| {
                c.height = px(60.);
                cx.notify();
            })
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(renders.get(), 3, "notified child must re-render");
        assert_eq!(last_bounds.get().origin.y, px(88.));
    }
}
