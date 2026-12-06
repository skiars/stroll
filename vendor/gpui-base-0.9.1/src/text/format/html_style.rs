use crate::text::node::TextMark;

use gpui::{
    AbsoluteLength, BorderStyle, DefiniteLength, FontFallbacks, FontStyle, FontWeight, Hsla,
    Length, Rgba, StyleRefinement, TextAlign, px, relative,
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
}

impl TextTransform {
    pub(super) fn apply(self, text: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::None => text.into(),
            Self::Uppercase => text.to_uppercase().into(),
            Self::Lowercase => text.to_lowercase().into(),
        }
    }
}

/// A supported subset of CSS declarations. Block styles use native layout
/// and text refinements, with no stylesheet or selector evaluation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HtmlStyle {
    pub(crate) refinement: StyleRefinement,
    pub(crate) font_size: Option<DefiniteLength>,
    pub(super) text_transform: Option<TextTransform>,
}

impl HtmlStyle {
    pub(super) fn parse(css: &str, align: Option<&str>) -> Self {
        let mut style = Self::default();
        style.refinement.text.text_align = align.and_then(alignment);
        // Apply in source order so shorthands and their longhands override
        // each other. Values outside the supported grammar are ignored.
        for (name, value) in declarations(css) {
            style.apply(&name.to_ascii_lowercase(), value);
        }
        style
    }

    fn apply(&mut self, name: &str, value: &str) {
        let style = &mut self.refinement;
        match name {
            "width" => assign(&mut style.size.width, length(value)),
            "height" => assign(&mut style.size.height, length(value)),
            "max-width" => assign(&mut style.max_size.width, length(value)),
            "min-width" => assign(&mut style.min_size.width, length(value)),
            "max-height" => assign(&mut style.max_size.height, length(value)),
            "min-height" => assign(&mut style.min_size.height, length(value)),
            "margin" => {
                if let Some([top, right, bottom, left]) = sides(value, length) {
                    style.margin.top = Some(top);
                    style.margin.right = Some(right);
                    style.margin.bottom = Some(bottom);
                    style.margin.left = Some(left);
                }
            }
            "margin-top" => assign(&mut style.margin.top, length(value)),
            "margin-right" => assign(&mut style.margin.right, length(value)),
            "margin-bottom" => assign(&mut style.margin.bottom, length(value)),
            "margin-left" => assign(&mut style.margin.left, length(value)),
            "padding" => {
                if let Some([top, right, bottom, left]) = sides(value, definite) {
                    style.padding.top = Some(top);
                    style.padding.right = Some(right);
                    style.padding.bottom = Some(bottom);
                    style.padding.left = Some(left);
                }
            }
            "padding-top" => assign(&mut style.padding.top, definite(value)),
            "padding-right" => assign(&mut style.padding.right, definite(value)),
            "padding-bottom" => assign(&mut style.padding.bottom, definite(value)),
            "padding-left" => assign(&mut style.padding.left, definite(value)),
            "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
                if let Some((width, kind, color)) = border(value) {
                    match name {
                        "border-top" => style.border_widths.top = Some(width),
                        "border-right" => style.border_widths.right = Some(width),
                        "border-bottom" => style.border_widths.bottom = Some(width),
                        "border-left" => style.border_widths.left = Some(width),
                        _ => {
                            style.border_widths.top = Some(width);
                            style.border_widths.right = Some(width);
                            style.border_widths.bottom = Some(width);
                            style.border_widths.left = Some(width);
                        }
                    }
                    assign(&mut style.border_style, kind);
                    assign(&mut style.border_color, color);
                }
            }
            "border-width" => {
                if let Some([top, right, bottom, left]) = sides(value, absolute) {
                    style.border_widths.top = Some(top);
                    style.border_widths.right = Some(right);
                    style.border_widths.bottom = Some(bottom);
                    style.border_widths.left = Some(left);
                }
            }
            "border-color" => assign(&mut style.border_color, color(value)),
            "border-style" if value == "none" => self.apply("border", "0"),
            "border-style" => assign(&mut style.border_style, border_style(value)),
            "border-radius" => {
                if let Some([top_left, top_right, bottom_right, bottom_left]) =
                    sides(value, absolute)
                {
                    style.corner_radii.top_left = Some(top_left);
                    style.corner_radii.top_right = Some(top_right);
                    style.corner_radii.bottom_right = Some(bottom_right);
                    style.corner_radii.bottom_left = Some(bottom_left);
                }
            }
            "color" => assign(&mut style.text.color, color(value)),
            "background" | "background-color" => {
                assign(&mut style.background, color(value).map(Into::into))
            }
            "font-family" => {
                let mut families = value
                    .split(',')
                    .map(|family| family.trim().trim_matches(['\'', '"']));
                if let Some(family) = families.next().filter(|family| !family.is_empty()) {
                    let generic = |family: &str| match family {
                        "system-ui" | "-apple-system" => Some(".SystemUIFont"),
                        _ => None,
                    };
                    style.text.font_family = Some(generic(family).unwrap_or(family).into());
                    let fallbacks = families
                        .filter(|family| !family.is_empty() && generic(family).is_none())
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    if !fallbacks.is_empty() {
                        style.text.font_fallbacks = Some(FontFallbacks::from_fonts(fallbacks));
                    }
                }
            }
            "font-size" => assign(
                &mut self.font_size,
                typography_length(value)
                    .or_else(|| number(value).filter(|v| *v == 0.).map(|_| px(0.).into())),
            ),
            "font-weight" => assign(
                &mut style.text.font_weight,
                match value {
                    "normal" => Some(FontWeight::NORMAL),
                    "bold" => Some(FontWeight::BOLD),
                    _ => number(value)
                        .filter(|n| (1. ..=1000.).contains(n))
                        .map(FontWeight),
                },
            ),
            "font-style" => assign(
                &mut style.text.font_style,
                match value {
                    "normal" => Some(FontStyle::Normal),
                    "italic" | "oblique" => Some(FontStyle::Italic),
                    _ => None,
                },
            ),
            "line-height" => assign(
                &mut style.text.line_height,
                typography_length(value)
                    .or_else(|| number(value).filter(|n| *n >= 0.).map(relative)),
            ),
            "letter-spacing" => assign(
                &mut style.text.letter_spacing,
                match value {
                    "normal" => Some(px(0.).into()),
                    _ => typography_length(value),
                },
            ),
            "text-align" => assign(&mut style.text.text_align, alignment(value)),
            "text-transform" => assign(
                &mut self.text_transform,
                match value {
                    "none" => Some(TextTransform::None),
                    "uppercase" => Some(TextTransform::Uppercase),
                    "lowercase" => Some(TextTransform::Lowercase),
                    _ => None,
                },
            ),
            "opacity" => assign(&mut style.opacity, number(value).map(|n| n.clamp(0., 1.))),
            _ => {}
        }
    }
}

// Keep punctuation inside strings or CSS functions together. The supported
// values are still parsed independently below.
pub(super) fn declarations(css: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut quote = None;
    let mut escaped = false;
    let mut parens = 0usize;
    css.split(move |ch| {
        if escaped {
            escaped = false;
            return false;
        }
        if ch == '\\' {
            escaped = true;
            return false;
        }
        if let Some(end) = quote {
            if ch == end {
                quote = None;
            }
            return false;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' => parens += 1,
            ')' => parens = parens.saturating_sub(1),
            _ => {}
        }
        ch == ';' && parens == 0
    })
    .filter_map(|part| part.split_once(':'))
    .map(|(name, value)| (name.trim(), value.trim()))
}

/// Text-run CSS shared by Markdown inline tags and raw HTML spans.
pub(super) fn span_mark(css: &str) -> TextMark {
    let mut mark = TextMark::default();
    for (name, value) in declarations(css) {
        match name.to_ascii_lowercase().as_str() {
            "color" => assign(&mut mark.color, color(value)),
            "background" | "background-color" => assign(&mut mark.background, color(value)),
            "text-decoration" | "text-decoration-line" => {
                let mut underline = false;
                let mut line_through = false;
                let mut valid = value.eq_ignore_ascii_case("none");
                for word in value.split_ascii_whitespace() {
                    if word.eq_ignore_ascii_case("underline") {
                        underline = true;
                        valid = true;
                    } else if word.eq_ignore_ascii_case("line-through") {
                        line_through = true;
                        valid = true;
                    }
                }
                if valid {
                    mark.underline = underline;
                    mark.strikethrough = line_through;
                }
            }
            _ => {}
        }
    }
    mark
}

fn assign<T>(slot: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *slot = value;
    }
}

fn number(value: &str) -> Option<f32> {
    value.parse::<f32>().ok().filter(|n| n.is_finite())
}

fn length(value: &str) -> Option<Length> {
    if value == "auto" {
        return Some(Length::Auto);
    }
    definite(value).map(Length::Definite)
}

fn definite(value: &str) -> Option<DefiniteLength> {
    if let Some(percent) = value.strip_suffix('%') {
        return number(percent).map(|n| relative(n / 100.));
    }
    absolute(value).map(Into::into)
}

fn absolute(value: &str) -> Option<AbsoluteLength> {
    if let Some(pixels) = value.strip_suffix("px") {
        return number(pixels).map(|n| px(n).into());
    }
    if let Some(rems) = value.strip_suffix("rem") {
        return number(rems).map(|n| gpui::rems(n).into());
    }
    (number(value) == Some(0.)).then(|| px(0.).into())
}

fn typography_length(value: &str) -> Option<DefiniteLength> {
    if let Some(em) = value.strip_suffix("em").filter(|_| !value.ends_with("rem")) {
        return number(em).map(relative);
    }
    definite(value)
}

fn sides<T: Copy>(value: &str, parse: impl Fn(&str) -> Option<T>) -> Option<[T; 4]> {
    let values = value
        .split_ascii_whitespace()
        .map(parse)
        .collect::<Option<Vec<_>>>()?;
    match values.as_slice() {
        &[a] => Some([a; 4]),
        &[a, b] => Some([a, b, a, b]),
        &[a, b, c] => Some([a, b, c, b]),
        &[a, b, c, d] => Some([a, b, c, d]),
        _ => None,
    }
}

fn alignment(value: &str) -> Option<TextAlign> {
    match value {
        "left" | "start" => Some(TextAlign::Left),
        "center" => Some(TextAlign::Center),
        "right" | "end" => Some(TextAlign::Right),
        _ => None,
    }
}

fn border_style(value: &str) -> Option<BorderStyle> {
    match value {
        "solid" => Some(BorderStyle::Solid),
        "dashed" => Some(BorderStyle::Dashed),
        _ => None,
    }
}

fn border(value: &str) -> Option<(AbsoluteLength, Option<BorderStyle>, Option<Hsla>)> {
    if matches!(value, "none" | "0") {
        return Some((px(0.).into(), None, None));
    }
    let mut width = None;
    let mut style = None;
    let mut shade = None;
    let mut start = 0;
    let mut parens = 0usize;
    let mut tokens = Vec::new();
    for (offset, ch) in value.char_indices() {
        match ch {
            '(' => parens += 1,
            ')' => parens = parens.saturating_sub(1),
            ch if ch.is_ascii_whitespace() && parens == 0 => {
                if start < offset {
                    tokens.push(&value[start..offset]);
                }
                start = offset + ch.len_utf8();
            }
            _ => {}
        }
    }
    if start < value.len() {
        tokens.push(&value[start..]);
    }
    for token in tokens {
        if let Some(value) = absolute(token.trim()) {
            width = Some(value);
        } else if let Some(value) = border_style(token.trim()) {
            style = Some(value);
        } else if let Some(value) = color(token.trim()) {
            shade = Some(value);
        } else {
            return None;
        }
    }
    width.map(|width| (width, style, shade))
}

fn color(value: &str) -> Option<Hsla> {
    if let Some(hex) = value.strip_prefix('#') {
        let expanded;
        let value = if matches!(hex.len(), 3 | 4) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            expanded = format!(
                "#{}",
                hex.chars().flat_map(|ch| [ch; 2]).collect::<String>()
            );
            expanded.as_str()
        } else {
            value
        };
        return Rgba::try_from(value).ok().map(Into::into);
    }
    let value = value.to_ascii_lowercase();
    Some(match value.as_str() {
        "transparent" => gpui::transparent_black(),
        "black" => gpui::black(),
        "white" => gpui::white(),
        "red" => gpui::rgb(0xff0000).into(),
        "green" => gpui::rgb(0x008000).into(),
        "blue" => gpui::rgb(0x0000ff).into(),
        "gray" | "grey" => gpui::rgb(0x808080).into(),
        _ => {
            let components = value
                .strip_suffix(')')?
                .strip_prefix("rgb(")
                .or_else(|| value.strip_suffix(')')?.strip_prefix("rgba("))?
                .split(',')
                .map(str::trim)
                .collect::<Vec<_>>();
            let (rgb, alpha) = match components.as_slice() {
                [r, g, b] => ([*r, *g, *b], 1.),
                [r, g, b, a] => ([*r, *g, *b], number(a)?.clamp(0., 1.)),
                _ => return None,
            };
            let channel = |s: &str| {
                s.strip_suffix('%')
                    .map_or_else(
                        || number(s).map(|v| v / 255.),
                        |percent| number(percent).map(|v| v / 100.),
                    )
                    .map(|v| v.clamp(0., 1.))
            };
            Rgba {
                r: channel(rgb[0])?,
                g: channel(rgb[1])?,
                b: channel(rgb[2])?,
                a: alpha,
            }
            .into()
        }
    })
}
