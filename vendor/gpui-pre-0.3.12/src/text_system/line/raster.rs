use std::collections::HashMap;

use image::{Pixel as _, RgbaImage};

use crate::{
    Bounds, DevicePixels, Hsla, IsZero, Pixels, Point, RenderGlyphParams, Result, Rgba, ShapedLine,
    Size, Window, black, point, px, underline_y_offset,
};

impl Window {
    /// Rasterize shaped text on a solid background at this window's device scale.
    ///
    /// The image uses grayscale glyph coverage so it can be viewed on displays with any
    /// subpixel arrangement. Line origins and line height are specified in logical pixels.
    #[doc(hidden)]
    pub fn rasterize_text<'a>(
        &self,
        dimensions: Size<DevicePixels>,
        background: Hsla,
        line_height: Pixels,
        lines: impl IntoIterator<Item = (Point<Pixels>, &'a ShapedLine)>,
    ) -> Result<RgbaImage> {
        let width = u32::try_from(dimensions.width.0)?;
        let height = u32::try_from(dimensions.height.0)?;
        let mut background = rgba(background);
        background[3] = 255;
        let mut image = RgbaImage::from_pixel(width, height, background);
        let mut glyphs = HashMap::new();
        let scale = self.scale_factor();
        for (origin, line) in lines {
            let baseline = (line_height - line.ascent - line.descent) / 2. + line.ascent;
            let mut end = 0;
            let mut decorations = Vec::with_capacity(line.decoration_runs.len());
            for decoration in &line.decoration_runs {
                let start = end;
                end += decoration.len as usize;
                decorations.push((end, decoration.color));
                if let Some(color) = decoration.background_color {
                    let x = origin.x + line.x_for_index(start);
                    let right = origin.x + line.x_for_index(end);
                    fill_rect(&mut image, scale, x, right, origin.y, line_height, color);
                }
            }

            for run in &line.runs {
                for glyph in &run.glyphs {
                    let index = decorations.partition_point(|&(end, _)| end <= glyph.index);
                    let color = decorations
                        .get(index)
                        .map_or_else(black, |&(_, color)| color);
                    let position = point(
                        origin.x + glyph.position.x,
                        origin.y + baseline + glyph.position.y,
                    );
                    let (position, params) = self.glyph_raster_params(
                        position,
                        run.font_id,
                        glyph.id,
                        line.font_size,
                        (!glyph.is_emoji).then_some(color),
                        false,
                    );
                    let (bounds, bitmap) = match glyphs.entry(params) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let params: &RenderGlyphParams = entry.key();
                            let bounds = self.text_system().raster_bounds(params)?;
                            let bitmap = if bounds.is_zero() {
                                Vec::new()
                            } else {
                                self.text_system().rasterize_glyph(params)?.1
                            };
                            entry.insert((bounds, bitmap))
                        }
                    };
                    draw_glyph(
                        &mut image,
                        point(position.x.0 as i32, position.y.0 as i32),
                        *bounds,
                        bitmap,
                        rgba(color),
                        glyph.is_emoji,
                    );
                }
            }

            let mut end = 0;
            for decoration in &line.decoration_runs {
                let start = end;
                end += decoration.len as usize;
                if decoration.underline.is_none() && decoration.strikethrough.is_none() {
                    continue;
                }
                let left = origin.x + line.x_for_index(start);
                let right = origin.x + line.x_for_index(end);
                if let Some(underline) = decoration.underline {
                    let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                    fill_rect(
                        &mut image,
                        scale,
                        left,
                        right,
                        y,
                        underline.thickness.max(px(1. / scale)),
                        underline.color.unwrap_or(decoration.color),
                    );
                }
                if let Some(strikethrough) = decoration.strikethrough {
                    let y = origin.y + ((line.ascent * 0.5) + baseline) * 0.5;
                    fill_rect(
                        &mut image,
                        scale,
                        left,
                        right,
                        y,
                        strikethrough.thickness.max(px(1. / scale)),
                        strikethrough.color.unwrap_or(decoration.color),
                    );
                }
            }
        }
        Ok(image)
    }
}

fn rgba(color: Hsla) -> image::Rgba<u8> {
    let color = Rgba::from(color);
    image::Rgba([color.r, color.g, color.b, color.a].map(|value| (value * 255.).round() as u8))
}

fn draw_glyph(
    image: &mut RgbaImage,
    position: Point<i32>,
    bounds: Bounds<DevicePixels>,
    bitmap: &[u8],
    color: image::Rgba<u8>,
    emoji: bool,
) {
    let width = bounds.size.width.0 as usize;
    if bitmap.is_empty() || width == 0 {
        return;
    }
    let stride = if emoji { 4 } else { 1 };
    let x = position.x + bounds.origin.x.0;
    let y = position.y + bounds.origin.y.0;
    for (row, bytes) in bitmap.chunks_exact(width * stride).enumerate() {
        let py = (y + row as i32) as u32;
        if py >= image.height() {
            continue;
        }
        for (column, sample) in bytes.chunks_exact(stride).enumerate() {
            let px = (x + column as i32) as u32;
            if px >= image.width() {
                continue;
            }
            let pixel = if emoji {
                image::Rgba([sample[2], sample[1], sample[0], sample[3]])
            } else {
                let alpha = (u16::from(sample[0]) * u16::from(color[3]) + 127) / 255;
                image::Rgba([color[0], color[1], color[2], alpha as u8])
            };
            if pixel[3] != 0 {
                image.get_pixel_mut(px, py).blend(&pixel);
            }
        }
    }
}

fn fill_rect(
    image: &mut RgbaImage,
    scale: f32,
    left: Pixels,
    right: Pixels,
    top: Pixels,
    height: Pixels,
    color: Hsla,
) {
    let color = rgba(color);
    let device = |position: Pixels| (f32::from(position) * scale).round() as u32;
    for y in device(top)..device(top + height).min(image.height()) {
        for x in device(left)..device(right).min(image.width()) {
            image.get_pixel_mut(x, y).blend(&color);
        }
    }
}
