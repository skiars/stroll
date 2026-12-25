use crate::{
    AssetSource, DevicePixels, Font, FontStyle, FontWeight, IsZero, Pixels, RenderImage, Result,
    Rgba, SharedString, Size, TextSystem, px, size, swap_rgba_pa_to_bgra,
};
use image::{ExtendedColorType, Frame, ImageEncoder as _, codecs::png::PngEncoder};
use resvg::tiny_skia::Pixmap;
use smallvec::SmallVec;
use std::{
    hash::Hash,
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use usvg::fontdb::{Database, Family, Query};

#[cfg(target_os = "macos")]
const EMOJI_FONT_FAMILIES: &[&str] = &["Apple Color Emoji", ".AppleColorEmojiUI"];

#[cfg(target_os = "windows")]
const EMOJI_FONT_FAMILIES: &[&str] = &["Segoe UI Emoji", "Segoe UI Symbol"];

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const EMOJI_FONT_FAMILIES: &[&str] = &[
    "Noto Color Emoji",
    "Emoji One",
    "Twitter Color Emoji",
    "JoyPixels",
];

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
)))]
const EMOJI_FONT_FAMILIES: &[&str] = &[];

fn is_emoji_presentation(c: char) -> bool {
    static EMOJI_PRESENTATION_REGEX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("\\p{Emoji_Presentation}").unwrap());
    let mut buf = [0u8; 4];
    EMOJI_PRESENTATION_REGEX.is_match(c.encode_utf8(&mut buf))
}

fn uses_han_fallback(ch: char) -> bool {
    static HAN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\A\p{scx=Han}\z").unwrap());
    HAN.is_match(ch.encode_utf8(&mut [0; 4]))
}

fn select_weight_matched_font(
    ch: char,
    used_fonts: &[usvg::fontdb::ID],
    db: &usvg::fontdb::Database,
) -> Option<usvg::fontdb::ID> {
    let requested = db.face(*used_fonts.first()?)?;
    db.faces()
        .find(|face| {
            face.weight == requested.weight
                && face.style == requested.style
                && face.stretch == requested.stretch
                && !used_fonts.contains(&face.id)
                && font_has_char(db, face.id, ch)
        })
        .map(|face| face.id)
}

fn font_has_char(db: &usvg::fontdb::Database, id: usvg::fontdb::ID, ch: char) -> bool {
    db.with_face_data(id, |font_data, face_index| {
        ttf_parser::Face::parse(font_data, face_index)
            .ok()
            .and_then(|face| face.glyph_index(ch))
            .is_some()
    })
    .unwrap_or(false)
}

fn select_emoji_font(
    ch: char,
    fonts: &[usvg::fontdb::ID],
    db: &usvg::fontdb::Database,
    families: &[&str],
) -> Option<usvg::fontdb::ID> {
    for family_name in families {
        let query = usvg::fontdb::Query {
            families: &[usvg::fontdb::Family::Name(family_name)],
            weight: usvg::fontdb::Weight(400),
            stretch: usvg::fontdb::Stretch::Normal,
            style: usvg::fontdb::Style::Normal,
        };

        let Some(id) = db.query(&query) else {
            continue;
        };

        if fonts.contains(&id) || !font_has_char(db, id, ch) {
            continue;
        }

        return Some(id);
    }

    None
}

/// When rendering SVGs, we render them at twice the size to get a higher-quality result.
pub const SMOOTH_SVG_SCALE_FACTOR: f32 = 2.;

#[derive(Clone, PartialEq, Hash, Eq)]
#[expect(missing_docs)]
pub struct RenderSvgParams {
    pub path: SharedString,
    pub size: Size<DevicePixels>,
}

#[derive(Clone)]
/// A struct holding everything necessary to render SVGs.
pub struct SvgRenderer {
    asset_source: Arc<dyn AssetSource>,
    font_db: Arc<OnceLock<Arc<Database>>>,
    usvg_options: Arc<usvg::Options<'static>>,
}

/// A parsed SVG document that can be rasterized at any scale.
///
/// Produced by [`SvgRenderer::parse_svg`] and rasterized by
/// [`SvgRenderer::render_parsed`]. Parsing resolves fonts and converts text
/// to paths, so callers that need to rasterize the same SVG at multiple
/// scales should retain this value to avoid re-paying the parse cost.
pub struct ParsedSvg {
    pub(crate) id: usize,
    tree: usvg::Tree,
}

impl ParsedSvg {
    fn new(tree: usvg::Tree) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            tree,
        }
    }

    /// The SVG's intrinsic logical size, independent of the display scale.
    pub fn size(&self) -> Size<Pixels> {
        let intrinsic = self.tree.size();
        size(px(intrinsic.width()), px(intrinsic.height()))
    }

    /// Whether this image contains text whose outlines depend on the font resolver.
    pub fn has_text(&self) -> bool {
        self.tree.has_text_nodes()
    }
}

/// The size in which to rasterize the SVG.
#[derive(Clone, Copy)]
pub enum SvgSize {
    /// A width in device pixels. The SVG retains its aspect ratio.
    Size(Size<DevicePixels>),
    /// An exact width and height in device pixels.
    ExactSize(Size<DevicePixels>),
    /// A logical scaling factor to apply to the size provided by the SVG.
    ScaleFactor(f32),
}

impl From<f32> for SvgSize {
    fn from(scale_factor: f32) -> Self {
        Self::ScaleFactor(scale_factor)
    }
}

impl SvgRenderer {
    /// Creates a new SVG renderer with the provided asset source.
    pub fn new(asset_source: Arc<dyn AssetSource>) -> Self {
        // Build the enriched font DB lazily on first SVG render rather than
        // eagerly at construction time. This avoids the expensive deep-clone
        // of the system font database for code paths that never render SVGs
        // (e.g. tests).
        let font_db = Arc::new(OnceLock::new());

        let default_font_resolver = usvg::FontResolver::default_font_selector();
        let font_resolver = Box::new({
            let asset_source = asset_source.clone();
            let font_db = font_db.clone();
            move |font: &usvg::Font, db: &mut Arc<usvg::fontdb::Database>| {
                initialize_font_db(db, &font_db, &*asset_source);
                if let Some(id) = default_font_resolver(font, db) {
                    return Some(id);
                }
                // fontdb doesn't recognize CSS system font keywords like "system-ui"
                // or "ui-sans-serif", so fall back to sans-serif before any face.
                let sans_query = usvg::fontdb::Query {
                    families: &[usvg::fontdb::Family::SansSerif],
                    ..Default::default()
                };
                db.query(&sans_query)
                    .or_else(|| db.faces().next().map(|f| f.id))
            }
        });
        let default_fallback_selection = usvg::FontResolver::default_fallback_selector();
        let fallback_selection = Box::new(
            move |ch: char, fonts: &[usvg::fontdb::ID], db: &mut Arc<usvg::fontdb::Database>| {
                if is_emoji_presentation(ch) {
                    if let Some(id) = select_emoji_font(ch, fonts, db.as_ref(), EMOJI_FONT_FAMILIES)
                    {
                        return Some(id);
                    }
                }

                // usvg's fallback can choose a heavier face solely because it appears first.
                if uses_han_fallback(ch)
                    && let Some(id) = select_weight_matched_font(ch, fonts, db)
                {
                    return Some(id);
                }

                default_fallback_selection(ch, fonts, db)
            },
        );
        let options = usvg::Options {
            font_resolver: usvg::FontResolver {
                select_font: font_resolver,
                select_fallback: fallback_selection,
            },
            ..Default::default()
        };
        Self {
            asset_source,
            font_db,
            usvg_options: Arc::new(options),
        }
    }

    /// Uses GPUI's default text family and glyph fallbacks when parsing SVG text.
    /// Explicit SVG families remain the first choice when they are available.
    pub fn with_text_fonts(
        mut self,
        text: Arc<TextSystem>,
        body: Font,
        mono: SharedString,
    ) -> Self {
        let previous = self.usvg_options;
        let default_family = body.family.to_string();
        let select_font = {
            let font_db = self.font_db.clone();
            let asset_source = self.asset_source.clone();
            let text = text.clone();
            let body = body.clone();
            let previous = previous.clone();
            Box::new(move |font: &usvg::Font, db: &mut Arc<Database>| {
                initialize_font_db(db, &font_db, &*asset_source);
                select_text_font(font, db, &text, &body, &mono)
                    .or_else(|| (previous.font_resolver.select_font)(font, db))
            })
        };
        let select_fallback = Box::new(
            move |ch, fonts: &[usvg::fontdb::ID], db: &mut Arc<Database>| {
                let native = || {
                    let face = db.face(*fonts.first()?)?;
                    let font = Font {
                        family: face.families.first()?.0.clone().into(),
                        style: gpui_font_style(face.style),
                        weight: FontWeight(f32::from(face.weight.0)),
                        ..body.clone()
                    };
                    let name = text.fallback_face_name(&font, ch)?;
                    db.faces()
                        .find(|face| face.post_script_name == name && !fonts.contains(&face.id))
                        .map(|face| face.id)
                        .filter(|id| font_has_char(db, *id, ch))
                };
                if !is_emoji_presentation(ch)
                    && let Some(id) = native()
                {
                    return Some(id);
                }
                (previous.font_resolver.select_fallback)(ch, fonts, db)
            },
        );
        self.usvg_options = Arc::new(usvg::Options {
            font_family: default_family,
            font_resolver: usvg::FontResolver {
                select_font,
                select_fallback,
            },
            ..Default::default()
        });
        self
    }

    /// Parses SVG data into a [`ParsedSvg`] that can be rasterized at any scale.
    pub fn parse_svg(&self, bytes: &[u8]) -> Result<ParsedSvg, usvg::Error> {
        usvg::Tree::from_data(bytes, &self.usvg_options).map(ParsedSvg::new)
    }

    /// Rasterizes a previously parsed SVG into an image buffer.
    pub fn render_parsed(
        &self,
        svg: &ParsedSvg,
        size: impl Into<SvgSize>,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let (size, image_scale_factor) = match size.into() {
            SvgSize::Size(size) => (SvgSize::Size(size), 1.0),
            SvgSize::ExactSize(size) => (SvgSize::ExactSize(size), 1.0),
            SvgSize::ScaleFactor(scale_factor) => (
                SvgSize::ScaleFactor(scale_factor * SMOOTH_SVG_SCALE_FACTOR),
                SMOOTH_SVG_SCALE_FACTOR,
            ),
        };
        let pixmap = rasterize_tree(&svg.tree, size)?;
        let mut buffer =
            image::ImageBuffer::from_raw(pixmap.width(), pixmap.height(), pixmap.take()).unwrap();

        for pixel in buffer.chunks_exact_mut(4) {
            swap_rgba_pa_to_bgra(pixel);
        }

        let mut image = RenderImage::new(SmallVec::from_const([Frame::new(buffer)]));
        image.scale_factor = image_scale_factor;
        Ok(Arc::new(image))
    }

    /// Rasterizes a previously parsed SVG directly to straight-RGBA8 PNG bytes,
    /// optionally filling an opaque/translucent background and uniform padding.
    pub fn render_parsed_png(
        &self,
        svg: &ParsedSvg,
        size: impl Into<SvgSize>,
        background: Option<Rgba>,
        padding: DevicePixels,
    ) -> Result<Vec<u8>> {
        const MAX_SIZE: f32 = 8192.0;

        let svg_size = svg.tree.size();
        let (mut width, mut height) = svg_pixel_dimensions(svg_size, size.into());
        let mut pad = padding.0.max(0) as f32;
        let total_w = width + pad * 2.0;
        let total_h = height + pad * 2.0;
        let scale = (MAX_SIZE / total_w).min(MAX_SIZE / total_h).min(1.0);
        width *= scale;
        height *= scale;
        pad *= scale;

        let pad_px = pad.round() as u32;
        let svg_w = width.round().max(1.0) as u32;
        let svg_h = height.round().max(1.0) as u32;
        let mut pixmap = Pixmap::new(svg_w + pad_px * 2, svg_h + pad_px * 2)
            .ok_or(usvg::Error::InvalidSize)?;

        if let Some(bg) = background {
            let color = resvg::tiny_skia::Color::from_rgba(
                bg.r.clamp(0.0, 1.0),
                bg.g.clamp(0.0, 1.0),
                bg.b.clamp(0.0, 1.0),
                bg.a.clamp(0.0, 1.0),
            )
            .unwrap_or(resvg::tiny_skia::Color::WHITE);
            pixmap.fill(color);
        }

        let transform = resvg::tiny_skia::Transform::from_scale(
            svg_w as f32 / svg_size.width(),
            svg_h as f32 / svg_size.height(),
        )
        .post_translate(pad_px as f32, pad_px as f32);
        resvg::render(&svg.tree, transform, &mut pixmap.as_mut());

        let mut rgba = Vec::with_capacity(pixmap.pixels().len() * 4);
        for pixel in pixmap.pixels() {
            let c = pixel.demultiply();
            rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }

        let mut png = Vec::new();
        PngEncoder::new(&mut png).write_image(
            &rgba,
            pixmap.width(),
            pixmap.height(),
            ExtendedColorType::Rgba8,
        )?;
        Ok(png)
    }

    /// Renders the given bytes into an image buffer.
    pub fn render_single_frame(
        &self,
        bytes: &[u8],
        scale_factor: f32,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let svg = self.parse_svg(bytes)?;
        self.render_parsed(&svg, scale_factor)
    }

    /// Parses a standalone SVG without resolving embedded or external images.
    pub fn parse_standalone_svg(&self, source: &str) -> Result<ParsedSvg, usvg::Error> {
        let options = usvg::Options {
            font_family: self.usvg_options.font_family.clone(),
            font_resolver: usvg::FontResolver {
                select_font: Box::new(|font, db| {
                    (self.usvg_options.font_resolver.select_font)(font, db)
                }),
                select_fallback: Box::new(|ch, excluded, db| {
                    (self.usvg_options.font_resolver.select_fallback)(ch, excluded, db)
                }),
            },
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: Box::new(|_, _, _| None),
                resolve_string: Box::new(|_, _| None),
            },
            ..Default::default()
        };
        let xml_options = usvg::roxmltree::ParsingOptions {
            nodes_limit: 50_000,
            ..Default::default()
        };
        let document = usvg::roxmltree::Document::parse_with_options(source, xml_options)
            .map_err(usvg::Error::ParsingFailed)?;
        usvg::Tree::from_xmltree(&document, &options).map(ParsedSvg::new)
    }

    /// Renders a standalone SVG without resolving embedded or external images.
    /// Bounds both raster dimensions by `max_dimension` in device pixels.
    pub fn render_standalone_svg(
        &self,
        source: &str,
        max_dimension: u32,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let svg = self.parse_standalone_svg(source)?;
        let size = svg.tree.size();
        let scale = (max_dimension as f32 / size.width().max(size.height())).min(1.0);
        let dimensions = Size::new(
            DevicePixels((size.width() * scale).round().max(1.0) as i32),
            DevicePixels((size.height() * scale).round().max(1.0) as i32),
        );
        self.render_parsed(&svg, SvgSize::ExactSize(dimensions))
    }

    pub(crate) fn render_alpha_mask(
        &self,
        params: &RenderSvgParams,
        bytes: Option<&[u8]>,
    ) -> Result<Option<(Size<DevicePixels>, Vec<u8>)>> {
        anyhow::ensure!(!params.size.is_zero(), "can't render at a zero size");

        let render_pixmap = |bytes| {
            let pixmap = self.render_pixmap(bytes, SvgSize::Size(params.size))?;

            // Convert the pixmap's pixels into an alpha mask.
            let size = Size::new(
                DevicePixels(pixmap.width() as i32),
                DevicePixels(pixmap.height() as i32),
            );
            let alpha_mask = pixmap
                .pixels()
                .iter()
                .map(|p| p.alpha())
                .collect::<Vec<_>>();

            Ok(Some((size, alpha_mask)))
        };

        if let Some(bytes) = bytes {
            render_pixmap(bytes)
        } else if let Some(bytes) = self.asset_source.load(&params.path)? {
            render_pixmap(&bytes)
        } else {
            Ok(None)
        }
    }

    fn render_pixmap(&self, bytes: &[u8], size: SvgSize) -> Result<Pixmap, usvg::Error> {
        let tree = usvg::Tree::from_data(bytes, &self.usvg_options)?;
        rasterize_tree(&tree, size)
    }
}

fn initialize_font_db(
    db: &mut Arc<Database>,
    enriched: &OnceLock<Arc<Database>>,
    assets: &dyn AssetSource,
) {
    static SYSTEM_FONT_DB: LazyLock<Database> = LazyLock::new(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        db
    });
    if db.is_empty() {
        *db = enriched
            .get_or_init(|| {
                let mut db = SYSTEM_FONT_DB.clone();
                load_bundled_fonts(assets, &mut db);
                fix_generic_font_families(&mut db);
                Arc::new(db)
            })
            .clone();
    }
}

fn select_text_font(
    font: &usvg::Font,
    db: &Database,
    text: &TextSystem,
    body: &Font,
    mono: &str,
) -> Option<usvg::fontdb::ID> {
    let query = Query {
        weight: usvg::fontdb::Weight(font.weight()),
        stretch: svg_font_stretch(font.stretch()),
        style: match font.style() {
            usvg::FontStyle::Normal => usvg::fontdb::Style::Normal,
            usvg::FontStyle::Italic => usvg::fontdb::Style::Italic,
            usvg::FontStyle::Oblique => usvg::fontdb::Style::Oblique,
        },
        ..Query::default()
    };
    font.families().iter().find_map(|family| {
        use usvg::FontFamily::*;
        let family = match family {
            SansSerif => Family::Name(&body.family),
            Monospace => Family::Name(mono),
            Named(name) => match name.as_str() {
                "system-ui" | "ui-sans-serif" => Family::Name(&body.family),
                "ui-monospace" => Family::Name(mono),
                name => Family::Name(name),
            },
            Serif => Family::Serif,
            Cursive => Family::Cursive,
            Fantasy => Family::Fantasy,
        };
        if let Family::Name(name) = family
            && (name == body.family.as_str() || name == mono)
            && query.stretch == usvg::fontdb::Stretch::Normal
        {
            let font = Font {
                family: name.to_owned().into(),
                style: gpui_font_style(query.style),
                weight: FontWeight(f32::from(query.weight.0)),
                ..body.clone()
            };
            if let Some(name) = text.font_postscript_name(text.resolve_font(&font))
                && let Some(face) = db.faces().find(|face| face.post_script_name == name)
            {
                return Some(face.id);
            }
        }
        let family = match family {
            Family::Name(name) => Family::Name(crate::font_name_with_fallbacks(name, "")),
            family => family,
        };
        db.query(&Query {
            families: &[family],
            ..query
        })
    })
}

fn gpui_font_style(style: usvg::fontdb::Style) -> FontStyle {
    match style {
        usvg::fontdb::Style::Normal => FontStyle::Normal,
        usvg::fontdb::Style::Italic => FontStyle::Italic,
        usvg::fontdb::Style::Oblique => FontStyle::Oblique,
    }
}

fn svg_font_stretch(stretch: usvg::FontStretch) -> usvg::fontdb::Stretch {
    use usvg::{FontStretch, fontdb::Stretch};
    match stretch {
        FontStretch::UltraCondensed => Stretch::UltraCondensed,
        FontStretch::ExtraCondensed => Stretch::ExtraCondensed,
        FontStretch::Condensed => Stretch::Condensed,
        FontStretch::SemiCondensed => Stretch::SemiCondensed,
        FontStretch::Normal => Stretch::Normal,
        FontStretch::SemiExpanded => Stretch::SemiExpanded,
        FontStretch::Expanded => Stretch::Expanded,
        FontStretch::ExtraExpanded => Stretch::ExtraExpanded,
        FontStretch::UltraExpanded => Stretch::UltraExpanded,
    }
}

fn svg_pixel_dimensions(svg_size: resvg::tiny_skia::Size, size: SvgSize) -> (f32, f32) {
    match size {
        SvgSize::Size(size) => {
            let scale = i32::from(size.width) as f32 / svg_size.width();
            (svg_size.width() * scale, svg_size.height() * scale)
        }
        SvgSize::ExactSize(size) => (i32::from(size.width) as f32, i32::from(size.height) as f32),
        SvgSize::ScaleFactor(scale) => (svg_size.width() * scale, svg_size.height() * scale),
    }
}

fn rasterize_tree(tree: &usvg::Tree, size: SvgSize) -> Result<Pixmap, usvg::Error> {
    // Cap the size of the rendered pixmap to avoid texture allocation panics
    // Related issue: #56466
    const MAX_SIZE: f32 = 8192.0;

    let svg_size = tree.size();
    let (mut width, mut height) = svg_pixel_dimensions(svg_size, size);

    if width > MAX_SIZE {
        log::warn!("Attempted to render pixmap where width ({width}) > MAX_SIZE ({MAX_SIZE})");
    }
    if height > MAX_SIZE {
        log::warn!("Attempted to render pixmap where height ({height}) > MAX_SIZE ({MAX_SIZE})");
    }
    let scale = (MAX_SIZE / width).min(MAX_SIZE / height).min(1.0);
    width *= scale;
    height *= scale;

    // Render the SVG to a pixmap with the specified width and height.
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width as u32, height as u32)
        .ok_or(usvg::Error::InvalidSize)?;

    let transform = resvg::tiny_skia::Transform::from_scale(
        width / svg_size.width(),
        height / svg_size.height(),
    );

    resvg::render(tree, transform, &mut pixmap.as_mut());

    Ok(pixmap)
}

fn load_bundled_fonts(asset_source: &dyn AssetSource, db: &mut usvg::fontdb::Database) {
    let font_paths = [
        "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf",
        "fonts/lilex/Lilex-Regular.ttf",
    ];
    for path in font_paths {
        match asset_source.load(path) {
            Ok(Some(data)) => db.load_font_data(data.into_owned()),
            Ok(None) => log::warn!("Bundled font not found: {path}"),
            Err(error) => log::warn!("Failed to load bundled font {path}: {error}"),
        }
    }
}

// fontdb defaults generic families to Microsoft fonts ("Arial", "Times New Roman")
// which aren't installed on most Linux systems. fontconfig normally overrides these,
// but when it fails the defaults remain and all generic family queries return None.
fn fix_generic_font_families(db: &mut usvg::fontdb::Database) {
    use usvg::fontdb::{Family, Query};

    let families_and_fallbacks: &[(Family<'_>, &str)] = &[
        (Family::SansSerif, "IBM Plex Sans"),
        // No serif font bundled; use sans-serif as best available fallback.
        (Family::Serif, "IBM Plex Sans"),
        (Family::Monospace, "Lilex"),
        (Family::Cursive, "IBM Plex Sans"),
        (Family::Fantasy, "IBM Plex Sans"),
    ];

    for (family, fallback_name) in families_and_fallbacks {
        let query = Query {
            families: &[*family],
            ..Default::default()
        };
        if db.query(&query).is_none() {
            match family {
                Family::SansSerif => db.set_sans_serif_family(*fallback_name),
                Family::Serif => db.set_serif_family(*fallback_name),
                Family::Monospace => db.set_monospace_family(*fallback_name),
                Family::Cursive => db.set_cursive_family(*fallback_name),
                Family::Fantasy => db.set_fantasy_family(*fallback_name),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use usvg::fontdb::{Database, Family, Query};

    const IBM_PLEX_REGULAR: &[u8] =
        include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
    const LILEX_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");

    #[test]
    fn renders_parsed_svg_at_requested_size() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24pt" height="12pt"></svg>"#,
        )?;
        let requested_size = Size::new(DevicePixels(24), DevicePixels(12));
        let image = renderer.render_parsed(&svg, SvgSize::ExactSize(requested_size))?;

        assert_eq!(image.size(0), requested_size);
        Ok(())
    }

    #[test]
    fn preserves_aspect_ratio_for_width_constrained_size() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24pt" height="12pt"></svg>"#,
        )?;
        let image = renderer.render_parsed(
            &svg,
            SvgSize::Size(Size::new(DevicePixels(24), DevicePixels(24))),
        )?;

        assert_eq!(image.size(0), Size::new(DevicePixels(24), DevicePixels(12)));
        Ok(())
    }

    #[test]
    fn renders_parsed_svg_to_png_with_background_and_padding() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#4f6bed"/></svg>"##,
        )?;
        let png = renderer.render_parsed_png(
            &svg,
            SvgSize::ScaleFactor(2.0),
            Some(crate::rgb(0xffffff)),
            DevicePixels(4),
        )?;
        let decoded =
            image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
        assert_eq!(decoded.dimensions(), (48, 28));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(decoded.get_pixel(24, 14).0, [0x4f, 0x6b, 0xed, 255]);
        Ok(())
    }

    #[test]
    fn renders_parsed_svg_to_png_preserving_transparency() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect x="10" y="0" width="10" height="10" fill="#ff0000" fill-opacity="0.5"/></svg>"##,
        )?;
        let png = renderer.render_parsed_png(
            &svg,
            SvgSize::ScaleFactor(1.0),
            None,
            DevicePixels(0),
        )?;
        let decoded =
            image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
        assert_eq!(decoded.dimensions(), (20, 10));
        assert_eq!(decoded.get_pixel(2, 5).0[3], 0);
        let [r, g, b, a] = decoded.get_pixel(15, 5).0;
        assert!(r >= 250 && g <= 2 && b <= 2, "unexpected rgb: [{r}, {g}, {b}, {a}]");
        assert!((126..=130).contains(&a), "unexpected alpha: {a}");
        Ok(())
    }

    fn db_with_bundled_fonts() -> Database {
        let mut db = Database::new();
        db.load_font_data(IBM_PLEX_REGULAR.to_vec());
        db.load_font_data(LILEX_REGULAR.to_vec());
        db
    }

    #[test]
    fn text_with_split_glyph_clusters_in_mixed_fonts_does_not_panic() {
        let mut db = Database::new();
        db.load_font_data(IBM_PLEX_REGULAR.to_vec());
        db.load_font_data(LILEX_REGULAR.to_vec());
        let options = usvg::Options {
            fontdb: std::sync::Arc::new(db),
            ..Default::default()
        };

        // A base letter followed by a stack of combining marks. Under HarfBuzz's
        // default cluster merging every mark glyph shares the base's byte index,
        // which is the "glyph splitting" condition that triggered the panic. The
        // chunk must use two different fonts so the buggy merge path runs.
        let zalgo = "e\u{0301}\u{0302}\u{0303}\u{0304}\u{0306}\u{0307}\u{0308}\u{030a}";
        let svg = format!(
            r#"<svg viewBox="0 0 200 200" xmlns="http://www.w3.org/2000/svg"><text font-family="Lilex" font-size="32">{zalgo}<tspan font-family="IBM Plex Sans">{zalgo}</tspan></text></svg>"#
        );

        // Before the fix this aborts via panic with a message like
        // "removal index (is 5) should be < len (is 5)".
        usvg::Tree::from_data(svg.as_bytes(), &options)
            .expect("SVG with mixed-font text should parse");
    }

    #[test]
    fn test_is_emoji_presentation() {
        let cases = [
            ("a", false),
            ("Z", false),
            ("1", false),
            ("#", false),
            ("*", false),
            ("漢", false),
            ("中", false),
            ("カ", false),
            ("©", false),
            ("♥", false),
            ("😀", true),
            ("✅", true),
            ("🇺🇸", true),
            // SVG fallback is not cluster-aware yet
            ("©️", false),
            ("♥️", false),
            ("1️⃣", false),
        ];
        for (s, expected) in cases {
            assert_eq!(
                is_emoji_presentation(s.chars().next().unwrap()),
                expected,
                "for char {:?}",
                s
            );
        }
    }

    #[test]
    fn fix_generic_font_families_sets_all_families() {
        let mut db = db_with_bundled_fonts();
        fix_generic_font_families(&mut db);

        let families = [
            Family::SansSerif,
            Family::Serif,
            Family::Monospace,
            Family::Cursive,
            Family::Fantasy,
        ];

        for family in families {
            let query = Query {
                families: &[family],
                ..Default::default()
            };
            assert!(
                db.query(&query).is_some(),
                "Expected generic family {family:?} to resolve after fix_generic_font_families"
            );
        }
    }

    #[test]
    fn test_select_emoji_font_skips_family_without_glyph() {
        let db = db_with_bundled_fonts();

        let ibm_plex_sans = db
            .query(&usvg::fontdb::Query {
                families: &[usvg::fontdb::Family::Name("IBM Plex Sans")],
                weight: usvg::fontdb::Weight(400),
                stretch: usvg::fontdb::Stretch::Normal,
                style: usvg::fontdb::Style::Normal,
            })
            .unwrap();
        let lilex = db
            .query(&usvg::fontdb::Query {
                families: &[usvg::fontdb::Family::Name("Lilex")],
                weight: usvg::fontdb::Weight(400),
                stretch: usvg::fontdb::Stretch::Normal,
                style: usvg::fontdb::Style::Normal,
            })
            .unwrap();
        let selected = select_emoji_font('│', &[], &db, &["IBM Plex Sans", "Lilex"]).unwrap();

        assert_eq!(selected, lilex);
        assert!(!font_has_char(&db, ibm_plex_sans, '│'));
        assert!(font_has_char(&db, selected, '│'));
    }

    #[test]
    fn han_fallback_includes_ideographic_punctuation() {
        for ch in ['中', '漢', '。'] {
            assert!(uses_han_fallback(ch), "{ch}");
        }
        for ch in ['a', 'カ', '😀'] {
            assert!(!uses_han_fallback(ch), "{ch}");
        }
    }

    #[test]
    fn svg_fallback_prefers_the_requested_weight_to_database_order() {
        use usvg::fontdb::Weight;

        let bundled = db_with_bundled_fonts();
        let face = |name| {
            let id = bundled
                .query(&Query {
                    families: &[Family::Name(name)],
                    ..Default::default()
                })
                .unwrap();
            bundled.face(id).unwrap().clone()
        };
        let mut db = Database::new();
        let base = db.push_face_info(face("IBM Plex Sans"));
        let mut heavier = face("Lilex");
        heavier.weight = Weight(900);
        let heavy = db.push_face_info(heavier);
        let regular = db.push_face_info(face("Lilex"));

        assert!(!font_has_char(&db, base, '│'));
        assert!(font_has_char(&db, heavy, '│'));
        assert_eq!(select_weight_matched_font('│', &[base], &db), Some(regular));
        assert_eq!(select_weight_matched_font('│', &[heavy], &db), None);
        assert_eq!(select_weight_matched_font('│', &[base, regular], &db), None);
    }

    #[test]
    fn fix_generic_font_families_monospace_resolves_to_lilex() {
        let mut db = db_with_bundled_fonts();
        fix_generic_font_families(&mut db);

        let query = Query {
            families: &[Family::Monospace],
            ..Default::default()
        };
        let id = db.query(&query).expect("Monospace should resolve");
        let face = db.face(id).expect("Face should exist");
        assert!(
            face.families.iter().any(|(name, _)| name.contains("Lilex")),
            "Monospace should map to Lilex, got {:?}",
            face.families
        );
    }
}
