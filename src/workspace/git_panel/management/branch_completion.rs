use gpui_component::ThemeStyled as _;

use super::*;

const MAX_BRANCH_SUGGESTIONS: usize = 40;

pub(super) fn is_valid_branch_name(name: &str) -> bool {
    if name.is_empty()
        || name == "@"
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.starts_with('.')
        || name.ends_with('.')
    {
        return false;
    }
    if name.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return false;
    }
    if name.contains("..") || name.contains("@{") || name.contains("//") || name.contains("/.") {
        return false;
    }
    name.split('/').all(|segment| {
        !segment.is_empty()
            && !segment.starts_with('.')
            && !segment.ends_with('.')
            && !segment.ends_with(".lock")
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BranchNameCandidate {
    pub(super) label: String,
    pub(super) remote: bool,
}

#[derive(Clone)]
pub(super) struct BranchNameCompletion {
    open: bool,
    cursor: Option<usize>,
    scroll: ScrollHandle,
    anchor_bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
}

impl BranchNameCompletion {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            cursor: None,
            scroll: ScrollHandle::new(),
            anchor_bounds: Rc::new(std::cell::Cell::new(Bounds::default())),
        }
    }

    pub(super) fn anchor_bounds(&self) -> Rc<std::cell::Cell<Bounds<Pixels>>> {
        self.anchor_bounds.clone()
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn open(&mut self) {
        self.open = true;
        self.cursor = None;
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.cursor = None;
    }

    pub(super) fn on_change(&mut self, query: &str) {
        self.open = !query.trim().is_empty();
        self.cursor = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn move_cursor(&mut self, down: bool, count: usize) -> bool {
        if count == 0 {
            return false;
        }
        let next = if down {
            self.cursor.map_or(0, |ix| (ix + 1) % count)
        } else {
            self.cursor.map_or(count - 1, |ix| (ix + count - 1) % count)
        };
        self.open = true;
        self.cursor = Some(next);
        self.scroll.scroll_to_item(next);
        true
    }

    pub(super) fn candidates(
        &self,
        query: &str,
        preferred: Option<&str>,
        locals: &[String],
        remotes: &[String],
    ) -> Vec<BranchNameCandidate> {
        let needle = query.trim().to_lowercase();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for name in locals {
            if seen.insert(name.as_str()) {
                items.push(BranchNameCandidate {
                    label: name.clone(),
                    remote: false,
                });
            }
        }
        for name in remotes {
            if seen.insert(name.as_str()) {
                items.push(BranchNameCandidate {
                    label: name.clone(),
                    remote: true,
                });
            }
        }
        items.retain(|item| needle.is_empty() || item.label.to_lowercase().contains(&needle));
        items.sort_by_cached_key(|item| {
            let lower = item.label.to_lowercase();
            let is_preferred = preferred.is_some_and(|pref| item.label == pref);
            (
                !is_preferred,
                !lower.starts_with(&needle),
                item.remote,
                lower,
            )
        });
        items.truncate(MAX_BRANCH_SUGGESTIONS);
        items
    }

    pub(super) fn highlighted_candidate(
        &self,
        query: &str,
        preferred: Option<&str>,
        locals: &[String],
        remotes: &[String],
    ) -> Option<String> {
        let index = self.open.then_some(self.cursor).flatten()?;
        self.candidates(query, preferred, locals, remotes)
            .into_iter()
            .nth(index)
            .map(|candidate| candidate.label)
    }

    pub(super) fn tab_candidate(
        &self,
        query: &str,
        preferred: Option<&str>,
        locals: &[String],
        remotes: &[String],
    ) -> Option<String> {
        if !self.open {
            return None;
        }
        let index = self.cursor.unwrap_or(0);
        self.candidates(query, preferred, locals, remotes)
            .into_iter()
            .nth(index)
            .map(|candidate| candidate.label)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_dropdown(
        &self,
        id_prefix: &'static str,
        option_prefix: &'static str,
        candidates: &[BranchNameCandidate],
        priority: usize,
        colors: Palette,
        input: &Entity<InputState>,
        on_select: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
        on_dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static,
        cx: &App,
    ) -> impl IntoElement {
        let input = input.clone();
        let anchor_bounds = self.anchor_bounds.clone();
        deferred(
            v_flex()
                .id(id_prefix)
                .debug_selector(move || id_prefix.into())
                .absolute()
                .top_full()
                .left_0()
                .w_full()
                .mt_1()
                .role(Role::ListBox)
                .aria_label(t!("git.branch_name_suggestions"))
                .occlude()
                .popover_style(cx)
                .p_1()
                .on_mouse_down_out(move |event: &MouseDownEvent, window, cx| {
                    if !anchor_bounds.get().contains(&event.position)
                        && !input.read(cx).input_bounds().contains(&event.position)
                    {
                        on_dismiss(window, cx);
                    }
                })
                .child(
                    v_flex()
                        .id((id_prefix, 1usize))
                        .max_h(px(152.))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .when(candidates.is_empty(), |list| {
                            list.child(message(
                                t!("git.worktree_no_matching_branches"),
                                colors.muted,
                            ))
                        })
                        .children(candidates.iter().enumerate().map(|(index, candidate)| {
                            let label = candidate.label.clone();
                            let selector = format!("{option_prefix}:{label}");
                            let on_select = on_select.clone();
                            let glyph = if candidate.remote {
                                IconName::Cloud
                            } else {
                                IconName::GitBranch
                            };
                            let selected = self.cursor == Some(index);
                            quiet_button((option_prefix, index))
                                .debug_selector(move || selector.clone())
                                .h(px(27.))
                                .w_full()
                                .px_2()
                                .selected(selected)
                                .when(selected, |button| {
                                    button.bg(colors.selection_bg()).font_semibold()
                                })
                                .tab_stop(false)
                                .role(Role::ListBoxOption)
                                .accessibility_label(label.clone())
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(icon(
                                            glyph,
                                            if selected {
                                                colors.accent
                                            } else {
                                                colors.muted
                                            },
                                            13.,
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_left()
                                                .truncate()
                                                .child(label.clone()),
                                        ),
                                )
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    on_select(label.clone(), window, cx);
                                    cx.stop_propagation();
                                })
                        })),
                ),
        )
        .with_priority(priority)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn branch_name_validation_follows_git_check_ref_format() {
        for valid in [
            "main",
            "feat/ui-polish",
            "release/v1.2.3",
            "user@domain/topic",
            "a.b/c_d",
        ] {
            assert!(is_valid_branch_name(valid), "{valid} should be valid");
        }

        for invalid in [
            "",
            "@",
            "-flag",
            "/leading",
            "trailing/",
            ".hidden",
            "trailing.",
            "has space",
            "has\ttab",
            "has\x01ctrl",
            "has\x7fdel",
            "a..b",
            "a@{b}",
            "a//b",
            "a/.b",
            "a~1",
            "a^2",
            "a:b",
            "a?b",
            "a*b",
            "a[0]",
            "a\\b",
            "branch.lock",
            "dir.lock/branch",
            "dir/branch.lock",
            "dir./branch",
            "dir/.",
        ] {
            assert!(
                !is_valid_branch_name(invalid),
                "{invalid:?} should be invalid"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn candidates_dedup_rank_preferred_and_truncate() {
        let completion = BranchNameCompletion::new();
        let locals = vec![
            "main".to_owned(),
            "feat/alpha".to_owned(),
            "my-feature".to_owned(),
        ];
        let remotes = vec![
            "feat/alpha".to_owned(),
            "feat/beta".to_owned(),
            "Feat/Gamma".to_owned(),
            "hotfix/feat".to_owned(),
        ];

        let all = completion.candidates("", Some("Feat/Gamma"), &locals, &remotes);
        assert_eq!(
            all,
            vec![
                BranchNameCandidate {
                    label: "Feat/Gamma".to_owned(),
                    remote: true,
                },
                BranchNameCandidate {
                    label: "feat/alpha".to_owned(),
                    remote: false,
                },
                BranchNameCandidate {
                    label: "main".to_owned(),
                    remote: false,
                },
                BranchNameCandidate {
                    label: "my-feature".to_owned(),
                    remote: false,
                },
                BranchNameCandidate {
                    label: "feat/beta".to_owned(),
                    remote: true,
                },
                BranchNameCandidate {
                    label: "hotfix/feat".to_owned(),
                    remote: true,
                },
            ]
        );

        let filtered = completion.candidates("  FEAT ", Some("feat/beta"), &locals, &remotes);
        assert_eq!(
            filtered,
            vec![
                BranchNameCandidate {
                    label: "feat/beta".to_owned(),
                    remote: true,
                },
                BranchNameCandidate {
                    label: "feat/alpha".to_owned(),
                    remote: false,
                },
                BranchNameCandidate {
                    label: "Feat/Gamma".to_owned(),
                    remote: true,
                },
                BranchNameCandidate {
                    label: "my-feature".to_owned(),
                    remote: false,
                },
                BranchNameCandidate {
                    label: "hotfix/feat".to_owned(),
                    remote: true,
                },
            ]
        );

        let many: Vec<String> = (0..60).map(|ix| format!("branch-{ix:02}")).collect();
        let truncated = completion.candidates("", None, &many, &[]);
        assert_eq!(truncated.len(), MAX_BRANCH_SUGGESTIONS);
        assert_eq!(truncated[0].label, "branch-00");
        assert_eq!(truncated[39].label, "branch-39");
    }

    #[::core::prelude::v1::test]
    fn completion_state_and_cursor_helpers() {
        let locals = vec!["alpha".to_owned(), "beta".to_owned()];
        let remotes = vec!["gamma".to_owned()];
        let mut completion = BranchNameCompletion::new();
        assert!(!completion.is_open());
        assert_eq!(
            completion.highlighted_candidate("", None, &locals, &remotes),
            None
        );
        assert_eq!(completion.tab_candidate("", None, &locals, &remotes), None);

        completion.on_change("   ");
        assert!(!completion.is_open());
        completion.on_change("a");
        assert!(completion.is_open());
        assert_eq!(
            completion.highlighted_candidate("a", None, &locals, &remotes),
            None
        );
        assert_eq!(
            completion.tab_candidate("a", None, &locals, &remotes),
            Some("alpha".to_owned())
        );

        assert!(!completion.move_cursor(true, 0));
        assert!(completion.move_cursor(false, 3));
        assert_eq!(
            completion.highlighted_candidate("", None, &locals, &remotes),
            Some("gamma".to_owned())
        );
        assert_eq!(
            completion.tab_candidate("", None, &locals, &remotes),
            Some("gamma".to_owned())
        );

        completion.close();
        assert!(!completion.is_open());
        assert_eq!(
            completion.highlighted_candidate("", None, &locals, &remotes),
            None
        );
        assert_eq!(completion.tab_candidate("", None, &locals, &remotes), None);
    }
}
