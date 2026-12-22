// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, ContentMask, Corners, Edges, Hsla, Pixels,
    Point, Radians, ScaledPixels, Size, bounds_tree::BoundsTree, point,
};
use collections::FxHasher;
use std::{
    fmt::Debug,
    hash::{Hash, Hasher},
    iter::Peekable,
    ops::{Add, Range, Sub},
    slice,
    sync::Arc,
};

#[allow(non_camel_case_types, unused)]
#[expect(missing_docs)]
pub type PathVertex_ScaledPixels = PathVertex<ScaledPixels>;

#[expect(missing_docs)]
pub type DrawOrder = u32;

/// A boolean stored as a `u32` so that GPU-facing structs contain no
/// compiler-inserted padding bytes, which would be undefined behavior to
/// reinterpret as `&[u8]` when writing instance buffers. Guaranteed to be
/// `0` or `1` by construction; shaders read it as a `u32`/`uint`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PaddedBool32(u32);

impl From<bool> for PaddedBool32 {
    fn from(value: bool) -> Self {
        PaddedBool32(value as u32)
    }
}

#[derive(Default)]
#[expect(missing_docs)]
pub struct Scene {
    pub(crate) paint_operations: Vec<PaintOperation>,
    pub(crate) text_highlights: Vec<usize>,
    primitive_bounds: BoundsTree<ScaledPixels>,
    layer_stack: Vec<(Bounds<ScaledPixels>, DrawOrder)>,
    pub shadows: Vec<Shadow>,
    pub quads: Vec<Quad>,
    pub paths: Vec<Path<ScaledPixels>>,
    pub underlines: Vec<Underline>,
    pub monochrome_sprites: Vec<MonochromeSprite>,
    pub subpixel_sprites: Vec<SubpixelSprite>,
    pub polychrome_sprites: Vec<PolychromeSprite>,
    pub surfaces: Vec<PaintSurface>,
    pub backdrop_blurs: Vec<BackdropBlur>,
    partial_regions: Vec<PartialRegion>,
    open_partial_regions: usize,
    partial_order_offset: DrawOrder,
    max_order: DrawOrder,
    cached_spans: Vec<CachedSpan>,
    cached_span_depth: usize,
    cached_span_bounds: Bounds<ScaledPixels>,
    cached_span_blurs_start: usize,
    cached_span_max_order: DrawOrder,
    cached_span_logical_len: usize,
}

#[expect(missing_docs)]
impl Scene {
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.text_highlights.clear();
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
        self.backdrop_blurs.clear();
        self.partial_regions.clear();
        self.open_partial_regions = 0;
        self.partial_order_offset = 0;
        self.max_order = 0;
        self.cached_spans.clear();
        self.cached_span_depth = 0;
        self.cached_span_bounds = Bounds::default();
        self.cached_span_blurs_start = 0;
        self.cached_span_max_order = 0;
        self.cached_span_logical_len = 0;
    }

    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    pub fn push_layer(&mut self, bounds: Bounds<ScaledPixels>) {
        let order = self.primitive_bounds.insert(bounds) + self.partial_order_offset;
        self.max_order = self.max_order.max(order);
        self.layer_stack.push((bounds, order));
        if self.cached_span_depth > 0 {
            self.cached_span_logical_len += 1;
        }
        self.paint_operations
            .push(PaintOperation::StartLayer(bounds));
    }

    pub fn pop_layer(&mut self) {
        self.layer_stack.pop();
        if self.cached_span_depth > 0 {
            self.cached_span_logical_len += 1;
        }
        self.paint_operations.push(PaintOperation::EndLayer);
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        let mut primitive = primitive.into();
        let clipped_bounds = primitive
            .bounds()
            .intersect(&primitive.content_mask().bounds);

        if clipped_bounds.is_empty() {
            return;
        }

        let order_bounds = match &primitive {
            Primitive::Shadow(shadow) => shadow
                .bounds
                .dilate(ScaledPixels(shadow.blur_radius.0 * 3.))
                .intersect(&shadow.content_mask.bounds),
            _ => clipped_bounds,
        };
        let order = self
            .layer_stack
            .last()
            .map(|&(_, order)| order)
            .unwrap_or_else(|| {
                self.primitive_bounds.insert(order_bounds) + self.partial_order_offset
            });
        let order = order.max(self.partial_order_offset + 1);
        self.max_order = self.max_order.max(order);
        if self.cached_span_depth > 0 {
            self.cached_span_bounds = if self.cached_span_bounds.is_empty() {
                clipped_bounds
            } else {
                self.cached_span_bounds.union(&clipped_bounds)
            };
            self.cached_span_max_order = self.cached_span_max_order.max(order);
            self.cached_span_logical_len += 1;
        }
        match &mut primitive {
            Primitive::Shadow(shadow) => {
                shadow.order = order;
                self.shadows.push(*shadow);
            }
            Primitive::Quad(quad) => {
                quad.order = order;
                self.quads.push(*quad);
            }
            Primitive::Path(path) => {
                path.order = order;
                path.id = PathId(self.paths.len());
                self.paths.push(path.clone());
            }
            Primitive::Underline(underline) => {
                underline.order = order;
                self.underlines.push(*underline);
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.order = order;
                self.monochrome_sprites.push(*sprite);
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.order = order;
                self.subpixel_sprites.push(*sprite);
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.order = order;
                self.polychrome_sprites.push(*sprite);
            }
            Primitive::Surface(surface) => {
                surface.order = order;
                self.surfaces.push(surface.clone());
            }
        }
        self.paint_operations
            .push(PaintOperation::Primitive(primitive));
    }

    /// Insert a filter as a global draw-order barrier after all preceding primitives.
    pub fn insert_backdrop_blur(&mut self, mut blur: BackdropBlur) {
        let clipped = blur.bounds.intersect(&blur.content_mask.bounds);
        if clipped.is_empty() {
            return;
        }
        blur.order = self.max_order.max(self.partial_order_offset) + 1;
        self.max_order = blur.order;
        self.partial_order_offset = blur.order;
        self.primitive_bounds.clear();
        // A backdrop is a paint barrier even inside an explicit layer.
        for (bounds, order) in &mut self.layer_stack {
            *order = self.primitive_bounds.insert(*bounds) + self.partial_order_offset;
            self.max_order = self.max_order.max(*order);
        }
        self.backdrop_blurs.push(blur);
        if self.cached_span_depth > 0 {
            self.cached_span_bounds = union_non_empty(self.cached_span_bounds, clipped);
            self.cached_span_max_order = self.cached_span_max_order.max(blur.order);
            self.cached_span_logical_len += 1;
        }
        self.paint_operations
            .push(PaintOperation::BackdropBlur(blur));
    }

    pub(crate) fn enter_cached_span(&mut self) -> usize {
        let start = self.paint_operations.len();
        if self.cached_span_depth == 0 {
            self.cached_span_bounds = Bounds::default();
            self.cached_span_blurs_start = self.backdrop_blurs.len();
            self.cached_span_max_order = 0;
            self.cached_span_logical_len = 0;
        }
        self.cached_span_depth += 1;
        start
    }

    pub(crate) fn exit_cached_span(&mut self, start: usize, content_id: u64) {
        self.cached_span_depth = self.cached_span_depth.saturating_sub(1);
        if self.cached_span_depth == 0 && content_id != 0 {
            let end = self.paint_operations.len();
            if end > start {
                self.cached_spans.push(CachedSpan {
                    range: start..end,
                    content_id,
                    max_order: self.cached_span_max_order,
                    bounds: self.cached_span_bounds,
                    contains_blur: self.backdrop_blurs.len() > self.cached_span_blurs_start,
                    logical_len: self.cached_span_logical_len,
                });
            }
        }
    }

    fn enclosing_cached_span(&self, range: Range<usize>) -> Option<(u64, usize, usize)> {
        if range.is_empty() {
            return None;
        }
        let idx = self
            .cached_spans
            .partition_point(|span| span.range.end <= range.start);
        let span = self.cached_spans.get(idx)?;
        if span.range.start <= range.start && range.end <= span.range.end {
            if span.range.len() == span.logical_len {
                Some((span.content_id, range.start - span.range.start, range.len()))
            } else {
                let rel_start = self.paint_operations[span.range.start..range.start]
                    .iter()
                    .map(op_logical_len)
                    .sum();
                let logical_len = self.paint_operations[range]
                    .iter()
                    .map(op_logical_len)
                    .sum();
                Some((span.content_id, rel_start, logical_len))
            }
        } else {
            None
        }
    }

    pub(crate) fn try_build_cached_chunk(&self, range: Range<usize>) -> Option<Arc<CachedSceneChunk>> {
        if range.len() < 16 {
            return None;
        }
        let first_highlight = self
            .text_highlights
            .partition_point(|&index| index < range.start);
        if self
            .text_highlights
            .get(first_highlight)
            .is_some_and(|&index| index < range.end)
        {
            return None;
        }

        let mut layer_depth = 0usize;
        let mut open_partials: Vec<usize> = Vec::new();
        let mut partial_regions: Vec<CachedChunkPartialRegion> = Vec::new();
        let mut min_order = DrawOrder::MAX;
        let mut max_order = 0 as DrawOrder;
        let mut chunk_bounds = Bounds::<ScaledPixels>::default();
        let mut partial_lookup_start = 0usize;

        for (offset, op) in self.paint_operations[range.clone()].iter().enumerate() {
            let scene_idx = range.start + offset;
            match op {
                PaintOperation::Primitive(primitive) => {
                    let Some(order) = primitive_order(primitive) else {
                        return None;
                    };
                    if order == 0 {
                        return None;
                    }
                    min_order = min_order.min(order);
                    max_order = max_order.max(order);
                    let order_bounds = match primitive {
                        Primitive::Shadow(shadow) => shadow
                            .bounds
                            .dilate(ScaledPixels(shadow.blur_radius.0 * 3.))
                            .intersect(&shadow.content_mask.bounds),
                        _ => primitive
                            .bounds()
                            .intersect(&primitive.content_mask().bounds),
                    };
                    chunk_bounds = union_non_empty(chunk_bounds, order_bounds);
                }
                PaintOperation::BackdropBlur(_) | PaintOperation::CachedSegment { .. } => {
                    return None;
                }
                PaintOperation::StartLayer(_) => {
                    layer_depth += 1;
                }
                PaintOperation::EndLayer => {
                    if layer_depth == 0 {
                        return None;
                    }
                    layer_depth -= 1;
                }
                PaintOperation::BeginPartial { bounds, scroll } => {
                    let rel_pos = self.partial_regions[partial_lookup_start..]
                        .iter()
                        .position(|r| r.start == scene_idx)?;
                    let reg = &self.partial_regions[partial_lookup_start + rel_pos];
                    partial_lookup_start += rel_pos + 1;
                    let end = reg.end?;
                    if end >= range.end || reg.order == 0 || reg.end_order < reg.order {
                        return None;
                    }
                    min_order = min_order.min(reg.order);
                    max_order = max_order.max(reg.end_order);
                    let reg_idx = partial_regions.len();
                    open_partials.push(reg_idx);
                    partial_regions.push(CachedChunkPartialRegion {
                        bounds: *bounds,
                        scroll: *scroll,
                        rel_order: reg.order,
                        rel_end_order: reg.end_order,
                    });
                }
                PaintOperation::EndPartial => {
                    open_partials.pop()?;
                }
            }
        }
        if layer_depth != 0 || !open_partials.is_empty() || min_order == 0 || min_order > max_order {
            return None;
        }

        let mut shadows = Vec::new();
        let mut quads = Vec::new();
        let mut paths = Vec::new();
        let mut underlines = Vec::new();
        let mut monochrome_sprites = Vec::new();
        let mut subpixel_sprites = Vec::new();
        let mut polychrome_sprites = Vec::new();
        let mut segments: Vec<CachedChunkSegment> = Vec::new();
        let mut op_layout: Vec<CachedChunkEntry> = Vec::new();
        let mut cur_ops: Vec<PaintOperation> = Vec::new();
        let mut cur_bounds = Bounds::<ScaledPixels>::default();
        let mut cur_scroll_bounds = Bounds::<ScaledPixels>::default();
        let mut cur_clip_union = Bounds::<ScaledPixels>::default();
        let mut cur_atlas_tiles: Vec<AtlasTile> = Vec::new();
        let mut cur_min_rel_order = DrawOrder::MAX;
        let mut cur_max_rel_order = 0 as DrawOrder;
        let mut next_reg_idx = 0usize;
        let mut active_regs: Vec<usize> = Vec::new();

        let flush_segment = |cur_ops: &mut Vec<PaintOperation>,
                             cur_bounds: &mut Bounds<ScaledPixels>,
                             cur_scroll_bounds: &mut Bounds<ScaledPixels>,
                             cur_clip_union: &mut Bounds<ScaledPixels>,
                             cur_atlas_tiles: &mut Vec<AtlasTile>,
                             cur_min_rel_order: &mut DrawOrder,
                             cur_max_rel_order: &mut DrawOrder,
                             segments: &mut Vec<CachedChunkSegment>,
                             op_layout: &mut Vec<CachedChunkEntry>| {
            if !cur_ops.is_empty() {
                let raw_op_len = cur_ops.len();
                let seg_idx = segments.len();
                segments.push(CachedChunkSegment {
                    ops: std::mem::take(cur_ops),
                    raw_op_len,
                    bounds: std::mem::take(cur_bounds),
                    scroll_bounds: std::mem::take(cur_scroll_bounds),
                    clip_union: std::mem::take(cur_clip_union),
                    atlas_tiles: std::mem::take(cur_atlas_tiles),
                    min_rel_order: if *cur_min_rel_order == DrawOrder::MAX {
                        0
                    } else {
                        *cur_min_rel_order
                    },
                    max_rel_order: *cur_max_rel_order,
                });
                *cur_min_rel_order = DrawOrder::MAX;
                *cur_max_rel_order = 0;
                op_layout.push(CachedChunkEntry::Segment(seg_idx));
            }
        };

        for op in &self.paint_operations[range.clone()] {
            match op {
                PaintOperation::Primitive(primitive) => {
                    let mut rel = primitive.clone();
                    shift_primitive_order_sub(&mut rel, min_order);
                    if let Some(rel_order) = primitive_order(&rel) {
                        cur_min_rel_order = cur_min_rel_order.min(rel_order);
                        cur_max_rel_order = cur_max_rel_order.max(rel_order);
                    }
                    let clipped = rel.bounds().intersect(&rel.content_mask().bounds);
                    cur_bounds = union_non_empty(cur_bounds, clipped);
                    cur_scroll_bounds =
                        union_non_empty(cur_scroll_bounds, rel.scroll_bounds(ScaledPixels(0.)));
                    cur_clip_union = union_non_empty(cur_clip_union, rel.content_mask().bounds);
                    match &rel {
                        Primitive::Shadow(s) => shadows.push(*s),
                        Primitive::Quad(q) => quads.push(*q),
                        Primitive::Path(p) => paths.push(p.clone()),
                        Primitive::Underline(u) => underlines.push(*u),
                        Primitive::MonochromeSprite(s) => {
                            cur_atlas_tiles.push(s.tile);
                            monochrome_sprites.push(*s);
                        }
                        Primitive::SubpixelSprite(s) => {
                            cur_atlas_tiles.push(s.tile);
                            subpixel_sprites.push(*s);
                        }
                        Primitive::PolychromeSprite(s) => {
                            cur_atlas_tiles.push(s.tile);
                            polychrome_sprites.push(*s);
                        }
                        Primitive::Surface(_) => return None,
                    }
                    cur_ops.push(PaintOperation::Primitive(rel));
                }
                PaintOperation::StartLayer(_) | PaintOperation::EndLayer => {
                    cur_ops.push(op.clone());
                }
                PaintOperation::BeginPartial { .. } => {
                    flush_segment(
                        &mut cur_ops,
                        &mut cur_bounds,
                        &mut cur_scroll_bounds,
                        &mut cur_clip_union,
                        &mut cur_atlas_tiles,
                        &mut cur_min_rel_order,
                        &mut cur_max_rel_order,
                        &mut segments,
                        &mut op_layout,
                    );
                    let reg_idx = next_reg_idx;
                    next_reg_idx += 1;
                    active_regs.push(reg_idx);
                    op_layout.push(CachedChunkEntry::BeginPartial(reg_idx));
                }
                PaintOperation::EndPartial => {
                    flush_segment(
                        &mut cur_ops,
                        &mut cur_bounds,
                        &mut cur_scroll_bounds,
                        &mut cur_clip_union,
                        &mut cur_atlas_tiles,
                        &mut cur_min_rel_order,
                        &mut cur_max_rel_order,
                        &mut segments,
                        &mut op_layout,
                    );
                    active_regs.pop()?;
                    op_layout.push(CachedChunkEntry::EndPartial);
                }
                PaintOperation::BackdropBlur(_) | PaintOperation::CachedSegment { .. } => {
                    return None;
                }
            }
        }
        flush_segment(
            &mut cur_ops,
            &mut cur_bounds,
            &mut cur_scroll_bounds,
            &mut cur_clip_union,
            &mut cur_atlas_tiles,
            &mut cur_min_rel_order,
            &mut cur_max_rel_order,
            &mut segments,
            &mut op_layout,
        );

        for reg in &mut partial_regions {
            reg.rel_order -= min_order;
            reg.rel_end_order -= min_order;
        }

        shadows.sort_by_key(|s| s.order);
        quads.sort_by_key(|q| q.order);
        paths.sort_by_key(|p| p.order);
        underlines.sort_by_key(|u| u.order);
        monochrome_sprites.sort_by_key(|s| (s.order, s.tile.texture_id.index));
        subpixel_sprites.sort_by_key(|s| (s.order, s.tile.texture_id.index));
        polychrome_sprites.sort_by_key(|s| (s.order, s.tile.texture_id.index));

        Some(Arc::new(CachedSceneChunk {
            bounds: chunk_bounds,
            order_span: max_order - min_order,
            contains_partial: !partial_regions.is_empty(),
            raw_op_len: range.len(),
            shadows,
            quads,
            paths,
            underlines,
            monochrome_sprites,
            subpixel_sprites,
            polychrome_sprites,
            segments,
            partial_regions,
            op_layout,
        }))
    }

    pub(crate) fn replay_cached_chunk(&mut self, chunk: &Arc<CachedSceneChunk>) {
        if !self.layer_stack.is_empty() {
            for entry in &chunk.op_layout {
                match *entry {
                    CachedChunkEntry::Segment(seg_idx) => {
                        for op in &chunk.segments[seg_idx].ops {
                            match op {
                                PaintOperation::Primitive(p) => self.insert_primitive(p.clone()),
                                PaintOperation::StartLayer(b) => self.push_layer(*b),
                                PaintOperation::EndLayer => self.pop_layer(),
                                _ => {}
                            }
                        }
                    }
                    CachedChunkEntry::BeginPartial(reg_idx) => {
                        let r = &chunk.partial_regions[reg_idx];
                        self.begin_scroll_region(r.bounds, r.scroll);
                    }
                    CachedChunkEntry::EndPartial => self.end_partial_region(),
                }
            }
            return;
        }

        let min_new_order = if chunk.contains_partial || self.open_partial_regions == 0 {
            self.max_order.max(self.partial_order_offset) + 1
        } else {
            let base_below = if chunk.bounds.is_empty() {
                0
            } else {
                self.primitive_bounds.find_max_ordering(&chunk.bounds)
            };
            (base_below + self.partial_order_offset + 1).max(self.partial_order_offset + 1)
        };
        let new_max_order = min_new_order + chunk.order_span;

        if !chunk.shadows.is_empty() {
            self.shadows.reserve(chunk.shadows.len());
            for mut s in chunk.shadows.iter().copied() {
                s.order += min_new_order;
                self.shadows.push(s);
            }
        }
        if !chunk.quads.is_empty() {
            self.quads.reserve(chunk.quads.len());
            for mut q in chunk.quads.iter().copied() {
                q.order += min_new_order;
                self.quads.push(q);
            }
        }
        if !chunk.paths.is_empty() {
            self.paths.reserve(chunk.paths.len());
            for mut p in chunk.paths.iter().cloned() {
                p.order += min_new_order;
                p.id = PathId(self.paths.len());
                self.paths.push(p);
            }
        }
        if !chunk.underlines.is_empty() {
            self.underlines.reserve(chunk.underlines.len());
            for mut u in chunk.underlines.iter().copied() {
                u.order += min_new_order;
                self.underlines.push(u);
            }
        }
        if !chunk.monochrome_sprites.is_empty() {
            self.monochrome_sprites
                .reserve(chunk.monochrome_sprites.len());
            for mut s in chunk.monochrome_sprites.iter().copied() {
                s.order += min_new_order;
                self.monochrome_sprites.push(s);
            }
        }
        if !chunk.subpixel_sprites.is_empty() {
            self.subpixel_sprites.reserve(chunk.subpixel_sprites.len());
            for mut s in chunk.subpixel_sprites.iter().copied() {
                s.order += min_new_order;
                self.subpixel_sprites.push(s);
            }
        }
        if !chunk.polychrome_sprites.is_empty() {
            self.polychrome_sprites
                .reserve(chunk.polychrome_sprites.len());
            for mut s in chunk.polychrome_sprites.iter().copied() {
                s.order += min_new_order;
                self.polychrome_sprites.push(s);
            }
        }

        self.max_order = self.max_order.max(new_max_order);
        if self.cached_span_depth > 0 {
            self.cached_span_bounds = union_non_empty(self.cached_span_bounds, chunk.bounds);
            self.cached_span_max_order = self.cached_span_max_order.max(new_max_order);
            self.cached_span_logical_len += chunk.raw_op_len;
        }

        let mut region_stack: Vec<usize> = Vec::new();
        for entry in &chunk.op_layout {
            match *entry {
                CachedChunkEntry::Segment(seg_idx) => {
                    self.paint_operations.push(PaintOperation::CachedSegment {
                        chunk: Arc::clone(chunk),
                        segment: seg_idx,
                        order_shift: min_new_order,
                    });
                }
                CachedChunkEntry::BeginPartial(reg_idx) => {
                    let r = &chunk.partial_regions[reg_idx];
                    let scene_reg_idx = self.partial_regions.len();
                    region_stack.push(scene_reg_idx);
                    self.partial_regions.push(PartialRegion {
                        bounds: r.bounds,
                        scroll: r.scroll,
                        order: min_new_order + r.rel_order,
                        end_order: min_new_order + r.rel_end_order,
                        start: self.paint_operations.len(),
                        end: None,
                    });
                    self.paint_operations.push(PaintOperation::BeginPartial {
                        bounds: r.bounds,
                        scroll: r.scroll,
                    });
                }
                CachedChunkEntry::EndPartial => {
                    if let Some(scene_reg_idx) = region_stack.pop() {
                        self.partial_regions[scene_reg_idx].end =
                            Some(self.paint_operations.len());
                    }
                    self.paint_operations.push(PaintOperation::EndPartial);
                }
            }
        }

        if chunk.contains_partial {
            self.partial_order_offset = self.max_order;
        } else if !chunk.bounds.is_empty() {
            self.primitive_bounds
                .insert_with_order(chunk.bounds, new_max_order.saturating_sub(self.partial_order_offset));
        }
    }

    pub(crate) fn has_untranslatable_in_range(&self, range: Range<usize>) -> bool {
        fn op_untranslatable(op: &PaintOperation) -> bool {
            match op {
                PaintOperation::BackdropBlur(_)
                | PaintOperation::BeginPartial { .. }
                | PaintOperation::EndPartial => true,
                PaintOperation::Primitive(Primitive::Surface(_)) => true,
                PaintOperation::Primitive(Primitive::MonochromeSprite(sprite)) => {
                    sprite.transformation != TransformationMatrix::unit()
                }
                PaintOperation::Primitive(Primitive::SubpixelSprite(sprite)) => {
                    sprite.transformation != TransformationMatrix::unit()
                }
                PaintOperation::CachedSegment { chunk, segment, .. } => {
                    chunk.segments[*segment].ops.iter().any(op_untranslatable)
                }
                PaintOperation::Primitive(_)
                | PaintOperation::StartLayer(_)
                | PaintOperation::EndLayer => false,
            }
        }
        self.paint_operations[range].iter().any(op_untranslatable)
    }

    pub fn replay(&mut self, range: Range<usize>, prev_scene: &Scene) {
        self.replay_inner(range, prev_scene, None);
    }

    pub(crate) fn replay_translated(
        &mut self,
        range: Range<usize>,
        prev_scene: &Scene,
        delta: Point<ScaledPixels>,
        clip: ContentMask<ScaledPixels>,
    ) {
        self.replay_inner(range, prev_scene, Some((delta, clip)));
    }

    fn replay_inner(
        &mut self,
        range: Range<usize>,
        prev_scene: &Scene,
        translation: Option<(Point<ScaledPixels>, ContentMask<ScaledPixels>)>,
    ) {
        let range_start = range.start;
        let first_highlight = prev_scene
            .text_highlights
            .partition_point(|&index| index < range_start);
        let mut highlights = prev_scene.text_highlights[first_highlight..]
            .iter()
            .copied()
            .peekable();
        for (offset, operation) in prev_scene.paint_operations[range].iter().enumerate() {
            match operation {
                PaintOperation::Primitive(primitive) => {
                    let start = self.len();
                    let mut primitive = primitive.clone();
                    if let Some((delta, clip)) = translation {
                        translate_primitive(&mut primitive, delta, clip);
                    }
                    self.insert_primitive(primitive);
                    if highlights.next_if_eq(&(offset + range_start)).is_some() {
                        self.mark_text_highlights(start);
                    }
                }
                PaintOperation::BackdropBlur(blur) => self.insert_backdrop_blur(*blur),
                PaintOperation::StartLayer(bounds) => {
                    let mut bounds = *bounds;
                    if let Some((delta, clip)) = translation {
                        bounds.origin += delta;
                        bounds = bounds.intersect(&clip.bounds);
                    }
                    self.push_layer(bounds);
                }
                PaintOperation::EndLayer => self.pop_layer(),
                PaintOperation::BeginPartial { bounds, scroll } => {
                    self.begin_scroll_region(*bounds, *scroll)
                }
                PaintOperation::EndPartial => self.end_partial_region(),
                PaintOperation::CachedSegment { chunk, segment, .. } => {
                    if translation.is_none() && self.layer_stack.is_empty() && !chunk.contains_partial && chunk.segments.len() == 1 {
                        self.replay_cached_chunk(chunk);
                    } else {
                        for inner in &chunk.segments[*segment].ops {
                            match inner {
                                PaintOperation::Primitive(primitive) => {
                                    let mut primitive = primitive.clone();
                                    if let Some((delta, clip)) = translation {
                                        translate_primitive(&mut primitive, delta, clip);
                                    }
                                    self.insert_primitive(primitive);
                                }
                                PaintOperation::StartLayer(bounds) => {
                                    let mut bounds = *bounds;
                                    if let Some((delta, clip)) = translation {
                                        bounds.origin += delta;
                                        bounds = bounds.intersect(&clip.bounds);
                                    }
                                    self.push_layer(bounds);
                                }
                                PaintOperation::EndLayer => self.pop_layer(),
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn mark_text_highlights(&mut self, start: usize) {
        self.text_highlights
            .extend(start..self.paint_operations.len());
    }

    #[doc(hidden)]
    pub fn begin_partial_region(&mut self, bounds: Bounds<ScaledPixels>) {
        self.begin_scroll_region(bounds, None);
    }

    #[doc(hidden)]
    pub fn begin_scroll_region(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        scroll: Option<ScaledPixels>,
    ) {
        self.partial_order_offset = self.max_order;
        for (_, order) in &mut self.layer_stack {
            *order = self.partial_order_offset + 1;
        }
        self.partial_regions.push(PartialRegion {
            bounds,
            scroll,
            order: self.partial_order_offset + 1,
            end_order: 0,
            start: self.paint_operations.len(),
            end: None,
        });
        self.open_partial_regions += 1;
        if self.cached_span_depth > 0 {
            self.cached_span_logical_len += 1;
        }
        self.paint_operations
            .push(PaintOperation::BeginPartial { bounds, scroll });
    }

    #[doc(hidden)]
    pub fn end_partial_region(&mut self) {
        if let Some(region) = self
            .partial_regions
            .iter_mut()
            .rev()
            .find(|region| region.end.is_none())
        {
            region.end = Some(self.paint_operations.len());
            region.end_order = self.max_order + 1;
            self.open_partial_regions = self.open_partial_regions.saturating_sub(1);
        }
        self.partial_order_offset = self.max_order;
        for (_, order) in &mut self.layer_stack {
            *order = self.partial_order_offset + 1;
        }
        if self.cached_span_depth > 0 {
            self.cached_span_logical_len += 1;
        }
        self.paint_operations.push(PaintOperation::EndPartial);
    }

    /// 返回局部绘制区域和捕获位置。滚动区域上方有模糊时，额外返回浮层的起始位置。
    #[doc(hidden)]
    pub fn partial_frame(
        &self,
        key: &mut PartialFrame,
    ) -> Option<(Bounds<ScaledPixels>, DrawOrder, Option<DrawOrder>)> {
        self.partial_frame_with_previous(None, key)
    }

    /// Select and validate the active partial repaint region against an optional
    /// previous frame, reusing the previous outside operations without cloning
    /// when they match element-by-element.
    #[doc(hidden)]
    pub fn partial_frame_with_previous(
        &self,
        previous: Option<&PartialFrame>,
        key: &mut PartialFrame,
    ) -> Option<(Bounds<ScaledPixels>, DrawOrder, Option<DrawOrder>)> {
        key.outside_reused = false;
        key.overlay_only = false;
        key.extra_dirty_regions.clear();
        if !self.surfaces.is_empty() {
            return None;
        }
        for region in &self.partial_regions {
            region.end?;
        }
        for pair in self.partial_regions.windows(2) {
            let prev_end = pair[0].end?;
            if pair[1].start <= prev_end {
                return None;
            }
        }
        let first_scene_blur_idx = (!self.backdrop_blurs.is_empty())
            .then(|| {
                self.paint_operations
                    .iter()
                    .position(|operation| matches!(operation, PaintOperation::BackdropBlur(_)))
            })
            .flatten();
        // Overlay partial regions (e.g. a popup list above a backdrop blur over
        // a base pane) sit after the blur and are redrawn in the overlay pass,
        // so only regions finishing strictly before the first blur compete as
        // retained base regions.
        let base_len = match first_scene_blur_idx {
            Some(blur_idx) => self
                .partial_regions
                .iter()
                .take_while(|region| region.end.is_some_and(|end| end < blur_idx))
                .count(),
            None => self.partial_regions.len(),
        };
        // Overlay-only retained base when there are no base partial regions
        // before the first backdrop blur (e.g. a modal over a static base).
        if self.partial_regions.is_empty() || (first_scene_blur_idx.is_some() && base_len == 0) {
            let first_blur_order = self.backdrop_blurs.iter().map(|b| b.order).min()?;
            if first_blur_order == 0 {
                return None;
            }
            let first_blur_idx = first_scene_blur_idx.unwrap_or(self.paint_operations.len());
            key.active_region_index = 0;
            key.bounds = Bounds::default();
            key.scroll = None;
            key.moving.clear();
            key.after.clear();
            key.prefix_len = 0;
            key.separate_overlay = true;
            key.overlay_only = true;
            key.region_summaries.clear();
            let can_compare_outside = previous.is_some_and(|prev| {
                prev.overlay_only && prev.separate_overlay && prev.region_summaries.is_empty()
            });
            let mut new_spans = smallvec::SmallVec::<[OutsideCachedSpan; 16]>::new();
            let keep = |op: &PaintOperation, scene_idx: usize| match op {
                PaintOperation::Primitive(p) => {
                    PartialFrame::scroll_paint_order(p).0 < first_blur_order
                }
                PaintOperation::StartLayer(_) | PaintOperation::EndLayer => {
                    scene_idx < first_blur_idx
                }
                _ => false,
            };
            let keep_seg = |chunk: &CachedSceneChunk,
                            seg_idx: usize,
                            order_shift: DrawOrder,
                            scene_idx: usize| {
                let seg = &chunk.segments[seg_idx];
                if scene_idx < first_blur_idx
                    && order_shift.saturating_add(seg.max_rel_order) < first_blur_order
                {
                    SegmentKeep::Keep
                } else if order_shift.saturating_add(seg.min_rel_order) >= first_blur_order {
                    SegmentKeep::Skip
                } else {
                    SegmentKeep::Expand
                }
            };
            let span_safe = |span: &CachedSpan, _start: usize, end: usize| {
                end <= first_blur_idx && !span.contains_blur && span.max_order < first_blur_order
            };
            let outside_matches = can_compare_outside
                && previous.is_some_and(|prev| {
                    match_outside_ops(
                        &self.paint_operations,
                        &self.cached_spans,
                        &[],
                        self.paint_operations.len(),
                        &keep,
                        &keep_seg,
                        &span_safe,
                        prev,
                        &mut new_spans,
                    )
                });
            if outside_matches {
                key.outside_reused = true;
                key.outside_cached_spans.clear();
                key.outside_cached_spans.extend_from_slice(&new_spans);
            } else {
                key.outside_reused = false;
                fill_outside_ops(
                    &self.paint_operations,
                    &self.cached_spans,
                    &[],
                    self.paint_operations.len(),
                    &keep,
                    &keep_seg,
                    &span_safe,
                    &mut key.outside,
                    &mut key.outside_cached_spans,
                );
            }
            return Some((Bounds::default(), 0, Some(first_blur_order)));
        }
        let base_regions = &self.partial_regions[..base_len];
        if base_regions.len() > 1 {
            for (index, left) in base_regions.iter().enumerate() {
                for right in &base_regions[index + 1..] {
                    if left.bounds.intersects(&right.bounds) {
                        return None;
                    }
                }
            }
        }

        let last_base_end = base_regions.last()?.end?;
        let first_blur_entry = self.paint_operations[last_base_end + 1..]
            .iter()
            .enumerate()
            .filter_map(|(offset, operation)| match operation {
                PaintOperation::BackdropBlur(blur) => Some((last_base_end + 1 + offset, blur.order)),
                _ => None,
            })
            .min_by_key(|&(_, order)| order);
        let first_blur = first_blur_entry.map(|(_, order)| order);
        let first_blur_idx = first_blur_entry.map(|(idx, _)| idx).unwrap_or(self.paint_operations.len());

        let region_is_opaque: smallvec::SmallVec<[bool; 4]> = base_regions
            .iter()
            .map(|r| {
                let end = r.end.unwrap_or(r.start + 1);
                is_opaque_region_ops(r.bounds, &self.paint_operations[r.start + 1..end])
            })
            .collect();

        let excluded_ranges: smallvec::SmallVec<[Range<usize>; 8]> = base_regions
            .iter()
            .map(|r| r.start..r.end.unwrap_or(r.start) + 1)
            .collect();

        let prev_bounds_match = previous.is_some_and(|prev| {
            prev.region_summaries.len() == base_regions.len()
                && prev
                    .region_summaries
                    .iter()
                    .zip(base_regions)
                    .all(|(prev_summary, region)| prev_summary.bounds == region.bounds)
        });

        // Fold suffix primitives strictly inside each opaque base region into that
        // region's fingerprint when multiple base regions exist so switching active
        // regions or concurrent updates remain sound without polluting `outside`.
        let mut suffix_after_hashes: smallvec::SmallVec<[Option<FxHasher>; 4]> =
            smallvec::SmallVec::new();
        if base_regions.len() > 1 && first_blur.is_none() {
            suffix_after_hashes.resize_with(base_regions.len(), || None);
            let mut scene_idx = base_regions[0].end? + 1;
            let mut excl_idx = 1;
            let mut curr_span_idx = 0;
            while scene_idx < self.paint_operations.len() {
                if excl_idx < excluded_ranges.len() && scene_idx == excluded_ranges[excl_idx].start
                {
                    scene_idx = excluded_ranges[excl_idx].end;
                    excl_idx += 1;
                    continue;
                }
                let seg_end = excluded_ranges
                    .get(excl_idx)
                    .map_or(self.paint_operations.len(), |r| r.start);
                while curr_span_idx < self.cached_spans.len()
                    && self.cached_spans[curr_span_idx].range.end <= scene_idx
                {
                    curr_span_idx += 1;
                }
                if let Some(span) = self.cached_spans.get(curr_span_idx)
                    && span.range.start <= scene_idx
                {
                    let hi = span.range.end.min(seg_end);
                    let touches_opaque = base_regions.iter().enumerate().any(|(i, r)| {
                        region_is_opaque[i]
                            && r.end.is_some_and(|e| scene_idx > e)
                            && span.bounds.intersects(&r.bounds)
                    });
                    if !touches_opaque {
                        scene_idx = hi;
                        continue;
                    }
                }
                let op = &self.paint_operations[scene_idx];
                match op {
                    PaintOperation::Primitive(p) => {
                        let b = p.scroll_bounds(ScaledPixels(0.));
                        for (i, r) in base_regions.iter().enumerate() {
                            if region_is_opaque[i]
                                && r.end.is_some_and(|e| scene_idx > e)
                                && b.intersect(&r.bounds) == b
                            {
                                let hasher =
                                    suffix_after_hashes[i].get_or_insert_with(FxHasher::default);
                                hash_paint_operation_without_order(hasher, op);
                                break;
                            }
                        }
                    }
                    PaintOperation::CachedSegment { chunk, segment, .. } => {
                        let seg = &chunk.segments[*segment];
                        let may_touch = base_regions.iter().enumerate().any(|(i, r)| {
                            region_is_opaque[i]
                                && r.end.is_some_and(|e| scene_idx > e)
                                && seg.scroll_bounds.intersects(&r.bounds)
                        });
                        if may_touch {
                            for inner in &seg.ops {
                                if let PaintOperation::Primitive(p) = inner {
                                    let b = p.scroll_bounds(ScaledPixels(0.));
                                    for (i, r) in base_regions.iter().enumerate() {
                                        if region_is_opaque[i]
                                            && r.end.is_some_and(|e| scene_idx > e)
                                            && b.intersect(&r.bounds) == b
                                        {
                                            let hasher = suffix_after_hashes[i]
                                                .get_or_insert_with(FxHasher::default);
                                            hash_paint_operation_without_order(hasher, inner);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                scene_idx += 1;
            }
        }

        key.region_summaries.clear();
        for (index, region) in base_regions.iter().enumerate() {
            let end = region.end?;
            let inner = region.start + 1..end;
            let span_info = self.enclosing_cached_span(inner.clone());
            let after_hash = suffix_after_hashes
                .get(index)
                .and_then(|h| h.as_ref().map(Hasher::finish))
                .unwrap_or(0);
            let reused_fp = if let Some((span_id, rel_start, span_len)) = span_info
                && after_hash == 0
                && prev_bounds_match
                && let Some(prev_summary) = previous.and_then(|p| p.region_summaries.get(index))
                && prev_summary.cached_span_id == span_id
                && prev_summary.cached_span_rel_start == rel_start
                && prev_summary.cached_span_len == span_len
                && prev_summary.scroll == region.scroll
                && prev_summary.bounds == region.bounds
                && prev_summary.after_hash == 0
            {
                Some(prev_summary.fingerprint)
            } else {
                None
            };
            let fingerprint = reused_fp.unwrap_or_else(|| {
                let base_fp = region_fingerprint(region, &self.paint_operations[inner]);
                if after_hash == 0 {
                    base_fp
                } else {
                    let mut h = FxHasher::default();
                    base_fp.hash(&mut h);
                    after_hash.hash(&mut h);
                    h.finish()
                }
            });
            let (cached_span_id, cached_span_rel_start, cached_span_len) =
                span_info.unwrap_or((0, 0, 0));
            key.region_summaries.push(PartialRegionSummary {
                bounds: region.bounds,
                scroll: region.scroll,
                fingerprint,
                after_hash,
                cached_span_id,
                cached_span_rel_start,
                cached_span_len,
            });
        }

        let base_stationary = prev_bounds_match
            && previous.is_some_and(|prev| {
                prev.region_summaries
                    .iter()
                    .zip(&key.region_summaries)
                    .all(|(p, c)| p.same_content(c))
            });

        let selected_idx = if base_regions.len() == 1 {
            0
        } else if prev_bounds_match && let Some(prev) = previous {
            let mut changed = smallvec::SmallVec::<[usize; 4]>::new();
            let mut scroll_changed = None;
            for (index, (prev_summary, curr_summary)) in prev
                .region_summaries
                .iter()
                .zip(&key.region_summaries)
                .enumerate()
            {
                if !prev_summary.same_content(curr_summary) {
                    if changed.len() >= 4 {
                        return None;
                    }
                    if prev_summary.scroll != curr_summary.scroll && scroll_changed.is_none() {
                        scroll_changed = Some(index);
                    }
                    changed.push(index);
                }
            }
            if changed.is_empty() {
                prev.active_region_index.min(base_regions.len() - 1)
            } else if changed.len() == 1 {
                changed[0]
            } else {
                if first_blur.is_some() {
                    return None;
                }
                for &idx in &changed {
                    if !region_is_opaque[idx]
                        || !region_clip_safe(&base_regions[idx], &self.paint_operations)
                    {
                        return None;
                    }
                }
                let primary = if changed.contains(&prev.active_region_index)
                    && prev.region_summaries[prev.active_region_index].scroll
                        != key.region_summaries[prev.active_region_index].scroll
                {
                    prev.active_region_index
                } else if let Some(idx) = scroll_changed {
                    idx
                } else if changed.contains(&prev.active_region_index) {
                    prev.active_region_index
                } else {
                    changed[0]
                };
                for &idx in &changed {
                    if idx != primary {
                        key.extra_dirty_regions.push(base_regions[idx].bounds);
                    }
                }
                primary
            }
        } else {
            0
        };

        let region = &base_regions[selected_idx];
        let end = region.end?;
        // Use the first blur order when the base is stationary so the entire
        // pre-blur base (including scrollbars) stays in `target` and enables
        // `direct_blur`. When the base is actively scrolling and a suffix op
        // intersects the scroll region, split at `region.end_order`.
        let overlay = first_blur.map(|order| {
            if base_stationary {
                return order;
            }
            let suffix = &self.paint_operations[end + 1..];
            let dilated = region.bounds.dilate(ScaledPixels(1.));
            let hits_scroll = suffix.iter().any(|operation| match operation {
                PaintOperation::Primitive(p) => {
                    PartialFrame::scroll_paint_order(p).0 < order
                        && p.scroll_bounds(ScaledPixels(0.)).intersects(&dilated)
                }
                PaintOperation::CachedSegment {
                    chunk,
                    segment,
                    order_shift,
                } => {
                    let seg = &chunk.segments[*segment];
                    if order_shift.saturating_add(seg.min_rel_order) >= order
                        || !seg.scroll_bounds.intersects(&dilated)
                    {
                        return false;
                    }
                    seg.ops.iter().any(|inner| {
                        matches!(inner, PaintOperation::Primitive(p)
                            if order_shift.saturating_add(PartialFrame::scroll_paint_order(p).0) < order
                                && p.scroll_bounds(ScaledPixels(0.)).intersects(&dilated))
                    })
                }
                _ => false,
            });
            if hits_scroll { region.end_order } else { order }
        });
        let overlay_only = overlay.is_some() && base_stationary;
        if overlay.is_some() && !overlay_only && region.scroll.is_none() {
            return None;
        }
        // A custom element that bypasses the viewport clip can affect pixels
        // retained outside the scissor, so fall back to a full frame.
        if !region_clip_safe(region, &self.paint_operations) {
            return None;
        }
        key.active_region_index = selected_idx;
        key.bounds = region.bounds;
        key.scroll = region.scroll;
        key.moving.clear();
        key.after.clear();
        if region.scroll.is_some() {
            for operation in &self.paint_operations[region.start + 1..end] {
                match operation {
                    PaintOperation::Primitive(primitive) => key.moving.push(primitive.clone()),
                    PaintOperation::CachedSegment {
                        chunk,
                        segment,
                        order_shift,
                    } => {
                        for inner in &chunk.segments[*segment].ops {
                            if let PaintOperation::Primitive(primitive) = inner {
                                let mut shifted = primitive.clone();
                                shift_primitive_order_add(&mut shifted, *order_shift);
                                key.moving.push(shifted);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if region.scroll.is_some() && overlay.is_none() {
            for operation in &self.paint_operations[end + 1..] {
                match operation {
                    PaintOperation::Primitive(primitive)
                        if primitive
                            .scroll_bounds(ScaledPixels(0.))
                            .intersects(&region.bounds) =>
                    {
                        key.after.push(primitive.clone());
                    }
                    PaintOperation::CachedSegment {
                        chunk,
                        segment,
                        order_shift,
                    } => {
                        let seg = &chunk.segments[*segment];
                        if seg.scroll_bounds.intersects(&region.bounds) {
                            for inner in &seg.ops {
                                if let PaintOperation::Primitive(primitive) = inner
                                    && primitive
                                        .scroll_bounds(ScaledPixels(0.))
                                        .intersects(&region.bounds)
                                {
                                    let mut shifted = primitive.clone();
                                    shift_primitive_order_add(&mut shifted, *order_shift);
                                    key.after.push(shifted);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        key.prefix_len = self.paint_operations[..base_regions[0].start]
            .iter()
            .map(op_logical_len)
            .sum();
        key.separate_overlay = overlay.is_some();
        key.overlay_only = overlay_only;

        let keep = |operation: &PaintOperation, scene_idx: usize| {
            if let Some(order) = overlay {
                if scene_idx < base_regions[0].start {
                    true
                } else {
                    match operation {
                        PaintOperation::Primitive(p) => {
                            PartialFrame::scroll_paint_order(p).0 < order
                        }
                        PaintOperation::StartLayer(_) | PaintOperation::EndLayer => {
                            scene_idx < first_blur_idx
                        }
                        _ => false,
                    }
                }
            } else {
                // Suffix draws fully inside an opaque scroll region are compared
                // with its moving/after fingerprint. They cannot invalidate retained pixels outside.
                !matches!(operation, PaintOperation::Primitive(p)
                    if base_regions.iter().enumerate().any(|(i, r)| {
                        region_is_opaque[i]
                            && r.end.is_some_and(|e| scene_idx > e)
                            && p.scroll_bounds(ScaledPixels(0.)).intersect(&r.bounds)
                                == p.scroll_bounds(ScaledPixels(0.))
                    }))
            }
        };
        let keep_seg = |chunk: &CachedSceneChunk,
                        seg_idx: usize,
                        order_shift: DrawOrder,
                        scene_idx: usize| {
            let seg = &chunk.segments[seg_idx];
            if let Some(order) = overlay {
                if scene_idx < base_regions[0].start {
                    SegmentKeep::Keep
                } else if order_shift.saturating_add(seg.max_rel_order) < order
                    && scene_idx < first_blur_idx
                {
                    SegmentKeep::Keep
                } else if order_shift.saturating_add(seg.min_rel_order) >= order {
                    SegmentKeep::Skip
                } else {
                    SegmentKeep::Expand
                }
            } else {
                let touches_opaque = base_regions.iter().enumerate().any(|(i, r)| {
                    region_is_opaque[i]
                        && r.end.is_some_and(|e| scene_idx > e)
                        && seg.scroll_bounds.intersects(&r.bounds)
                });
                if touches_opaque {
                    SegmentKeep::Expand
                } else {
                    SegmentKeep::Keep
                }
            }
        };
        let span_safe = |span: &CachedSpan, start: usize, end: usize| {
            if let Some(order) = overlay {
                if start < base_regions[0].start {
                    true
                } else {
                    end <= first_blur_idx && !span.contains_blur && span.max_order < order
                }
            } else {
                !base_regions.iter().enumerate().any(|(i, r)| {
                    region_is_opaque[i]
                        && r.end.is_some_and(|e| start > e)
                        && span.bounds.intersects(&r.bounds)
                })
            }
        };

        let can_compare_outside = previous.is_some_and(|prev| {
            prev.prefix_len == key.prefix_len
                && prev.separate_overlay == key.separate_overlay
                && prev.overlay_only == key.overlay_only
                && prev.region_summaries.len() == key.region_summaries.len()
                && prev
                    .region_summaries
                    .iter()
                    .zip(&key.region_summaries)
                    .all(|(p, c)| p.bounds == c.bounds)
        });
        let mut new_spans = smallvec::SmallVec::<[OutsideCachedSpan; 16]>::new();
        let outside_matches = can_compare_outside
            && previous.is_some_and(|prev| {
                match_outside_ops(
                    &self.paint_operations,
                    &self.cached_spans,
                    &excluded_ranges,
                    self.paint_operations.len(),
                    &keep,
                    &keep_seg,
                    &span_safe,
                    prev,
                    &mut new_spans,
                )
            });

        if outside_matches {
            key.outside_reused = true;
            key.outside_cached_spans.clear();
            key.outside_cached_spans.extend_from_slice(&new_spans);
        } else {
            key.outside_reused = false;
            fill_outside_ops(
                &self.paint_operations,
                &self.cached_spans,
                &excluded_ranges,
                self.paint_operations.len(),
                &keep,
                &keep_seg,
                &span_safe,
                &mut key.outside,
                &mut key.outside_cached_spans,
            );
        }
        Some((region.bounds, region.order, overlay))
    }

    pub fn finish(&mut self) {
        self.shadows.sort_by_key(|shadow| shadow.order);
        self.quads.sort_by_key(|quad| quad.order);
        self.paths.sort_by_key(|path| path.order);
        self.underlines.sort_by_key(|underline| underline.order);
        self.monochrome_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.texture_id.index));
        self.subpixel_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.texture_id.index));
        self.polychrome_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.texture_id.index));
        self.surfaces.sort_by_key(|surface| surface.order);
        self.backdrop_blurs.sort_by_key(|blur| blur.order);
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub fn batches(&self) -> impl Iterator<Item = PrimitiveBatch> + '_ {
        self.batch_iterator()
    }

    /// Draw batches in paint order, with a boundary at each backdrop sample.
    pub fn batches_with_backdrop(&self) -> impl Iterator<Item = SceneBatch> + '_ {
        self.batches_with_capture(None, None)
    }

    #[doc(hidden)]
    pub fn batches_with_capture(
        &self,
        mut capture: Option<DrawOrder>,
        mut overlay: Option<DrawOrder>,
    ) -> impl Iterator<Item = SceneBatch> + '_ {
        let mut batches = self.batch_iterator();
        let mut blurs = self.backdrop_blurs.iter().peekable();
        std::iter::from_fn(move || {
            let blur_order = blurs.peek().map_or(u32::MAX, |blur| blur.order);
            let limit = blur_order
                .min(capture.unwrap_or(u32::MAX))
                .min(overlay.unwrap_or(u32::MAX));
            if let Some(batch) = batches.next_before(limit) {
                Some(SceneBatch::Draw(batch))
            } else if capture == Some(limit) {
                capture = None;
                Some(SceneBatch::Capture)
            } else if overlay == Some(limit) {
                overlay = None;
                Some(SceneBatch::Overlay)
            } else {
                blurs.next().copied().map(SceneBatch::Backdrop)
            }
        })
    }

    /// Compare the scene pixels a backdrop can sample, independently of
    /// foreground animations and of paint commands outside that region.
    #[doc(hidden)]
    pub fn backdrop_input(
        &self,
        effect: BackdropBlur,
        mut region: Bounds<ScaledPixels>,
        input: &mut BackdropInput,
    ) -> bool {
        input.primitives.clear();
        input.effects.clear();
        // Earlier filters contribute both their output and their input pixels.
        for previous in self
            .backdrop_blurs
            .iter()
            .rev()
            .filter(|blur| blur.order < effect.order)
        {
            let visible = previous.bounds.intersect(&previous.content_mask.bounds);
            if !visible.intersect(&region).is_empty() {
                region =
                    region.union(&visible.dilate(ScaledPixels(previous.sampling_margin() as f32)));
                input.effects.push(*previous);
            }
        }
        let visible = |bounds: Bounds<ScaledPixels>, clip: ContentMask<ScaledPixels>| {
            !region.intersect(&bounds.intersect(&clip.bounds)).is_empty()
        };
        if self
            .surfaces
            .iter()
            .take_while(|surface| surface.order < effect.order)
            .any(|surface| visible(surface.bounds, surface.content_mask))
        {
            return false;
        }
        // An outer shadow can intersect the sample even when its source
        // rectangle lies outside it. Transformed glyph bounds are likewise
        // conservative: include them even when their untransformed box misses.
        input.primitives.extend(
            self.shadows
                .iter()
                .take_while(|item| item.order < effect.order)
                .filter(|item| {
                    visible(
                        item.bounds.dilate(ScaledPixels(3. * item.blur_radius.0)),
                        item.content_mask,
                    )
                })
                .copied()
                .map(BackdropPrimitive::Shadow),
        );
        macro_rules! remember {
            ($field:ident, $variant:ident $(, $include:expr)?) => {
                input.primitives.extend(self.$field.iter()
                    .take_while(|item| item.order < effect.order)
                    .filter(|item| visible(item.bounds, item.content_mask) $(|| ($include)(item))?)
                    .cloned().map(BackdropPrimitive::$variant));
            };
        }
        remember!(quads, Quad);
        remember!(paths, Path);
        remember!(underlines, Underline);
        remember!(
            monochrome_sprites,
            MonochromeSprite,
            |item: &&MonochromeSprite| item.transformation != TransformationMatrix::unit()
        );
        remember!(
            subpixel_sprites,
            SubpixelSprite,
            |item: &&SubpixelSprite| item.transformation != TransformationMatrix::unit()
        );
        remember!(polychrome_sprites, PolychromeSprite);
        true
    }

    fn batch_iterator(&self) -> BatchIterator<'_> {
        BatchIterator {
            shadows_start: 0,
            shadows_iter: self.shadows.iter().peekable(),
            quads_start: 0,
            quads_iter: self.quads.iter().peekable(),
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: self.monochrome_sprites.iter().peekable(),
            subpixel_sprites_start: 0,
            subpixel_sprites_iter: self.subpixel_sprites.iter().peekable(),
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: self.polychrome_sprites.iter().peekable(),
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
        }
    }
}

fn translate_primitive(
    primitive: &mut Primitive,
    delta: Point<ScaledPixels>,
    clip: ContentMask<ScaledPixels>,
) {
    let shift_clip = |bounds: &mut Bounds<ScaledPixels>, mask: &mut ContentMask<ScaledPixels>| {
        bounds.origin += delta;
        mask.bounds.origin += delta;
        mask.bounds = mask.bounds.intersect(&clip.bounds);
    };
    match primitive {
        Primitive::Shadow(shadow) => {
            shift_clip(&mut shadow.bounds, &mut shadow.content_mask);
            shadow.element_bounds.origin += delta;
        }
        Primitive::Quad(quad) => shift_clip(&mut quad.bounds, &mut quad.content_mask),
        Primitive::Path(path) => {
            shift_clip(&mut path.bounds, &mut path.content_mask);
            path.start += delta;
            path.current += delta;
            for vertex in &mut path.vertices {
                vertex.xy_position += delta;
                vertex.content_mask.bounds.origin += delta;
                vertex.content_mask.bounds = vertex.content_mask.bounds.intersect(&clip.bounds);
            }
        }
        Primitive::Underline(underline) => {
            shift_clip(&mut underline.bounds, &mut underline.content_mask)
        }
        Primitive::MonochromeSprite(sprite) => {
            shift_clip(&mut sprite.bounds, &mut sprite.content_mask)
        }
        Primitive::SubpixelSprite(sprite) => {
            shift_clip(&mut sprite.bounds, &mut sprite.content_mask)
        }
        Primitive::PolychromeSprite(sprite) => {
            shift_clip(&mut sprite.bounds, &mut sprite.content_mask)
        }
        Primitive::Surface(surface) => shift_clip(&mut surface.bounds, &mut surface.content_mask),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveKind {
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    Surface,
}

pub(crate) struct CachedSceneChunk {
    bounds: Bounds<ScaledPixels>,
    order_span: DrawOrder,
    contains_partial: bool,
    raw_op_len: usize,
    shadows: Vec<Shadow>,
    quads: Vec<Quad>,
    paths: Vec<Path<ScaledPixels>>,
    underlines: Vec<Underline>,
    monochrome_sprites: Vec<MonochromeSprite>,
    subpixel_sprites: Vec<SubpixelSprite>,
    polychrome_sprites: Vec<PolychromeSprite>,
    pub(crate) segments: Vec<CachedChunkSegment>,
    partial_regions: Vec<CachedChunkPartialRegion>,
    op_layout: Vec<CachedChunkEntry>,
}

pub(crate) struct CachedChunkSegment {
    ops: Vec<PaintOperation>,
    raw_op_len: usize,
    pub(crate) bounds: Bounds<ScaledPixels>,
    scroll_bounds: Bounds<ScaledPixels>,
    clip_union: Bounds<ScaledPixels>,
    atlas_tiles: Vec<AtlasTile>,
    min_rel_order: DrawOrder,
    max_rel_order: DrawOrder,
}

struct CachedChunkPartialRegion {
    bounds: Bounds<ScaledPixels>,
    scroll: Option<ScaledPixels>,
    rel_order: DrawOrder,
    rel_end_order: DrawOrder,
}

#[derive(Clone, Copy)]
enum CachedChunkEntry {
    Segment(usize),
    BeginPartial(usize),
    EndPartial,
}

#[derive(Clone)]
pub(crate) enum PaintOperation {
    Primitive(Primitive),
    BackdropBlur(BackdropBlur),
    StartLayer(Bounds<ScaledPixels>),
    EndLayer,
    BeginPartial {
        bounds: Bounds<ScaledPixels>,
        scroll: Option<ScaledPixels>,
    },
    EndPartial,
    CachedSegment {
        chunk: Arc<CachedSceneChunk>,
        segment: usize,
        order_shift: DrawOrder,
    },
}

impl PartialEq for PaintOperation {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Primitive(a), Self::Primitive(b)) => a == b,
            (Self::BackdropBlur(a), Self::BackdropBlur(b)) => a == b,
            (Self::StartLayer(a), Self::StartLayer(b)) => a == b,
            (Self::EndLayer, Self::EndLayer) => true,
            (
                Self::BeginPartial {
                    bounds: ab,
                    scroll: asc,
                },
                Self::BeginPartial {
                    bounds: bb,
                    scroll: bsc,
                },
            ) => ab == bb && asc == bsc,
            (Self::EndPartial, Self::EndPartial) => true,
            (
                Self::CachedSegment {
                    chunk: a,
                    segment: as_,
                    order_shift: ao,
                },
                Self::CachedSegment {
                    chunk: b,
                    segment: bs,
                    order_shift: bo,
                },
            ) => {
                ao == bo
                    && ((Arc::ptr_eq(a, b) && as_ == bs)
                        || a.segments[*as_].ops == b.segments[*bs].ops)
            }
            _ => false,
        }
    }
}

fn op_logical_len(op: &PaintOperation) -> usize {
    match op {
        PaintOperation::CachedSegment { chunk, segment, .. } => chunk.segments[*segment].raw_op_len,
        _ => 1,
    }
}

fn union_non_empty(a: Bounds<ScaledPixels>, b: Bounds<ScaledPixels>) -> Bounds<ScaledPixels> {
    if a.is_empty() {
        b
    } else if b.is_empty() {
        a
    } else {
        a.union(&b)
    }
}

fn primitive_order(primitive: &Primitive) -> Option<DrawOrder> {
    match primitive {
        Primitive::Shadow(p) => Some(p.order),
        Primitive::Quad(p) => Some(p.order),
        Primitive::Path(p) => Some(p.order),
        Primitive::Underline(p) => Some(p.order),
        Primitive::MonochromeSprite(p) => Some(p.order),
        Primitive::SubpixelSprite(p) => Some(p.order),
        Primitive::PolychromeSprite(p) => Some(p.order),
        Primitive::Surface(_) => None,
    }
}

fn shift_primitive_order_add(primitive: &mut Primitive, delta: DrawOrder) {
    match primitive {
        Primitive::Shadow(p) => p.order = p.order.saturating_add(delta),
        Primitive::Quad(p) => p.order = p.order.saturating_add(delta),
        Primitive::Path(p) => p.order = p.order.saturating_add(delta),
        Primitive::Underline(p) => p.order = p.order.saturating_add(delta),
        Primitive::MonochromeSprite(p) => p.order = p.order.saturating_add(delta),
        Primitive::SubpixelSprite(p) => p.order = p.order.saturating_add(delta),
        Primitive::PolychromeSprite(p) => p.order = p.order.saturating_add(delta),
        Primitive::Surface(_) => {}
    }
}

fn shift_primitive_order_sub(primitive: &mut Primitive, delta: DrawOrder) {
    match primitive {
        Primitive::Shadow(p) => p.order = p.order.saturating_sub(delta),
        Primitive::Quad(p) => p.order = p.order.saturating_sub(delta),
        Primitive::Path(p) => p.order = p.order.saturating_sub(delta),
        Primitive::Underline(p) => p.order = p.order.saturating_sub(delta),
        Primitive::MonochromeSprite(p) => p.order = p.order.saturating_sub(delta),
        Primitive::SubpixelSprite(p) => p.order = p.order.saturating_sub(delta),
        Primitive::PolychromeSprite(p) => p.order = p.order.saturating_sub(delta),
        Primitive::Surface(_) => {}
    }
}

enum EitherTiles<'a> {
    Empty,
    One(Option<AtlasTile>),
    Slice(slice::Iter<'a, AtlasTile>),
}

impl Iterator for EitherTiles<'_> {
    type Item = AtlasTile;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Empty => None,
            Self::One(tile) => tile.take(),
            Self::Slice(iter) => iter.next().copied(),
        }
    }
}

struct PartialRegion {
    bounds: Bounds<ScaledPixels>,
    scroll: Option<ScaledPixels>,
    order: DrawOrder,
    end_order: DrawOrder,
    start: usize,
    end: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
struct CachedSpan {
    range: Range<usize>,
    content_id: u64,
    max_order: DrawOrder,
    bounds: Bounds<ScaledPixels>,
    contains_blur: bool,
    logical_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutsideCachedSpan {
    outside_range: Range<usize>,
    content_id: u64,
    rel_logical_start: usize,
    logical_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PartialRegionSummary {
    bounds: Bounds<ScaledPixels>,
    scroll: Option<ScaledPixels>,
    fingerprint: u64,
    after_hash: u64,
    cached_span_id: u64,
    cached_span_rel_start: usize,
    cached_span_len: usize,
}

impl PartialRegionSummary {
    fn same_content(&self, other: &Self) -> bool {
        self.bounds == other.bounds
            && self.scroll == other.scroll
            && self.fingerprint == other.fingerprint
    }
}

#[doc(hidden)]
#[derive(Default)]
pub struct PartialFrame {
    active_region_index: usize,
    bounds: Bounds<ScaledPixels>,
    scroll: Option<ScaledPixels>,
    moving: Vec<Primitive>,
    after: Vec<Primitive>,
    prefix_len: usize,
    separate_overlay: bool,
    overlay_only: bool,
    outside_reused: bool,
    extra_dirty_regions: smallvec::SmallVec<[Bounds<ScaledPixels>; 3]>,
    region_summaries: Vec<PartialRegionSummary>,
    outside_cached_spans: Vec<OutsideCachedSpan>,
    outside: Vec<PaintOperation>,
}

impl PartialEq for PartialFrame {
    fn eq(&self, other: &Self) -> bool {
        self.active_region_index == other.active_region_index
            && self.bounds == other.bounds
            && self.prefix_len == other.prefix_len
            && self.separate_overlay == other.separate_overlay
            && self.overlay_only == other.overlay_only
            && self.scroll.is_some() == other.scroll.is_some()
            && self.region_summaries.len() == other.region_summaries.len()
            && self
                .region_summaries
                .iter()
                .zip(&other.region_summaries)
                .all(|(a, b)| a.bounds == b.bounds)
            && (other.outside_reused || self.outside_reused || self.outside == other.outside)
    }
}

impl PartialFrame {
    #[doc(hidden)]
    pub fn scroll_offset(&self) -> Option<ScaledPixels> {
        self.scroll
    }

    #[doc(hidden)]
    pub fn outside_reused(&self) -> bool {
        self.outside_reused
    }

    #[doc(hidden)]
    pub fn overlay_only(&self) -> bool {
        self.overlay_only
    }

    #[doc(hidden)]
    pub fn extra_dirty_regions(&self) -> &[Bounds<ScaledPixels>] {
        &self.extra_dirty_regions
    }

    #[doc(hidden)]
    pub fn restore_reused_outside(&mut self, previous: &mut Self) {
        std::mem::swap(&mut self.outside, &mut previous.outside);
        self.outside_reused = false;
    }

    #[doc(hidden)]
    pub fn swap_region_summaries(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.region_summaries, &mut other.region_summaries);
    }

    #[doc(hidden)]
    pub fn scroll_primitives(&self) -> impl Iterator<Item = &Primitive> {
        self.moving.iter().chain(self.after.iter())
    }

    #[doc(hidden)]
    pub fn scroll_paint_order(primitive: &Primitive) -> (DrawOrder, u8, u32) {
        match primitive {
            Primitive::Shadow(p) => (p.order, 0, 0),
            Primitive::Quad(p) => (p.order, 1, 0),
            Primitive::Path(p) => (p.order, 2, 0),
            Primitive::Underline(p) => (p.order, 3, 0),
            Primitive::MonochromeSprite(p) => (p.order, 4, p.tile.texture_id.index),
            Primitive::SubpixelSprite(p) => (p.order, 5, p.tile.texture_id.index),
            Primitive::PolychromeSprite(p) => (p.order, 6, p.tile.texture_id.index),
            Primitive::Surface(p) => (p.order, 7, 0),
        }
    }

    #[doc(hidden)]
    pub fn opaque_scroll_background(&self, region: Bounds<ScaledPixels>) -> bool {
        matches!(self.moving.first(), Some(Primitive::Quad(quad))
            if quad.bounds.intersect(&region) == region
                && quad.content_mask.bounds.intersect(&region) == region
                && quad.background.as_solid().is_some_and(|color| color.is_opaque())
                && quad.corner_radii == Corners::default()
                && quad.border_widths == Edges::default())
    }

    #[doc(hidden)]
    pub fn replace_scroll(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.scroll, &mut other.scroll);
        std::mem::swap(&mut self.moving, &mut other.moving);
        std::mem::swap(&mut self.after, &mut other.after);
        std::mem::swap(&mut self.region_summaries, &mut other.region_summaries);
        self.active_region_index = other.active_region_index;
        self.bounds = other.bounds;
    }

    /// Atlas tiles referenced by the pixels retained outside the region.
    #[doc(hidden)]
    pub fn atlas_tiles(&self) -> impl Iterator<Item = AtlasTile> + '_ {
        self.outside.iter().flat_map(|operation| match operation {
            PaintOperation::Primitive(Primitive::MonochromeSprite(item)) => {
                EitherTiles::One(Some(item.tile))
            }
            PaintOperation::Primitive(Primitive::SubpixelSprite(item)) => {
                EitherTiles::One(Some(item.tile))
            }
            PaintOperation::Primitive(Primitive::PolychromeSprite(item)) => {
                EitherTiles::One(Some(item.tile))
            }
            PaintOperation::CachedSegment { chunk, segment, .. } => {
                EitherTiles::Slice(chunk.segments[*segment].atlas_tiles.iter())
            }
            _ => EitherTiles::Empty,
        })
    }
}

fn hash_f32(state: &mut impl Hasher, value: f32) {
    let bits = if value == 0.0 { 0u32 } else { value.to_bits() };
    bits.hash(state);
}

fn hash_scaled_pixels(state: &mut impl Hasher, value: ScaledPixels) {
    hash_f32(state, value.0);
}

fn hash_point_scaled(state: &mut impl Hasher, value: Point<ScaledPixels>) {
    hash_scaled_pixels(state, value.x);
    hash_scaled_pixels(state, value.y);
}

fn hash_bounds_scaled(state: &mut impl Hasher, bounds: Bounds<ScaledPixels>) {
    hash_point_scaled(state, bounds.origin);
    hash_scaled_pixels(state, bounds.size.width);
    hash_scaled_pixels(state, bounds.size.height);
}

fn hash_content_mask_scaled(state: &mut impl Hasher, mask: ContentMask<ScaledPixels>) {
    hash_bounds_scaled(state, mask.bounds);
}

fn hash_corners_scaled(state: &mut impl Hasher, corners: Corners<ScaledPixels>) {
    hash_scaled_pixels(state, corners.top_left);
    hash_scaled_pixels(state, corners.top_right);
    hash_scaled_pixels(state, corners.bottom_right);
    hash_scaled_pixels(state, corners.bottom_left);
}

fn hash_edges_scaled(state: &mut impl Hasher, edges: Edges<ScaledPixels>) {
    hash_scaled_pixels(state, edges.top);
    hash_scaled_pixels(state, edges.right);
    hash_scaled_pixels(state, edges.bottom);
    hash_scaled_pixels(state, edges.left);
}

fn hash_hsla(state: &mut impl Hasher, color: Hsla) {
    hash_f32(state, color.h);
    hash_f32(state, color.s);
    hash_f32(state, color.l);
    hash_f32(state, color.a);
}

fn hash_background(state: &mut impl Hasher, background: Background) {
    (background.tag as u8).hash(state);
    (background.color_space as u8).hash(state);
    hash_hsla(state, background.solid);
    hash_f32(state, background.gradient_angle_or_pattern_height);
    for stop in background.colors {
        hash_hsla(state, stop.color);
        hash_f32(state, stop.percentage);
    }
}

fn hash_atlas_tile(state: &mut impl Hasher, tile: AtlasTile) {
    tile.texture_id.index.hash(state);
    (tile.texture_id.kind as u8).hash(state);
    tile.tile_id.0.hash(state);
    tile.padding.hash(state);
    tile.bounds.origin.x.0.hash(state);
    tile.bounds.origin.y.0.hash(state);
    tile.bounds.size.width.0.hash(state);
    tile.bounds.size.height.0.hash(state);
}

fn hash_transform(state: &mut impl Hasher, matrix: TransformationMatrix) {
    for row in matrix.rotation_scale {
        for cell in row {
            hash_f32(state, cell);
        }
    }
    for cell in matrix.translation {
        hash_f32(state, cell);
    }
}

fn hash_backdrop_blur_without_order(state: &mut impl Hasher, blur: &BackdropBlur) {
    hash_bounds_scaled(state, blur.bounds);
    hash_content_mask_scaled(state, blur.content_mask);
    hash_corners_scaled(state, blur.corner_radii);
    hash_scaled_pixels(state, blur.radius);
    hash_f32(state, blur.saturation);
    hash_f32(state, blur.opacity);
}

fn hash_primitive_without_order(state: &mut impl Hasher, primitive: &Primitive) {
    match primitive {
        Primitive::Shadow(item) => {
            0u8.hash(state);
            hash_scaled_pixels(state, item.blur_radius);
            hash_bounds_scaled(state, item.bounds);
            hash_corners_scaled(state, item.corner_radii);
            hash_content_mask_scaled(state, item.content_mask);
            hash_hsla(state, item.color);
            hash_bounds_scaled(state, item.element_bounds);
            hash_corners_scaled(state, item.element_corner_radii);
            item.inset.hash(state);
            item.clip_interior.hash(state);
        }
        Primitive::Quad(item) => {
            1u8.hash(state);
            (item.border_style as u32).hash(state);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
            hash_background(state, item.background);
            hash_hsla(state, item.border_color);
            hash_corners_scaled(state, item.corner_radii);
            hash_edges_scaled(state, item.border_widths);
        }
        Primitive::Path(item) => {
            2u8.hash(state);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
            hash_background(state, item.color);
            hash_point_scaled(state, item.start);
            hash_point_scaled(state, item.current);
            item.contour_count.hash(state);
            item.vertices.len().hash(state);
            for vertex in &item.vertices {
                hash_point_scaled(state, vertex.xy_position);
                hash_f32(state, vertex.st_position.x);
                hash_f32(state, vertex.st_position.y);
                hash_content_mask_scaled(state, vertex.content_mask);
            }
        }
        Primitive::Underline(item) => {
            3u8.hash(state);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
            hash_hsla(state, item.color);
            hash_scaled_pixels(state, item.thickness);
            item.wavy.0.hash(state);
        }
        Primitive::MonochromeSprite(item) => {
            4u8.hash(state);
            hash_atlas_tile(state, item.tile);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
            hash_hsla(state, item.color);
            hash_transform(state, item.transformation);
        }
        Primitive::SubpixelSprite(item) => {
            5u8.hash(state);
            hash_atlas_tile(state, item.tile);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
            hash_hsla(state, item.color);
            hash_transform(state, item.transformation);
        }
        Primitive::PolychromeSprite(item) => {
            6u8.hash(state);
            item.nearest_neighbor.hash(state);
            hash_atlas_tile(state, item.tile);
            item.grayscale.0.hash(state);
            hash_f32(state, item.opacity);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
            hash_corners_scaled(state, item.corner_radii);
        }
        Primitive::Surface(item) => {
            7u8.hash(state);
            hash_bounds_scaled(state, item.bounds);
            hash_content_mask_scaled(state, item.content_mask);
        }
    }
}

fn hash_paint_operation_without_order(state: &mut impl Hasher, operation: &PaintOperation) {
    match operation {
        PaintOperation::Primitive(primitive) => {
            0u8.hash(state);
            hash_primitive_without_order(state, primitive);
        }
        PaintOperation::BackdropBlur(blur) => {
            1u8.hash(state);
            hash_backdrop_blur_without_order(state, blur);
        }
        PaintOperation::StartLayer(bounds) => {
            2u8.hash(state);
            hash_bounds_scaled(state, *bounds);
        }
        PaintOperation::EndLayer => {
            3u8.hash(state);
        }
        PaintOperation::BeginPartial { bounds, scroll } => {
            4u8.hash(state);
            hash_bounds_scaled(state, *bounds);
            scroll.is_some().hash(state);
            if let Some(scroll) = scroll {
                hash_scaled_pixels(state, *scroll);
            }
        }
        PaintOperation::EndPartial => {
            5u8.hash(state);
        }
        PaintOperation::CachedSegment { chunk, segment, .. } => {
            for inner in &chunk.segments[*segment].ops {
                hash_paint_operation_without_order(state, inner);
            }
        }
    }
}

fn is_opaque_region_ops(region: Bounds<ScaledPixels>, ops: &[PaintOperation]) -> bool {
    let first = ops.iter().find_map(|op| match op {
        PaintOperation::Primitive(p) => Some(p),
        PaintOperation::CachedSegment { chunk, segment, .. } => {
            chunk.segments[*segment].ops.iter().find_map(|inner| match inner {
                PaintOperation::Primitive(p) => Some(p),
                _ => None,
            })
        }
        _ => None,
    });
    first.is_some_and(|p| {
        matches!(p, Primitive::Quad(quad)
            if quad.bounds.intersect(&region) == region
                && quad.content_mask.bounds.intersect(&region) == region
                && quad.background.as_solid().is_some_and(|color| color.is_opaque())
                && quad.corner_radii == Corners::default()
                && quad.border_widths == Edges::default())
    })
}

fn region_clip_safe(region: &PartialRegion, paint_operations: &[PaintOperation]) -> bool {
    let Some(end) = region.end else {
        return false;
    };
    !paint_operations[region.start + 1..end]
        .iter()
        .any(|operation| match operation {
            PaintOperation::Primitive(primitive) => {
                let clip = primitive.content_mask().bounds;
                clip.intersect(&region.bounds) != clip
            }
            PaintOperation::CachedSegment { chunk, segment, .. } => {
                let clip = chunk.segments[*segment].clip_union;
                !clip.is_empty() && clip.intersect(&region.bounds) != clip
            }
            PaintOperation::BackdropBlur(_) => true,
            _ => false,
        })
}

enum SegmentKeep {
    Keep,
    Skip,
    Expand,
}

fn match_op_against_outside(
    op: &PaintOperation,
    outside: &[PaintOperation],
    out_cursor: &mut usize,
) -> bool {
    match op {
        PaintOperation::CachedSegment { chunk, segment, .. } => {
            let Some(expected) = outside.get(*out_cursor) else {
                return false;
            };
            if matches!(expected, PaintOperation::CachedSegment { .. }) {
                if !op.eq_without_order(expected) {
                    return false;
                }
                *out_cursor += 1;
                true
            } else {
                for inner in &chunk.segments[*segment].ops {
                    let Some(expected) = outside.get(*out_cursor) else {
                        return false;
                    };
                    if !inner.eq_without_order(expected) {
                        return false;
                    }
                    *out_cursor += 1;
                }
                true
            }
        }
        _ => {
            let Some(expected) = outside.get(*out_cursor) else {
                return false;
            };
            if !op.eq_without_order(expected) {
                return false;
            }
            *out_cursor += 1;
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn match_outside_ops(
    paint_operations: &[PaintOperation],
    cached_spans: &[CachedSpan],
    excluded_ranges: &[Range<usize>],
    max_idx: usize,
    keep: &impl Fn(&PaintOperation, usize) -> bool,
    keep_seg: &impl Fn(&CachedSceneChunk, usize, DrawOrder, usize) -> SegmentKeep,
    span_safe: &impl Fn(&CachedSpan, usize, usize) -> bool,
    prev: &PartialFrame,
    new_spans: &mut smallvec::SmallVec<[OutsideCachedSpan; 16]>,
) -> bool {
    new_spans.clear();
    let mut scene_idx = 0;
    let mut excl_idx = 0;
    let mut curr_span_idx = 0;
    let mut prev_span_idx = 0;
    let mut out_cursor = 0;

    while scene_idx < max_idx {
        if excl_idx < excluded_ranges.len() && scene_idx == excluded_ranges[excl_idx].start {
            scene_idx = excluded_ranges[excl_idx].end;
            excl_idx += 1;
            continue;
        }
        let seg_end = excluded_ranges
            .get(excl_idx)
            .map_or(max_idx, |r| r.start.min(max_idx));
        while curr_span_idx < cached_spans.len()
            && cached_spans[curr_span_idx].range.end <= scene_idx
        {
            curr_span_idx += 1;
        }
        if let Some(span) = cached_spans.get(curr_span_idx)
            && span.range.start <= scene_idx
        {
            let hi = span.range.end.min(seg_end);
            if span_safe(span, scene_idx, hi) {
                let (rel_logical_start, logical_len) = if span.range.len() == span.logical_len {
                    (scene_idx - span.range.start, hi - scene_idx)
                } else {
                    (
                        paint_operations[span.range.start..scene_idx]
                            .iter()
                            .map(op_logical_len)
                            .sum(),
                        paint_operations[scene_idx..hi]
                            .iter()
                            .map(op_logical_len)
                            .sum(),
                    )
                };
                while prev_span_idx < prev.outside_cached_spans.len()
                    && prev.outside_cached_spans[prev_span_idx].outside_range.end <= out_cursor
                {
                    prev_span_idx += 1;
                }
                if let Some(prev_span) = prev.outside_cached_spans.get(prev_span_idx)
                    && prev_span.outside_range.start <= out_cursor
                    && prev_span.content_id == span.content_id
                {
                    if prev_span.outside_range.start == out_cursor
                        && prev_span.rel_logical_start == rel_logical_start
                        && prev_span.logical_len == logical_len
                    {
                        let range_len = prev_span.outside_range.len();
                        new_spans.push(OutsideCachedSpan {
                            outside_range: out_cursor..out_cursor + range_len,
                            content_id: span.content_id,
                            rel_logical_start,
                            logical_len,
                        });
                        out_cursor += range_len;
                        scene_idx = hi;
                        continue;
                    }
                    if prev_span.outside_range.len() == prev_span.logical_len {
                        let prev_offset = out_cursor - prev_span.outside_range.start;
                        let prev_remaining = prev_span.outside_range.end - out_cursor;
                        if prev_span.rel_logical_start + prev_offset == rel_logical_start
                            && prev_remaining >= logical_len
                        {
                            new_spans.push(OutsideCachedSpan {
                                outside_range: out_cursor..out_cursor + logical_len,
                                content_id: span.content_id,
                                rel_logical_start,
                                logical_len,
                            });
                            out_cursor += logical_len;
                            scene_idx = hi;
                            continue;
                        }
                    }
                }
                // Content ID didn't match previous frame: compare ops one by one,
                // still recording this span if everything matches so the next frame hits O(1).
                let span_out_start = out_cursor;
                for op in &paint_operations[scene_idx..hi] {
                    if !match_op_against_outside(op, &prev.outside, &mut out_cursor) {
                        return false;
                    }
                }
                new_spans.push(OutsideCachedSpan {
                    outside_range: span_out_start..out_cursor,
                    content_id: span.content_id,
                    rel_logical_start,
                    logical_len,
                });
                scene_idx = hi;
                continue;
            }
        }
        let op = &paint_operations[scene_idx];
        match op {
            PaintOperation::CachedSegment {
                chunk,
                segment,
                order_shift,
            } => match keep_seg(chunk, *segment, *order_shift, scene_idx) {
                SegmentKeep::Keep => {
                    if !match_op_against_outside(op, &prev.outside, &mut out_cursor) {
                        return false;
                    }
                }
                SegmentKeep::Skip => {}
                SegmentKeep::Expand => {
                    for inner in &chunk.segments[*segment].ops {
                        let mut shifted = inner.clone();
                        if let PaintOperation::Primitive(p) = &mut shifted {
                            shift_primitive_order_add(p, *order_shift);
                        }
                        if keep(&shifted, scene_idx)
                            && !match_op_against_outside(inner, &prev.outside, &mut out_cursor)
                        {
                            return false;
                        }
                    }
                }
            },
            _ => {
                if keep(op, scene_idx)
                    && !match_op_against_outside(op, &prev.outside, &mut out_cursor)
                {
                    return false;
                }
            }
        }
        scene_idx += 1;
    }
    out_cursor == prev.outside.len()
}

#[allow(clippy::too_many_arguments)]
fn fill_outside_ops(
    paint_operations: &[PaintOperation],
    cached_spans: &[CachedSpan],
    excluded_ranges: &[Range<usize>],
    max_idx: usize,
    keep: &impl Fn(&PaintOperation, usize) -> bool,
    keep_seg: &impl Fn(&CachedSceneChunk, usize, DrawOrder, usize) -> SegmentKeep,
    span_safe: &impl Fn(&CachedSpan, usize, usize) -> bool,
    outside: &mut Vec<PaintOperation>,
    outside_cached_spans: &mut Vec<OutsideCachedSpan>,
) {
    outside.clear();
    outside_cached_spans.clear();
    let mut scene_idx = 0;
    let mut excl_idx = 0;
    let mut curr_span_idx = 0;
    while scene_idx < max_idx {
        if excl_idx < excluded_ranges.len() && scene_idx == excluded_ranges[excl_idx].start {
            scene_idx = excluded_ranges[excl_idx].end;
            excl_idx += 1;
            continue;
        }
        let seg_end = excluded_ranges
            .get(excl_idx)
            .map_or(max_idx, |r| r.start.min(max_idx));
        while curr_span_idx < cached_spans.len()
            && cached_spans[curr_span_idx].range.end <= scene_idx
        {
            curr_span_idx += 1;
        }
        if let Some(span) = cached_spans.get(curr_span_idx)
            && span.range.start <= scene_idx
        {
            let hi = span.range.end.min(seg_end);
            if span_safe(span, scene_idx, hi) {
                let (rel_logical_start, logical_len) = if span.range.len() == span.logical_len {
                    (scene_idx - span.range.start, hi - scene_idx)
                } else {
                    (
                        paint_operations[span.range.start..scene_idx]
                            .iter()
                            .map(op_logical_len)
                            .sum(),
                        paint_operations[scene_idx..hi]
                            .iter()
                            .map(op_logical_len)
                            .sum(),
                    )
                };
                let out_start = outside.len();
                outside.extend(
                    paint_operations[scene_idx..hi]
                        .iter()
                        .map(PaintOperation::without_order),
                );
                outside_cached_spans.push(OutsideCachedSpan {
                    outside_range: out_start..outside.len(),
                    content_id: span.content_id,
                    rel_logical_start,
                    logical_len,
                });
                scene_idx = hi;
                continue;
            }
        }
        let op = &paint_operations[scene_idx];
        match op {
            PaintOperation::CachedSegment {
                chunk,
                segment,
                order_shift,
            } => match keep_seg(chunk, *segment, *order_shift, scene_idx) {
                SegmentKeep::Keep => {
                    outside.push(op.without_order());
                }
                SegmentKeep::Skip => {}
                SegmentKeep::Expand => {
                    for inner in &chunk.segments[*segment].ops {
                        let mut shifted = inner.clone();
                        if let PaintOperation::Primitive(p) = &mut shifted {
                            shift_primitive_order_add(p, *order_shift);
                        }
                        if keep(&shifted, scene_idx) {
                            outside.push(inner.without_order());
                        }
                    }
                }
            },
            _ => {
                if keep(op, scene_idx) {
                    outside.push(op.without_order());
                }
            }
        }
        scene_idx += 1;
    }
}

fn region_fingerprint(region: &PartialRegion, operations: &[PaintOperation]) -> u64 {
    let mut hasher = FxHasher::default();
    hash_bounds_scaled(&mut hasher, region.bounds);
    region.scroll.is_some().hash(&mut hasher);
    if let Some(scroll) = region.scroll {
        hash_scaled_pixels(&mut hasher, scroll);
    }
    let logical_len: usize = operations.iter().map(op_logical_len).sum();
    logical_len.hash(&mut hasher);
    for operation in operations {
        hash_paint_operation_without_order(&mut hasher, operation);
    }
    hasher.finish()
}

impl PaintOperation {
    fn without_order(&self) -> Self {
        let mut operation = self.clone();
        match &mut operation {
            Self::Primitive(primitive) => match primitive {
                Primitive::Shadow(item) => item.order = 0,
                Primitive::Quad(item) => item.order = 0,
                Primitive::Path(item) => {
                    item.order = 0;
                    item.id = PathId(0);
                }
                Primitive::Underline(item) => item.order = 0,
                Primitive::MonochromeSprite(item) => item.order = 0,
                Primitive::SubpixelSprite(item) => item.order = 0,
                Primitive::PolychromeSprite(item) => item.order = 0,
                Primitive::Surface(_) => unreachable!("surface frames cannot be reused"),
            },
            Self::BackdropBlur(blur) => blur.order = 0,
            Self::CachedSegment { order_shift, .. } => *order_shift = 0,
            _ => {}
        }
        operation
    }

    fn eq_without_order(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Primitive(left), Self::Primitive(right)) => left.eq_without_order(right),
            (Self::BackdropBlur(left), Self::BackdropBlur(right)) => {
                left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.corner_radii == right.corner_radii
                    && left.radius == right.radius
                    && left.saturation == right.saturation
                    && left.opacity == right.opacity
            }
            (Self::StartLayer(left), Self::StartLayer(right)) => left == right,
            (Self::EndLayer, Self::EndLayer) => true,
            (
                Self::BeginPartial {
                    bounds: left_bounds,
                    scroll: left_scroll,
                },
                Self::BeginPartial {
                    bounds: right_bounds,
                    scroll: right_scroll,
                },
            ) => left_bounds == right_bounds && left_scroll == right_scroll,
            (Self::EndPartial, Self::EndPartial) => true,
            (
                Self::CachedSegment {
                    chunk: left_chunk,
                    segment: left_seg,
                    ..
                },
                Self::CachedSegment {
                    chunk: right_chunk,
                    segment: right_seg,
                    ..
                },
            ) => {
                if Arc::ptr_eq(left_chunk, right_chunk) && left_seg == right_seg {
                    return true;
                }
                let lops = &left_chunk.segments[*left_seg].ops;
                let rops = &right_chunk.segments[*right_seg].ops;
                lops.len() == rops.len()
                    && lops
                        .iter()
                        .zip(rops)
                        .all(|(l, r)| l.eq_without_order(r))
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
#[expect(missing_docs)]
pub enum Primitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(Path<ScaledPixels>),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
}

impl Primitive {
    fn eq_without_order(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shadow(left), Self::Shadow(right)) => {
                left.blur_radius == right.blur_radius
                    && left.bounds == right.bounds
                    && left.corner_radii == right.corner_radii
                    && left.content_mask == right.content_mask
                    && left.color == right.color
                    && left.element_bounds == right.element_bounds
                    && left.element_corner_radii == right.element_corner_radii
                    && left.inset == right.inset
                    && left.clip_interior == right.clip_interior
            }
            (Self::Quad(left), Self::Quad(right)) => {
                left.border_style == right.border_style
                    && left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.background == right.background
                    && left.border_color == right.border_color
                    && left.corner_radii == right.corner_radii
                    && left.border_widths == right.border_widths
            }
            (Self::Path(left), Self::Path(right)) => {
                left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.color == right.color
                    && left.start == right.start
                    && left.current == right.current
                    && left.contour_count == right.contour_count
                    && left.vertices == right.vertices
            }
            (Self::Underline(left), Self::Underline(right)) => {
                left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.color == right.color
                    && left.thickness == right.thickness
                    && left.wavy == right.wavy
            }
            (Self::MonochromeSprite(left), Self::MonochromeSprite(right)) => {
                left.tile == right.tile
                    && left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.color == right.color
                    && left.transformation == right.transformation
            }
            (Self::SubpixelSprite(left), Self::SubpixelSprite(right)) => {
                left.tile == right.tile
                    && left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.color == right.color
                    && left.transformation == right.transformation
            }
            (Self::PolychromeSprite(left), Self::PolychromeSprite(right)) => {
                left.nearest_neighbor == right.nearest_neighbor
                    && left.tile == right.tile
                    && left.grayscale == right.grayscale
                    && left.opacity == right.opacity
                    && left.bounds == right.bounds
                    && left.content_mask == right.content_mask
                    && left.corner_radii == right.corner_radii
            }
            _ => false,
        }
    }
}

impl PartialEq for Primitive {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shadow(a), Self::Shadow(b)) => a == b,
            (Self::Quad(a), Self::Quad(b)) => a == b,
            (Self::Path(a), Self::Path(b)) => a == b,
            (Self::Underline(a), Self::Underline(b)) => a == b,
            (Self::MonochromeSprite(a), Self::MonochromeSprite(b)) => a == b,
            (Self::SubpixelSprite(a), Self::SubpixelSprite(b)) => a == b,
            (Self::PolychromeSprite(a), Self::PolychromeSprite(b)) => a == b,
            _ => false,
        }
    }
}

#[expect(missing_docs)]
impl Primitive {
    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::SubpixelSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
        }
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
        }
    }
}

impl Primitive {
    #[doc(hidden)]
    pub fn scroll_tile(&self) -> Option<AtlasTile> {
        match self {
            Self::MonochromeSprite(item) => Some(item.tile),
            Self::SubpixelSprite(item) => Some(item.tile),
            Self::PolychromeSprite(item) => Some(item.tile),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn scroll_bounds(&self, dy: ScaledPixels) -> Bounds<ScaledPixels> {
        let mut bounds = *self.bounds();
        match self {
            Self::Shadow(shadow) => bounds = bounds.dilate(ScaledPixels(shadow.blur_radius.0 * 3.)),
            Self::MonochromeSprite(sprite)
                if sprite.transformation != TransformationMatrix::unit() =>
            {
                bounds = self.content_mask().bounds
            }
            Self::SubpixelSprite(sprite)
                if sprite.transformation != TransformationMatrix::unit() =>
            {
                bounds = self.content_mask().bounds
            }
            _ => {}
        }
        bounds = bounds.intersect(&self.content_mask().bounds);
        bounds.origin.y += dy;
        bounds
    }

    #[doc(hidden)]
    pub fn same_scrolled_paint(
        &self,
        other: &Self,
        dy: ScaledPixels,
        tile: Bounds<ScaledPixels>,
    ) -> bool {
        macro_rules! compare {
            ($a:expr, $b:expr) => {{
                let (mut a, mut b) = (*$a, *$b);
                a.order = 0;
                b.order = 0;
                a.bounds.origin.y += dy;
                a.content_mask.bounds.origin.y += dy;
                a.content_mask.bounds = a.content_mask.bounds.intersect(&tile);
                b.content_mask.bounds = b.content_mask.bounds.intersect(&tile);
                a == b
            }};
        }
        match (self, other) {
            (Self::Quad(a), Self::Quad(b)) => {
                // A solid rectangle may extend beyond the reusable pixels.
                if a.corner_radii == Corners::default()
                    && b.corner_radii == Corners::default()
                    && a.border_widths == Edges::default()
                    && b.border_widths == Edges::default()
                    && a.background.as_solid().is_some()
                    && a.background == b.background
                {
                    self.scroll_bounds(dy).intersect(&tile)
                        == other.scroll_bounds(ScaledPixels(0.)).intersect(&tile)
                } else {
                    compare!(a, b)
                }
            }
            (Self::Path(a), Self::Path(b))
                if a.color.as_solid().is_some() && a.color == b.color =>
            {
                // 矢量路径离屏栅格化。裁剪边界和三角形一起平移时，
                // 整数设备像素位移保留相同的采样位置。
                let mut clip = a.clipped_bounds();
                clip.origin.y += dy;
                clip == b.clipped_bounds()
                    && a.vertices.len() == b.vertices.len()
                    && a.vertices.iter().zip(&b.vertices).all(|(a, b)| {
                        a.xy_position.x == b.xy_position.x
                            && a.xy_position.y + dy == b.xy_position.y
                            && a.st_position == b.st_position
                    })
            }
            (Self::Underline(a), Self::Underline(b))
                if a.wavy == false.into() && b.wavy == false.into() =>
            {
                compare!(a, b)
            }
            (Self::MonochromeSprite(a), Self::MonochromeSprite(b))
                if a.transformation == TransformationMatrix::unit()
                    && b.transformation == TransformationMatrix::unit() =>
            {
                compare!(a, b)
            }
            (Self::SubpixelSprite(a), Self::SubpixelSprite(b))
                if a.transformation == TransformationMatrix::unit()
                    && b.transformation == TransformationMatrix::unit() =>
            {
                compare!(a, b)
            }
            (Self::PolychromeSprite(a), Self::PolychromeSprite(b)) => compare!(a, b),
            _ => false,
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, Path<ScaledPixels>>>,
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    subpixel_sprites_start: usize,
    subpixel_sprites_iter: Peekable<slice::Iter<'a, SubpixelSprite>>,
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_before(u32::MAX)
    }
}

impl BatchIterator<'_> {
    fn next_before(&mut self, before: DrawOrder) -> Option<PrimitiveBatch> {
        let mut orders_and_kinds = [
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (self.paths_iter.peek().map(|q| q.order), PrimitiveKind::Path),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.subpixel_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::SubpixelSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
        ];
        orders_and_kinds.sort_by_key(|(order, kind)| (order.unwrap_or(u32::MAX), *kind));

        let first = orders_and_kinds[0];
        let second = orders_and_kinds[1];
        let first_order = first.0?;
        if first_order >= before {
            return None;
        }
        let batch_kind = first.1;
        let max_order_and_kind =
            (second.0.unwrap_or(u32::MAX), second.1).min((before, PrimitiveKind::Shadow));

        match batch_kind {
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(shadows_start..shadows_end))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(quads_start..quads_end))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(paths_start..paths_end))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(underlines_start..underlines_end))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::SubpixelSprite => {
                let texture_id = self.subpixel_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.subpixel_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.subpixel_sprites_iter.next();
                while self
                    .subpixel_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.subpixel_sprites_start = sprites_end;
                Some(PrimitiveBatch::SubpixelSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(surfaces_start..surfaces_end))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[allow(missing_docs)]
#[derive(Clone)]
pub enum PrimitiveBatch {
    Shadows(Range<usize>),
    Quads(Range<usize>),
    Paths(Range<usize>),
    Underlines(Range<usize>),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    SubpixelSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    Surfaces(Range<usize>),
}

impl PrimitiveBatch {
    #[expect(missing_docs)]
    pub fn label(&self) -> String {
        match self {
            Self::Shadows(range) => format!("shadows ({})", range.len()),
            Self::Quads(range) => format!("quads ({})", range.len()),
            Self::Paths(range) => format!("paths ({})", range.len()),
            Self::Underlines(range) => format!("underlines ({})", range.len()),
            Self::MonochromeSprites { texture_id, range } => {
                format!(
                    "monochrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::SubpixelSprites { texture_id, range } => {
                format!(
                    "subpixel sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::PolychromeSprites { texture_id, range } => {
                format!(
                    "polychrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::Surfaces(range) => format!("surfaces ({})", range.len()),
        }
    }
}

#[derive(Default, PartialEq)]
#[doc(hidden)]
pub struct BackdropInput {
    primitives: Vec<BackdropPrimitive>,
    effects: Vec<BackdropBlur>,
}

impl BackdropInput {
    #[doc(hidden)]
    pub fn atlas_tiles(&self) -> impl Iterator<Item = AtlasTile> + '_ {
        self.primitives
            .iter()
            .filter_map(|primitive| match primitive {
                BackdropPrimitive::MonochromeSprite(item) => Some(item.tile),
                BackdropPrimitive::SubpixelSprite(item) => Some(item.tile),
                BackdropPrimitive::PolychromeSprite(item) => Some(item.tile),
                _ => None,
            })
    }
}

#[derive(PartialEq)]
enum BackdropPrimitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(Path<ScaledPixels>),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
}

/// A rounded backdrop filter at a particular point in the scene's paint order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropBlur {
    /// Draw order assigned by the scene.
    pub order: DrawOrder,
    /// Rounded destination rectangle in device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip applied at the paint call.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Corner radii of the uncut rectangle.
    pub corner_radii: Corners<ScaledPixels>,
    /// Gaussian standard deviation in device pixels.
    pub radius: ScaledPixels,
    /// Saturation multiplier for the filtered pixels.
    pub saturation: f32,
    /// Amount of filtered backdrop to mix with the original.
    pub opacity: f32,
}

impl BackdropBlur {
    /// Downsample broad filters while keeping the working Gaussian between
    /// three and eight pixels wide. Narrow filters retain full resolution.
    #[doc(hidden)]
    pub fn kernel(self) -> BackdropKernel {
        let sigma = self.radius.0.clamp(0.25, 64.);
        let scale = self.kernel_scale();
        let scale_f = scale as f32;
        let variance = (scale_f * scale_f - 1.) / 12.;
        let sigma = ((sigma * sigma - variance).sqrt() / scale_f).max(0.25);
        let pairs = (sigma * 1.5).ceil() as usize;
        let mut taps = [[0.; 4]; 16];
        let gaussian = |x: f32| (-0.5 * (x / sigma).powi(2)).exp();
        let mut total = 1.;
        for (i, tap) in taps.iter_mut().take(pairs).enumerate() {
            let first = (2 * i + 1) as f32;
            let a = gaussian(first);
            let b = gaussian(first + 1.);
            let weight = a + b;
            if weight > 0. {
                *tap = [first + b / weight, weight, 0., 0.];
            }
            total += 2. * weight;
        }
        for tap in &mut taps[..pairs] {
            tap[1] /= total;
        }
        BackdropKernel {
            scale,
            pairs: pairs as u32,
            center: 1. / total,
            taps,
        }
    }

    #[doc(hidden)]
    pub fn kernel_scale(self) -> u32 {
        let sigma = self.radius.0;
        if sigma >= 32. {
            8
        } else if sigma >= 16. {
            4
        } else if sigma >= 8. {
            2
        } else {
            1
        }
    }

    #[doc(hidden)]
    pub fn sampling_margin(self) -> u32 {
        (3. * self.radius.0.clamp(0.25, 64.)).ceil() as u32 + 24
    }
}

#[doc(hidden)]
pub struct BackdropKernel {
    pub scale: u32,
    pub pairs: u32,
    pub center: f32,
    pub taps: [[f32; 4]; 16],
}

/// A run of draw commands, or a backdrop filter sampling the preceding runs.
#[derive(Clone)]
pub enum SceneBatch {
    /// A batch of regular primitives.
    Draw(PrimitiveBatch),
    /// A single read of the preceding scene color.
    Backdrop(BackdropBlur),
    /// Capture the composed color before a partial update region.
    Capture,
    /// 正文滚动区域结束，接下来绘制窗口浮层。
    Overlay,
}

#[derive(Default, Debug, Copy, Clone, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Underline {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: PaddedBool32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub element_bounds: Bounds<ScaledPixels>,
    pub element_corner_radii: Corners<ScaledPixels>,
    /// 0 = drop shadow (rendered outside the element), 1 = inset shadow (rendered inside).
    pub inset: u32,
    /// Clip the drop shadow to the exterior of its element.
    pub clip_interior: u32,
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// The style of a border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

/// A data type representing a 2 dimensional transformation that can be applied to an element.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct TransformationMatrix {
    /// 2x2 matrix containing rotation and scale,
    /// stored row-major
    pub rotation_scale: [[f32; 2]; 2],
    /// translation vector
    pub translation: [f32; 2],
}

impl Eq for TransformationMatrix {}

impl TransformationMatrix {
    /// The unit matrix, has no effect.
    pub fn unit() -> Self {
        Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [0.0, 0.0],
        }
    }

    /// Move the origin by a given point
    pub fn translate(self, point: Point<ScaledPixels>) -> Self {
        self.compose(Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [point.x.0, point.y.0],
        })
    }

    /// Clockwise rotation in radians around the origin
    pub fn rotate(self, angle: Radians) -> Self {
        self.compose(Self {
            rotation_scale: [
                [angle.0.cos(), -angle.0.sin()],
                [angle.0.sin(), angle.0.cos()],
            ],
            translation: [0.0, 0.0],
        })
    }

    /// Scale around the origin
    pub fn scale(self, size: Size<f32>) -> Self {
        self.compose(Self {
            rotation_scale: [[size.width, 0.0], [0.0, size.height]],
            translation: [0.0, 0.0],
        })
    }

    /// Perform matrix multiplication with another transformation
    /// to produce a new transformation that is the result of
    /// applying both transformations: first, `other`, then `self`.
    #[inline]
    pub fn compose(self, other: TransformationMatrix) -> TransformationMatrix {
        if other == Self::unit() {
            return self;
        }
        // Perform matrix multiplication
        TransformationMatrix {
            rotation_scale: [
                [
                    self.rotation_scale[0][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][0],
                    self.rotation_scale[0][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][1],
                ],
                [
                    self.rotation_scale[1][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][0],
                    self.rotation_scale[1][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][1],
                ],
            ],
            translation: [
                self.translation[0]
                    + self.rotation_scale[0][0] * other.translation[0]
                    + self.rotation_scale[0][1] * other.translation[1],
                self.translation[1]
                    + self.rotation_scale[1][0] * other.translation[0]
                    + self.rotation_scale[1][1] * other.translation[1],
            ],
        }
    }

    /// Apply transformation to a point, mainly useful for debugging
    pub fn apply(&self, point: Point<Pixels>) -> Point<Pixels> {
        let input = [point.x.0, point.y.0];
        let mut output = self.translation;
        for (i, output_cell) in output.iter_mut().enumerate() {
            for (k, input_cell) in input.iter().enumerate() {
                *output_cell += self.rotation_scale[i][k] * *input_cell;
            }
        }
        Point::new(output[0].into(), output[1].into())
    }
}

impl Default for TransformationMatrix {
    fn default() -> Self {
        Self::unit()
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct SubpixelSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

impl From<SubpixelSprite> for Primitive {
    fn from(sprite: SubpixelSprite) -> Self {
        Primitive::SubpixelSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub nearest_neighbor: u32,
    pub tile: AtlasTile,
    pub grayscale: PaddedBool32,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub image_buffer: objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[expect(missing_docs)]
pub struct PathId(pub usize);

/// A line made up of a series of vertices and control points.
#[derive(Clone, Debug, PartialEq)]
#[expect(missing_docs)]
pub struct Path<P: Clone + Debug + Default + PartialEq> {
    pub id: PathId,
    pub order: DrawOrder,
    pub bounds: Bounds<P>,
    pub content_mask: ContentMask<P>,
    pub vertices: Vec<PathVertex<P>>,
    pub color: Background,
    start: Point<P>,
    current: Point<P>,
    contour_count: usize,
}

impl Path<Pixels> {
    /// Create a new path with the given starting point.
    pub fn new(start: Point<Pixels>) -> Self {
        Self {
            id: PathId(0),
            order: DrawOrder::default(),
            vertices: Vec::new(),
            start,
            current: start,
            bounds: Bounds {
                origin: start,
                size: Default::default(),
            },
            content_mask: Default::default(),
            color: Default::default(),
            contour_count: 0,
        }
    }

    /// Scale this path by the given factor.
    pub fn scale(&self, factor: f32) -> Path<ScaledPixels> {
        Path {
            id: self.id,
            order: self.order,
            bounds: self.bounds.scale(factor),
            content_mask: self.content_mask.scale(factor),
            vertices: self
                .vertices
                .iter()
                .map(|vertex| vertex.scale(factor))
                .collect(),
            start: self.start.map(|start| start.scale(factor)),
            current: self.current.scale(factor),
            contour_count: self.contour_count,
            color: self.color,
        }
    }

    /// Move the start, current point to the given point.
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        self.start = to;
        self.current = to;
    }

    /// Draw a straight line from the current point to the given point.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }
        self.current = to;
    }

    /// Draw a curve from the current point to the given point, using the given control point.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }

        self.push_triangle(
            (self.current, ctrl, to),
            (point(0., 0.), point(0.5, 0.), point(1., 1.)),
        );
        self.current = to;
    }

    /// Push a triangle to the Path.
    pub fn push_triangle(
        &mut self,
        xy: (Point<Pixels>, Point<Pixels>, Point<Pixels>),
        st: (Point<f32>, Point<f32>, Point<f32>),
    ) {
        self.bounds = self
            .bounds
            .union(&Bounds {
                origin: xy.0,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.1,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.2,
                size: Default::default(),
            });

        self.vertices.push(PathVertex {
            xy_position: xy.0,
            st_position: st.0,
            content_mask: Default::default(),
        });
        self.vertices.push(PathVertex {
            xy_position: xy.1,
            st_position: st.1,
            content_mask: Default::default(),
        });
        self.vertices.push(PathVertex {
            xy_position: xy.2,
            st_position: st.2,
            content_mask: Default::default(),
        });
    }
}

impl<T> Path<T>
where
    T: Clone + Debug + Default + PartialEq + PartialOrd + Add<T, Output = T> + Sub<Output = T>,
{
    #[allow(unused)]
    #[expect(missing_docs)]
    pub fn clipped_bounds(&self) -> Bounds<T> {
        self.bounds.intersect(&self.content_mask.bounds)
    }
}

/// Pixel-aligned bounds of a path batch inside a render target.
#[doc(hidden)]
pub fn path_raster_bounds(
    paths: &[Path<ScaledPixels>],
    target: Size<ScaledPixels>,
) -> Option<Bounds<ScaledPixels>> {
    let bounds = paths
        .iter()
        .filter(|path| !path.vertices.is_empty())
        .map(Path::clipped_bounds)
        .filter(|bounds| !bounds.is_empty())
        .reduce(|left, right| left.union(&right))?;
    let left = bounds.left().0.floor().max(0.);
    let top = bounds.top().0.floor().max(0.);
    let right = bounds.right().0.ceil().min(target.width.0);
    let bottom = bounds.bottom().0.ceil().min(target.height.0);
    (right > left && bottom > top).then(|| {
        Bounds::new(
            point(ScaledPixels(left), ScaledPixels(top)),
            crate::size(ScaledPixels(right - left), ScaledPixels(bottom - top)),
        )
    })
}

impl From<Path<ScaledPixels>> for Primitive {
    fn from(path: Path<ScaledPixels>) -> Self {
        Primitive::Path(path)
    }
}

#[derive(Clone, Debug, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathVertex<P: Clone + Debug + Default + PartialEq> {
    pub xy_position: Point<P>,
    pub st_position: Point<f32>,
    pub content_mask: ContentMask<P>,
}

#[expect(missing_docs)]
impl PathVertex<Pixels> {
    pub fn scale(&self, factor: f32) -> PathVertex<ScaledPixels> {
        PathVertex {
            xy_position: self.xy_position.scale(factor),
            st_position: self.st_position,
            content_mask: self.content_mask.scale(factor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BorderStyle, Quad, Size, rgb, size};

    fn test_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(w), ScaledPixels(h)),
        )
    }

    fn solid_quad(bounds: Bounds<ScaledPixels>, hex: u32) -> Quad {
        let color: Hsla = rgb(hex).into();
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            border_color: color,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        }
    }

    #[test]
    fn cached_span_tracks_top_level_and_skips_chained_outside_comparisons() {
        let screen = test_bounds(0., 0., 400., 300.);
        let region = test_bounds(10., 40., 180., 220.);
        let make_scene = |offset: f32, chrome_id: u64, region_id: u64| {
            let mut scene = Scene::default();
            let s0 = scene.enter_cached_span();
            scene.insert_primitive(solid_quad(screen, 0x10141c));
            scene.insert_primitive(solid_quad(test_bounds(0., 0., 400., 30.), 0x202634));
            scene.exit_cached_span(s0, chrome_id);

            let s1 = scene.enter_cached_span();
            scene.begin_scroll_region(region, Some(ScaledPixels(offset)));
            scene.insert_primitive(solid_quad(region, 0x181c26));
            let mut row = solid_quad(test_bounds(20., 50. + offset, 120., 16.), 0x3b82f6);
            row.content_mask = ContentMask { bounds: region };
            scene.insert_primitive(row);
            scene.end_partial_region();
            scene.exit_cached_span(s1, region_id);
            scene.finish();
            scene
        };

        let mut prev = PartialFrame::default();
        let s1 = make_scene(0., 11, 21);
        assert!(s1.partial_frame_with_previous(None, &mut prev).is_some());
        assert_eq!(prev.outside_cached_spans.len(), 1);
        assert_eq!(prev.outside_cached_spans[0].content_id, 11);
        assert_eq!(prev.region_summaries[0].cached_span_id, 21);

        // Chained frames with identical chrome content_id reuse outside and region span metadata.
        let s2 = make_scene(0., 11, 21);
        let mut c2 = PartialFrame::default();
        assert!(
            s2.partial_frame_with_previous(Some(&prev), &mut c2)
                .is_some()
        );
        assert!(c2.outside_reused());
        assert_eq!(c2.outside_cached_spans[0].content_id, 11);
        assert_eq!(
            c2.region_summaries[0].fingerprint,
            prev.region_summaries[0].fingerprint
        );
        c2.restore_reused_outside(&mut prev);
        prev = c2;

        // Changing chrome content_id with identical ops still matches and updates content_id.
        let s3 = make_scene(0., 12, 22);
        let mut c3 = PartialFrame::default();
        assert!(
            s3.partial_frame_with_previous(Some(&prev), &mut c3)
                .is_some()
        );
        assert!(c3.outside_reused());
        assert_eq!(c3.outside_cached_spans[0].content_id, 12);
        assert_eq!(c3.region_summaries[0].cached_span_id, 22);
    }

    #[test]
    fn stationary_base_with_blur_uses_direct_overlay_only() {
        let screen = test_bounds(0., 0., 400., 300.);
        let region = test_bounds(10., 40., 200., 220.);
        let make_scene = |offset: f32, card_x: f32| {
            let mut scene = Scene::default();
            scene.insert_primitive(solid_quad(screen, 0x10141c));
            scene.begin_scroll_region(region, Some(ScaledPixels(offset)));
            scene.insert_primitive(solid_quad(region, 0x181c26));
            let mut row = solid_quad(test_bounds(20., 50. + offset, 120., 16.), 0x3b82f6);
            row.content_mask = ContentMask { bounds: region };
            scene.insert_primitive(row);
            scene.end_partial_region();
            // Scrollbar intersecting the scroll region after EndPartial.
            scene.insert_primitive(solid_quad(test_bounds(204., 60., 4., 40.), 0x94a3b8));
            let card = test_bounds(card_x, 50., 120., 80.);
            scene.insert_backdrop_blur(BackdropBlur {
                order: 0,
                bounds: card,
                content_mask: ContentMask { bounds: screen },
                corner_radii: Corners::default(),
                radius: ScaledPixels(10.),
                saturation: 1.1,
                opacity: 0.8,
            });
            scene.insert_primitive(solid_quad(card, 0xffffff));
            scene.finish();
            scene
        };

        // First frame (no previous): hits_scroll splits at region.end_order.
        let s1 = make_scene(0., 80.);
        let mut p1 = PartialFrame::default();
        let (_, _, o1) = s1.partial_frame_with_previous(None, &mut p1).unwrap();
        let blur_order = s1.backdrop_blurs[0].order;
        assert!(o1.unwrap() < blur_order);
        assert!(!p1.overlay_only());

        // Stationary base with previous frame: upgrades to overlay_only at first blur order.
        let s2 = make_scene(0., 120.);
        let mut p2 = PartialFrame::default();
        let (_, _, o2) = s2.partial_frame_with_previous(Some(&p1), &mut p2).unwrap();
        assert_eq!(o2, Some(blur_order));
        assert!(p2.overlay_only());

        // Subsequent stationary drag reuses outside completely.
        let s3 = make_scene(0., 150.);
        let mut p3 = PartialFrame::default();
        let (_, _, o3) = s3.partial_frame_with_previous(Some(&p2), &mut p3).unwrap();
        assert_eq!(o3, Some(blur_order));
        assert!(p3.overlay_only());
        assert!(p3.outside_reused());

        // Actively scrolling base reverts to splitting at region.end_order.
        let s4 = make_scene(-16., 150.);
        let mut p4 = PartialFrame::default();
        let (_, _, o4) = s4.partial_frame_with_previous(Some(&p3), &mut p4).unwrap();
        assert!(o4.unwrap() < blur_order);
        assert!(!p4.overlay_only());
    }

    #[test]
    fn multi_region_concurrent_rejects_blur_and_tracks_extra_dirty_regions() {
        let screen = test_bounds(0., 0., 500., 300.);
        let left = test_bounds(10., 20., 200., 240.);
        let right = test_bounds(240., 20., 240., 240.);
        let make_scene = |lo: f32, ro: f32, with_blur: bool| {
            let mut scene = Scene::default();
            scene.insert_primitive(solid_quad(screen, 0x10141c));
            scene.begin_scroll_region(left, Some(ScaledPixels(lo)));
            scene.insert_primitive(solid_quad(left, 0x181c26));
            let mut lrow = solid_quad(test_bounds(20., 40. + lo, 120., 16.), 0x3b82f6);
            lrow.content_mask = ContentMask { bounds: left };
            scene.insert_primitive(lrow);
            scene.end_partial_region();

            scene.begin_scroll_region(right, Some(ScaledPixels(ro)));
            scene.insert_primitive(solid_quad(right, 0x141923));
            let mut rrow = solid_quad(test_bounds(250., 40. + ro, 120., 16.), 0x22c55e);
            rrow.content_mask = ContentMask { bounds: right };
            scene.insert_primitive(rrow);
            scene.end_partial_region();

            if with_blur {
                let card = test_bounds(100., 60., 180., 80.);
                scene.insert_backdrop_blur(BackdropBlur {
                    order: 0,
                    bounds: card,
                    content_mask: ContentMask { bounds: screen },
                    corner_radii: Corners::default(),
                    radius: ScaledPixels(8.),
                    saturation: 1.,
                    opacity: 0.8,
                });
            }
            scene.finish();
            scene
        };

        let mut prev = PartialFrame::default();
        assert!(
            make_scene(0., 0., false)
                .partial_frame_with_previous(None, &mut prev)
                .is_some()
        );

        let mut curr = PartialFrame::default();
        let (primary, _, overlay) = make_scene(-12., -20., false)
            .partial_frame_with_previous(Some(&prev), &mut curr)
            .expect("concurrent opaque updates should stay partial");
        assert_eq!(primary, left);
        assert!(overlay.is_none());
        assert!(curr.outside_reused());
        assert_eq!(curr.extra_dirty_regions(), &[right]);

        let mut blur_prev = PartialFrame::default();
        assert!(
            make_scene(0., 0., true)
                .partial_frame_with_previous(None, &mut blur_prev)
                .is_some()
        );
        let mut blur_curr = PartialFrame::default();
        assert!(
            make_scene(-12., -20., true)
                .partial_frame_with_previous(Some(&blur_prev), &mut blur_curr)
                .is_none(),
            "concurrent updates with backdrop blur must fall back to full repaint"
        );
        let _ = Size::<ScaledPixels>::default();
    }

    #[test]
    fn backdrop_blur_acts_as_global_draw_order_barrier_across_cached_chunks_and_layers() {
        let screen = test_bounds(0., 0., 500., 300.);
        let chunk_area = test_bounds(0., 260., 500., 40.);
        let blur_area = test_bounds(100., 40., 200., 160.);
        let after_outside = test_bounds(380., 20., 80., 40.);

        // Build a cached chunk disjoint from the blur region (like a status bar).
        let mut chunk_src = Scene::default();
        for i in 0..20 {
            chunk_src.insert_primitive(solid_quad(
                test_bounds(i as f32 * 20., 265., 16., 24.),
                0x334155,
            ));
        }
        let chunk = chunk_src
            .try_build_cached_chunk(0..chunk_src.len())
            .expect("chunk should build");
        assert!(chunk_area.intersect(&blur_area).is_empty());

        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(screen, 0x0f172a));
        scene.replay_cached_chunk(&chunk);
        let pre_blur_max = scene.quads.iter().map(|q| q.order).max().unwrap();

        scene.push_layer(test_bounds(0., 0., 500., 300.));
        scene.insert_backdrop_blur(BackdropBlur {
            order: 0,
            bounds: blur_area,
            content_mask: ContentMask { bounds: screen },
            corner_radii: Corners::default(),
            radius: ScaledPixels(12.),
            saturation: 1.,
            opacity: 0.7,
        });
        let blur_order = scene.backdrop_blurs[0].order;
        assert!(
            blur_order > pre_blur_max,
            "blur ({blur_order}) must order strictly after disjoint cached chunk ({pre_blur_max})"
        );

        // Primitive inside layer painted after blur must stay strictly after blur.
        scene.insert_primitive(solid_quad(after_outside, 0xef4444));
        let in_layer_after_order = scene.quads.last().unwrap().order;
        scene.pop_layer();

        // Primitive outside layer and outside blur bounds painted after blur must stay strictly after blur.
        scene.insert_primitive(solid_quad(after_outside, 0x22c55e));
        let after_order = scene.quads.last().unwrap().order;
        assert!(
            in_layer_after_order > blur_order,
            "layer primitive after blur ({in_layer_after_order}) must exceed blur ({blur_order})"
        );
        assert!(
            after_order > blur_order,
            "disjoint primitive after blur ({after_order}) must exceed blur ({blur_order})"
        );
    }

    #[test]
    fn partial_frame_splits_at_blur_with_non_scroll_base_and_overlay_only_with_overlay_partials() {
        let screen = test_bounds(0., 0., 500., 300.);
        let sidebar = test_bounds(0., 0., 120., 300.);
        let popup = test_bounds(100., 40., 300., 200.);
        let popup_pane = test_bounds(110., 80., 280., 140.);
        let make_blur = || BackdropBlur {
            order: 0,
            bounds: popup,
            content_mask: ContentMask { bounds: screen },
            corner_radii: Corners::default(),
            radius: ScaledPixels(12.),
            saturation: 1.,
            opacity: 0.7,
        };

        // Case 1: non-scroll partial_repaint sidebar before blur + overlay partial_repaint pane after blur.
        let make_sidebar_scene = |sidebar_color: u32, pane_color: u32| {
            let mut scene = Scene::default();
            scene.insert_primitive(solid_quad(screen, 0x0f172a));
            scene.begin_partial_region(sidebar);
            scene.insert_primitive(solid_quad(sidebar, sidebar_color));
            scene.end_partial_region();
            scene.insert_backdrop_blur(make_blur());
            scene.begin_partial_region(popup_pane);
            scene.insert_primitive(solid_quad(popup_pane, pane_color));
            scene.end_partial_region();
            scene.finish();
            scene
        };
        let mut prev = PartialFrame::default();
        let (_, _, o1) = make_sidebar_scene(0x1e293b, 0x3b82f6)
            .partial_frame_with_previous(None, &mut prev)
            .expect("sidebar + blur + overlay pane must stay partial");
        let blur_order = make_sidebar_scene(0x1e293b, 0x3b82f6).backdrop_blurs[0].order;
        assert_eq!(o1, Some(blur_order));
        assert!(!prev.overlay_only());

        // When only overlay pane changes, base stays stationary and upgrades to overlay_only.
        let mut curr = PartialFrame::default();
        let (_, _, o2) = make_sidebar_scene(0x1e293b, 0x22c55e)
            .partial_frame_with_previous(Some(&prev), &mut curr)
            .expect("overlay pane update must stay partial");
        assert_eq!(o2, Some(blur_order));
        assert!(curr.overlay_only());

        // Case 2: all partial_regions sit after the first blur -> overlay_only without leaking
        // overlay BeginPartial/EndPartial into `outside`.
        let make_overlay_only_scene = |with_pane: bool, pane_color: u32| {
            let mut scene = Scene::default();
            scene.insert_primitive(solid_quad(screen, 0x0f172a));
            scene.insert_backdrop_blur(make_blur());
            if with_pane {
                scene.begin_partial_region(popup_pane);
                scene.insert_primitive(solid_quad(popup_pane, pane_color));
                scene.end_partial_region();
            } else {
                scene.insert_primitive(solid_quad(popup_pane, pane_color));
            }
            scene.finish();
            scene
        };
        let mut p1 = PartialFrame::default();
        let (_, _, ov1) = make_overlay_only_scene(true, 0x3b82f6)
            .partial_frame_with_previous(None, &mut p1)
            .expect("overlay-only scene with overlay partial must succeed");
        assert!(ov1.is_some());
        assert!(p1.overlay_only());

        let mut p2 = PartialFrame::default();
        let (_, _, ov2) = make_overlay_only_scene(false, 0xef4444)
            .partial_frame_with_previous(Some(&p1), &mut p2)
            .expect("toggling overlay partial region must keep overlay_only");
        assert!(ov2.is_some());
        assert!(p2.overlay_only());
        assert!(
            p2.outside_reused(),
            "overlay BeginPartial/EndPartial must not leak into outside comparison"
        );
    }
}
