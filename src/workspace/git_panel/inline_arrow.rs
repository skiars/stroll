use gpui::{prelude::FluentBuilder as _, *};
use gpui_kit_assets::IconName;

const ARROW: &str = "→";
// ArrowRight occupies 16 units of its 24-unit viewBox, including the stroke.
const ARROW_SIZE: Pixels = px(12.);

/// The full text still determines wrapping, truncation, and the arrow's advance.
#[derive(Clone, Default)]
pub(super) struct ArrowLabel {
    pub text: SharedString,
    pub arrow: Option<usize>,
}

impl ArrowLabel {
    pub fn localized(text: impl Into<SharedString>) -> Self {
        let text = text.into();
        let arrow = text.find(ARROW);
        Self { text, arrow }
    }

    pub fn reference(reference: &crate::git::Reference) -> Self {
        let arrow =
            (reference.head && reference.label.starts_with("HEAD → ")).then_some("HEAD ".len());
        Self {
            text: reference.label.clone().into(),
            arrow,
        }
    }

    pub fn path(path: &str, previous: Option<&str>) -> Self {
        match previous {
            Some(previous) => Self {
                text: format!("{previous} → {path}").into(),
                arrow: Some(previous.len() + 1),
            },
            None => Self::from(SharedString::new(path)),
        }
    }

    pub fn tooltip(self) -> impl Fn(&mut Window, &mut App) -> AnyView {
        move |window, cx| {
            if self.arrow.is_none() {
                return gpui_component::tooltip::Tooltip::new(self.text.clone()).build(window, cx);
            }
            let label = self.clone();
            gpui_component::tooltip::Tooltip::element(move |_, _| label.clone().render(div()))
                .build(window, cx)
        }
    }

    pub fn styled(&self) -> StyledText {
        let text = StyledText::new(self.text.clone());
        let highlight = HighlightStyle {
            fade_out: Some(1.),
            ..Default::default()
        };
        text.with_highlights(
            self.arrow
                .map(|start| (start..start + ARROW.len(), highlight)),
        )
    }

    pub fn render(self, parent: Div) -> Div {
        let text = self.styled();
        self.render_styled(parent, text)
    }

    pub fn render_styled(self, parent: Div, text: StyledText) -> Div {
        let layout = text.layout().clone();
        let text_len = self.text.len();
        parent.child(text).when_some(self.arrow, |parent, start| {
            parent.relative().child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, cx| {
                        let end = start + ARROW.len();
                        if layout.len() != text_len && layout.text().get(start..end) != Some(ARROW)
                        {
                            return;
                        }
                        let Some((start, end)) = layout
                            .position_for_index(start)
                            .zip(layout.position_for_index(end))
                        else {
                            return;
                        };
                        let style = window.text_style();
                        let font_size = style.font_size.to_pixels(window.rem_size());
                        let (left, advance) = if start.y == end.y {
                            (start.x.min(end.x), (end.x - start.x).abs())
                        } else {
                            // The glyph is the first character on a wrapped line.
                            let advance = window
                                .text_system()
                                .layout_line(ARROW, font_size, &[style.to_run(ARROW.len())], None)
                                .width;
                            (end.x - advance, advance)
                        };
                        if advance <= px(0.) {
                            return;
                        }
                        let origin = point(
                            left + (advance - ARROW_SIZE) / 2.,
                            end.y + (layout.line_height() - ARROW_SIZE) / 2.,
                        );
                        let _ = window.paint_svg(
                            Bounds::new(origin, size(ARROW_SIZE, ARROW_SIZE)),
                            IconName::ArrowRight.path(),
                            None,
                            TransformationMatrix::unit(),
                            style.color,
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
        })
    }
}

impl<T: Into<SharedString>> From<T> for ArrowLabel {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            arrow: None,
        }
    }
}
