use gpui::{
    Action, ClipboardItem, Context, DevicePixels, EntityId, Image, ImageFormat, Window, px,
};
use gpui_component::{
    ActiveTheme as _, input::EditorState, native_menu::NativeMenu, notification::NotificationType,
};
use gpui_kit_assets::IconName;
use image::{ImageEncoder as _, codecs::png::PngEncoder};
use rust_i18n::t;

use super::{Workspace, WorkspaceView, code_theme, toast};

const MAX_EDGE: i32 = 8192;
const MAX_PIXELS: i64 = 16 * 1024 * 1024;

#[derive(Action, Clone, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
pub(super) struct CopyCodeScreenshot(pub(super) EntityId);

impl CopyCodeScreenshot {
    pub(super) fn menu(self, menu: NativeMenu, editor: &EditorState) -> NativeMenu {
        menu.menu_with_icon_disabled(
            t!("editor.copy_code_screenshot"),
            IconName::Image,
            !editor.can_capture_code_selection(),
            Box::new(self),
        )
    }
}

impl Workspace {
    pub(super) fn copy_code_screenshot(
        &mut self,
        action: &CopyCodeScreenshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor {
            return;
        }
        let Some(file) = self
            .active_file()
            .filter(|file| file.editor.entity_id() == action.0)
        else {
            return;
        };
        let editor = file.editor.read(cx);
        if !editor.can_capture_code_selection() {
            return;
        }
        let scale = window.scale_factor();
        let Some(snapshot) = editor.code_selection_layout(window, cx, px(MAX_EDGE as f32 / scale))
        else {
            toast::warning(
                window,
                cx,
                t!("editor.code_screenshot_too_large").into_owned(),
            );
            return;
        };
        let dimensions = snapshot
            .size
            .map(|length| DevicePixels((f32::from(length) * scale).ceil() as i32));
        if dimensions.width.0 > MAX_EDGE
            || dimensions.height.0 > MAX_EDGE
            || i64::from(dimensions.width.0) * i64::from(dimensions.height.0) > MAX_PIXELS
        {
            toast::warning(
                window,
                cx,
                t!("editor.code_screenshot_too_large").into_owned(),
            );
            return;
        }
        let background =
            code_theme::surface(self.config.current().appearance.code_theme, cx.theme().mode);
        let image = window
            .rasterize_text(
                dimensions,
                background,
                snapshot.line_height,
                snapshot.lines.iter().map(|(origin, line)| (*origin, line)),
            )
            .and_then(|image| {
                let mut png = Vec::new();
                PngEncoder::new(&mut png).write_image(
                    image.as_raw(),
                    image.width(),
                    image.height(),
                    image::ExtendedColorType::Rgba8,
                )?;
                Ok(Image::from_bytes(ImageFormat::Png, png))
            });
        match image {
            Ok(image) => {
                cx.write_to_clipboard(ClipboardItem::new_image(&image));
                toast::post(
                    toast::Message::new(
                        NotificationType::Success,
                        t!("editor.code_screenshot_copied").into_owned(),
                    )
                    .key("code-screenshot-copied".into())
                    .occlude_background(false)
                    .without_history(),
                    window,
                    cx,
                );
            }
            Err(error) => {
                eprintln!("Could not create code screenshot: {error:#}");
                toast::error(window, cx, t!("editor.code_screenshot_failed").into_owned());
            }
        }
    }
}
