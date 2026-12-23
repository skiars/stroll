use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use gpui::{App, AppContext as _, Context, Window};
use gpui_component::{
    highlighter::LanguageRegistry,
    input::{Rope, RopeExt as _, TabSize},
};
use rust_i18n::t;

use super::source::{ExLineAddress, ExLineRange, SetOptionOp};
use crate::{
    paths,
    repository::Document,
    workspace::{FileBuffer, OpenFile, Workspace, WorkspaceView, app_menu, toast, untitled},
};

struct ResolvedExPath {
    key: PathBuf,
    destination: PathBuf,
}

impl Workspace {
    pub(super) fn ex_home_dir(&self) -> Option<PathBuf> {
        self.standalone_state
            .standalone_home
            .clone()
            .or_else(dirs::home_dir)
    }

    pub(in crate::workspace) fn ex_display_path(&self, path: &Path) -> String {
        if let Some(dest) = self.standalone_state.untitled_destinations.get(path) {
            if let Some(repo) = &self.repository
                && repo.ssh.is_none()
                && let Ok(rel) = dest.strip_prefix(&repo.root)
            {
                return paths::display(rel);
            }
            return if self.standalone_state.standalone {
                paths::display_from_home(dest, self.standalone_state.standalone_home.as_deref())
            } else {
                paths::display(dest)
            };
        }
        if self.standalone_state.standalone && path.is_absolute() {
            paths::display_from_home(path, self.standalone_state.standalone_home.as_deref())
        } else {
            self.display_file_path(path)
        }
    }

    fn resolve_ex_path(&self, raw: &str, active_path: Option<&Path>) -> Result<ResolvedExPath> {
        let trimmed = raw.trim();
        ensure!(!trimmed.is_empty(), t!("storage.local_regular_file"));

        let expanded = if trimmed == "~" {
            self.ex_home_dir()
                .context("Could not resolve home directory")?
        } else if let Some(rest) = trimmed.strip_prefix("~/") {
            self.ex_home_dir()
                .context("Could not resolve home directory")?
                .join(rest)
        } else {
            PathBuf::from(trimmed)
        };

        if let Some(repo) = &self.repository {
            if repo.ssh.is_some() {
                ensure!(!expanded.is_absolute(), t!("common.path_outside_repo"));
                let normalized = normalize_lexical(&expanded);
                crate::remote::RepoPath::from_local(&normalized)?;
                return Ok(ResolvedExPath {
                    key: normalized.clone(),
                    destination: normalized,
                });
            }

            let abs = if expanded.is_absolute() {
                expanded
            } else {
                repo.root.join(expanded)
            };
            let normalized = normalize_lexical(&abs);
            let canonical_abs = canonicalize_with_missing_tail(&normalized)?;
            ensure!(!canonical_abs.is_dir(), t!("storage.local_regular_file"));
            let repo_root = repo
                .root
                .canonicalize()
                .unwrap_or_else(|_| repo.root.clone());
            let key = canonical_abs
                .strip_prefix(&repo_root)
                .or_else(|_| normalized.strip_prefix(&repo.root))
                .map_err(|_| anyhow::anyhow!(t!("common.path_outside_repo")))?
                .to_owned();
            ensure!(
                !key.as_os_str().is_empty()
                    && key.components().all(|part| part.as_os_str() != ".git"),
                t!("storage.local_regular_file")
            );
            let destination = repo.root.join(&key);
            return Ok(ResolvedExPath { key, destination });
        }

        let base = active_path
            .and_then(|active| {
                if untitled::is_untitled(active) {
                    self.standalone_state
                        .untitled_destinations
                        .get(active)
                        .and_then(|dest| dest.parent())
                        .map(Path::to_path_buf)
                } else {
                    active.parent().map(Path::to_path_buf)
                }
            })
            .or_else(|| self.ex_home_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let abs = if expanded.is_absolute() {
            expanded
        } else {
            base.join(expanded)
        };
        let normalized = normalize_lexical(&abs);
        let canonical_abs = canonicalize_with_missing_tail(&normalized)?;
        ensure!(
            !canonical_abs.is_dir()
                && canonical_abs
                    .components()
                    .all(|part| part.as_os_str() != ".git"),
            t!("storage.local_regular_file")
        );
        Ok(ResolvedExPath {
            key: canonical_abs.clone(),
            destination: canonical_abs,
        })
    }

    pub(super) fn vim_file_info(&self, window: &mut Window, cx: &mut App) {
        let Some(file) = self.active_file() else {
            let Some(path) = self.tabs.active() else {
                toast::error(window, cx, "E32: No file name");
                return;
            };
            let display_path = self.ex_display_path(path);
            toast::transient_info(window, cx, format!("\"{display_path}\" [readonly]"));
            return;
        };
        let display_path = if untitled::is_untitled(&file.path)
            && !self
                .standalone_state
                .untitled_destinations
                .contains_key(&file.path)
        {
            "[No Name]".to_owned()
        } else {
            self.ex_display_path(&file.path)
        };
        let mut flags = String::new();
        if self.tab_is_dirty(&file.path) {
            flags.push_str(" [Modified]");
        }
        if self.file_editor_locked(file) {
            flags.push_str(" [readonly]");
        }
        if untitled::is_untitled(&file.path) || file.missing {
            flags.push_str(" [New]");
        }
        let editor = file.editor.read(cx);
        let text = editor.text();
        if text.len() == 0 {
            toast::transient_info(
                window,
                cx,
                format!("\"{display_path}\"{flags} --No lines in buffer--"),
            );
            return;
        }
        let total_lines = text.lines_len().max(1);
        let caret = editor.cursor_position();
        let line = caret.line as usize + 1;
        let col = caret.character as usize + 1;
        let percent = (line * 100 / total_lines).min(100);
        toast::transient_info(
            window,
            cx,
            format!(
                "\"{display_path}\"{flags} {total_lines} lines --{percent}%-- (Ln {line}, Col {col})"
            ),
        );
    }

    pub(super) fn vim_rename_buffer(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            toast::error(window, cx, "E32: No file name");
            return;
        };
        if !self.files.contains_key(&path) {
            toast::error(window, cx, "Cannot rename non-editable buffer");
            return;
        }
        let resolved = match self.resolve_ex_path(&name, Some(&path)) {
            Ok(resolved) => resolved,
            Err(error) => {
                toast::error(window, cx, format!("{error:#}"));
                return;
            }
        };
        let already_open = (resolved.key != path
            && (self.tabs.index(&resolved.key).is_some()
                || self.files.contains_key(&resolved.key)))
            || self
                .standalone_state
                .untitled_destinations
                .iter()
                .any(|(key, dest)| key != &path && *dest == resolved.destination);
        let is_untitled = untitled::is_untitled(&path);
        let is_anonymous = is_untitled
            && !self
                .standalone_state
                .untitled_destinations
                .contains_key(&path);

        if is_anonymous {
            if already_open {
                toast::error(window, cx, t!("workspace.tree_destination_exists"));
                return;
            }
            self.standalone_state
                .untitled_destinations
                .insert(path.clone(), resolved.destination);
            self.standalone_state.untitled_titles.remove(&path);
            if self
                .files
                .get(&path)
                .is_some_and(|file| file.language_override.is_none())
            {
                self.refresh_auto_language(&path, false, window, cx);
            }
            self.sync_standalone_title(window, cx);
            app_menu::sync_app_menus(cx);
            cx.notify();
            self.vim_file_info(window, cx);
            return;
        }

        if resolved.key == path
            || self.standalone_state.untitled_destinations.get(&path) == Some(&resolved.destination)
        {
            self.vim_file_info(window, cx);
            return;
        }

        if let Some(existing) = self
            .tabs
            .index(&resolved.key)
            .map(|_| resolved.key.clone())
            .or_else(|| {
                self.standalone_state
                    .untitled_destinations
                    .iter()
                    .find(|(key, dest)| *key != &path && **dest == resolved.destination)
                    .map(|(key, _)| key.clone())
            })
        {
            self.switch_view(WorkspaceView::Editor, window, cx);
            self.open_file(existing, false, window, cx);
            self.vim_file_info(window, cx);
            return;
        }

        let (text, invalid_utf8, language_override, wrap, doc) = {
            let Some(file) = self.files.get(&path) else {
                return;
            };
            let mut doc = Document::untitled();
            doc.retain_buffer_line_ending(&file.document);
            (
                file.editor.read(cx).text().clone(),
                file.committed_invalid_utf8.clone(),
                file.language_override.clone(),
                file.wrap,
                doc,
            )
        };

        let new_key = untitled::next_untitled_path();
        self.standalone_state
            .untitled_destinations
            .insert(new_key.clone(), resolved.destination);
        let buffer = FileBuffer {
            document: doc,
            text: text.clone(),
            saved: Rope::new(),
            lsp_config: None,
        };
        self.install_file(&new_key, buffer, None, window, cx);
        if let Some(new_file) = self.files.get_mut(&new_key) {
            new_file.committed = text;
            new_file.dirty = true;
            if !invalid_utf8.is_empty() {
                new_file.committed_invalid_utf8 = invalid_utf8.clone();
                new_file.editor.update(cx, |editor, cx| {
                    editor.set_file_invalid_utf8(invalid_utf8, cx);
                });
            }
        }
        self.switch_view(WorkspaceView::Editor, window, cx);
        self.open_file(new_key.clone(), false, window, cx);
        if self
            .files
            .get(&new_key)
            .is_some_and(|file| file.wrap != wrap)
        {
            self.set_file_wrap(&new_key, Some(wrap), window, cx);
        }
        if let Some(override_id) = language_override {
            self.set_file_language(&new_key, Some(override_id), window, cx);
        } else {
            self.refresh_auto_language(&new_key, false, window, cx);
        }
        self.sync_standalone_title(window, cx);
        app_menu::sync_app_menus(cx);
        cx.notify();
        self.vim_file_info(window, cx);
    }

    pub(super) fn vim_edit(
        &mut self,
        path: Option<String>,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.tabs.active().map(Path::to_owned);
        let Some(raw_path) = path else {
            let Some(active) = active else {
                toast::error(window, cx, "E32: No file name");
                return;
            };
            if untitled::is_untitled(&active) {
                let bound_exists = self
                    .standalone_state
                    .untitled_destinations
                    .get(&active)
                    .filter(|_| self.repository.as_ref().is_none_or(|r| r.ssh.is_none()))
                    .and_then(|dest| {
                        std::fs::symlink_metadata(dest)
                            .is_ok()
                            .then(|| dest.clone())
                    });
                let Some(dest) = bound_exists else {
                    toast::error(window, cx, "E32: No file name");
                    return;
                };
                if !force && self.files.get(&active).is_some_and(|f| f.is_dirty()) {
                    toast::error(
                        window,
                        cx,
                        "E37: No write since last change (add ! to override)",
                    );
                    return;
                }
                let target_key = self
                    .repository
                    .as_ref()
                    .and_then(|repo| repo.local_file_key(&dest).ok())
                    .unwrap_or(dest);
                self.remove_tab(&active, window, cx);
                self.open_file(target_key, false, window, cx);
                return;
            }
            if !force && self.files.get(&active).is_some_and(|f| f.is_dirty()) {
                toast::error(
                    window,
                    cx,
                    "E37: No write since last change (add ! to override)",
                );
                return;
            }
            self.reload_from_disk(&active, window, cx);
            return;
        };

        let resolved = match self.resolve_ex_path(&raw_path, active.as_deref()) {
            Ok(resolved) => resolved,
            Err(error) => {
                toast::error(window, cx, format!("{error:#}"));
                return;
            }
        };

        if let Some(existing) = self
            .tabs
            .index(&resolved.key)
            .map(|_| resolved.key.clone())
            .or_else(|| {
                self.standalone_state
                    .untitled_destinations
                    .iter()
                    .find(|(_, dest)| **dest == resolved.destination)
                    .map(|(key, _)| key.clone())
            })
        {
            self.switch_view(WorkspaceView::Editor, window, cx);
            self.open_file(existing.clone(), false, window, cx);
            if force && !untitled::is_untitled(&existing) {
                self.reload_from_disk(&existing, window, cx);
            }
            return;
        }

        if self
            .repository
            .as_ref()
            .is_some_and(|repo| repo.ssh.is_some())
        {
            self.switch_view(WorkspaceView::Editor, window, cx);
            self.open_file(resolved.key, false, window, cx);
            return;
        }

        if std::fs::symlink_metadata(&resolved.destination).is_ok() {
            self.switch_view(WorkspaceView::Editor, window, cx);
            if self.repository.is_some() {
                self.open_file(resolved.key, false, window, cx);
            } else {
                self.open_chosen_local_file(resolved.destination, window, cx);
            }
            return;
        }

        self.switch_view(WorkspaceView::Editor, window, cx);
        let draft_key = self.named_draft(resolved.destination, window, cx);
        self.open_file(draft_key, false, window, cx);
        self.vim_file_info(window, cx);
    }

    pub(super) fn vim_save_force(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        self.keep_tab(&path, cx);
        if untitled::is_untitled(&path) {
            if let Some(dest) = self
                .standalone_state
                .untitled_destinations
                .get(&path)
                .cloned()
            {
                self.vim_save_untitled_overwrite(path, dest, false, window, cx);
            } else {
                self.save_new_file(path, false, window, cx);
            }
            return;
        }
        let overwrite = self
            .files
            .get(&path)
            .filter(|file| !file.missing)
            .and_then(|file| {
                if !file.document.conflict && file.external.is_none() {
                    return None;
                }
                file.external
                    .as_ref()
                    .map(|(digest, _, _)| *digest)
                    .or_else(|| Some(file.document.draft_baseline()))
            });
        self.save_buffer(path, false, overwrite, window, cx);
    }

    pub(super) fn vim_save_as(
        &mut self,
        raw_path: String,
        force: bool,
        saveas: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source_path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        if !self.files.contains_key(&source_path) {
            return;
        }
        self.keep_tab(&source_path, cx);

        let resolved = match self.resolve_ex_path(&raw_path, Some(&source_path)) {
            Ok(resolved) => resolved,
            Err(error) => {
                toast::error(window, cx, format!("{error:#}"));
                return;
            }
        };

        let is_ssh = self
            .repository
            .as_ref()
            .is_some_and(|repo| repo.ssh.is_some());
        if !is_ssh && !force && std::fs::symlink_metadata(&resolved.destination).is_ok() {
            toast::error(window, cx, "E13: File exists (add ! to override)");
            return;
        }

        let is_untitled = untitled::is_untitled(&source_path);
        let is_anonymous = is_untitled
            && !self
                .standalone_state
                .untitled_destinations
                .contains_key(&source_path);

        if is_anonymous {
            if self.tabs.index(&resolved.key).is_some() {
                toast::error(window, cx, t!("workspace.tree_destination_exists"));
                return;
            }
            if force {
                self.vim_save_untitled_overwrite(
                    source_path,
                    resolved.destination,
                    false,
                    window,
                    cx,
                );
            } else {
                self.save_untitled(source_path, resolved.destination, false, window, cx);
            }
            return;
        }

        if saveas {
            if resolved.key == source_path
                || self
                    .standalone_state
                    .untitled_destinations
                    .get(&source_path)
                    == Some(&resolved.destination)
            {
                self.vim_save_force(window, cx);
                return;
            }
            if is_ssh {
                toast::error(
                    window,
                    cx,
                    "Save as to a new path is not supported over SSH remote",
                );
                return;
            }
            self.finish_save_as(source_path, resolved.destination, false, window, cx);
            return;
        }

        if resolved.key == source_path && force && !is_untitled {
            self.vim_save_force(window, cx);
            return;
        }

        let Some(file) = self.files.get(&source_path) else {
            return;
        };
        let mut document = file.document.clone();
        let text = file.committed.clone();
        let invalid_utf8 = file.committed_invalid_utf8.clone();
        let repo = self.repository.clone();
        let target_key = resolved.key.clone();
        let remote_target = target_key.clone();
        let dest = resolved.destination.clone();
        let display_target = self.ex_display_path(&target_key);
        let write_task = cx.background_spawn(async move {
            if let Some(repo) = repo.as_deref().filter(|r| r.ssh.is_some()) {
                if let Some(mut disk) = Document::read_for_editor_sync(Some(repo), &remote_target)?
                {
                    ensure!(force, "E13: File exists (add ! to override)");
                    disk.retain_buffer_line_ending(&document);
                    disk.save_rope_target(Some(repo), &remote_target, &text, &invalid_utf8)?;
                } else {
                    document.recreate_rope_target(
                        Some(repo),
                        &remote_target,
                        &text,
                        &invalid_utf8,
                    )?;
                }
                return Ok::<(), anyhow::Error>(());
            }
            let encoded = document.encode_editor_buffer(&text, &invalid_utf8);
            if !force && std::fs::symlink_metadata(&dest).is_ok() {
                anyhow::bail!("E13: File exists (add ! to override)");
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if force {
                std::fs::write(&dest, &encoded)?;
            } else {
                use std::io::Write as _;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dest)?;
                f.write_all(&encoded)?;
                f.sync_all()?;
            }
            Ok(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = write_task.await;
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        if !is_ssh
                            && !target_key.is_absolute()
                            && this.repository.is_some()
                            && let Some(parent) = target_key.parent()
                        {
                            this.refresh_tree_paths([parent.to_owned()], window, cx);
                        }
                        toast::transient_info(window, cx, format!("\"{display_target}\" written"));
                    }
                    Err(error) => {
                        toast::error(window, cx, format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn vim_save_untitled_overwrite(
        &mut self,
        source: PathBuf,
        dest: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy || self.saving.contains(&source) {
            return;
        }
        let Some(file) = self.files.get(&source) else {
            return;
        };
        let repo = self.repository.clone();
        let is_bound = self.standalone_state.untitled_destinations.get(&source) == Some(&dest);
        let destination =
            untitled::untitled_destination(repo.as_deref(), dest, is_bound).and_then(|path| {
                ensure!(
                    !untitled::is_untitled(&path) && self.tabs.index(&path).is_none(),
                    t!("workspace.tree_destination_exists")
                );
                Ok(path)
            });
        let path = match destination {
            Ok(path) => path,
            Err(error) => {
                self.show_error(error, window, cx);
                return;
            }
        };
        let mut document = file.document.clone();
        let saved = file.editor.read(cx).text().clone();
        let invalid_utf8 = file.committed_invalid_utf8.clone();
        let text = saved.clone();
        let target = path.clone();
        let write = cx.background_spawn(async move {
            if let Some(mut disk) = Document::read_for_editor_sync(repo.as_deref(), &target)? {
                disk.retain_buffer_line_ending(&document);
                disk.save_rope_target(repo.as_deref(), &target, &text, &invalid_utf8)?;
                Ok::<_, anyhow::Error>(disk)
            } else {
                document.recreate_rope_target(repo.as_deref(), &target, &text, &invalid_utf8)?;
                Ok::<_, anyhow::Error>(document)
            }
        });
        self.saving.insert(source.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = write.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&source);
                match result.and_then(|document| {
                    this.bind_untitled_path(&source, &path, document, saved, window, cx)
                }) {
                    Ok(()) => {
                        if close_after && !this.tab_is_dirty(&path) {
                            this.close_tabs(vec![path], window, cx);
                        }
                    }
                    Err(error) => {
                        this.show_error(error, window, cx);
                    }
                }
                app_menu::sync_app_menus(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn vim_save_and_close(
        &mut self,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        self.keep_tab(&path, cx);
        if untitled::is_untitled(&path) {
            if force
                && let Some(dest) = self
                    .standalone_state
                    .untitled_destinations
                    .get(&path)
                    .cloned()
            {
                self.vim_save_untitled_overwrite(path, dest, true, window, cx);
            } else {
                self.save_new_file(path, true, window, cx);
            }
            return;
        }
        if force {
            let overwrite = self
                .files
                .get(&path)
                .filter(|file| !file.missing)
                .and_then(|file| {
                    if !file.document.conflict && file.external.is_none() {
                        return None;
                    }
                    file.external
                        .as_ref()
                        .map(|(digest, _, _)| *digest)
                        .or_else(|| Some(file.document.draft_baseline()))
                });
            self.save_buffer(path, true, overwrite, window, cx);
        } else {
            self.start_save(path, true, window, cx);
        }
    }

    pub(super) fn vim_save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.tabs.paths().to_vec();
        let mut anonymous_dirty = false;
        for path in paths {
            if untitled::is_untitled(&path) {
                if self
                    .standalone_state
                    .untitled_destinations
                    .contains_key(&path)
                {
                    self.save_new_file(path, false, window, cx);
                } else if self.tab_is_dirty(&path) {
                    anonymous_dirty = true;
                }
            } else if self
                .files
                .get(&path)
                .is_some_and(|file| file.is_dirty() || file.has_unsaved_changes())
            {
                self.start_save(path, false, window, cx);
            }
        }
        if anonymous_dirty {
            toast::error(window, cx, "E32: No file name for untitled buffer");
        }
    }

    pub(super) fn vim_save_and_close_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.tabs.paths().to_vec();
        let mut anonymous_dirty = false;
        for path in paths {
            if untitled::is_untitled(&path) {
                if self
                    .standalone_state
                    .untitled_destinations
                    .contains_key(&path)
                {
                    self.save_new_file(path, true, window, cx);
                } else if self.tab_is_dirty(&path) {
                    anonymous_dirty = true;
                } else {
                    self.close_tabs(vec![path], window, cx);
                }
            } else if self
                .files
                .get(&path)
                .is_some_and(|file| file.is_dirty() || file.has_unsaved_changes())
            {
                self.start_save(path, true, window, cx);
            } else {
                self.close_tabs(vec![path], window, cx);
            }
        }
        if anonymous_dirty {
            toast::error(window, cx, "E32: No file name for untitled buffer");
        }
    }

    pub(super) fn vim_force_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        self.remove_tab(&path, window, cx);
        self.restore_active_file(window, cx);
        self.sync_standalone_title(window, cx);
        app_menu::sync_app_menus(cx);
        cx.notify();
    }

    pub(super) fn vim_force_close_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.tabs.paths().to_vec();
        for path in paths {
            self.remove_tab(&path, window, cx);
        }
        self.restore_active_file(window, cx);
        self.sync_standalone_title(window, cx);
        app_menu::sync_app_menus(cx);
        cx.notify();
    }

    fn effective_language_id(&self, file: &OpenFile, _cx: &App) -> String {
        if let Some(override_id) = &file.language_override {
            return override_id.clone();
        }
        file.detected_language.to_string()
    }

    fn resolve_ex_filetype(&self, path: &Path, query: &str) -> Option<String> {
        let lower = query.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        let canonical = match lower.as_str() {
            "py" | "python3" => "python",
            "sh" | "zsh" | "ksh" | "ash" | "dash" | "shell" => "bash",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "ts" | "mts" | "cts" => "typescript",
            "md" | "markdown" => "markdown",
            "rs" => "rust",
            "yml" => "yaml",
            "c++" => "cpp",
            "dosini" | "cfg" | "systemd" | "gitconfig" | "editorconfig" => "ini",
            "env" | "properties" | "jproperties" => "dotenv",
            "config" | "sshconfig" | "ssh_config" | "sshdconfig" | "nginx" | "tmux" | "fstab"
            | "crontab" => "conf",
            "gitignore" | "dockerignore" => "ignore",
            "patch" => "diff",
            "plain" | "plaintext" | "none" | "text" => "text",
            other => other,
        };
        if canonical == "text" {
            return Some("text".to_owned());
        }
        let resources = self.source_resources(path);
        let available = resources.available_languages();
        if let Some(option) = available.iter().find(|option| {
            option.id.eq_ignore_ascii_case(canonical) || option.id.eq_ignore_ascii_case(&lower)
        }) {
            return Some(option.id.clone());
        }
        if let Some(option) = available.iter().find(|option| {
            option.label.eq_ignore_ascii_case(canonical)
                || option.label.eq_ignore_ascii_case(&lower)
                || option.aliases.iter().any(|alias| {
                    alias.eq_ignore_ascii_case(canonical) || alias.eq_ignore_ascii_case(&lower)
                })
        }) {
            return Some(option.id.clone());
        }
        LanguageRegistry::singleton()
            .language(canonical)
            .or_else(|| LanguageRegistry::singleton().language(&lower))
            .map(|grammar| grammar.name.to_string())
    }

    pub(super) fn vim_set_options(
        &mut self,
        ops: Vec<SetOptionOp>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        if !self.files.contains_key(&path) {
            return;
        }
        for op in ops {
            match op {
                SetOptionOp::FileTypeSet(lang) => {
                    if lang.is_empty()
                        || lang.eq_ignore_ascii_case("auto")
                        || lang.eq_ignore_ascii_case("reset")
                    {
                        self.set_file_language(&path, None, window, cx);
                    } else if let Some(resolved) = self.resolve_ex_filetype(&path, &lang) {
                        self.set_file_language(&path, Some(resolved), window, cx);
                    } else {
                        toast::error(window, cx, format!("Unknown filetype: {lang}"));
                    }
                }
                SetOptionOp::FileTypeQuery => {
                    if let Some(file) = self.files.get(&path) {
                        let effective_id = self.effective_language_id(file, cx);
                        toast::transient_info(window, cx, format!("  filetype={effective_id}"));
                    }
                }
                SetOptionOp::Wrap(choice) => {
                    if let Some(file) = self.files.get(&path) {
                        let next = choice.unwrap_or(!file.wrap);
                        self.set_file_wrap(&path, Some(next), window, cx);
                    }
                }
                SetOptionOp::WrapQuery => {
                    if let Some(file) = self.files.get(&path) {
                        toast::transient_info(
                            window,
                            cx,
                            if file.wrap { "  wrap" } else { "nowrap" },
                        );
                    }
                }
                SetOptionOp::LineNumbers(choice) => {
                    if let Some(file) = self.files.get_mut(&path) {
                        let next = choice.unwrap_or(!file.line_numbers);
                        file.line_numbers = next;
                        file.editor
                            .update(cx, |editor, cx| editor.set_line_number(next, window, cx));
                        cx.notify();
                    }
                }
                SetOptionOp::LineNumbersQuery => {
                    if let Some(file) = self.files.get(&path) {
                        toast::transient_info(
                            window,
                            cx,
                            if file.line_numbers {
                                "  number"
                            } else {
                                "nonumber"
                            },
                        );
                    }
                }
                SetOptionOp::TabStopSet(size) | SetOptionOp::ShiftWidthSet(size) => {
                    if let Some(file) = self.files.get(&path) {
                        let tab = file.editor.read(cx).tab_settings();
                        self.set_file_indentation(
                            &path,
                            TabSize {
                                tab_size: size,
                                hard_tabs: tab.hard_tabs,
                            },
                            window,
                            cx,
                        );
                    }
                }
                SetOptionOp::TabStopQuery => {
                    if let Some(file) = self.files.get(&path) {
                        let tab = file.editor.read(cx).tab_settings();
                        toast::transient_info(window, cx, format!("  tabstop={}", tab.tab_size));
                    }
                }
                SetOptionOp::ShiftWidthQuery => {
                    if let Some(file) = self.files.get(&path) {
                        let tab = file.editor.read(cx).tab_settings();
                        toast::transient_info(window, cx, format!("  shiftwidth={}", tab.tab_size));
                    }
                }
                SetOptionOp::ExpandTab(choice) => {
                    if let Some(file) = self.files.get(&path) {
                        let tab = file.editor.read(cx).tab_settings();
                        let next_et = choice.unwrap_or(tab.hard_tabs);
                        self.set_file_indentation(
                            &path,
                            TabSize {
                                tab_size: tab.tab_size,
                                hard_tabs: !next_et,
                            },
                            window,
                            cx,
                        );
                    }
                }
                SetOptionOp::ExpandTabQuery => {
                    if let Some(file) = self.files.get(&path) {
                        let tab = file.editor.read(cx).tab_settings();
                        toast::transient_info(
                            window,
                            cx,
                            if !tab.hard_tabs {
                                "  expandtab"
                            } else {
                                "noexpandtab"
                            },
                        );
                    }
                }
                SetOptionOp::InvalidOptionValue(msg) => {
                    toast::error(window, cx, msg);
                }
                SetOptionOp::Unknown(opt) => {
                    toast::error(window, cx, format!("E518: Unknown option: {opt}"));
                }
            }
        }
    }

    pub(super) fn vim_retab(
        &mut self,
        range: Option<ExLineRange>,
        bang: bool,
        tab_size: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            toast::error(window, cx, "E32: No file name");
            return;
        };
        let Some(file) = self.files.get(&path) else {
            toast::error(window, cx, "E21: Cannot make changes, 'modifiable' is off");
            return;
        };
        if self.file_editor_locked(file) || !file.editor.read(cx).is_editable() {
            toast::error(window, cx, "E21: Cannot make changes, 'modifiable' is off");
            return;
        }
        let rows = match resolve_ex_line_range(file, range, cx) {
            Ok(rows) => rows,
            Err(msg) => {
                toast::error(window, cx, msg);
                return;
            }
        };
        let current = file.editor.read(cx).tab_settings();
        let to = TabSize {
            tab_size: tab_size.unwrap_or(current.tab_size),
            hard_tabs: current.hard_tabs,
        };
        if let Some(file) = self.files.get_mut(&path)
            && file.vim.mode().visual()
        {
            let editor = file.editor.clone();
            editor.update(cx, |editor, cx| file.vim.exit_visual_mode(editor, cx));
        }
        self.convert_file_indentation(&path, to, rows, bang, window, cx);
        if tab_size.is_some() {
            self.set_file_indentation(&path, to, window, cx);
        }
    }

    pub(super) fn vim_set_filetype(
        &mut self,
        language: String,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        let Some(file) = self.files.get(&path) else {
            return;
        };
        let effective = self.effective_language_id(file, cx);
        if effective != "text" && !force {
            return;
        }
        if language.is_empty() {
            return;
        }
        if language.eq_ignore_ascii_case("auto") || language.eq_ignore_ascii_case("reset") {
            self.set_file_language(&path, None, window, cx);
        } else if let Some(resolved) = self.resolve_ex_filetype(&path, &language) {
            self.set_file_language(&path, Some(resolved), window, cx);
        } else {
            toast::error(window, cx, format!("Unknown filetype: {language}"));
        }
    }
}

fn resolve_ex_line_range(
    file: &OpenFile,
    range: Option<ExLineRange>,
    cx: &App,
) -> std::result::Result<Option<std::ops::Range<usize>>, &'static str> {
    let Some(range) = range else {
        return Ok(None);
    };
    match range {
        ExLineRange::All => Ok(None),
        ExLineRange::Single(addr) => {
            let row = resolve_ex_line_address(file, addr, cx)?;
            Ok(Some(row..(row + 1)))
        }
        ExLineRange::Span(start_addr, end_addr) => {
            let start = resolve_ex_line_address(file, start_addr, cx)?;
            let end = resolve_ex_line_address(file, end_addr, cx)?;
            Ok(Some(start.min(end)..(start.max(end) + 1)))
        }
    }
}

fn resolve_ex_line_address(
    file: &OpenFile,
    addr: ExLineAddress,
    cx: &App,
) -> std::result::Result<usize, &'static str> {
    let editor = file.editor.read(cx);
    let text = editor.text();
    let max_row = super::source::last_row_index(text);
    match addr {
        ExLineAddress::Line(n) => Ok(n.saturating_sub(1).min(max_row)),
        ExLineAddress::Current => Ok(text.offset_to_point(editor.cursor()).row.min(max_row)),
        ExLineAddress::Last => Ok(max_row),
        ExLineAddress::VisualStart => file
            .vim
            .visual_marks_rows(editor)
            .map(|(start, _)| start.min(max_row))
            .ok_or("E20: Mark not set"),
        ExLineAddress::VisualEnd => file
            .vim
            .visual_marks_rows(editor)
            .map(|(_, end)| end.min(max_row))
            .ok_or("E20: Mark not set"),
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.is_absolute() {
                    normalized.push(component);
                }
            }
            _ => normalized.push(component),
        }
    }
    normalized
}

fn canonicalize_with_missing_tail(path: &Path) -> Result<PathBuf> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(canonical);
    }
    for ancestor in path.ancestors().skip(1) {
        match ancestor.canonicalize() {
            Ok(parent) => {
                let tail = path.strip_prefix(ancestor)?;
                return Ok(parent.join(tail));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path.to_owned())
}
