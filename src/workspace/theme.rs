use std::{env, fs, path::PathBuf, sync::Arc};

use gpui::{App, FontFallbacks, FontFeatures, Global, Hsla, Pixels, SharedString, px, rgb};
use gpui_component::{ActiveTheme as _, Colorize as _, Theme, ThemeMode};

use super::{code_theme, toast};
use crate::config::{CodeContrast, CodeTheme};

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) bg: Hsla,
    pub(crate) elevated: Hsla,
    pub(in crate::workspace) titlebar: Hsla,
    pub(in crate::workspace) nav_track: Hsla,
    pub(in crate::workspace) nav_hover: Option<Hsla>,
    pub(in crate::workspace) nav_selected: Hsla,
    pub(in crate::workspace) repository_icon: Hsla,
    pub(in crate::workspace) locator_icon: Hsla,
    pub(in crate::workspace) topbar_action_icon: Hsla,
    pub(crate) soft: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) border: Hsla,
    pub(crate) surface: Hsla,
    pub(crate) ink: Hsla,
    pub(crate) muted: Hsla,
    pub(crate) accent: Hsla,
    pub(crate) warning: Hsla,
    pub(crate) danger: Hsla,
    /// Border color for unchecked custom controls such as checkboxes, which have transparent backgrounds.
    pub(crate) control: Hsla,
    dark: bool,
}

impl Palette {
    pub(crate) fn for_mode(mode: ThemeMode) -> Self {
        let [
            bg,
            elevated,
            soft,
            hover,
            border,
            surface,
            ink,
            muted,
            accent,
            warning,
            danger,
            control,
        ] = match mode {
            ThemeMode::Dark => [
                0x141518, 0x1c1d22, 0x232428, 0x2b2c32, 0x2e2f36, 0x3b414e, 0xdcdde2, 0xa3a5ad,
                0x8ea2ff, 0xd3a95f, 0xe3837a, 0x757983,
            ],
            ThemeMode::Light => [
                0xffffff, 0xffffff, 0xf5f6f9, 0xeceff5, 0xe4e4df, 0xd7dce8, 0x303540, 0x697386,
                0x4f6bed, 0xa7741f, 0xc0453b, 0x878d9a,
            ],
        }
        .map(|color| rgb(color).into());
        let [repository_icon, locator_icon, topbar_action_icon] = match mode {
            ThemeMode::Dark => [0xc0b4f4, 0xceb5ff, 0xaab9d4],
            ThemeMode::Light => [0x4e4d9f, 0x633db1, 0x526480],
        }
        .map(|color| rgb(color).into());
        Self {
            bg,
            elevated,
            titlebar: if mode == ThemeMode::Light {
                soft
            } else {
                elevated
            },
            nav_track: rgb(if mode == ThemeMode::Light {
                0xe8ebf1
            } else {
                0x15161a
            })
            .into(),
            nav_hover: None,
            nav_selected: if mode.is_dark() {
                rgb(0x383838).into()
            } else {
                elevated
            },
            repository_icon,
            locator_icon,
            topbar_action_icon,
            soft,
            hover,
            border,
            surface,
            ink,
            muted,
            accent,
            warning,
            danger,
            control,
            dark: mode.is_dark(),
        }
    }

    pub(crate) fn selection_bg(self) -> Hsla {
        self.accent.opacity(if self.dark { 0.20 } else { 0.15 })
    }

    pub(crate) fn current_bg(self) -> Hsla {
        self.accent.opacity(if self.dark { 0.11 } else { 0.08 })
    }

    pub(crate) fn is_dark(self) -> bool {
        self.dark
    }
}

pub fn apply_theme(mode: ThemeMode, cx: &mut App) {
    apply_theme_with_fonts(
        mode,
        px(crate::config::Appearance::default().ui_font_size as f32),
        None,
        None,
        None,
        CodeTheme::default(),
        CodeContrast::Enhanced,
        false,
        cx,
    );
}

/// The monospace font configured for the code editor, when it is installed.
struct CodeFontOverride(Option<SharedString>);

impl Global for CodeFontOverride {}

/// The family every code surface outside the code editor draws in: code blocks
/// and inline code in documents, code snippets in the UI, and the markdown in
/// the editor's LSP popovers.
pub(crate) fn ui_code_font(cx: &App) -> SharedString {
    cx.try_global::<CodeFontOverride>()
        .and_then(|font| font.0.clone())
        .unwrap_or_else(|| cx.theme().mono_font_family.clone())
}

pub(super) fn code_font_features(ligatures: bool) -> FontFeatures {
    FontFeatures(Arc::new(
        ["calt", "liga", "clig"]
            .map(|tag| (tag.into(), u32::from(ligatures)))
            .into(),
    ))
}

pub(super) fn apply_theme_with_fonts(
    mode: ThemeMode,
    ui_font_size: Pixels,
    ui_font: Option<SharedString>,
    code_font: Option<SharedString>,
    fallbacks: Option<FontFallbacks>,
    code_theme: CodeTheme,
    code_contrast: CodeContrast,
    rainbow_brackets: bool,
    cx: &mut App,
) {
    Theme::change(mode, None, cx);
    let palette = Palette::for_mode(mode);
    let mono_font = kde_monospace().filter(|font| cx.text_system().all_font_names().contains(font));
    cx.set_global(CodeFontOverride(code_font));
    Theme::update(cx, |theme| {
        let mut highlight = code_theme::highlight_theme(
            code_theme,
            code_contrast,
            mode,
            &[palette.bg, palette.elevated, palette.soft],
            rainbow_brackets,
        );
        code_theme::apply_diff_contrast(
            std::sync::Arc::make_mut(&mut highlight),
            code_theme,
            code_contrast,
            mode,
            rainbow_brackets,
        );
        theme.highlight_theme = highlight;
        theme.window_radius = px(10.);
        theme.font_size = ui_font_size;
        theme.control_font_size = ui_font_size;
        theme.mono_font_size = px(13.5);
        theme.hover_inline_code_size = Some(px(12.));
        theme.font_family = ui_font.unwrap_or_else(|| {
            let config = if mode.is_dark() {
                &theme.dark_theme
            } else {
                &theme.light_theme
            };
            config
                .font_family
                .clone()
                .unwrap_or_else(|| ".SystemUIFont".into())
        });
        theme.font_fallbacks = fallbacks;
        if let Some(font) = mono_font {
            theme.mono_font_family = font.into();
        }
        theme.colors.background = palette.bg;
        theme.colors.foreground = palette.ink;
        theme.colors.border = palette.border;
        theme.colors.muted = palette.soft;
        theme.colors.muted_foreground = palette.muted;
        theme.colors.title_bar = palette.elevated;
        theme.colors.title_bar_border = palette.bg;
        theme.colors.accent = palette.accent;
        theme.colors.secondary_foreground = palette.muted;
        theme.colors.primary = palette.accent;
        theme.colors.button_primary = palette.accent;
        theme.colors.button_primary_hover = palette.accent.mix_oklab(palette.ink, 0.94);
        theme.colors.button_primary_active = palette.accent.mix_oklab(palette.ink, 0.88);
        theme.colors.button_primary_foreground = if mode.is_dark() {
            palette.bg
        } else {
            Hsla::white()
        };
        theme.colors.secondary_hover = palette.hover;
        theme.colors.secondary_active = palette.hover;
        theme.colors.button_active = palette.hover.mix_oklab(palette.ink, 0.90);
        theme.colors.button_secondary = palette.hover;
        theme.colors.button_secondary_foreground = palette.ink;
        theme.colors.button_secondary_hover = palette.hover.mix_oklab(palette.ink, 0.94);
        theme.colors.button_secondary_active = theme.colors.button_active;
        theme.colors.ring = palette.accent;
        theme.focus_ring = false;
        theme.colors.link = palette.accent;
        theme.colors.caret = palette.accent;
        theme.colors.selection = palette.accent.opacity(0.23);
        theme.colors.popover = palette.elevated;
        theme.colors.popover_foreground = palette.ink;
        theme.radius = px(8.);
        theme.cursor_blink =
            gpui_base::input::CursorBlink::blinking(std::time::Duration::from_millis(500))
                .with_idle_timeout(std::time::Duration::from_secs(10));
        theme.notification.placement = toast::PLACEMENT;
    });
}

fn kde_monospace() -> Option<String> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let settings = fs::read_to_string(config.join("kdeglobals")).ok()?;
    settings
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[General]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find_map(|(key, value)| {
            (key.trim() == "fixed").then(|| {
                value
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_selection_tiers_track_mode_and_accent() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let mut palette = Palette::for_mode(mode);
            let sel = palette.selection_bg();
            let cur = palette.current_bg();
            assert!(sel.a > cur.a && cur.a > 0.0);
            assert_eq!(sel.h, palette.accent.h);
            assert_eq!(cur.h, palette.accent.h);

            palette.accent = rgb(0x228844).into();
            assert_eq!(palette.selection_bg().h, palette.accent.h);
            assert_eq!(palette.current_bg().h, palette.accent.h);
        }
    }
}
