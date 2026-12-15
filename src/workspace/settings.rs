use rust_i18n::t;

mod shortcut_page;

use std::{borrow::Cow, rc::Rc, time::Duration};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme, AxisExt as _, Disableable as _, Icon, IndexPath, Root, Side, Sizable as _,
    StyledExt as _, TitleBar,
    accordion::Accordion,
    button::ButtonVariants as _,
    h_flex,
    highlighter::HighlightTheme,
    input::{Input, InputContentType, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    setting::{
        AnySettingField, NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage,
        Settings,
    },
    tooltip::label_with_overflow_tooltip,
    v_flex, window_corner_radii,
};

use super::{
    CloseSettings, ToggleSettings, Workspace, WorkspaceView, action_button, apply_theme_with_fonts,
    associated_highlight, config_watch, shortcuts, source_highlighter_factory, ui_scale,
};
use crate::{
    agent::{AgentProbeResult, AgentProfile, AgentProtocol, discovery::probe_profiles},
    config::{
        CodeContrast, CodeTheme, Config, ConfigFile, DiffLayout, EDITOR_LINE_HEIGHT_RANGE,
        EDITOR_TAB_SIZE_RANGE, FONT_SIZE_MAX, FONT_SIZE_MIN, LspMemoryGuard, Theme,
        UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN, UI_SCALE_DEFAULT, UI_SCALE_MAX, UI_SCALE_MIN,
    },
    language::CommandSource,
    locale::Language,
    lsp::LanguageServer,
};
use gpui_kit_assets::IconName;

const CONTROL_LINE_HEIGHT: Pixels = px(18.);
const DESCRIPTION_FONT_SIZE: Pixels = px(12.);
const DESCRIPTION_LINE_HEIGHT: Pixels = px(17.);
const SAVED_API_KEY_MASK: &str = "••••••••";

/// The code color preview uses the same syntax captures as the editor.
// The Web reading controls use the same sample and token roles.
const CODE_PREVIEW: &[&[(&str, &str)]] = &[
    &[("// Read source without losing meaning.", "comment")],
    &[
        ("interface", "keyword"),
        (" ", ""),
        ("Reader", "type.interface.lsp.1"),
        ("<", ""),
        ("T", "type.parameter.lsp.0"),
        ("> {", ""),
    ],
    &[
        ("  ", ""),
        ("readonly", "keyword.modifier"),
        (" ", ""),
        ("name", "property.lsp.3"),
        (": ", ""),
        ("string", "type.builtin"),
        (";", ""),
    ],
    &[
        ("  ", ""),
        ("read", "function.method.lsp.1"),
        ("(", ""),
        ("input", "variable.special.lsp.0"),
        (": ", ""),
        ("T", "type.parameter.lsp.0"),
        ("): ", ""),
        ("number", "type.builtin"),
        (";", ""),
    ],
    &[("}", "")],
    &[
        ("const", "keyword"),
        (" ", ""),
        ("LIMIT", "constant.lsp.0"),
        (" = ", ""),
        ("42", "number"),
        (";", ""),
    ],
    &[
        ("const", "keyword"),
        (" ", ""),
        ("sample", "variable.lsp.2"),
        (" = [", ""),
        ("\"current\"", "string"),
        (", ", ""),
        ("true", "boolean"),
        (", ", ""),
        ("false", "boolean"),
        ("];", ""),
    ],
    &[
        ("source", "namespace.lsp.0"),
        (".", ""),
        ("read", "function.lsp.0"),
        ("(", ""),
        ("sample", "variable.lsp.2"),
        (");", ""),
    ],
    &[
        ("class", "keyword"),
        (" ", ""),
        ("Source", "type.lsp.1"),
        (" {", ""),
    ],
    &[
        ("  ", ""),
        ("static", "keyword.modifier"),
        (" ", ""),
        ("create", "function.method.lsp.1"),
        ("() { ", ""),
        ("return", "keyword.return"),
        (" ", ""),
        ("new", "keyword.modifier"),
        (" ", ""),
        ("Source", "type.lsp.0"),
        ("(); }", ""),
    ],
    &[
        ("  ", ""),
        ("read", "function.method.lsp.1"),
        ("(", ""),
        ("input", "variable.special.lsp.0"),
        (": ", ""),
        ("string", "type.builtin"),
        (") {", ""),
    ],
    &[
        ("    ", ""),
        ("const", "keyword"),
        (" ", ""),
        ("size", "variable.lsp.2"),
        (" = ", ""),
        ("input", "variable.special.lsp.0"),
        (".", ""),
        ("length", "property.lsp.0"),
        (";", ""),
    ],
    &[
        ("    ", ""),
        ("return", "keyword.return"),
        (" ", ""),
        ("size", "variable.lsp.2"),
        (" > ", ""),
        ("LIMIT", "constant.lsp.0"),
        (" ? ", ""),
        ("0", "number"),
        (" : ", ""),
        ("size", "variable.lsp.2"),
        (";", ""),
    ],
    &[("  }", "")],
    &[("}", "")],
];

pub(super) struct SettingsWindow {
    pub(super) handle: AnyWindowHandle,
    pub(super) page: WeakEntity<SettingsPage>,
}

pub(super) struct SettingsPage {
    store: std::sync::Arc<crate::repository::Store>,
    config: ConfigFile,
    owner: WeakEntity<Workspace>,
    owner_window: Option<AnyWindowHandle>,
    draft: Entity<Config>,
    base: Config,
    focus: FocusHandle,
    title: SharedString,
    ai_base: Entity<InputState>,
    ai_model: Entity<InputState>,
    ai_key: Entity<InputState>,
    ai_saving: bool,
    ai_fetching_models: bool,
    ai_models: Option<(
        Entity<SelectState<SearchableVec<ModelChoice>>>,
        Subscription,
    )>,
    ai_models_error: Option<String>,
    code_preview_open: bool,
    error: Option<String>,
    save_task: Task<()>,
    shortcut_filter: Entity<InputState>,
    shortcut_recording: Option<shortcut_page::Recording>,
    shortcut_error: Option<String>,
    agent_probing: bool,
    agent_probes: Vec<AgentProbeResult>,
    agent_probe_task: Task<()>,
    agent_editing_id: Option<String>,
    agent_profile_id: Entity<InputState>,
    agent_profile_label: Entity<InputState>,
    agent_profile_protocol: AgentProtocol,
    agent_profile_command: Entity<InputState>,
    agent_profile_args: Entity<InputState>,
    agent_profile_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
struct FontChoice {
    family: SharedString,
    default_key: Option<&'static str>,
}

const FONT_CHOICE_SIZE: Pixels = px(13.5);

impl SelectItem for FontChoice {
    type Value = SharedString;

    fn title(&self) -> SharedString {
        if let Some(key) = self.default_key {
            crate::locale::text(key).into()
        } else {
            self.family.clone()
        }
    }

    fn value(&self) -> &SharedString {
        &self.family
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        label_with_overflow_tooltip(self.title())
            .text_size(FONT_CHOICE_SIZE)
            .line_height(CONTROL_LINE_HEIGHT)
    }
}

type FontChoices = SearchableVec<FontChoice>;

struct FontPicker {
    select: Entity<SelectState<FontChoices>>,
    _subscription: Subscription,
    choices: Vec<FontChoice>,
    label_width: Option<(Font, SharedString, Pixels)>,
}

impl FontPicker {
    fn menu_width(&mut self, window: &Window, cx: &App) -> Pixels {
        let mut font = gpui::font(cx.theme().font_family.clone());
        font.fallbacks = cx.theme().font_fallbacks.clone();
        let default_label = self
            .choices
            .first()
            .map(SelectItem::title)
            .unwrap_or_default();
        let width = match &self.label_width {
            Some((cached_font, cached_default_label, width))
                if *cached_font == font && *cached_default_label == default_label =>
            {
                *width
            }
            _ => {
                let width = self
                    .choices
                    .iter()
                    .map(|choice| {
                        let label = choice.title();
                        let mut run = window.text_style().to_run(label.len());
                        run.font = font.clone();
                        window
                            .text_system()
                            .shape_text(label, FONT_CHOICE_SIZE, &[run], None, None)
                    })
                    .filter_map(Result::ok)
                    .flatten()
                    .map(|line| line.size(FONT_CHOICE_SIZE).width)
                    .fold(px(0.), Pixels::max);
                self.label_width = Some((font, default_label, width));
                width
            }
        };
        // Leave room for the row padding, check mark, and popup edges.
        width.ceil() + rems(2.).to_pixels(window.rem_size()) + px(10.)
    }
}

#[derive(Clone)]
struct ModelChoice(String);

impl SelectItem for ModelChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.0.clone().into()
    }

    fn value(&self) -> &String {
        &self.0
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        label_with_overflow_tooltip(self.title())
    }
}

impl Theme {
    pub(super) const MODES: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(super) fn label(self) -> Cow<'static, str> {
        match self {
            Self::System => t!("common.system"),
            Self::Light => t!("settings.light"),
            Self::Dark => t!("settings.dark"),
        }
    }

    pub(super) fn icon(self) -> Icon {
        match self {
            Self::System => Icon::default().path("icons/sun-moon.svg"),
            Self::Light => Icon::new(IconName::Sun),
            Self::Dark => Icon::new(IconName::Moon),
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }
}

impl CodeTheme {
    pub(super) fn label(self) -> Cow<'static, str> {
        match self {
            Self::Prism => t!("settings.code_theme_prism"),
            Self::Orchard => t!("settings.code_theme_orchard"),
            Self::Spectrum => t!("settings.code_theme_spectrum"),
            Self::Neon => t!("settings.code_theme_neon"),
            Self::Lilac => t!("settings.code_theme_lilac"),
            Self::LilacWhite => t!("settings.code_theme_lilac_white"),
            Self::Balanced => t!("settings.code_theme_balanced"),
            Self::Paper => t!("settings.code_theme_paper"),
        }
    }
}

impl CodeContrast {
    pub(super) fn label(self) -> Cow<'static, str> {
        match self {
            Self::Standard => t!("settings.code_contrast_standard"),
            Self::Enhanced => t!("settings.code_contrast_enhanced"),
            Self::High => t!("settings.code_contrast_high"),
        }
    }
}

impl Workspace {
    pub(super) fn toggle_settings(
        &mut self,
        _: &ToggleSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_global::<super::app_coordinator::AppCoordinator>() {
            let handle = window.window_handle();
            let entity = cx.entity();
            cx.defer(move |cx| {
                super::app_coordinator::AppCoordinator::toggle_settings(Some((handle, entity)), cx);
            });
            return;
        }
        if let Some(settings) = &self.settings
            && settings
                .handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }

        let owner = cx.entity();
        window.defer(cx, move |window, cx| {
            if owner
                .read(cx)
                .settings
                .as_ref()
                .is_some_and(|settings| cx.windows().contains(&settings.handle))
            {
                return;
            }
            let draft = cx.new(|cx| owner.read(cx).config.current().clone());
            let mut options = TitleBar::window_options();
            if let Some(titlebar) = &mut options.titlebar {
                titlebar.title = Some(t!("common.settings").into());
            }
            options.app_id = Some("io.stroll.Stroll".into());
            options.window_decorations = Some(WindowDecorations::Client);
            options.window_min_size = Some(size(px(560.), px(400.)));
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                window.display(cx).map(|display| display.id()),
                size(px(720.), px(520.)),
                cx,
            )));
            let owner_window = window.window_handle();
            let mut settings_page = None;
            let result = cx.open_window(options, |window, cx| {
                let page =
                    cx.new(|cx| SettingsPage::new(owner.clone(), owner_window, draft, window, cx));
                let weak = page.downgrade();
                settings_page = Some(weak.clone());
                window.on_window_should_close(cx, move |_, cx| {
                    weak.update(cx, |page, cx| page.save_now(cx))
                        .unwrap_or(true)
                });
                cx.new(|cx| Root::new(page, window, cx))
            });
            match result {
                Ok(handle) => owner.update(cx, |owner, _| {
                    owner.settings = Some(SettingsWindow {
                        handle: handle.into(),
                        page: settings_page.unwrap(),
                    });
                }),
                Err(error) => {
                    _ = window.prompt(
                        PromptLevel::Warning,
                        &t!("settings.open_failed"),
                        Some(&format!("{error:#}")),
                        &[PromptButton::new(t!("common.ok"))],
                        cx,
                    );
                }
            }
        });
    }

    pub fn request_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.tab_bar.confirming_close || !self.saving.is_empty() {
            return false;
        }
        let dirty = if self.standalone_state.standalone {
            self.tabs
                .paths()
                .iter()
                .filter(|path| self.tab_is_dirty(path))
                .cloned()
                .collect()
        } else {
            self.dirty_untitled_tabs()
        };
        if !dirty.is_empty() {
            self.capture_session(cx);
            self.tab_bar.after_tab_close = Some(super::AfterTabClose::Window);
            self.close_tabs(dirty, window, cx);
            return false;
        }
        if !self.flush_before_close(window, cx) {
            return false;
        }
        if let Some(settings) = &self.settings
            && cx.windows().contains(&settings.handle)
            && let Some(page) = settings.page.upgrade()
        {
            let handle = settings.handle;
            let page_state = page.read(cx);
            let result = if page_state.conflicts_with(&self.config, cx) {
                Err(anyhow::anyhow!(t!("settings.config_conflict")))
            } else {
                let base = page_state.base.clone();
                self.commit_settings_draft(page_state.draft.read(cx).clone(), &base, window, cx)
            };
            if let Err(error) = result {
                page.update(cx, |page, cx| page.show_save_error(error, cx));
                _ = handle.update(cx, |_, window, _| window.activate_window());
                return false;
            }
            _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        self.settings = None;
        self.audio_preview.stop();
        self.detach_all_language_services(cx);
        self.save_window_geometry(window);
        true
    }

    pub(super) fn cycle_theme(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_theme_step(window, cx);
    }

    pub(super) fn cycle_theme_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let base = self.config.current().clone();
        let mut config = base.clone();
        config.appearance.theme = config.appearance.theme.next();
        let theme = config.appearance.theme;
        match self.commit_settings(config, window, cx) {
            Ok(()) => {
                if let Some(settings) = &self.settings {
                    _ = settings.page.update(cx, |page, cx| {
                        if page.base == base {
                            page.base.appearance.theme = theme;
                            page.draft.update(cx, |draft, cx| {
                                draft.appearance.theme = theme;
                                cx.notify();
                            });
                        }
                    });
                }
            }
            Err(error) => {
                _ = window.prompt(
                    PromptLevel::Warning,
                    &t!("settings.theme_save_failed"),
                    Some(&format!("{error:#}")),
                    &[PromptButton::new(t!("common.ok"))],
                    cx,
                );
            }
        }
    }

    pub(super) fn toggle_vim_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let base = self.config.current().clone();
        let mut draft = base.clone();
        let enabled = !base.keyboard.vim_mode;
        draft.keyboard.vim_mode = enabled;
        match self.commit_settings(draft, window, cx) {
            Ok(()) => {
                if let Some(settings) = &self.settings {
                    _ = settings.page.update(cx, |page, cx| {
                        if page.base == base {
                            page.base.keyboard.vim_mode = enabled;
                            page.draft.update(cx, |draft, cx| {
                                draft.keyboard.vim_mode = enabled;
                                cx.notify();
                            });
                        }
                    });
                }
                if self.view == WorkspaceView::Editor && !self.terminal_maximized() {
                    self.focus_workspace_content(None, window, cx);
                }
            }
            Err(error) => self.show_error(error, window, cx),
        }
    }

    pub(super) fn commit_settings(
        &mut self,
        draft: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let previous = self.config.clone();
        if &draft == previous.current() {
            return Ok(());
        }
        for (name, old_name) in [
            (
                &draft.editor.font_family,
                &previous.current().editor.font_family,
            ),
            (
                &draft.appearance.ui_font_family,
                &previous.current().appearance.ui_font_family,
            ),
            (
                &draft.appearance.fallback_font_family,
                &previous.current().appearance.fallback_font_family,
            ),
        ] {
            if name != old_name && !name.is_empty() && installed_font(name, cx).is_none() {
                anyhow::bail!(t!("settings.font_missing", name = name));
            }
        }
        if draft.keyboard.shortcuts != previous.current().keyboard.shortcuts {
            shortcuts::validate(&draft.keyboard.shortcuts, cx)?;
        }
        self.config.save(draft)?;
        config_watch::publish(&self.config, cx);
        self.apply_config(&previous, window, cx);
        Ok(())
    }

    fn commit_settings_draft(
        &mut self,
        draft: Config,
        base: &Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        if &draft == base || &draft == self.config.current() {
            return Ok(());
        }
        anyhow::ensure!(
            base == self.config.current(),
            t!("settings.config_conflict")
        );
        self.commit_settings(draft, window, cx)
    }

    pub(super) fn configured_editor_font(config: &Config, cx: &App) -> Option<SharedString> {
        installed_font(&config.editor.font_family, cx)
    }

    pub(super) fn configured_terminal_font(config: &Config, cx: &App) -> Option<SharedString> {
        installed_font(&config.terminal.font_family, cx)
    }

    pub(super) fn apply_appearance(&self, window: &Window, cx: &mut App) {
        let config = self.config.current();
        let appearance = &config.appearance;
        let mode = match appearance.theme {
            Theme::System => window.appearance().into(),
            Theme::Light => gpui_component::ThemeMode::Light,
            Theme::Dark => gpui_component::ThemeMode::Dark,
        };
        let ui_font = installed_font(&appearance.ui_font_family, cx);
        let code_font = Self::configured_editor_font(config, cx);
        let fallbacks = installed_font(&appearance.fallback_font_family, cx)
            .map(|family| FontFallbacks::from_fonts(vec![family.to_string()]));
        apply_theme_with_fonts(
            mode,
            px(appearance.ui_font_size as f32),
            ui_font,
            code_font,
            fallbacks,
            appearance.code_theme,
            appearance.code_contrast,
            config.editor.rainbow_brackets,
            cx,
        );
        cx.set_smooth_scrolling(appearance.smooth_scroll);
        cx.set_text_rendering_preference(appearance.text_rendering);
    }

    pub(super) fn apply_config(
        &mut self,
        previous_file: &ConfigFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = previous_file.current();
        if previous.keyboard != self.config.current().keyboard {
            self.reset_vim(cx);
        }
        let config = self.config.current();
        if previous.notifications != config.notifications {
            super::toast::Messages::set_do_not_disturb(
                &self.messages,
                config.notifications.do_not_disturb,
                window,
                cx,
            );
        }
        if previous.files != config.files {
            let associations = &self.config.file_associations;
            let mut updated_detected = Vec::new();
            for (path, file) in &self.files {
                if file.language_override.is_some() {
                    continue;
                }
                let resources = self.source_resources(path);
                let scoped = resources.scoped_syntax(&file.editor.read(cx).language_name());
                let previous =
                    associated_highlight(&previous_file.file_associations, resources, path)
                        .map(|(_, syntax)| syntax)
                        .or_else(|| scoped.clone());
                let next = associated_highlight(associations, resources, path)
                    .map(|(_, syntax)| syntax)
                    .or(scoped);
                if previous != next {
                    updated_detected.push((
                        path.clone(),
                        SharedString::from(self.auto_detected_language_id(path, &file.committed)),
                    ));
                    file.editor.update(cx, |editor, cx| {
                        editor.set_highlighter_factory(source_highlighter_factory(next), cx);
                        editor.apply_highlighter_fold_candidates(Vec::new(), cx);
                        editor.prepare_language(window, cx);
                    });
                }
            }
            for (path, detected) in updated_detected {
                if let Some(file) = self.files.get_mut(&path) {
                    file.detected_language = detected;
                }
            }
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| {
                    panel.refresh_file_associations(
                        associations,
                        self.repository.as_deref(),
                        window,
                        cx,
                    );
                });
            }
        }
        if previous.ai != config.ai {
            self.ai.configure(config.ai.clone());
            for file in self.files.values() {
                file.editor
                    .update(cx, |editor, cx| editor.clear_hover_state(cx));
            }
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| panel.ai_settings_changed(cx));
            }
        }
        ui_scale::apply_and_notify(config.appearance.ui_scale_percent, window, cx);
        let mut previous_appearance = previous.appearance.clone();
        previous_appearance.ui_scale_percent = config.appearance.ui_scale_percent;
        previous_appearance.ui_font_size = config.appearance.ui_font_size;
        previous_appearance.gradient_title_bar = config.appearance.gradient_title_bar;
        previous_appearance.throttle_inactive_windows = config.appearance.throttle_inactive_windows;
        previous_appearance.file_tree_sticky_scroll = config.appearance.file_tree_sticky_scroll;
        previous_appearance.file_tree_horizontal_scroll =
            config.appearance.file_tree_horizontal_scroll;
        if previous.appearance.file_tree_horizontal_scroll
            != config.appearance.file_tree_horizontal_scroll
        {
            self.tree_horizontal = Default::default();
        }
        let mut appearance_applied = false;
        if previous_appearance != config.appearance {
            self.apply_appearance(window, cx);
            appearance_applied = true;
        } else if previous.appearance.ui_font_size != config.appearance.ui_font_size {
            let size = px(config.appearance.ui_font_size as f32);
            gpui_component::Theme::update(cx, |theme| {
                theme.font_size = size;
                theme.control_font_size = size;
            });
        }
        if previous.docs != config.docs {
            if let Some(doc) = &self.doc {
                doc.update(cx, |reader, cx| reader.set_typography(config.docs, cx));
            }
            self.update_preview_typography(config.docs, cx);
        }
        if previous.editor.font_family != config.editor.font_family {
            self.editor_font = Self::configured_editor_font(config, cx);
            // Documents and the LSP popovers take their code font from the
            // same setting, so the theme has to be re-applied with it.
            if !appearance_applied {
                self.apply_appearance(window, cx);
                appearance_applied = true;
            }
        }
        if previous.editor.font_family != config.editor.font_family
            || previous.editor.ligatures != config.editor.ligatures
        {
            let font = self.source_font(cx);
            for view in self.large_files.values() {
                view.update(cx, |view, cx| view.set_font(font.clone(), cx));
            }
        }
        if previous.terminal.font_family != config.terminal.font_family {
            self.terminal_font = Self::configured_terminal_font(config, cx);
        }
        if previous.editor.line_height != config.editor.line_height
            && let Some(panel) = &self.git
        {
            panel.update(cx, |_, cx| cx.notify());
        }
        let wrap_or_indent_changed = previous.editor.soft_wrap != config.editor.soft_wrap
            || previous.editor.tab_size != config.editor.tab_size
            || previous.editor.hard_tabs != config.editor.hard_tabs
            || previous.editor.detect_indentation != config.editor.detect_indentation
            || previous.editor.languages != config.editor.languages;
        if previous.editor.line_numbers != config.editor.line_numbers {
            for file in self.files.values_mut() {
                file.line_numbers = config.editor.line_numbers;
                file.editor.update(cx, |editor, cx| {
                    editor.set_line_number(config.editor.line_numbers, window, cx)
                });
            }
        }
        if previous.editor.inlay_hints != config.editor.inlay_hints {
            let enabled = config.editor.inlay_hints;
            for file in self.files.values() {
                file.inlay_hints.set_enabled(enabled, cx);
            }
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| {
                    panel.set_inlay_hints_enabled(enabled, window, cx)
                });
            }
        }
        if previous.git != config.git
            && let Some(panel) = &self.git
        {
            panel.update(cx, |panel, cx| {
                panel.apply_settings(previous.git, config.git, window, cx)
            });
        }
        if previous.appearance.gradient_title_bar != config.appearance.gradient_title_bar
            && let Some(panel) = &self.git
        {
            panel.update(cx, |panel, cx| {
                panel.set_project_gradient(config.appearance.gradient_title_bar, cx);
            });
        }
        if previous.appearance.language != config.appearance.language
            && config.appearance.language.activate()
        {
            self.repository_ui.refresh_language(window, cx);
            if let Some(reader) = &self.doc {
                reader.update(cx, |reader, cx| reader.refresh_language(window, cx));
            }
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| panel.refresh_language(window, cx));
            }
            cx.refresh_windows();
        }
        let rainbow_brackets_changed =
            previous.editor.rainbow_brackets != config.editor.rainbow_brackets;
        let agent_changed = previous.agent != config.agent;
        let lsp_guard_changed = previous.lsp.memory_guard != config.lsp.memory_guard
            || previous.lsp.memory_limit_mb != config.lsp.memory_limit_mb;
        if previous.editor.selection_highlight != config.editor.selection_highlight {
            self.refresh_active_selection_highlight(window, cx);
        }
        if rainbow_brackets_changed {
            if !appearance_applied {
                self.apply_appearance(window, cx);
            }
            cx.refresh_windows();
        }
        if agent_changed {
            self.on_agent_config_changed(window, cx);
        }
        if lsp_guard_changed {
            super::language_service::LspRegistry::evaluate_in_app(cx);
        }
        if wrap_or_indent_changed {
            let paths: Vec<std::path::PathBuf> = self.files.keys().cloned().collect();
            for path in paths {
                self.recompute_file_indentation_and_wrap(&path, window, cx);
            }
            if let Some(panel) = self.git.clone() {
                panel.update(cx, |panel, cx| panel.sync_source_indentation(None, cx));
            }
        }
        cx.notify();
    }
}

fn installed_font(name: &str, cx: &App) -> Option<SharedString> {
    if name.is_empty() {
        return None;
    }
    cx.text_system()
        .all_font_names()
        .into_iter()
        .find(|font| font == name)
        .map(Into::into)
}

impl SettingsPage {
    fn new(
        owner: Entity<Workspace>,
        owner_window: AnyWindowHandle,
        draft: Entity<Config>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (store, config) = {
            let ws = owner.read(cx);
            (ws.store.clone(), ws.config.clone())
        };
        Self::new_global(
            store,
            config,
            owner.downgrade(),
            Some(owner_window),
            draft,
            window,
            cx,
        )
    }

    pub(super) fn new_global(
        store: std::sync::Arc<crate::repository::Store>,
        config: ConfigFile,
        owner: WeakEntity<Workspace>,
        owner_window: Option<AnyWindowHandle>,
        draft: Entity<Config>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let config = config_watch::ensure_watched(config, cx);
        shortcuts::initialize(&config, cx);
        ui_scale::apply(draft.read(cx).appearance.ui_scale_percent, window, cx);
        let changes = cx.observe_in(&draft, window, |page, _, window, cx| {
            page.save_task = cx.spawn_in(window, async move |page, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(450))
                    .await;
                _ = page.update(cx, |page, cx| page.save_now(cx));
            });
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |page, window, cx| {
            if !window.is_window_active() && page.shortcut_recording.take().is_some() {
                cx.notify();
            }
        });
        let mut subscriptions = vec![changes, activation];
        let shortcut_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("shortcut.filter")));
        subscriptions.push(
            cx.subscribe(&shortcut_filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
        if let Some(owner_entity) = owner.upgrade() {
            let owner_changes = cx.observe_in(&owner_entity, window, |page, owner, window, cx| {
                let config = owner.read(cx).config.clone();
                page.handle_external_config(&config, window, cx);
            });
            subscriptions.push(owner_changes);
        }
        let config_changes =
            cx.observe_global_in::<config_watch::ConfigSources>(window, |page, window, cx| {
                if let Some(latest) = cx
                    .global::<config_watch::ConfigSources>()
                    .latest(&page.config)
                    .cloned()
                {
                    page.config = latest.clone();
                    page.handle_external_config(&latest, window, cx);
                }
            });
        subscriptions.push(config_changes);
        let base = draft.read(cx).clone();
        let ai = draft.read(cx).ai.clone();
        let key_placeholder = if ai.has_key_for(&ai.base_url) {
            SAVED_API_KEY_MASK
        } else {
            ""
        };
        let ai_base = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(ai.base_url)
                .placeholder("https://api.openai.com/v1")
        });
        let ai_model = cx.new(|cx| InputState::new(window, cx).default_value(ai.model));
        let ai_key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(key_placeholder)
        });
        let base_changes = cx.subscribe_in(&ai_base, window, |page, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                page.refresh_ai_key_mask(window, cx);
                page.clear_ai_models(cx);
            }
        });
        let key_changes = cx.subscribe(&ai_key, |page, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                page.clear_ai_models(cx);
            }
        });
        subscriptions.push(base_changes);
        subscriptions.push(key_changes);
        let agent_profile_id = cx.new(|cx| InputState::new(window, cx));
        let agent_profile_label = cx.new(|cx| InputState::new(window, cx));
        let agent_profile_command = cx.new(|cx| InputState::new(window, cx));
        let agent_profile_args = cx.new(|cx| InputState::new(window, cx));
        let mut page = Self {
            ai_base,
            ai_model,
            ai_key,
            ai_saving: false,
            ai_fetching_models: false,
            ai_models: None,
            ai_models_error: None,
            store,
            config,
            owner,
            owner_window,
            draft,
            base,
            focus,
            title: t!("common.settings").into(),
            code_preview_open: false,
            error: None,
            save_task: Task::ready(()),
            shortcut_filter,
            shortcut_recording: None,
            shortcut_error: None,
            agent_probing: false,
            agent_probes: Vec::new(),
            agent_probe_task: Task::ready(()),
            agent_editing_id: None,
            agent_profile_id,
            agent_profile_label,
            agent_profile_protocol: AgentProtocol::PiRpc,
            agent_profile_command,
            agent_profile_args,
            agent_profile_error: None,
            _subscriptions: subscriptions,
        };
        page.probe_agent_profiles(window, cx);
        page
    }

    fn handle_external_config(
        &mut self,
        config: &ConfigFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let percent = config.current().appearance.ui_scale_percent;
        ui_scale::apply_and_notify(percent, window, cx);
        self.sync_ui_scale(config, cx);
        if self.conflicts_with(config, cx) {
            self.save_task = Task::ready(());
        } else if &self.base != config.current() {
            self.use_current_config(config.current().clone(), false, window, cx);
        }
        cx.notify();
    }

    pub(super) fn current_config(&self, cx: &App) -> ConfigFile {
        if let Some(owner) = self.owner.upgrade() {
            return owner.read(cx).config.clone();
        }
        if let Some(latest) = cx
            .try_global::<config_watch::ConfigSources>()
            .and_then(|sources| sources.latest(&self.config))
        {
            return latest.clone();
        }
        self.config.clone()
    }

    fn live_workspace(&self, cx: &App) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        if let (Some(handle), Some(ws)) = (self.owner_window, self.owner.upgrade())
            && cx.windows().contains(&handle)
        {
            return Some((handle, ws));
        }
        super::app_coordinator::AppCoordinator::active_workspace_and_window(cx)
    }

    pub(super) fn workspace(&self, cx: &App) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        self.live_workspace(cx)
    }

    pub(super) fn adjust_ui_scale_direct(
        &mut self,
        percent: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let mut config = self.current_config(cx);
        let mut next = config.current().clone();
        next.appearance.ui_scale_percent = percent;
        config.save(next.clone())?;
        config_watch::publish(&config, cx);
        self.config = config;
        self.handle_external_config(&self.config.clone(), window, cx);
        Ok(())
    }

    fn sync_ui_scale(&mut self, config: &ConfigFile, cx: &mut Context<Self>) {
        let current = config.current();
        let previous = self.base.appearance.ui_scale_percent;
        let next = current.appearance.ui_scale_percent;
        if next == previous || config.load_error.is_some() {
            return;
        }
        let mut base = self.base.clone();
        base.appearance.ui_scale_percent = next;
        let draft = self.draft.read(cx).appearance.ui_scale_percent;
        if &base == current && (draft == previous || draft == next) {
            self.base = base;
            if draft != next {
                self.draft.update(cx, |draft, cx| {
                    draft.appearance.ui_scale_percent = next;
                    cx.notify();
                });
            }
        }
    }

    fn conflicts_with(&self, config: &ConfigFile, cx: &App) -> bool {
        let current = config.current();
        let draft = self.draft.read(cx);
        let ai_editing = || {
            self.ai_base.read(cx).value().as_str() != self.base.ai.base_url
                || self.ai_model.read(cx).value().as_str() != self.base.ai.model
                || self.ai_key.read(cx).text().len() != 0
        };
        if config.load_error.is_some() {
            return draft != &self.base || ai_editing();
        }
        &self.base != current
            && (draft != &self.base && draft != current
                || self.base.ai != current.ai && ai_editing())
    }

    fn use_current_config(
        &mut self,
        current: Config,
        discard_ai_draft: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let update_ai = self.base.ai != current.ai || discard_ai_draft;
        self.base = current.clone();
        self.shortcut_error = None;
        self.shortcut_recording = None;
        self.error = None;
        self.save_task = Task::ready(());
        if self.draft.read(cx) != &current {
            self.draft.update(cx, |draft, cx| {
                *draft = current.clone();
                cx.notify();
            });
        }
        if update_ai {
            self.ai_base.update(cx, |state, cx| {
                state.set_value(current.ai.base_url, window, cx)
            });
            self.ai_model.update(cx, |state, cx| {
                state.set_value(current.ai.model, window, cx)
            });
            self.ai_key
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.refresh_ai_key_mask(window, cx);
            self.clear_ai_models(cx);
        }
        cx.notify();
    }

    fn use_disk_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current_config(cx).current().clone();
        self.use_current_config(current, true, window, cx);
    }

    fn show_save_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.error = Some(t!("settings.save_failed", error = format!("{error:#}")).into_owned());
        cx.notify();
    }

    fn commit_draft(&mut self, draft: Config, base: &Config, cx: &mut App) -> anyhow::Result<()> {
        if let Some((handle, ws)) = self.live_workspace(cx) {
            return handle.update(cx, |_, window, cx| {
                ws.update(cx, |owner, cx| {
                    owner.commit_settings_draft(draft, base, window, cx)
                })
            })?;
        }
        if &draft == base || &draft == self.config.current() {
            return Ok(());
        }
        anyhow::ensure!(
            base == self.config.current(),
            t!("settings.config_conflict")
        );
        if draft.keyboard.shortcuts != base.keyboard.shortcuts {
            shortcuts::validate(&draft.keyboard.shortcuts, cx)?;
        }
        self.config.save(draft)?;
        config_watch::publish(&self.config, cx);
        Ok(())
    }

    pub(super) fn save_now(&mut self, cx: &mut Context<Self>) -> bool {
        let active_config = self.current_config(cx);
        if self.conflicts_with(&active_config, cx) {
            self.show_save_error(anyhow::anyhow!(t!("settings.config_conflict")), cx);
            return false;
        }
        let draft = self.draft.read(cx).clone();
        let base = self.base.clone();
        match self.commit_draft(draft, &base, cx) {
            Ok(()) => {
                self.error = None;
                cx.notify();
                true
            }
            Err(error) => {
                self.show_save_error(error, cx);
                false
            }
        }
    }

    fn edit_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_task = Task::ready(());
        let saved = self.save_now(cx);
        let result = (|| -> anyhow::Result<()> {
            let mut config = self.current_config(cx);
            let path = config.path_for_editing()?;
            config_watch::publish(&config, cx);
            Workspace::open_standalone_in_view(
                self.store.clone(),
                config,
                path,
                None,
                Some(WorkspaceView::Editor),
                cx,
            )
        })();
        match result {
            Ok(()) if saved => window.remove_window(),
            Ok(()) => {}
            Err(error) => {
                self.error = Some(
                    t!("settings.open_config_failed", error = format!("{error:#}")).into_owned(),
                );
                cx.notify();
            }
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_now(cx) {
            window.remove_window();
        }
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = t!("common.settings").into();
        if self.title != title {
            window.set_window_title(title.as_ref());
            self.title = title.clone();
        }
        let owner = self.owner.upgrade();
        let workspace = owner.as_ref().map(|owner| owner.read(cx));
        let active_config = self.current_config(cx);
        let conflict = self.conflicts_with(&active_config, cx);
        let mut errors = Vec::new();
        if conflict {
            errors.push(t!("settings.config_conflict").into_owned());
        } else if let Some(error) = &self.error {
            errors.push(error.clone());
        }
        {
            errors.extend(active_config.load_error.clone());
            let associations = &active_config.file_associations;
            errors.extend(associations.invalid_patterns().map(|pattern| {
                t!(
                    "settings.invalid_file_pattern",
                    pattern = format!("{pattern:?}")
                )
                .into_owned()
            }));
            let resources = if let Some(repo) = workspace.and_then(|w| w.repository.as_ref()) {
                repo.language_resources()
            } else {
                crate::language::resources::LanguageResources::installed()
            };
            errors.extend(associations.rules().filter_map(|(pattern, language)| {
                resources.syntax_for_id(language).is_none().then(|| {
                    t!(
                        "settings.unknown_file_language",
                        pattern = format!("{pattern:?}"),
                        language = format!("{language:?}")
                    )
                    .into_owned()
                })
            }));
        }
        let error = (!errors.is_empty()).then(|| errors.join("\n"));
        let restart = workspace.is_some_and(|owner| {
            owner
                .lsp
                .startup_lsp
                .restart_required(&owner.config.current().lsp)
        });
        let pages = self.pages(workspace, cx.weak_entity(), cx);
        let font_size = px(self.draft.read(cx).appearance.ui_font_size as f32);
        let radii = window_corner_radii(window, cx);
        v_flex()
            .id("settings-window")
            .key_context("SettingsPage")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloseSettings, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|_, _: &ToggleSettings, window, _| window.activate_window()))
            .size_full()
            .min_h_0()
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new()
                    .h(px(36.))
                    .child(
                        div()
                            .debug_selector(|| "settings-window-title".into())
                            .px_3()
                            .text_size(font_size)
                            .line_height(CONTROL_LINE_HEIGHT)
                            .font_semibold()
                            .child(title),
                    )
                    .on_close_window(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
            .child(
                div().flex_1().min_h_0().w_full().child(
                    Settings::new("preferences")
                        .font_size(font_size)
                        .sidebar_width(px(152.))
                        .sidebar_size_range(px(120.)..px(220.))
                        .sidebar_footer(
                            div().w_full().child(
                                action_button("edit-config")
                                    .link()
                                    .max_w_full()
                                    .h(px(26.))
                                    .debug_selector(|| "settings-edit-config".into())
                                    .label_size(font_size)
                                    .label(t!("settings.edit_config"))
                                    .tooltip(t!("settings.edit_config_tooltip"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.edit_config(window, cx)
                                    })),
                            ),
                        )
                        .when(error.is_none() && !restart, |settings| {
                            settings.sidebar_style(
                                &StyleRefinement::default().rounded_bl(radii.bottom_left),
                            )
                        })
                        .pages(pages),
                ),
            )
            .when_some(error, |view, error| {
                view.child(
                    div()
                        .px_3()
                        .py_2()
                        .max_h(px(100.))
                        .id("settings-error")
                        .debug_selector(|| "settings-error".into())
                        .overflow_y_scroll()
                        .text_size(DESCRIPTION_FONT_SIZE)
                        .line_height(DESCRIPTION_LINE_HEIGHT)
                        .text_color(cx.theme().danger)
                        .child(error)
                        .when(conflict, |view| {
                            view.child(
                                action_button("use-disk-settings")
                                    .link()
                                    .label(t!("settings.discard_config_draft"))
                                    .on_click(cx.listener(|page, _, window, cx| {
                                        page.use_disk_settings(window, cx)
                                    })),
                            )
                        }),
                )
            })
            .when(restart, |view| {
                view.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(DESCRIPTION_FONT_SIZE)
                        .line_height(DESCRIPTION_LINE_HEIGHT)
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("settings.lsp_restart")),
                )
            })
    }
}

impl SettingsPage {
    fn pages(
        &self,
        workspace: Option<&Workspace>,
        page: WeakEntity<Self>,
        cx: &App,
    ) -> [SettingPage; 9] {
        let default = Config::default();
        let appearance = SettingGroup::new().items([
            setting_item(t!("settings.theme"), self.theme_picker()),
            setting_item(
                t!("settings.gradient_title_bar"),
                self.switch(default.appearance.gradient_title_bar, |c| {
                    &mut c.appearance.gradient_title_bar
                }),
            )
            .description(t!("settings.gradient_title_bar_description").into_owned()),
            setting_item(
                t!("settings.code_theme"),
                self.dropdown(
                    &CodeTheme::ALL.map(|theme| (theme.config_value(), theme.label())),
                    default.appearance.code_theme.config_value(),
                    |c| c.appearance.code_theme.config_value(),
                    |c, value| c.appearance.code_theme = CodeTheme::from_config(value),
                ),
            )
            .description(t!("settings.code_theme_description").into_owned()),
            setting_item(
                t!("settings.code_contrast"),
                self.dropdown(
                    &CodeContrast::ALL.map(|contrast| (contrast.config_value(), contrast.label())),
                    CodeContrast::Enhanced.config_value(),
                    |c| c.appearance.code_contrast.config_value(),
                    |c, value| c.appearance.code_contrast = CodeContrast::from_config(value),
                ),
            )
            .description(t!("settings.code_contrast_description").into_owned()),
            self.code_preview(page.clone()),
            setting_item(
                t!("settings.interface_language"),
                self.dropdown(
                    &[
                        ("system", t!("common.system")),
                        ("zh-CN", t!("settings.language_chinese")),
                        ("en", t!("settings.language_english")),
                    ],
                    Language::System.config_value(),
                    |c| c.appearance.language.config_value(),
                    |c, value| c.appearance.language = Language::from_config(value),
                ),
            )
            .keywords([
                t!("settings.interface_language", locale = "zh-CN"),
                Cow::Borrowed("interface language"),
            ]),
            setting_item(t!("settings.ui_scale"), self.ui_scale_field())
                .description(t!("settings.ui_scale_description").into_owned()),
            setting_item(
                t!("settings.ui_font_family"),
                self.font_picker(
                    "ui-font-picker",
                    t!("settings.ui_font_family"),
                    Some("settings.system_ui_font_family"),
                    |c| &mut c.appearance.ui_font_family,
                ),
            )
            .description(t!("settings.ui_font_family_description").into_owned()),
            setting_item(
                t!("settings.ui_font_size"),
                self.number_in(
                    default.appearance.ui_font_size,
                    UI_FONT_SIZE_MIN..=UI_FONT_SIZE_MAX,
                    0.5,
                    |c| &mut c.appearance.ui_font_size,
                ),
            )
            .description(t!("settings.ui_font_size_description").into_owned()),
            setting_item(
                t!("settings.fallback_font_family"),
                self.font_picker(
                    "fallback-font-picker",
                    t!("settings.fallback_font_family"),
                    Some("settings.system_fallback"),
                    |c| &mut c.appearance.fallback_font_family,
                ),
            )
            .description(t!("settings.fallback_font_family_description").into_owned()),
            setting_item(
                t!("settings.smooth_scroll"),
                self.switch(default.appearance.smooth_scroll, |c| {
                    &mut c.appearance.smooth_scroll
                }),
            )
            .description(t!("settings.smooth_scroll_description").into_owned()),
            setting_item(
                t!("settings.throttle_inactive_windows"),
                self.switch(default.appearance.throttle_inactive_windows, |c| {
                    &mut c.appearance.throttle_inactive_windows
                }),
            )
            .description(t!("settings.throttle_inactive_windows_description").into_owned()),
            setting_item(
                t!("settings.file_tree_sticky_scroll"),
                self.switch(default.appearance.file_tree_sticky_scroll, |c| {
                    &mut c.appearance.file_tree_sticky_scroll
                }),
            )
            .description(t!("settings.file_tree_sticky_scroll_description").into_owned()),
            setting_item(
                t!("settings.file_tree_horizontal_scroll"),
                self.switch(default.appearance.file_tree_horizontal_scroll, |c| {
                    &mut c.appearance.file_tree_horizontal_scroll
                }),
            )
            .description(t!("settings.file_tree_horizontal_scroll_description").into_owned()),
        ]);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        let appearance = appearance.item(
            setting_item(
                t!("settings.text_rendering"),
                self.dropdown(
                    &[
                        ("auto", t!("settings.auto")),
                        ("pixel_aligned", t!("settings.pixel_aligned")),
                        ("high_precision", t!("settings.high_precision")),
                    ],
                    "auto",
                    |c| match c.appearance.text_rendering {
                        TextRenderingPreference::Auto => "auto",
                        TextRenderingPreference::PixelAligned => "pixel_aligned",
                        TextRenderingPreference::HighPrecision => "high_precision",
                    },
                    |c, value| {
                        c.appearance.text_rendering = match value {
                            "pixel_aligned" => TextRenderingPreference::PixelAligned,
                            "high_precision" => TextRenderingPreference::HighPrecision,
                            _ => TextRenderingPreference::Auto,
                        }
                    },
                ),
            )
            .keywords([Cow::Borrowed("hinting"), t!("settings.hinting")])
            .description(t!("settings.text_rendering_description").into_owned()),
        );
        let docs = SettingGroup::new().items([
            setting_item(
                t!("settings.body_font_size"),
                self.size(default.docs.body_font_size, |c| &mut c.docs.body_font_size),
            ),
            setting_item(
                t!("settings.code_block_font_size"),
                self.size(default.docs.code_block_font_size, |c| {
                    &mut c.docs.code_block_font_size
                }),
            ),
            setting_item(
                t!("settings.heading_numbers"),
                self.switch(default.docs.heading_numbers, |c| {
                    &mut c.docs.heading_numbers
                }),
            )
            .description(t!("settings.heading_numbers_description").into_owned()),
        ]);
        let font_description = if workspace.is_some_and(|workspace| {
            !workspace.config.current().editor.font_family.is_empty()
                && workspace.editor_font.is_none()
        }) {
            t!("settings.missing_mono_font")
        } else {
            t!("settings.filter_fonts")
        };
        let editor = SettingGroup::new().items([
            setting_item(
                t!("settings.vim_mode"),
                self.switch(default.keyboard.vim_mode, |c| &mut c.keyboard.vim_mode),
            ),
            setting_item(
                t!("settings.code_font_family"),
                self.font_picker(
                    "editor-font-picker",
                    t!("settings.code_font_family"),
                    Some("settings.system_monospace_font"),
                    |c| &mut c.editor.font_family,
                ),
            )
            .description(font_description.into_owned()),
            setting_item(
                t!("settings.code_font_size"),
                self.size(default.editor.font_size, |c| &mut c.editor.font_size),
            ),
            setting_item(
                t!("settings.editor_ligatures"),
                self.switch(default.editor.ligatures, |c| &mut c.editor.ligatures),
            )
            .description(t!("settings.editor_ligatures_description").into_owned()),
            setting_item(
                t!("settings.editor_line_height"),
                self.number_in(
                    default.editor.line_height,
                    EDITOR_LINE_HEIGHT_RANGE,
                    0.1,
                    |c| &mut c.editor.line_height,
                ),
            )
            .description(t!("settings.editor_line_height_description").into_owned()),
            setting_item(
                t!("settings.line_numbers"),
                self.switch(default.editor.line_numbers, |c| &mut c.editor.line_numbers),
            ),
            setting_item(
                t!("settings.editor_wrap"),
                self.switch(default.editor.soft_wrap, |c| &mut c.editor.soft_wrap),
            ),
            setting_item(
                t!("settings.tab_size"),
                self.tab_size_field(default.editor.tab_size),
            )
            .description(t!("settings.tab_size_description").into_owned()),
            setting_item(
                t!("settings.hard_tabs"),
                self.switch(default.editor.hard_tabs, |c| &mut c.editor.hard_tabs),
            )
            .description(t!("settings.hard_tabs_description").into_owned()),
            setting_item(
                t!("settings.detect_indentation"),
                self.switch(default.editor.detect_indentation, |c| {
                    &mut c.editor.detect_indentation
                }),
            )
            .description(t!("settings.detect_indentation_description").into_owned()),
            setting_item(
                t!("settings.inlay_hints"),
                self.switch(default.editor.inlay_hints, |c| &mut c.editor.inlay_hints),
            )
            .description(t!("settings.inlay_hints_description").into_owned()),
            setting_item(
                t!("settings.selection_highlight"),
                self.switch(default.editor.selection_highlight, |c| {
                    &mut c.editor.selection_highlight
                }),
            )
            .description(t!("settings.selection_highlight_description").into_owned()),
            setting_item(
                t!("settings.rainbow_brackets"),
                self.switch(default.editor.rainbow_brackets, |c| {
                    &mut c.editor.rainbow_brackets
                }),
            )
            .description(t!("settings.rainbow_brackets_description").into_owned()),
        ]);
        let git = SettingGroup::new().items([
            setting_item(
                t!("settings.diff_layout"),
                self.dropdown(
                    &[
                        ("unified", t!("settings.unified")),
                        ("split", t!("settings.split")),
                    ],
                    "unified",
                    |c| match c.git.diff_layout {
                        DiffLayout::Unified => "unified",
                        DiffLayout::Split => "split",
                    },
                    |c, value| {
                        c.git.diff_layout = if value == "split" {
                            DiffLayout::Split
                        } else {
                            DiffLayout::Unified
                        }
                    },
                ),
            )
            .description(t!("settings.narrow_diff_layout").into_owned()),
            setting_item(
                t!("settings.diff_wrap"),
                self.switch(default.git.soft_wrap, |c| &mut c.git.soft_wrap),
            ),
            setting_item(
                t!("settings.ignore_whitespace"),
                self.switch(default.git.ignore_whitespace, |c| {
                    &mut c.git.ignore_whitespace
                }),
            ),
        ]);
        let terminal_font_description = if workspace.is_some_and(|workspace| {
            !workspace.config.current().terminal.font_family.is_empty()
                && workspace.terminal_font.is_none()
        }) {
            t!("settings.missing_terminal_font")
        } else {
            t!("settings.terminal_font_family_description")
        };
        let terminal = SettingGroup::new()
            .item(
                setting_item(
                    t!("settings.terminal_font_family"),
                    self.font_picker(
                        "terminal-font-picker",
                        t!("settings.terminal_font_family"),
                        None,
                        |c| &mut c.terminal.font_family,
                    ),
                )
                .description(terminal_font_description.into_owned()),
            )
            .item(setting_item(
                t!("settings.terminal_font_size"),
                self.size(default.terminal.font_size, |c| &mut c.terminal.font_size),
            ))
            .item(
                setting_item(
                    t!("settings.terminal_ligatures"),
                    self.switch(default.terminal.ligatures, |c| &mut c.terminal.ligatures),
                )
                .description(t!("settings.terminal_ligatures_description").into_owned()),
            )
            .item(
                setting_item(
                    t!("settings.default_shell"),
                    self.input(|c| &mut c.terminal.shell),
                )
                .description(
                    if cfg!(windows) {
                        t!("settings.windows_shell_description")
                    } else {
                        t!("settings.shell_description")
                    }
                    .into_owned(),
                ),
            )
            .item(
                setting_item(
                    t!("settings.terminal_restore_scrollback"),
                    self.switch(default.terminal.restore_scrollback, |c| {
                        &mut c.terminal.restore_scrollback
                    }),
                )
                .description(t!("settings.terminal_restore_scrollback_description").into_owned()),
            );
        let mut lsp = SettingGroup::new()
            .item(setting_item(
                t!("settings.enable_lsp"),
                self.switch(default.lsp.enabled, |c| &mut c.lsp.enabled),
            ))
            .item(
                setting_item(
                    t!("settings.lsp_memory_guard"),
                    self.dropdown(
                        &[
                            ("auto", t!("settings.lsp_memory_guard_auto")),
                            ("compact", t!("settings.lsp_memory_guard_compact")),
                            ("relaxed", t!("settings.lsp_memory_guard_relaxed")),
                        ],
                        "auto",
                        |c| match c.lsp.memory_guard {
                            LspMemoryGuard::Auto => "auto",
                            LspMemoryGuard::Compact => "compact",
                            LspMemoryGuard::Relaxed => "relaxed",
                        },
                        |c, value| {
                            c.lsp.memory_guard = match value {
                                "compact" => LspMemoryGuard::Compact,
                                "relaxed" => LspMemoryGuard::Relaxed,
                                _ => LspMemoryGuard::Auto,
                            }
                        },
                    ),
                )
                .description(t!("settings.lsp_memory_guard_description").into_owned()),
            );
        let startup_lsp = workspace.map(|workspace| &workspace.lsp.startup_lsp);
        for (server, title, field) in [
            (
                LanguageServer::Rust,
                "Rust",
                (|c: &mut Config| &mut c.lsp.rust.command) as fn(&mut Config) -> &mut String,
            ),
            (LanguageServer::Clangd, "C / C++ / Objective-C", |c| {
                &mut c.lsp.clangd.command
            }),
            (LanguageServer::TypeScript, "JavaScript / TypeScript", |c| {
                &mut c.lsp.typescript.command
            }),
            (LanguageServer::Python, "Python", |c| {
                &mut c.lsp.python.command
            }),
            (LanguageServer::Vue, "Vue", |c| &mut c.lsp.vue.command),
            (LanguageServer::Html, "HTML", |c| &mut c.lsp.html.command),
            (LanguageServer::Json, "JSON", |c| &mut c.lsp.json.command),
            (LanguageServer::Tombi, "TOML", |c| &mut c.lsp.tombi.command),
            (LanguageServer::Yaml, "YAML", |c| &mut c.lsp.yaml.command),
            (LanguageServer::Marksman, "Markdown", |c| {
                &mut c.lsp.marksman.command
            }),
            (LanguageServer::Lean, "Lean 4", |c| &mut c.lsp.lean.command),
        ] {
            let (command, source) = server
                .local_command(startup_lsp.map_or("", |lsp| &lsp.server(server).command))
                .expect("startup LSP configuration was validated");
            let words: Vec<_> = std::iter::once(command.get_program())
                .chain(command.get_args())
                .map(|word| word.to_string_lossy())
                .collect();
            let command = shlex::try_join(words.iter().map(|word| word.as_ref()))
                .unwrap_or_else(|_| command.get_program().to_string_lossy().into_owned());
            let source = match source {
                CommandSource::Environment(variable) => Cow::Borrowed(variable),
                CommandSource::Config => t!("settings.lsp_source_config"),
                CommandSource::Path => t!("settings.lsp_source_path"),
            };
            let effective = if startup_lsp.is_none_or(|lsp| lsp.enabled) {
                t!("settings.lsp_command", command = command, source = source).into_owned()
            } else {
                t!(
                    "settings.lsp_disabled_command",
                    command = command,
                    source = source
                )
                .into_owned()
            };
            lsp = lsp.item(
                setting_item(title, self.input(field))
                    .keywords([
                        t!("common.language_server"),
                        Cow::Borrowed("LSP"),
                        t!("settings.lsp_launch_command"),
                    ])
                    .description(effective),
            );
        }
        [
            SettingPage::new(t!("settings.appearance")).group(appearance),
            SettingPage::new(t!("common.docs"))
                .description(t!("settings.font_size_units"))
                .group(docs),
            SettingPage::new(t!("common.editor"))
                .description(t!("settings.font_size_units"))
                .group(editor),
            SettingPage::new(t!("common.terminal"))
                .description(t!("settings.font_size_units"))
                .group(terminal),
            SettingPage::new("Git").group(git),
            SettingPage::new(t!("common.language_server"))
                .description(t!("settings.lsp_description"))
                .group(lsp),
            self.shortcuts_page(page.clone(), cx),
            SettingPage::new(t!("ai.page")).group(
                SettingGroup::new()
                    .item(self.provider_settings(page.clone()))
                    .item(setting_item(
                        t!("ai.translate_hover"),
                        self.switch(default.ai.auto_translate, |config| {
                            &mut config.ai.auto_translate
                        }),
                    )),
            ),
            self.agent_page(page, cx),
        ]
    }

    fn probe_agent_profiles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profiles = self.draft.read(cx).agent.effective_profiles();
        self.agent_probing = true;
        self.agent_probe_task = cx.spawn_in(window, async move |this, cx| {
            let results = blocking::unblock(move || probe_profiles(&profiles, None)).await;
            _ = this.update(cx, |page, cx| {
                page.agent_probing = false;
                page.agent_probes = results;
                cx.notify();
            });
        });
    }

    fn begin_edit_agent_profile(
        &mut self,
        profile: Option<AgentProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_profile_error = None;
        if let Some(profile) = profile {
            self.agent_editing_id = Some(profile.id.clone());
            self.agent_profile_protocol = profile.protocol;
            self.agent_profile_id
                .update(cx, |s, cx| s.set_value(profile.id, window, cx));
            self.agent_profile_label
                .update(cx, |s, cx| s.set_value(profile.label, window, cx));
            self.agent_profile_command
                .update(cx, |s, cx| s.set_value(profile.command, window, cx));
            let args = shlex::try_join(profile.args.iter().map(String::as_str))
                .unwrap_or_else(|_| profile.args.join(" "));
            self.agent_profile_args
                .update(cx, |s, cx| s.set_value(args, window, cx));
        } else {
            self.agent_editing_id = Some(String::new());
            self.agent_profile_protocol = AgentProtocol::PiRpc;
            self.agent_profile_id
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_label
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_command
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_args
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn save_agent_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.agent_profile_id.read(cx).value().trim().to_owned();
        if id.is_empty() || id.chars().any(char::is_control) {
            self.agent_profile_error = Some(t!("agent.profile_id_required").into_owned());
            cx.notify();
            return;
        }
        let command = self
            .agent_profile_command
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if command.is_empty() || command.chars().any(char::is_control) {
            self.agent_profile_error = Some(t!("agent.profile_command_required").into_owned());
            cx.notify();
            return;
        }
        let label = {
            let raw = self.agent_profile_label.read(cx).value().trim().to_owned();
            if raw.is_empty() { id.clone() } else { raw }
        };
        let args_raw = self.agent_profile_args.read(cx).value().to_string();
        let args = shlex::split(&args_raw)
            .unwrap_or_else(|| args_raw.split_whitespace().map(str::to_owned).collect());
        let env = self
            .draft
            .read(cx)
            .agent
            .profiles
            .get(&id)
            .map(|existing| existing.env.clone())
            .unwrap_or_default();
        let profile = AgentProfile {
            id: id.clone(),
            label,
            protocol: self.agent_profile_protocol,
            command,
            args,
            env,
        };
        let previous_edit = self.agent_editing_id.take();
        self.agent_profile_error = None;
        self.draft.update(cx, |draft, cx| {
            if let Some(prev_id) = previous_edit
                && !prev_id.is_empty()
                && prev_id != id
                && prev_id != "pi"
            {
                draft.agent.profiles.remove(&prev_id);
                if draft.agent.default == prev_id {
                    draft.agent.default = id.clone();
                }
            }
            draft.agent.profiles.insert(id, profile);
            cx.notify();
        });
        self.probe_agent_profiles(window, cx);
    }

    fn remove_agent_profile(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.update(cx, |draft, cx| {
            draft.agent.profiles.remove(id);
            if draft.agent.default == id {
                draft.agent.default = "pi".into();
            }
            cx.notify();
        });
        if self.agent_editing_id.as_deref() == Some(id) {
            self.agent_editing_id = None;
        }
        self.probe_agent_profiles(window, cx);
    }

    fn agent_page(&self, page: WeakEntity<Self>, cx: &App) -> SettingPage {
        let profiles = self.draft.read(cx).agent.effective_profiles();
        let default_options: Vec<(SharedString, SharedString)> = profiles
            .iter()
            .map(|p| {
                (
                    SharedString::from(p.id.clone()),
                    SharedString::from(p.label.clone()),
                )
            })
            .collect();
        let read_draft = self.draft.clone();
        let write_draft = self.draft.clone();
        let default_field = SettingField::dropdown(
            default_options,
            move |cx| SharedString::from(read_draft.read(cx).agent.default.clone()),
            move |value, cx| {
                write_draft.update(cx, |draft, cx| {
                    draft.agent.default = value.to_string();
                    cx.notify();
                });
            },
        )
        .default_value("pi");

        let probing = self.agent_probing;
        let probes = self.agent_probes.clone();
        let probe_page = page.clone();
        let probe_item = SettingItem::render(move |_, _, cx| {
            let probe_page = probe_page.clone();
            v_flex()
                .debug_selector(|| "settings-agent-probes".into())
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(div().font_medium().child(t!("agent.probe_status")))
                        .child(
                            action_button("settings-agent-probe-refresh")
                                .debug_selector(|| "settings-agent-probe-refresh".into())
                                .secondary()
                                .small()
                                .loading(probing)
                                .label(if probing {
                                    t!("agent.probe_checking")
                                } else {
                                    t!("agent.probe_recheck")
                                })
                                .on_click(move |_, window, cx| {
                                    _ = probe_page.update(cx, |page, cx| {
                                        page.probe_agent_profiles(window, cx);
                                    });
                                }),
                        ),
                )
                .children(probes.iter().map(|probe| {
                    let status_text = if probe.available {
                        probe
                            .version
                            .as_deref()
                            .map(|v| format!("{} · {v}", t!("agent.probe_available")))
                            .unwrap_or_else(|| t!("agent.probe_available").into_owned())
                    } else {
                        probe
                            .error
                            .clone()
                            .unwrap_or_else(|| t!("agent.probe_unavailable").into_owned())
                    };
                    h_flex()
                        .debug_selector({
                            let id = probe.profile_id.clone();
                            move || format!("settings-agent-probe:{id}")
                        })
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded(px(6.))
                        .bg(cx.theme().secondary.opacity(0.4))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(super::icon(
                                    if probe.available {
                                        IconName::Check
                                    } else {
                                        IconName::TriangleAlert
                                    },
                                    if probe.available {
                                        cx.theme().success
                                    } else {
                                        cx.theme().warning
                                    },
                                    13.,
                                ))
                                .child(div().font_medium().child(probe.profile_id.clone())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_size(DESCRIPTION_FONT_SIZE)
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(status_text),
                        )
                }))
        })
        .keywords([t!("agent.probe_status"), t!("agent.settings_page")]);

        let configured_overrides: std::collections::HashSet<String> =
            self.draft.read(cx).agent.profiles.keys().cloned().collect();
        let editing_id = self.agent_editing_id.clone();
        let id_input = self.agent_profile_id.clone();
        let label_input = self.agent_profile_label.clone();
        let command_input = self.agent_profile_command.clone();
        let args_input = self.agent_profile_args.clone();
        let protocol = self.agent_profile_protocol;
        let profile_error = self.agent_profile_error.clone();
        let profiles_page = page.clone();

        let profiles_item = SettingItem::render(move |_, _, cx| {
            let add_page = profiles_page.clone();
            let proto_pi_page = profiles_page.clone();
            let proto_acp_page = profiles_page.clone();
            let save_page = profiles_page.clone();
            let cancel_page = profiles_page.clone();
            let is_editing_pi = editing_id.as_deref() == Some("pi");

            v_flex()
                .debug_selector(|| "settings-agent-profiles".into())
                .gap_2p5()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(div().font_medium().child(t!("agent.profiles_heading")))
                        .child(
                            action_button("settings-agent-add-profile")
                                .debug_selector(|| "settings-agent-add-profile".into())
                                .secondary()
                                .small()
                                .icon(Icon::new(IconName::Plus).size(px(12.)))
                                .label(t!("agent.add_profile"))
                                .on_click(move |_, window, cx| {
                                    _ = add_page.update(cx, |page, cx| {
                                        page.begin_edit_agent_profile(None, window, cx);
                                    });
                                }),
                        ),
                )
                .children(profiles.iter().map(|profile| {
                    let edit_page = profiles_page.clone();
                    let remove_page = profiles_page.clone();
                    let edit_profile = profile.clone();
                    let remove_id = profile.id.clone();
                    let is_overridden = configured_overrides.contains(&profile.id);
                    let is_builtin_pi = profile.id == "pi";
                    let proto_label = match profile.protocol {
                        AgentProtocol::PiRpc => t!("agent.protocol_pi_rpc"),
                        AgentProtocol::Acp => t!("agent.protocol_acp"),
                    };
                    let args_joined = shlex::try_join(profile.args.iter().map(String::as_str))
                        .unwrap_or_else(|_| profile.args.join(" "));
                    let cmd_summary = if args_joined.is_empty() {
                        profile.command.clone()
                    } else {
                        format!("{} {args_joined}", profile.command)
                    };

                    h_flex()
                        .debug_selector({
                            let id = profile.id.clone();
                            move || format!("settings-agent-profile:{id}")
                        })
                        .px_2p5()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded(px(6.))
                        .bg(cx.theme().secondary.opacity(0.35))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(div().font_medium().child(profile.label.clone()))
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(cx.theme().secondary)
                                                .text_size(px(11.))
                                                .text_color(cx.theme().muted_foreground)
                                                .child(proto_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(DESCRIPTION_FONT_SIZE)
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(cmd_summary),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .child(
                                    action_button(SharedString::from(format!(
                                        "settings-agent-edit:{}",
                                        profile.id
                                    )))
                                    .debug_selector({
                                        let id = profile.id.clone();
                                        move || format!("settings-agent-edit:{id}")
                                    })
                                    .secondary()
                                    .small()
                                    .label(t!("agent.edit_profile"))
                                    .on_click(
                                        move |_, window, cx| {
                                            _ = edit_page.update(cx, |page, cx| {
                                                page.begin_edit_agent_profile(
                                                    Some(edit_profile.clone()),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                )
                                .when(!is_builtin_pi || is_overridden, |row| {
                                    row.child(
                                        action_button(SharedString::from(format!(
                                            "settings-agent-remove:{}",
                                            profile.id
                                        )))
                                        .secondary()
                                        .small()
                                        .label(if is_builtin_pi {
                                            t!("agent.reset_profile")
                                        } else {
                                            t!("agent.remove_profile")
                                        })
                                        .on_click(
                                            move |_, window, cx| {
                                                _ = remove_page.update(cx, |page, cx| {
                                                    page.remove_agent_profile(
                                                        &remove_id, window, cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                }),
                        )
                }))
                .when(editing_id.is_some(), |col| {
                    col.child(
                        v_flex()
                            .debug_selector(|| "settings-agent-profile-editor".into())
                            .p_3()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(cx.theme().secondary.opacity(0.45))
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .gap_1()
                                            .child(div().text_xs().child(t!("agent.profile_id")))
                                            .child(
                                                Input::new(&id_input)
                                                    .small()
                                                    .disabled(is_editing_pi)
                                                    .aria_label(t!("agent.profile_id")),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .gap_1()
                                            .child(div().text_xs().child(t!("agent.profile_label")))
                                            .child(
                                                Input::new(&label_input)
                                                    .small()
                                                    .aria_label(t!("agent.profile_label")),
                                            ),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(t!("agent.profile_protocol")))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .child(
                                                action_button("settings-agent-proto-pi")
                                                    .secondary()
                                                    .small()
                                                    .toggled(protocol == AgentProtocol::PiRpc)
                                                    .label(t!("agent.protocol_pi_rpc"))
                                                    .on_click(move |_, _, cx| {
                                                        _ = proto_pi_page.update(cx, |page, cx| {
                                                            page.agent_profile_protocol =
                                                                AgentProtocol::PiRpc;
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            .child(
                                                action_button("settings-agent-proto-acp")
                                                    .secondary()
                                                    .small()
                                                    .toggled(protocol == AgentProtocol::Acp)
                                                    .label(t!("agent.protocol_acp"))
                                                    .on_click(move |_, _, cx| {
                                                        _ = proto_acp_page.update(
                                                            cx,
                                                            |page, cx| {
                                                                page.agent_profile_protocol =
                                                                    AgentProtocol::Acp;
                                                                cx.notify();
                                                            },
                                                        );
                                                    }),
                                            ),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(t!("agent.profile_command")))
                                    .child(
                                        Input::new(&command_input)
                                            .small()
                                            .aria_label(t!("agent.profile_command")),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(t!("agent.profile_args")))
                                    .child(
                                        Input::new(&args_input)
                                            .small()
                                            .aria_label(t!("agent.profile_args")),
                                    ),
                            )
                            .when_some(profile_error.clone(), |editor, error| {
                                editor.child(
                                    div()
                                        .text_size(DESCRIPTION_FONT_SIZE)
                                        .text_color(cx.theme().danger)
                                        .child(error),
                                )
                            })
                            .child(
                                h_flex()
                                    .gap_2()
                                    .justify_end()
                                    .child(
                                        action_button("settings-agent-profile-cancel")
                                            .secondary()
                                            .small()
                                            .label(t!("common.cancel"))
                                            .on_click(move |_, _, cx| {
                                                _ = cancel_page.update(cx, |page, cx| {
                                                    page.agent_editing_id = None;
                                                    page.agent_profile_error = None;
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        action_button("settings-agent-profile-save")
                                            .debug_selector(|| "settings-agent-profile-save".into())
                                            .primary()
                                            .small()
                                            .label(t!("agent.save_profile"))
                                            .on_click(move |_, window, cx| {
                                                _ = save_page.update(cx, |page, cx| {
                                                    page.save_agent_profile(window, cx);
                                                });
                                            }),
                                    ),
                            ),
                    )
                })
        })
        .keywords([
            t!("agent.profiles_heading"),
            t!("agent.profile_command"),
            t!("agent.settings_page"),
        ]);

        SettingPage::new(t!("agent.settings_page"))
            .description(t!("agent.settings_description"))
            .group(
                SettingGroup::new()
                    .item(
                        setting_item(t!("agent.default_profile"), default_field)
                            .description(t!("agent.default_profile_description").into_owned()),
                    )
                    .item(probe_item),
            )
            .group(SettingGroup::new().item(profiles_item))
    }

    fn provider_settings(&self, page: WeakEntity<Self>) -> SettingItem {
        let base = self.ai_base.clone();
        let model = self.ai_model.clone();
        let key = self.ai_key.clone();
        let saving = self.ai_saving;
        let fetching = self.ai_fetching_models;
        let busy = saving || fetching;
        let models = self.ai_models.as_ref().map(|(state, _)| state.clone());
        let models_error = self.ai_models_error.clone();
        SettingItem::render(move |_, _, cx| {
            let page = page.clone();
            let fetch_page = page.clone();
            let field = |selector: &'static str, label: SharedString, input| {
                v_flex()
                    .debug_selector(move || selector.into())
                    .gap_1()
                    .child(label)
                    .child(input)
            };
            v_flex()
                .gap_3()
                .child(t!("ai.provider_description").into_owned())
                .child(field(
                    "ai-base-url",
                    t!("ai.base_url").into(),
                    Input::new(&base)
                        .disabled(busy)
                        .aria_label(t!("ai.base_url")),
                ))
                .child(field(
                    "ai-api-key",
                    t!("ai.api_key").into(),
                    Input::new(&key)
                        .disabled(busy)
                        .content_type(InputContentType::Password)
                        .aria_label(t!("ai.api_key")),
                ))
                .child(
                    v_flex()
                        .debug_selector(|| "ai-model-id".into())
                        .gap_1()
                        .child(t!("ai.model"))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Input::new(&model)
                                        .flex_1()
                                        .min_w_0()
                                        .disabled(saving)
                                        .aria_label(t!("ai.model")),
                                )
                                .child(
                                    action_button("ai-fetch-models")
                                        .debug_selector(|| "ai-fetch-models".into())
                                        .secondary()
                                        .small()
                                        .label(t!("ai.fetch_models"))
                                        .loading(fetching)
                                        .disabled(busy)
                                        .on_click(move |_, window, cx| {
                                            _ = fetch_page.update(cx, |page, cx| {
                                                page.fetch_ai_models(window, cx);
                                            });
                                        }),
                                ),
                        )
                        .when_some(models.as_ref(), |view, models| {
                            view.child(
                                div().debug_selector(|| "ai-model-picker".into()).child(
                                    Select::new(models)
                                        .w_full()
                                        .disabled(busy)
                                        .label_tooltip_on_overflow()
                                        .placeholder(t!("ai.choose_model"))
                                        .accessibility_label(t!("ai.choose_model"))
                                        .search_placeholder(t!("ai.search_models")),
                                ),
                            )
                        }),
                )
                .when_some(models_error.clone(), |view, error| {
                    view.child(div().text_color(cx.theme().muted_foreground).child(error))
                })
                .child(
                    div().flex().justify_end().child(
                        action_button("ai-save-provider")
                            .debug_selector(|| "ai-save-provider".into())
                            .secondary()
                            .small()
                            .label(t!("ai.save_provider"))
                            .loading(saving)
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                _ = page.update(cx, |page, cx| page.save_ai_provider(window, cx));
                            }),
                    ),
                )
        })
        .keywords([t!("ai.base_url"), t!("ai.api_key"), t!("ai.model")])
    }

    fn refresh_ai_key_mask(&self, window: &mut Window, cx: &mut Context<Self>) {
        let base = self.ai_base.read(cx).value();
        let placeholder = if self.draft.read(cx).ai.has_key_for(&base) {
            SAVED_API_KEY_MASK
        } else {
            ""
        };
        self.ai_key.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
    }

    fn clear_ai_models(&mut self, cx: &mut Context<Self>) {
        self.ai_models = None;
        self.ai_models_error = None;
        cx.notify();
    }

    fn fetch_ai_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_saving || self.ai_fetching_models {
            return;
        }
        self.clear_ai_models(cx);
        let Ok(scope) = self.current_config(cx).path().map(|p| p.to_owned()) else {
            self.ai_models_error = Some(t!("config.no_directory").into_owned());
            return;
        };
        let base = self.ai_base.read(cx).value().to_string();
        let key = self.ai_key.read(cx).text().to_string();
        let saved = self.draft.read(cx).ai.clone();
        self.ai_fetching_models = true;
        cx.spawn_in(window, async move |this, cx| {
            let result =
                blocking::unblock(move || crate::ai::fetch_models(&scope, &saved, &base, &key))
                    .await;
            _ = this.update_in(cx, |page, window, cx| {
                page.ai_fetching_models = false;
                match result {
                    Ok(models) => {
                        let current = page.ai_model.read(cx).value();
                        let selected = models.iter().position(|model| model == current.as_str());
                        let state = cx.new(|cx| {
                            SelectState::new(
                                SearchableVec::from(
                                    models.into_iter().map(ModelChoice).collect::<Vec<_>>(),
                                ),
                                selected.map(IndexPath::new),
                                window,
                                cx,
                            )
                            .searchable(true)
                        });
                        let subscription =
                            cx.subscribe_in(&state, window, |page, _, event, window, cx| {
                                if let SelectEvent::Confirm(Some(model)) = event {
                                    page.ai_model.update(cx, |input, cx| {
                                        input.set_value(model.as_str(), window, cx);
                                    });
                                }
                            });
                        page.ai_models = Some((state, subscription));
                    }
                    Err(error) => page.ai_models_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_ai_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_saving || self.ai_fetching_models {
            return;
        }
        let Ok(scope) = self.current_config(cx).path().map(|p| p.to_owned()) else {
            self.error = Some(t!("config.no_directory").into_owned());
            cx.notify();
            return;
        };
        let base = self.ai_base.read(cx).value().to_string();
        let model = self.ai_model.read(cx).value().to_string();
        let key = self.ai_key.read(cx).text().to_string();
        let previous = self.draft.read(cx).ai.clone();
        let original = previous.clone();
        let config_base = self.base.clone();
        let worker_scope = scope.clone();
        self.ai_saving = true;
        self.error = None;
        cx.spawn_in(window, async move |this, cx| {
            let saved = blocking::unblock(move || {
                crate::ai::save_provider(&worker_scope, &previous, &base, &model, &key)
            })
            .await;
            let new_settings = saved.as_ref().ok().cloned();
            let committed = this
                .update_in(cx, |page, window, cx| {
                    page.ai_saving = false;
                    let result = saved.and_then(|mut ai| {
                        let mut draft = page.draft.read(cx).clone();
                        ai.auto_translate = draft.ai.auto_translate;
                        draft.ai = ai;
                        page.commit_draft(draft.clone(), &config_base, cx)?;
                        page.draft.update(cx, |draft_config, cx| {
                            *draft_config = draft;
                            cx.notify();
                        });
                        page.ai_key
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        page.refresh_ai_key_mask(window, cx);
                        Ok(())
                    });
                    page.error = result.as_ref().err().map(|err| err.to_string());
                    cx.notify();
                    result.is_ok()
                })
                .unwrap_or(false);
            if let Some(saved) =
                new_settings.filter(|saved| saved.credential != original.credential)
            {
                let obsolete = if committed { original } else { saved };
                blocking::unblock(move || crate::ai::remove_credential(&scope, &obsolete)).await;
            }
        })
        .detach();
        cx.notify();
    }

    /// Highlight the code preview from the settings draft so browsing palettes need not wait for autosave.
    fn code_preview(&self, page: WeakEntity<Self>) -> SettingItem {
        let draft = self.draft.clone();
        let open = self.code_preview_open;
        SettingItem::render(move |_, _, cx| {
            let config = draft.read(cx);
            let appearance = &config.appearance;
            let mode = cx.theme().mode;
            let colors = super::Palette::for_mode(mode);
            let highlight = super::code_theme::highlight_theme(
                appearance.code_theme,
                appearance.code_contrast,
                mode,
                &[colors.bg, colors.elevated, colors.soft],
                config.editor.rainbow_brackets,
            );
            Accordion::new("settings-code-preview")
                .bordered(false)
                .h_auto()
                .item(|item| {
                    item.open(open)
                        .bg(transparent_black())
                        .title(
                            div()
                                .debug_selector(|| "settings-code-preview-title".into())
                                .text_size(px(12.))
                                .line_height(CONTROL_LINE_HEIGHT)
                                .child(t!("settings.code_preview")),
                        )
                        .child(
                            v_flex()
                                .debug_selector(|| "settings-code-preview-sample".into())
                                .w_full()
                                .p(px(12.))
                                .text_color(highlight.style.editor_foreground.unwrap_or(colors.ink))
                                .border_1()
                                .border_color(cx.theme().border)
                                .rounded(cx.theme().radius)
                                .font_family(super::ui_code_font(cx))
                                .text_size(px(12.))
                                .line_height(relative(1.5))
                                .children(preview_lines(&highlight)),
                        )
                })
                .on_toggle_click({
                    let page = page.clone();
                    move |items, _, cx| {
                        _ = page.update(cx, |page, cx| {
                            page.code_preview_open = items.contains(&0);
                            cx.notify();
                        });
                    }
                })
        })
        .keywords([t!("settings.code_preview"), Cow::Borrowed("preview")])
    }

    fn switch(&self, default: bool, field: fn(&mut Config) -> &mut bool) -> SettingField<bool> {
        let (read, write) = self.field(field);
        SettingField::switch(read, write).default_value(default)
    }

    fn size(&self, default: f64, field: fn(&mut Config) -> &mut f64) -> SettingField<f64> {
        self.number_in(default, FONT_SIZE_MIN..=FONT_SIZE_MAX, 0.5, field)
    }

    fn number_in(
        &self,
        default: f64,
        range: std::ops::RangeInclusive<f64>,
        step: f64,
        field: fn(&mut Config) -> &mut f64,
    ) -> SettingField<f64> {
        let (read, write) = self.field(field);
        SettingField::number_input(
            NumberFieldOptions {
                min: *range.start(),
                max: *range.end(),
                step,
            },
            read,
            write,
        )
        .default_value(default)
    }

    fn tab_size_field(&self, default: usize) -> SettingField<f64> {
        let (read, write) = self.field(|config| &mut config.editor.tab_size);
        SettingField::number_input(
            NumberFieldOptions {
                min: *EDITOR_TAB_SIZE_RANGE.start() as f64,
                max: *EDITOR_TAB_SIZE_RANGE.end() as f64,
                step: 1.,
            },
            move |cx| read(cx) as f64,
            move |value, cx| {
                write(
                    (value.round() as usize)
                        .clamp(*EDITOR_TAB_SIZE_RANGE.start(), *EDITOR_TAB_SIZE_RANGE.end()),
                    cx,
                )
            },
        )
        .default_value(default as f64)
    }

    fn ui_scale_field(&self) -> SettingField<f64> {
        let (read, write) = self.field(|config| &mut config.appearance.ui_scale_percent);
        SettingField::number_input(
            NumberFieldOptions {
                min: f64::from(UI_SCALE_MIN),
                max: f64::from(UI_SCALE_MAX),
                step: 1.,
            },
            move |cx| f64::from(read(cx)),
            move |value, cx| write(value.round() as u16, cx),
        )
        .default_value(f64::from(UI_SCALE_DEFAULT))
    }

    fn input(&self, field: fn(&mut Config) -> &mut String) -> SettingField<SharedString> {
        let (read, write) = self.field(field);
        SettingField::input(
            move |cx| read(cx).into(),
            move |value, cx| write(value.to_string(), cx),
        )
        .default_value(SharedString::default())
    }

    fn theme_picker(&self) -> SettingField<SharedString> {
        let (read, write) = self.field(|config| &mut config.appearance.theme);
        let write = Rc::new(write);
        let reset = write.clone();
        let dirty = self.draft.clone();
        SettingField::render(move |options, _, cx| {
            let current = read(cx);
            let write = write.clone();
            action_button("theme-picker")
                .map(|button| {
                    if options.layout().is_vertical() {
                        button.w_full()
                    } else {
                        button.min_w(px(128.))
                    }
                })
                .with_size(options.size())
                .disabled(options.is_disabled())
                .outline()
                .icon(current.icon())
                .icon_size(px(15.))
                .label(current.label())
                .label_tooltip_on_overflow()
                .label_size(options.font_size())
                .line_height(CONTROL_LINE_HEIGHT)
                .accessibility_label(
                    t!("settings.theme_label", theme = current.label()).into_owned(),
                )
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    Theme::MODES.into_iter().fold(
                        menu.check_side(Side::Right).label_tooltips_on_overflow(),
                        |menu, mode| {
                            let write = write.clone();
                            menu.item(
                                PopupMenuItem::new(mode.label())
                                    .icon(mode.icon().with_size(px(15.)))
                                    .checked(mode == current)
                                    .on_click(move |_, _, cx| write(mode, cx)),
                            )
                        },
                    )
                })
        })
        .on_reset(
            move |cx| dirty.read(cx).appearance.theme != Theme::System,
            move |_, cx| reset(Theme::System, cx),
        )
    }

    fn font_picker(
        &self,
        id: &'static str,
        label: Cow<'static, str>,
        default_key: Option<&'static str>,
        field: fn(&mut Config) -> &mut String,
    ) -> SettingField<SharedString> {
        let (read, write) = self.field(field);
        let read = Rc::new(read);
        let write = Rc::new(write);
        let dirty = read.clone();
        let reset = write.clone();
        SettingField::render(move |options, window, cx| {
            let family: SharedString = read(cx).into();
            let picker = window.use_keyed_state(id, cx, |window, cx| {
                let mut fonts: Vec<_> = default_key
                    .map(|default_key| FontChoice {
                        family: SharedString::default(),
                        default_key: Some(default_key),
                    })
                    .into_iter()
                    .collect();
                fonts.extend(cx.text_system().all_font_names().into_iter().map(|name| {
                    FontChoice {
                        family: name.into(),
                        default_key: None,
                    }
                }));
                let selected = fonts.iter().position(|font| font.family == family);
                let state = cx.new(|cx| {
                    SelectState::new(
                        FontChoices::from(fonts.clone()),
                        selected.map(IndexPath::new),
                        window,
                        cx,
                    )
                    .searchable(true)
                });
                let write = write.clone();
                let subscription =
                    cx.subscribe(&state, move |_, _, event: &SelectEvent<FontChoices>, cx| {
                        if let SelectEvent::Confirm(Some(family)) = event {
                            write(family.to_string(), cx);
                        }
                    });
                FontPicker {
                    select: state,
                    _subscription: subscription,
                    choices: fonts,
                    label_width: None,
                }
            });
            let menu_width = picker.update(cx, |picker, cx| picker.menu_width(window, cx));
            let state = picker.read(cx).select.clone();
            let selected = state.read(cx).selected_value();
            if selected != Some(&family)
                && (selected.is_some()
                    || picker
                        .read(cx)
                        .choices
                        .iter()
                        .any(|font| font.family == family))
            {
                state.update(cx, |state, cx| {
                    state.set_selected_value(&family, window, cx)
                });
            }
            let placeholder = if family.is_empty() && default_key.is_none() {
                t!("settings.no_font_selected").into()
            } else {
                family
            };
            Select::new(&state)
                .accessibility_label(label.clone())
                .label_tooltip_on_overflow()
                .menu_min_width(menu_width)
                .placeholder(placeholder)
                .search_placeholder(t!("settings.search_fonts"))
                .with_size(options.size())
                .text_size(options.font_size())
                .line_height(CONTROL_LINE_HEIGHT)
                .disabled(options.is_disabled())
                .map(|select| {
                    if options.layout().is_vertical() {
                        select.w_full()
                    } else {
                        select.w(px(215.))
                    }
                })
        })
        .on_reset(
            move |cx| !dirty(cx).is_empty(),
            move |_, cx| reset(String::new(), cx),
        )
    }

    fn dropdown(
        &self,
        options: &[(&'static str, Cow<'static, str>)],
        default: &'static str,
        read: fn(&Config) -> &'static str,
        write: fn(&mut Config, &str),
    ) -> SettingField<SharedString> {
        let draft = self.draft.clone();
        let change = self.draft.clone();
        SettingField::dropdown(
            options
                .iter()
                .map(|(value, label)| ((*value).into(), label.clone().into()))
                .collect(),
            move |cx| read(draft.read(cx)).into(),
            move |value, cx| {
                change.update(cx, |draft, cx| {
                    write(draft, &value);
                    cx.notify();
                })
            },
        )
        .default_value(default)
    }

    fn field<T: Clone + PartialEq + 'static>(
        &self,
        field: fn(&mut Config) -> &mut T,
    ) -> (impl Fn(&App) -> T + 'static, impl Fn(T, &mut App) + 'static) {
        let read = self.draft.clone();
        let write = self.draft.clone();
        (
            move |cx| field(&mut read.read(cx).clone()).clone(),
            move |value, cx| {
                write.update(cx, |draft, cx| {
                    let field = field(draft);
                    if *field != value {
                        *field = value;
                        cx.notify();
                    }
                })
            },
        )
    }
}

fn setting_item(
    title: impl Into<SharedString>,
    field: impl AnySettingField + 'static,
) -> SettingItem {
    SettingItem::new(title, field).reset_button(t!("settings.reset"))
}

fn preview_lines(highlight: &HighlightTheme) -> impl Iterator<Item = StyledText> + '_ {
    CODE_PREVIEW.iter().map(move |line| {
        let mut text = String::new();
        let mut highlights = Vec::new();
        for &(segment, capture) in *line {
            let start = text.len();
            text.push_str(segment);
            if let Some(style) = highlight.style(capture) {
                highlights.push((start..text.len(), style));
            }
        }
        StyledText::new(text).with_highlights(highlights)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::ConfigFile, repository::Store, workspace::WorkspaceView};
    use std::sync::Arc;

    #[::core::prelude::v1::test]
    fn ui_scale_shortcuts_update_all_windows_and_show_a_bottom_popup() -> anyhow::Result<()> {
        use gpui_component::WindowExt as _;

        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("config.toml");
        std::fs::write(&path, "[appearance]\nui_scale_percent = 115 # keep\n")?;
        let config = ConfigFile::load(Some(path.clone()));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            Workspace::bind_ui_scale_keys(cx);
            cx.set_reduce_motion(false);
        });
        let mut owner = None;
        let (_, main) = app.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::with_config(
                    store.clone(),
                    config.clone(),
                    WorkspaceView::Editor,
                    window,
                    cx,
                )
            });
            owner = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        let owner = owner.unwrap();
        let owner_window = main.update(|window, _| window.window_handle());
        let (_, second) = app.add_window_view(|window, cx| {
            let workspace =
                cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Docs, window, cx));
            Root::new(workspace, window, cx)
        });
        let second_window = second.update(|window, _| window.window_handle());
        let mut draft = None;
        let (_, settings) = app.add_window_view(|window, cx| {
            let config = cx.new(|cx| owner.read(cx).config.current().clone());
            draft = Some(config.clone());
            let page =
                cx.new(|cx| SettingsPage::new(owner.clone(), owner_window, config, window, cx));
            Root::new(page, window, cx)
        });
        let settings_window = settings.update(|window, _| window.window_handle());
        let draft = draft.unwrap();
        for handle in [owner_window, second_window, settings_window] {
            app.update_window(handle, |_, window, cx| {
                assert_eq!(window.ui_scale(), 1.15);
                assert!(window.notifications(cx).is_empty());
                window.draw(cx).clear(cx);
            })?;
            let mut visual = VisualTestContext::from_window(handle, &app);
            assert!(visual.debug_bounds("ui-scale-popup").is_none());
        }

        let (increase, decrease, reset) = if cfg!(target_os = "macos") {
            ("cmd-=", "cmd--", "cmd-0")
        } else {
            ("ctrl-=", "ctrl--", "ctrl-0")
        };
        let focus = app.update_window(settings_window, |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
            window.focused(cx).unwrap()
        })?;
        let pending_wrap = draft.update(&mut app, |draft, cx| {
            draft.editor.soft_wrap = !draft.editor.soft_wrap;
            cx.notify();
            draft.editor.soft_wrap
        });
        app.simulate_keystrokes(settings_window, increase);
        app.simulate_keystrokes(settings_window, increase);
        app.update_window(settings_window, |_, window, cx| {
            assert!(focus.is_focused(window));
            assert!(window.notifications(cx).is_empty());
            assert_eq!(draft.read(cx).appearance.ui_scale_percent, 135);
            assert_eq!(draft.read(cx).editor.soft_wrap, pending_wrap);
        })?;
        let mut main_visual = VisualTestContext::from_window(owner_window, &app);
        main_visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(main_visual.debug_bounds("ui-scale-popup").is_none());

        let mut settings_visual = VisualTestContext::from_window(settings_window, &app);
        let viewport = settings_visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.viewport_size()
        });
        let popup = settings_visual.debug_bounds("ui-scale-popup").unwrap();
        assert!((popup.center().x - viewport.width / 2.).abs() < px(1.));
        assert!(popup.bottom() >= viewport.height - px(40.));
        for handle in [owner_window, second_window, settings_window] {
            app.update_window(handle, |_, window, _| assert_eq!(window.ui_scale(), 1.35))?;
        }
        assert!(std::fs::read_to_string(&path)?.contains("ui_scale_percent = 135 # keep"));
        assert_eq!(
            ConfigFile::load(Some(path))
                .current()
                .appearance
                .ui_scale_percent,
            135
        );

        app.update_window(owner_window, |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })?;
        app.run_until_parked();
        let popup_alpha = |visual: &mut VisualTestContext, elapsed_ms| {
            visual
                .executor()
                .advance_clock(Duration::from_millis(elapsed_ms));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let center = visual.debug_bounds("ui-scale-popup")?.center();
            Some(visual.update(|window, _| {
                let sample = center.scale(window.scale_factor());
                window
                    .painted_quads()
                    .iter()
                    .rev()
                    .filter(|quad| {
                        quad.bounds.contains(&sample) && quad.content_mask.bounds.contains(&sample)
                    })
                    .find_map(|quad| quad.background.as_solid().map(|color| color.a))
                    .expect("painted popup background")
            }))
        };
        app.simulate_keystrokes(owner_window, decrease);
        app.update_window(owner_window, |_, window, _| {
            assert_eq!(window.ui_scale(), 1.25)
        })?;
        let entering = popup_alpha(&mut main_visual, 75).unwrap();
        let shown = popup_alpha(&mut main_visual, 75).unwrap();
        assert!(entering > 0. && entering < shown);

        assert_eq!(popup_alpha(&mut main_visual, 950), Some(shown));
        app.simulate_keystrokes(owner_window, reset);
        app.update_window(second_window, |_, window, _| {
            assert_eq!(window.ui_scale(), 1.)
        })?;
        assert_eq!(popup_alpha(&mut main_visual, 0), Some(shown));
        assert_eq!(popup_alpha(&mut main_visual, 1199), Some(shown));
        assert_eq!(popup_alpha(&mut main_visual, 1), Some(shown));
        let leaving = popup_alpha(&mut main_visual, 55).unwrap();
        assert!(leaving > 0. && leaving < shown);

        app.simulate_keystrokes(owner_window, decrease);
        assert_eq!(popup_alpha(&mut main_visual, 0), Some(leaving));
        assert_eq!(popup_alpha(&mut main_visual, 150), Some(shown));
        assert_eq!(popup_alpha(&mut main_visual, 1050), Some(shown));
        assert_eq!(popup_alpha(&mut main_visual, 110), None);

        app.update(|cx| cx.set_reduce_motion(true));
        app.simulate_keystrokes(owner_window, reset);
        assert_eq!(popup_alpha(&mut main_visual, 0), Some(shown));
        assert_eq!(popup_alpha(&mut main_visual, 1199), Some(shown));
        assert_eq!(popup_alpha(&mut main_visual, 1), None);

        let repo = fixture.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        std::fs::write(repo.join("notes.txt"), "Presentation notes\n")?;
        main_visual.update(|window, cx| {
            owner.update(cx, |workspace, cx| {
                workspace.open_repository(
                    crate::repository::Location {
                        root: repo,
                        file: Some("notes.txt".into()),
                    },
                    window,
                    cx,
                );
            });
        });
        main_visual.run_until_parked();

        for (shortcut, step, limit, native_size) in [
            (decrease, -10, 50, size(px(740.), px(480.))),
            (increase, 10, 250, size(px(1920.), px(1080.))),
        ] {
            main_visual.simulate_resize(native_size);
            let mut expected = 100;
            while expected != limit {
                expected += step;
                app.simulate_keystrokes(owner_window, shortcut);
                app.update_window(owner_window, |_, window, _| {
                    assert_eq!(window.ui_scale(), expected as f32 / 100.);
                })?;
            }
            app.simulate_keystrokes(owner_window, shortcut);
            let scale = limit as f32 / 100.;
            let viewport = main_visual.update(|window, cx| {
                assert_eq!(window.ui_scale(), scale);
                assert_eq!(window.window_bounds().get_bounds().size, native_size);
                window.draw(cx).clear(cx);
                window.viewport_size()
            });
            assert_eq!(viewport, native_size.map(|side| side / scale));

            let nav = main_visual.debug_bounds("nav-git").unwrap();
            let actions = main_visual
                .debug_bounds("workspace-topbar-actions")
                .unwrap();
            let tree = main_visual
                .debug_bounds("workspace-file-tree-viewport")
                .unwrap();
            let editor = main_visual.debug_bounds("workspace-editor").unwrap();
            let status = main_visual.debug_bounds("workspace-status").unwrap();
            let popup = main_visual.debug_bounds("ui-scale-popup").unwrap();
            assert!(nav.right() < actions.left(), "top bar at {limit}%");
            assert!(tree.right() <= editor.left(), "file tree at {limit}%");
            assert!(editor.bottom() <= status.top(), "editor at {limit}%");
            for bounds in [actions, tree, editor, status, popup] {
                assert!(bounds.size.width > px(0.) && bounds.size.height > px(0.));
                assert!(bounds.right() <= viewport.width && bounds.bottom() <= viewport.height);
            }

            app.simulate_keystrokes(owner_window, reset);
            app.update_window(owner_window, |_, window, _| {
                assert_eq!(window.ui_scale(), 1.)
            })?;
        }

        Ok(())
    }

    #[::core::prelude::v1::test]
    fn reloads_config_in_open_windows_and_protects_a_conflicting_settings_draft()
    -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("config.toml");
        let config = ConfigFile::load(Some(path.clone()));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let (owner, visual) = app.add_window_view(|window, cx| {
            Workspace::with_config(
                store.clone(),
                config.clone(),
                WorkspaceView::Editor,
                window,
                cx,
            )
        });
        let owner_window = visual.update(|window, _| window.window_handle());
        let (second, _) = app.add_window_view(|window, cx| {
            Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
        });
        let mut settings = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let draft = cx.new(|cx| owner.read(cx).config.current().clone());
            let page =
                cx.new(|cx| SettingsPage::new(owner.clone(), owner_window, draft, window, cx));
            settings = Some(page.clone());
            Root::new(page, window, cx)
        });
        let settings = settings.unwrap();
        let wait = |visual: &mut VisualTestContext, message, ready: &dyn Fn(&App) -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                visual.executor().advance_clock(Duration::from_millis(25));
                visual.run_until_parked();
                if visual.update(|_, cx| ready(cx)) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "Waiting for {message}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let write = |contents: &str| crate::repository::atomic_write(&path, contents.as_bytes());
        write("[editor]\nline_numbers = false\n[keyboard.shortcuts]\n\"file.save\" = [\"f9\"]\n")?;
        wait(
            visual,
            "both workspaces and the clean settings form to update",
            &|cx| {
                [&owner, &second]
                    .into_iter()
                    .all(|workspace| !workspace.read(cx).config.current().editor.line_numbers)
                    && !settings.read(cx).draft.read(cx).editor.line_numbers
                    && shortcuts::display("file.save", cx).as_deref() == Some("F9")
            },
        );

        write("[editor\n")?;
        wait(visual, "the parsing error", &|cx| {
            owner.read(cx).config.load_error.is_some()
        });
        visual.update(|_, cx| assert!(!owner.read(cx).config.current().editor.line_numbers));

        visual.update(|_, cx| {
            let draft = settings.read(cx).draft.clone();
            draft.update(cx, |draft, cx| {
                draft.editor.soft_wrap = false;
                cx.notify();
            });
            assert!(settings.read(cx).conflicts_with(&owner.read(cx).config, cx));
        });
        let external = "[editor]\nline_numbers = true # External edit\n";
        write(external)?;
        wait(
            visual,
            "recovery from the parsing error and the draft conflict",
            &|cx| {
                let workspace = owner.read(cx);
                workspace.config.load_error.is_none()
                    && workspace.config.current().editor.line_numbers
                    && settings.read(cx).conflicts_with(&workspace.config, cx)
            },
        );
        visual.update(|window, cx| {
            settings.update(cx, |page, cx| page.edit_config(window, cx));
            assert!(!settings.read(cx).draft.read(cx).editor.soft_wrap);
        });
        assert_eq!(std::fs::read_to_string(&path)?, external);

        visual.update(|window, cx| {
            settings.update(cx, |page, cx| page.use_disk_settings(window, cx));
            let page = settings.read(cx);
            assert_eq!(page.draft.read(cx), owner.read(cx).config.current());
            assert!(!page.conflicts_with(&owner.read(cx).config, cx));
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn sidebar_footer_opens_the_active_config_and_closes_settings() -> anyhow::Result<()> {
        for invalid in [false, true] {
            let fixture = tempfile::tempdir()?;
            let path = fixture.path().join("custom/config.toml");
            let malformed = "[editor\n";
            if invalid {
                std::fs::create_dir_all(path.parent().unwrap())?;
                std::fs::write(&path, malformed)?;
            }
            let config = ConfigFile::load(Some(path.clone()));
            let store = Arc::new(Store::new(fixture.path().join("state"))?);
            let mut app = TestAppContext::build_with_text_system(
                TestDispatcher::new(0),
                None,
                crate::test_support::text_system(cfg!(target_os = "linux")),
            );
            app.update(gpui_component::init);
            let (owner, visual) = app.add_window_view(|window, cx| {
                Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
            });
            let owner_window = visual.update(|window, _| window.window_handle());
            let (_, visual) = app.add_window_view(|window, cx| {
                let draft = cx.new(|cx| owner.read(cx).config.current().clone());
                let page = cx.new(|cx| SettingsPage::new(owner, owner_window, draft, window, cx));
                Root::new(page, window, cx)
            });
            visual.simulate_resize(size(px(720.), px(520.)));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let footer = visual
                .debug_bounds("settings-edit-config")
                .expect("sidebar footer");
            assert!(footer.left() < px(16.));
            assert!(footer.right() <= px(152.));
            let navigation_bottom = if invalid {
                visual.debug_bounds("settings-error").unwrap().top()
            } else {
                visual.update(|window, _| window.viewport_size().height)
            };
            let bottom_gap = navigation_bottom - footer.bottom();
            assert!(
                (px(0.)..=px(20.)).contains(&bottom_gap),
                "Invalid TOML: {invalid}, footer: {footer:?}, navigation bottom: {navigation_bottom:?}"
            );

            let settings_window = visual.update(|window, _| window.window_handle());
            visual.simulate_click(footer.center(), Modifiers::default());
            visual.run_until_parked();
            let expected = if invalid { malformed } else { "version = 1\n" };
            assert_eq!(std::fs::read_to_string(&path)?, expected);
            let path = path.canonicalize()?;
            app.update(|cx| {
                assert!(!cx.windows().contains(&settings_window));
                assert!(cx.windows().into_iter().any(|handle| {
                    handle
                        .update(cx, |root, _, cx| {
                            root.downcast::<Root>()
                                .ok()
                                .and_then(|root| {
                                    root.read(cx).view().clone().downcast::<Workspace>().ok()
                                })
                                .is_some_and(|workspace| {
                                    let workspace = workspace.read(cx);
                                    workspace.standalone_state.standalone
                                        && workspace.standalone_active_path()
                                            == Some(path.as_path())
                                        && workspace.view == WorkspaceView::Editor
                                })
                        })
                        .unwrap_or(false)
                }));
            });
        }
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn ai_provider_settings_mask_the_key_and_fetch_model_ids() -> anyhow::Result<()> {
        use std::{
            io::{BufRead as _, BufReader, Write as _},
            net::TcpListener,
            time::Instant,
        };

        struct ProviderProbe(Entity<SettingsPage>);
        impl Render for ProviderProbe {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                Settings::new("provider-test").page(SettingPage::new(t!("ai.page")).group(
                    SettingGroup::new().item(self.0.read(cx).provider_settings(self.0.downgrade())),
                ))
            }
        }

        crate::ai::install_test_keyring();
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let base_url = format!("http://{}/v1", listener.local_addr()?);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut request).unwrap() > 0);
                }
                assert!(request.starts_with("GET /v1/models HTTP/1.1\r\n"));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("\r\nauthorization: bearer test-credential\r\n")
                );
                let body = r#"{"data":[{"id":"writer"},{"id":"reader"},{"id":"reader"}]}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                )
                .unwrap();
            }
        });
        let fixture = tempfile::tempdir()?;
        let config_path = fixture.path().join("config.toml");
        let config = ConfigFile::load(Some(config_path.clone()));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let (owner, owner_window) = app.add_window_view(|window, cx| {
            Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
        });
        let owner_window = owner_window.update(|window, _| window.window_handle());
        let mut settings = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let draft = cx.new(|cx| owner.read(cx).config.current().clone());
            let page =
                cx.new(|cx| SettingsPage::new(owner.clone(), owner_window, draft, window, cx));
            settings = Some(page.clone());
            let probe = cx.new(|_| ProviderProbe(page));
            Root::new(probe, window, cx)
        });
        let page = settings.unwrap();
        visual.simulate_resize(size(px(760.), px(650.)));
        visual.update(|window, cx| {
            let settings = page.read(cx);
            let key = settings.ai_key.clone();
            assert!(key.read(cx).presentation().placeholder().is_empty());
            for (state, value) in [
                (settings.ai_base.clone(), base_url.as_str()),
                (key.clone(), "test-credential"),
            ] {
                state.update(cx, |input, cx| input.set_value(value, window, cx));
            }
            assert!(key.read(cx).presentation().is_masked());
            window.draw(cx).clear(cx);
        });
        let field_y = |visual: &mut VisualTestContext, selector| {
            visual.debug_bounds(selector).unwrap().origin.y
        };
        assert!(field_y(visual, "ai-base-url") < field_y(visual, "ai-api-key"));
        assert!(field_y(visual, "ai-api-key") < field_y(visual, "ai-model-id"));
        let click_and_wait = |visual: &mut VisualTestContext, selector| {
            let button = visual.debug_bounds(selector).unwrap();
            visual.simulate_click(button.center(), Modifiers::default());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                visual.run_until_parked();
                if !visual.update(|_, cx| {
                    let settings = page.read(cx);
                    settings.ai_saving || settings.ai_fetching_models
                }) {
                    break;
                }
                assert!(Instant::now() < deadline, "{selector} did not finish");
                std::thread::sleep(Duration::from_millis(10));
            }
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        click_and_wait(visual, "ai-fetch-models");
        let picker = visual
            .debug_bounds("ai-model-picker")
            .expect("model picker");
        assert_eq!(picker.size.height, px(26.));
        visual.update(|window, _| {
            let bounds = picker.scale(window.scale_factor());
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| { quad.bounds == bounds && quad.border_widths.top.0 > 0. })
            );
        });
        visual.simulate_click(picker.center(), Modifiers::default());
        visual.simulate_keystrokes("down enter");
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| page.read(cx).ai_model.read(cx).value()),
            "reader"
        );
        click_and_wait(visual, "ai-save-provider");
        let config = ConfigFile::load(Some(config_path.clone()));
        let saved = config.current().ai.clone();
        assert_eq!(saved.base_url, base_url);
        assert_eq!(saved.model, "reader");
        assert!(!saved.credential.is_empty());
        assert!(!std::fs::read_to_string(&config_path)?.contains("test-credential"));
        visual.update(|_, cx| {
            let key = page.read(cx).ai_key.clone();
            assert_eq!(key.read(cx).text().len(), 0);
            assert_eq!(
                key.read(cx).presentation().placeholder().as_str(),
                SAVED_API_KEY_MASK
            );
            assert!(owner.read(cx).ai.snapshot(true).is_some());
        });
        click_and_wait(visual, "ai-fetch-models");
        assert!(visual.debug_bounds("ai-model-picker").is_some());
        server.join().unwrap();
        visual.update(|window, cx| {
            let base = page.read(cx).ai_base.clone();
            base.update(cx, |base, cx| {
                base.replace_all("https://different.invalid", window, cx)
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            let settings = page.read(cx);
            assert!(
                settings
                    .ai_key
                    .read(cx)
                    .presentation()
                    .placeholder()
                    .is_empty()
            );
            assert!(settings.ai_models.is_none());
            window.draw(cx).clear(cx);
        });
        click_and_wait(visual, "ai-fetch-models");
        assert!(visual.update(|_, cx| page.read(cx).ai_models_error.is_some()));
        click_and_wait(visual, "ai-save-provider");
        assert_eq!(
            ConfigFile::load(Some(config_path.clone())).current().ai,
            saved
        );
        assert!(visual.update(|_, cx| page.read(cx).error.is_some()));
        crate::ai::remove_credential(&config_path, &saved);
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn page_reset_keeps_settings_title_and_content_in_place() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let (owner, visual) = app.add_window_view(|window, cx| {
            Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
        });
        let owner_window = visual.update(|window, _| window.window_handle());
        let draft = app.new(|_| Config::default());
        let (_, visual) = app.add_window_view(|window, cx| {
            let page = cx.new(|cx| {
                SettingsPage::new(owner.clone(), owner_window, draft.clone(), window, cx)
            });
            Root::new(page, window, cx)
        });
        visual.simulate_resize(size(px(560.), px(640.)));
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        let geometry = |visual: &mut VisualTestContext| {
            ["settings-page-title-row", "settings-code-preview-title"]
                .map(|selector| visual.debug_bounds(selector).unwrap())
        };
        draw(visual);
        let clean = geometry(visual);
        assert!(visual.debug_bounds("settings-page-reset").is_none());

        draft.update(visual, |draft, cx| {
            draft.appearance.file_tree_sticky_scroll = !draft.appearance.file_tree_sticky_scroll;
            draft.appearance.throttle_inactive_windows = false;
            cx.notify();
        });
        draw(visual);
        let reset = visual.debug_bounds("settings-page-reset").unwrap();
        assert_eq!(geometry(visual), clean);

        visual.simulate_click(reset.center(), Modifiers::default());
        draw(visual);
        assert!(visual.debug_bounds("settings-page-reset").is_none());
        visual.update(|_, cx| {
            let appearance = &draft.read(cx).appearance;
            assert!(appearance.file_tree_sticky_scroll);
            assert!(appearance.throttle_inactive_windows);
        });
        assert_eq!(geometry(visual), clean);

        Ok(())
    }

    #[::core::prelude::v1::test]
    fn code_palette_preview_is_collapsed_until_opened() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let (owner, owner_window) = app.add_window_view(|window, cx| {
            Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
        });
        let owner_window = owner_window.update(|window, _| window.window_handle());
        let mut settings_draft = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let draft = cx.new(|cx| owner.read(cx).config.current().clone());
            settings_draft = Some(draft.clone());
            let page = cx.new(|cx| SettingsPage::new(owner, owner_window, draft, window, cx));
            Root::new(page, window, cx)
        });
        let draft = settings_draft.unwrap();
        visual.simulate_resize(size(px(760.), px(760.)));
        let settle = |visual: &mut VisualTestContext| {
            for _ in 0..60 {
                visual.executor().advance_clock(Duration::from_millis(16));
                visual.update(|window, cx| {
                    window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                });
            }
        };
        let assert_window_background = |visual: &mut VisualTestContext, position: Point<Pixels>| {
            visual.update(|window, cx| {
                let position = position.scale(window.scale_factor());
                let background = window.painted_quads().into_iter().rev().find(|quad| {
                    quad.bounds.contains(&position)
                        && quad.content_mask.bounds.contains(&position)
                        && !quad.background.is_transparent()
                });
                assert_eq!(
                    background.map(|quad| quad.background),
                    Some(cx.theme().tokens.background.into())
                );
            });
        };
        settle(visual);
        let assert_search_insets = |visual: &mut VisualTestContext| {
            let field = visual.debug_bounds("settings-search-field").unwrap();
            let icon = visual.debug_bounds("settings-search-icon").unwrap();
            let left = icon.left() - field.left();
            let top = icon.top() - field.top();
            let bottom = field.bottom() - icon.bottom();
            assert!(
                (left - top).abs() <= px(0.5) && (left - bottom).abs() <= px(0.5),
                "settings search icon insets: left={left:?}, top={top:?}, bottom={bottom:?}"
            );
        };
        assert_search_insets(visual);
        assert!(
            visual
                .debug_bounds("settings-code-preview-sample")
                .is_none()
        );

        for open in [true, false] {
            let title = visual
                .debug_bounds("settings-code-preview-title")
                .expect("the preview title stays visible while collapsed");
            assert_eq!(title.size.height, px(18.));
            assert_window_background(visual, title.center());
            visual.simulate_click(title.center(), Modifiers::default());
            settle(visual);
            let sample = visual.debug_bounds("settings-code-preview-sample");
            assert_eq!(sample.is_some(), open);
            if let Some(sample) = sample {
                assert_window_background(visual, sample.center());
            }
        }

        visual.simulate_resize(size(px(560.), px(400.)));
        settle(visual);
        let title_at_default = visual.debug_bounds("settings-window-title").unwrap();
        let preview_title_size = visual
            .debug_bounds("settings-code-preview-title")
            .unwrap()
            .size;
        draft.update(visual, |draft, cx| {
            draft.appearance.ui_font_size = UI_FONT_SIZE_MAX;
            cx.notify();
        });
        settle(visual);
        let title_at_max = visual.debug_bounds("settings-window-title").unwrap();
        assert!(title_at_max.size.width > title_at_default.size.width);
        assert_eq!(title_at_max.size.height, title_at_default.size.height);
        assert_eq!(
            visual
                .debug_bounds("settings-code-preview-title")
                .unwrap()
                .size,
            preview_title_size
        );
        visual.update(|window, _| assert_eq!(window.rem_size(), px(UI_FONT_SIZE_MAX as f32)));
        assert_search_insets(visual);

        Ok(())
    }
}
