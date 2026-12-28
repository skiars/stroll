use std::path::Path;

use gpui::{AnyElement, Hsla, IntoElement as _, ParentElement as _, Styled as _, div, px, rgb};
use gpui_component::{Icon, Sizable as _};
use gpui_kit_assets::IconName;

use crate::{
    config::FileAssociations, language::resources::LanguageResources, repository::Repository,
};

use super::{Palette, associated_highlight, audio_preview, icon, language_for};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KnownFormat {
    Text,
    Binary,
}

impl KnownFormat {
    pub(super) fn binary_label(self) -> Option<gpui::SharedString> {
        match self {
            Self::Binary => Some(rust_i18n::t!("file_details.binary_type").into()),
            Self::Text => None,
        }
    }
}

pub(super) fn symlink_badge(
    base: AnyElement,
    badge_color: Hsla,
    badge_bg: Hsla,
    size: f32,
) -> AnyElement {
    let badge_icon = (size * 0.54).round().clamp(7., 9.);
    let badge_box = badge_icon + 1.;
    div()
        .relative()
        .size(px(size))
        .flex_shrink_0()
        .child(base)
        .child(
            div()
                .absolute()
                .right(px(-1.))
                .bottom(px(-1.))
                .size(px(badge_box))
                .rounded(px(2.))
                .bg(badge_bg)
                .child(icon(IconName::ArrowUpRight, badge_color, badge_icon)),
        )
        .into_any_element()
}

pub(super) fn file_type_icon(
    repository: Option<&Repository>,
    associations: &FileAssociations,
    path: &Path,
    confirmed: Option<KnownFormat>,
    colors: Palette,
    size: f32,
) -> Icon {
    // File types use a Material-inspired palette on both workspace themes.
    let tint = |light, dark| rgb(if colors.bg.l < 0.5 { dark } else { light }).into();
    let glyph = |name, light, dark| icon(name, tint(light, dark), size);
    let mark = |data: &[u8], light, dark| {
        Icon::default()
            .data(data)
            .with_size(px(size))
            .text_color(tint(light, dark))
            .flex_shrink_0()
    };

    let extension = path.extension().and_then(|extension| extension.to_str());
    let wasm = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("wasm"));
    if confirmed == Some(KnownFormat::Binary) {
        return if wasm {
            mark(include_bytes!("file_icons/wasm.svg"), 0x654ff0, 0xaa9cff)
        } else {
            glyph(IconName::Binary, 0x605187, 0xb5a0e4)
        };
    }
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("AGENTS.md"))
    {
        return glyph(IconName::Bot, 0x0e7067, 0x67d4c3);
    }

    if crate::image_viewer::is_image(path) {
        return glyph(IconName::Image, 0x117065, 0x58c2b6);
    }
    if audio_preview::is_audio(path) {
        return glyph(IconName::Music, 0xa63349, 0xf17d94);
    }
    let resources = LanguageResources::for_file(repository, path);
    let association = associated_highlight(associations, resources, path).map(|(_, syntax)| syntax);
    if association.is_none()
        && confirmed.is_none()
        && let Some(extension) = extension
    {
        if wasm {
            return mark(include_bytes!("file_icons/wasm.svg"), 0x654ff0, 0xaa9cff);
        }
        if [
            "exe", "bin", "dll", "so", "dylib", "a", "lib", "o", "class", "pyc",
        ]
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        {
            return glyph(IconName::Binary, 0x605187, 0xb5a0e4);
        }
    }
    let language = association.as_deref().unwrap_or_else(|| language_for(path));
    match language {
        "markdown" => mark(
            include_bytes!("file_icons/markdown.svg"),
            0x1764b5,
            0x64b5f6,
        ),
        "rust" => glyph(IconName::Cog, 0xb84a22, 0xff8a65),
        "typescript" | "tsx" => mark(
            include_bytes!("file_icons/typescript.svg"),
            0x0b638d,
            0x7ac7f4,
        ),
        "c" if extension == Some("c") || association.is_some() => {
            mark(include_bytes!("file_icons/c.svg"), 0x215ba2, 0x83b7ff)
        }
        "cpp" if matches!(extension, Some("h" | "H" | "hh" | "hpp" | "hxx" | "h++")) => {
            mark(include_bytes!("file_icons/header.svg"), 0x693b9e, 0xc8a3f6)
        }
        "cpp" if extension != Some("mm") || association.is_some() => {
            mark(include_bytes!("file_icons/cpp.svg"), 0x693b9e, 0xc8a3f6)
        }
        "python" => mark(include_bytes!("file_icons/python.svg"), 0x1764a3, 0x78baf4),
        "bash" => glyph(IconName::Terminal, 0x286b37, 0x8ad999),
        "javascript" => mark(
            include_bytes!("file_icons/javascript.svg"),
            0x856000,
            0xf6ca58,
        ),
        "html" => glyph(IconName::Code, 0xa8421c, 0xff986c),
        "css" => glyph(IconName::Hash, 0x087183, 0x71d2e4),
        "cmake" => glyph(IconName::Construction, 0xa84231, 0xff9a81),
        "json" | "jsonc" => glyph(IconName::Braces, 0x926100, 0xf9bd50),
        "toml" => mark(include_bytes!("file_icons/toml.svg"), 0xaa3135, 0xf17b7d),
        "yaml" => glyph(IconName::FileCog, 0xaa3135, 0xf17b7d),
        "lean4" | "lean" => mark(include_bytes!("file_icons/lean.svg"), 0x3949ab, 0x8c9eff),
        "ini" | "conf" | "dotenv" | "ignore" => glyph(IconName::FileCog, 0x4e6480, 0x92aecf),
        "diff" => glyph(IconName::FileDiff, 0x4e6480, 0x92aecf),
        "text" if association.is_none() && resources.is_source_file(path) => {
            icon(IconName::FileCode, colors.muted, size)
        }
        "text" => Icon::default()
            .data(include_bytes!("file_icons/text.svg"))
            .with_size(px(size))
            .text_color(colors.muted)
            .flex_shrink_0(),
        _ => icon(IconName::FileCode, colors.muted, size),
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn file_icons_render_at_tree_and_tab_sizes() -> anyhow::Result<()> {
    use std::sync::Arc;

    use gpui::{
        AppContext as _, Context, HeadlessAppContext, ParentElement as _, Render, Window, div, size,
    };
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;

    use crate::config::ConfigFile;

    struct IconProbe {
        config: ConfigFile,
        name: &'static str,
        confirmed: Option<KnownFormat>,
        mode: ThemeMode,
        size: f32,
    }

    impl Render for IconProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let colors = Palette::for_mode(self.mode);
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(colors.bg)
                .child(file_type_icon(
                    None,
                    &self.config.file_associations,
                    Path::new(self.name),
                    self.confirmed,
                    colors,
                    self.size,
                ))
        }
    }

    let fixture = tempfile::tempdir()?;
    let path = fixture.path().join("config.toml");
    std::fs::write(
        &path,
        concat!(
            "[files.associations]\n",
            "\"*.ux\" = \"html\"\n",
            "\"photo.png\" = \"html\"\n",
            "\"mapped.bin\" = \"html\"\n",
            "\"mapped.wasm\" = \"html\"\n",
        ),
    )?;
    let config = ConfigFile::load(Some(path));
    let mut app = HeadlessAppContext::with_platform(
        crate::test_support::text_system(true),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(gpui_component::init);
    let mut probe = None;
    let window = app.open_window(size(px(160.), px(80.)), |_, cx| {
        let view = cx.new(|_| IconProbe {
            config,
            name: "mapped.ux",
            confirmed: None,
            mode: ThemeMode::Light,
            size: 15.,
        });
        probe = Some(view.clone());
        view
    })?;
    let probe = probe.unwrap();
    let mut paint = |name, confirmed, mode, size| -> anyhow::Result<_> {
        app.update(|cx| {
            probe.update(cx, |probe, cx| {
                probe.name = name;
                probe.confirmed = confirmed;
                probe.mode = mode;
                probe.size = size;
                cx.notify();
            })
        });
        app.run_until_parked();
        app.capture_screenshot(window.into())
    };
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        for size in [15., 12.] {
            let mut render = |name| paint(name, None, mode, size);
            let text = render("reference.txt")?;
            let wasm = render("module.wasm")?;
            let binary = render("payload.bin")?;
            let python = render("app.py")?;
            let lean = render("Main.lean")?;
            let icons = [&text, &wasm, &binary, &python, &lean];
            for (index, icon) in icons.iter().enumerate() {
                assert!(icon.pixels().any(|pixel| pixel != icon.get_pixel(0, 0)));
                assert!(!icons[..index].contains(icon));
            }
            assert!(render("module.WASM")? == wasm);
            assert!(render("stroll.EXE")? == binary);
            assert!(render("library.so")? == binary);
            assert!(render("app.pyi")? == python);
            assert!(render("module.wat")? == text);

            let html = render("reference.html")?;
            assert!(render("mapped.ux")? == html);
            assert!(render("mapped.bin")? == html);
            assert!(render("mapped.wasm")? == html);
            assert!(text != html);
            let image = render("reference.png")?;
            assert!(render("photo.png")? == image);
            assert!(image != html);
            assert!(paint("no-extension", Some(KnownFormat::Binary), mode, size)? == binary);
            assert!(paint("mapped.bin", Some(KnownFormat::Binary), mode, size)? == binary);
            assert!(paint("mapped.bin", Some(KnownFormat::Text), mode, size)? == html);
        }
    }
    Ok(())
}
