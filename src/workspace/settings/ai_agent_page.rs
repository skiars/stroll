use std::collections::{BTreeMap, HashSet};

use gpui_base::spring;
use gpui_component::{collapsible::Collapsible, input::InputContentType, spinner::Spinner};

use super::*;
use crate::agent::{AgentProfile, discovery::probe_profiles};
use crate::workspace::{Palette, icon, quiet_button, ui_code_font};

#[derive(Clone)]
struct AgentProfileFormHandles {
    id: Entity<InputState>,
    label: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<InputState>,
    env: Entity<InputState>,
    protocol: AgentProtocol,
    error: Option<String>,
}

#[derive(Clone)]
struct ProviderFormState {
    base: Entity<InputState>,
    model: Entity<InputState>,
    key: Entity<InputState>,
    saving: bool,
    fetching: bool,
    models: Option<Entity<SelectState<SearchableVec<ModelChoice>>>>,
    models_error: Option<String>,
}

fn format_args(args: &[String]) -> String {
    shlex::try_join(args.iter().map(String::as_str)).unwrap_or_else(|_| args.join(" "))
}

fn format_command_summary(profile: &AgentProfile) -> String {
    let args_joined = format_args(&profile.args);
    if args_joined.is_empty() {
        profile.command.clone()
    } else {
        format!("{} {args_joined}", profile.command)
    }
}

fn format_env_pairs(env: &BTreeMap<String, String>) -> String {
    let pairs: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    shlex::try_join(pairs.iter().map(String::as_str)).unwrap_or_else(|_| pairs.join(" "))
}

fn parse_env_pairs(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    if raw.trim().is_empty() {
        return Ok(env);
    }
    let Some(tokens) = shlex::split(raw) else {
        return Err(t!("agent.profile_env_invalid").into_owned());
    };
    for token in tokens {
        let Some((key, value)) = token.split_once('=') else {
            return Err(t!("agent.profile_env_invalid").into_owned());
        };
        let key = key.trim();
        if key.is_empty() || key.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(t!("agent.profile_env_invalid").into_owned());
        }
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(env)
}

fn unique_preset_id(base_id: &str, existing: &[AgentProfile]) -> String {
    if !existing.iter().any(|p| p.id == base_id) {
        return base_id.to_owned();
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{base_id}-{index}");
        if !existing.iter().any(|p| p.id == candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn provider_subtitle(model: &str, base_url: &str) -> SharedString {
    let model = model.trim();
    if model.is_empty() {
        return t!("ai.provider_not_configured").into();
    }
    let host = url::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    match host {
        Some(host) if !host.is_empty() => format!("{model} · {host}").into(),
        _ => model.to_owned().into(),
    }
}

fn render_animated_chevron(
    id: impl Into<ElementId>,
    open: bool,
    colors: Palette,
    window: &mut Window,
    cx: &mut App,
) -> Icon {
    let progress = spring(
        (id.into(), "chevron"),
        if open { 1.0 } else { 0.0 },
        cx.theme().motion_tokens().spring_control,
        window,
        cx,
    );
    Icon::new(IconName::ChevronRight)
        .size(px(13.))
        .flex_none()
        .text_color(colors.muted)
        .rotate(percentage(progress * 0.25))
}

fn render_field_label(label: SharedString, colors: Palette) -> Div {
    div()
        .text_size(DESCRIPTION_FONT_SIZE)
        .font_medium()
        .text_color(colors.muted)
        .child(label)
}

fn render_static_field_cell(
    label: SharedString,
    value: String,
    monospace: bool,
    colors: Palette,
    cx: &App,
) -> Div {
    let display: SharedString = if value.is_empty() {
        " ".into()
    } else {
        value.into()
    };
    let mut cell = div()
        .h(px(26.))
        .px_2()
        .flex()
        .items_center()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(colors.border)
        .bg(colors.elevated)
        .text_size(DESCRIPTION_FONT_SIZE)
        .text_color(colors.ink)
        .truncate();
    if monospace {
        cell = cell.font_family(ui_code_font(cx));
    }
    v_flex()
        .gap_1()
        .child(render_field_label(label, colors))
        .child(cell.child(display))
}

#[allow(clippy::too_many_arguments)]
fn render_segmented_protocol(
    card_key: &str,
    active_protocol: AgentProtocol,
    is_live: bool,
    page: WeakEntity<SettingsPage>,
    colors: Palette,
    cx: &App,
) -> Div {
    let make_segment =
        |protocol: AgentProtocol, label: SharedString, id_suffix: &str, debug_id: &'static str| {
            let selected = active_protocol == protocol;
            let click_page = page.clone();
            let mut segment = div()
                .id(SharedString::from(format!("{id_suffix}:{card_key}")))
                .when(is_live, |el| el.debug_selector(move || debug_id.into()))
                .cursor_pointer()
                .px_2p5()
                .py(px(3.))
                .rounded(px(5.))
                .text_size(DESCRIPTION_FONT_SIZE)
                .when(selected, |el| {
                    el.bg(colors.elevated)
                        .border_1()
                        .border_color(colors.border.opacity(0.85))
                        .font_medium()
                        .text_color(colors.ink)
                })
                .when(!selected, |el| {
                    el.border_1()
                        .border_color(transparent_black())
                        .text_color(colors.muted)
                        .hover(|s| s.text_color(colors.ink))
                })
                .on_click(move |_, _, cx| {
                    _ = click_page.update(cx, |page, cx| {
                        page.agent_profile_protocol = protocol;
                        cx.notify();
                    });
                })
                .child(label);
            if !selected && !cx.theme().mode.is_dark() {
                segment = segment.bg(transparent_black());
            }
            segment
        };

    h_flex()
        .flex_wrap()
        .items_center()
        .gap_2p5()
        .child(
            h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(7.))
                .bg(colors.soft)
                .border_1()
                .border_color(colors.border.opacity(0.75))
                .child(make_segment(
                    AgentProtocol::Acp,
                    t!("agent.protocol_acp").into(),
                    "settings-agent-proto-acp",
                    "settings-agent-proto-acp",
                ))
                .child(make_segment(
                    AgentProtocol::PiRpc,
                    t!("agent.protocol_pi_rpc").into(),
                    "settings-agent-proto-pi",
                    "settings-agent-proto-pi",
                )),
        )
        .when(active_protocol == AgentProtocol::Acp, |row| {
            row.child(
                div()
                    .text_size(DESCRIPTION_FONT_SIZE)
                    .text_color(colors.muted)
                    .child(t!("agent.acp_auth_hint")),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_agent_profile_form(
    card_key: &str,
    is_live: bool,
    is_editing_pi: bool,
    form: &AgentProfileFormHandles,
    preview_profile: Option<&AgentProfile>,
    page: WeakEntity<SettingsPage>,
    footer_left: Option<AnyElement>,
    colors: Palette,
    cx: &App,
) -> Div {
    let cancel_page = page.clone();
    let save_page = page.clone();
    let active_protocol = if is_live {
        form.protocol
    } else {
        preview_profile
            .map(|profile| profile.protocol)
            .unwrap_or(form.protocol)
    };
    let code_font = ui_code_font(cx);

    let label_field = if is_live {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(render_field_label(t!("agent.profile_label").into(), colors))
            .child(
                Input::new(&form.label)
                    .small()
                    .aria_label(t!("agent.profile_label")),
            )
    } else {
        render_static_field_cell(
            t!("agent.profile_label").into(),
            preview_profile
                .map(|profile| profile.label.clone())
                .unwrap_or_default(),
            false,
            colors,
            cx,
        )
        .flex_1()
        .min_w_0()
    };

    let id_field = if is_live {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(render_field_label(t!("agent.profile_id").into(), colors))
            .child(
                Input::new(&form.id)
                    .small()
                    .font_family(code_font.clone())
                    .disabled(is_editing_pi)
                    .aria_label(t!("agent.profile_id")),
            )
    } else {
        render_static_field_cell(
            t!("agent.profile_id").into(),
            preview_profile
                .map(|profile| profile.id.clone())
                .unwrap_or_default(),
            true,
            colors,
            cx,
        )
        .flex_1()
        .min_w_0()
    };

    let command_field = if is_live {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(render_field_label(
                t!("agent.profile_command").into(),
                colors,
            ))
            .child(
                Input::new(&form.command)
                    .small()
                    .font_family(code_font.clone())
                    .aria_label(t!("agent.profile_command")),
            )
    } else {
        render_static_field_cell(
            t!("agent.profile_command").into(),
            preview_profile
                .map(|profile| profile.command.clone())
                .unwrap_or_default(),
            true,
            colors,
            cx,
        )
        .flex_1()
        .min_w_0()
    };

    let args_field = if is_live {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(render_field_label(t!("agent.profile_args").into(), colors))
            .child(
                Input::new(&form.args)
                    .small()
                    .font_family(code_font.clone())
                    .aria_label(t!("agent.profile_args")),
            )
    } else {
        render_static_field_cell(
            t!("agent.profile_args").into(),
            preview_profile
                .map(|profile| format_args(&profile.args))
                .unwrap_or_default(),
            true,
            colors,
            cx,
        )
        .flex_1()
        .min_w_0()
    };

    let env_field = if is_live {
        v_flex()
            .gap_1()
            .child(render_field_label(t!("agent.profile_env").into(), colors))
            .child(
                Input::new(&form.env)
                    .small()
                    .font_family(code_font)
                    .aria_label(t!("agent.profile_env")),
            )
    } else {
        render_static_field_cell(
            t!("agent.profile_env").into(),
            preview_profile
                .map(|profile| format_env_pairs(&profile.env))
                .unwrap_or_default(),
            true,
            colors,
            cx,
        )
    };

    v_flex()
        .gap_3()
        .child(h_flex().gap_3().child(label_field).child(id_field))
        .child(
            v_flex()
                .gap_1()
                .child(render_field_label(
                    t!("agent.profile_protocol").into(),
                    colors,
                ))
                .child(render_segmented_protocol(
                    card_key,
                    active_protocol,
                    is_live,
                    page,
                    colors,
                    cx,
                )),
        )
        .child(h_flex().gap_3().child(command_field).child(args_field))
        .child(env_field)
        .when(is_live, |col| {
            col.when_some(form.error.clone(), |editor, error| {
                editor.child(
                    div()
                        .text_size(DESCRIPTION_FONT_SIZE)
                        .text_color(colors.danger)
                        .child(error),
                )
            })
        })
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .pt_1()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .when_some(footer_left, |row, left| row.child(left)),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            action_button(SharedString::from(format!(
                                "settings-agent-profile-cancel:{card_key}"
                            )))
                            .when(is_live, |button| {
                                button.debug_selector(|| "settings-agent-profile-cancel".into())
                            })
                            .ghost()
                            .small()
                            .label(t!("common.cancel"))
                            .on_click(move |_, _, cx| {
                                _ = cancel_page.update(cx, |page, cx| {
                                    page.agent_editing_id = None;
                                    page.agent_new_profile_open = false;
                                    page.agent_new_preset = None;
                                    page.agent_profile_error = None;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(SharedString::from(format!(
                                "settings-agent-profile-save:{card_key}"
                            )))
                            .when(is_live, |button| {
                                button.debug_selector(|| "settings-agent-profile-save".into())
                            })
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
}

#[allow(clippy::too_many_arguments)]
fn render_profile_card(
    index: usize,
    profile: &AgentProfile,
    probe: Option<&AgentProbeResult>,
    probing: bool,
    is_open: bool,
    mount_live_inputs: bool,
    is_overridden: bool,
    is_default: bool,
    form: &AgentProfileFormHandles,
    page: WeakEntity<SettingsPage>,
    colors: Palette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let toggle_page = page.clone();
    let toggle_profile = profile.clone();
    let remove_page = page.clone();
    let default_page = page.clone();
    let is_builtin_pi = profile.id == "pi";
    let proto_label = match profile.protocol {
        AgentProtocol::PiRpc => t!("agent.protocol_pi_rpc"),
        AgentProtocol::Acp => t!("agent.protocol_acp"),
    };
    let cmd_summary = format_command_summary(profile);

    let probe_summary = if let Some(probe) = probe {
        if probe.available {
            probe
                .version
                .clone()
                .unwrap_or_else(|| t!("agent.probe_available").into_owned())
        } else {
            t!("agent.probe_unavailable").into_owned()
        }
    } else if probing {
        String::new()
    } else {
        t!("agent.probe_unavailable").into_owned()
    };

    let status_indicator = if probing {
        Spinner::new()
            .with_size(px(11.))
            .color(colors.muted)
            .into_any_element()
    } else {
        let dot_color = match probe {
            Some(probe) if probe.available => cx.theme().success,
            Some(_) => colors.muted.opacity(0.35),
            None => colors.muted.opacity(0.25),
        };
        div()
            .size(px(7.))
            .rounded_full()
            .flex_shrink_0()
            .bg(dot_color)
            .into_any_element()
    };

    let chevron = render_animated_chevron(
        SharedString::from(format!("settings-agent-chevron:{}", profile.id)),
        is_open,
        colors,
        window,
        cx,
    );

    let header = h_flex()
        .id(SharedString::from(format!(
            "settings-agent-profile-header:{}",
            profile.id
        )))
        .debug_selector({
            let id = profile.id.clone();
            move || format!("settings-agent-profile:{id}")
        })
        .cursor_pointer()
        .px_3p5()
        .py_2p5()
        .gap_3()
        .items_center()
        .justify_between()
        .hover(move |style| style.bg(colors.hover.opacity(0.55)))
        .on_click(move |_, window, cx| {
            _ = toggle_page.update(cx, |page, cx| {
                if page.agent_editing_id.as_deref() == Some(toggle_profile.id.as_str())
                    && !page.agent_new_profile_open
                {
                    page.agent_editing_id = None;
                    page.agent_profile_error = None;
                    cx.notify();
                } else {
                    page.agent_new_profile_open = false;
                    page.agent_new_preset = None;
                    page.begin_edit_agent_profile(Some(toggle_profile.clone()), window, cx);
                }
            });
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2p5()
                .items_center()
                .child(status_indicator)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .font_medium()
                                        .text_color(colors.ink)
                                        .truncate()
                                        .child(profile.label.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(0.5))
                                        .rounded(px(4.))
                                        .border_1()
                                        .border_color(colors.border)
                                        .text_size(px(10.5))
                                        .text_color(colors.muted)
                                        .child(proto_label),
                                )
                                .when(is_default, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.))
                                            .font_medium()
                                            .text_color(colors.accent)
                                            .child(t!("agent.default_badge")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .font_family(ui_code_font(cx))
                                .text_size(px(11.5))
                                .text_color(colors.muted)
                                .truncate()
                                .child(cmd_summary),
                        ),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .max_w(px(150.))
                        .text_right()
                        .text_size(DESCRIPTION_FONT_SIZE)
                        .text_color(colors.muted)
                        .truncate()
                        .child(probe_summary),
                )
                .child(chevron),
        );

    let probe_detail = probe.and_then(|probe| {
        if let Some(path) = &probe.executable_path {
            Some(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_size(DESCRIPTION_FONT_SIZE)
                    .text_color(colors.muted)
                    .child(icon(IconName::Check, cx.theme().success, 12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(ui_code_font(cx))
                            .truncate()
                            .child(t!("agent.probe_path", path = path.display().to_string())),
                    ),
            )
        } else {
            probe.error.as_ref().map(|err| {
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_size(DESCRIPTION_FONT_SIZE)
                    .text_color(colors.warning)
                    .child(icon(IconName::TriangleAlert, colors.warning, 12.))
                    .child(div().flex_1().min_w_0().child(err.clone()))
            })
        }
    });

    let remove_id = profile.id.clone();
    let set_default_id = profile.id.clone();
    let show_remove = !is_builtin_pi || is_overridden;
    let footer_left = (show_remove || !is_default).then(|| {
        h_flex()
            .gap_1p5()
            .items_center()
            .when(show_remove, |row| {
                row.child(
                    action_button(SharedString::from(format!(
                        "settings-agent-remove:{}",
                        profile.id
                    )))
                    .when(mount_live_inputs, |button| {
                        let id = profile.id.clone();
                        button.debug_selector(move || format!("settings-agent-remove:{id}"))
                    })
                    .ghost()
                    .small()
                    .label(if is_builtin_pi {
                        t!("agent.reset_profile")
                    } else {
                        t!("agent.remove_profile")
                    })
                    .on_click(move |_, window, cx| {
                        _ = remove_page.update(cx, |page, cx| {
                            page.remove_agent_profile(&remove_id, window, cx);
                        });
                    }),
                )
            })
            .when(!is_default, |row| {
                row.child(
                    quiet_button(SharedString::from(format!(
                        "settings-agent-set-default:{}",
                        profile.id
                    )))
                    .small()
                    .label(t!("agent.set_default"))
                    .on_click(move |_, _, cx| {
                        _ = default_page.update(cx, |page, cx| {
                            page.draft.update(cx, |draft, cx| {
                                draft.agent.default = set_default_id.clone();
                                cx.notify();
                            });
                        });
                    }),
                )
            })
            .into_any_element()
    });

    let body = v_flex()
        .w_full()
        .when(is_open, |el| {
            el.debug_selector(|| "settings-agent-profile-editor".into())
        })
        .px_3p5()
        .pb_3p5()
        .pt_3()
        .gap_3()
        .bg(colors.soft.opacity(0.55))
        .border_t_1()
        .border_color(colors.border.opacity(0.65))
        .when_some(probe_detail, |col, detail| col.child(detail))
        .child(render_agent_profile_form(
            &profile.id,
            mount_live_inputs,
            is_builtin_pi,
            form,
            Some(profile),
            page,
            footer_left,
            colors,
            cx,
        ));

    v_flex()
        .debug_selector({
            let id = profile.id.clone();
            move || format!("settings-agent-card:{id}")
        })
        .when(index > 0, |row| {
            row.border_t_1().border_color(colors.border.opacity(0.65))
        })
        .child(
            Collapsible::new()
                .motion_id(SharedString::from(format!(
                    "settings-agent-card:{}",
                    profile.id
                )))
                .open(is_open)
                .child(header)
                .content(body),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_new_profile_card(
    new_open: bool,
    mount_live_inputs: bool,
    selected_preset: Option<&str>,
    profiles: &[AgentProfile],
    form: &AgentProfileFormHandles,
    page: WeakEntity<SettingsPage>,
    colors: Palette,
    cx: &App,
) -> Div {
    let presets = AgentProfile::acp_presets();
    let custom_selected = selected_preset.is_none();
    let custom_page = page.clone();

    let make_template_tab = |key: &'static str,
                             label: SharedString,
                             selected: bool,
                             already_added: bool,
                             preset: Option<AgentProfile>,
                             click_page: WeakEntity<SettingsPage>| {
        div()
            .id(SharedString::from(format!("settings-agent-preset:{key}")))
            .debug_selector(move || format!("settings-agent-preset:{key}"))
            .cursor_pointer()
            .px_2p5()
            .py(px(3.))
            .rounded(px(5.))
            .text_size(DESCRIPTION_FONT_SIZE)
            .flex()
            .items_center()
            .gap_1()
            .when(selected, |el| {
                el.bg(colors.elevated)
                    .border_1()
                    .border_color(colors.border.opacity(0.85))
                    .font_medium()
                    .text_color(colors.ink)
            })
            .when(!selected, |el| {
                el.border_1()
                    .border_color(transparent_black())
                    .text_color(colors.muted)
                    .hover(|s| s.text_color(colors.ink))
            })
            .on_click(move |_, window, cx| {
                _ = click_page.update(cx, |page, cx| {
                    page.apply_new_profile_preset(preset.clone(), window, cx);
                });
            })
            .child(label)
            .when(already_added, |el| {
                el.child(icon(IconName::Check, cx.theme().success, 11.))
            })
    };

    let preset_tabs = h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(7.))
        .bg(colors.soft)
        .border_1()
        .border_color(colors.border.opacity(0.75))
        .children(presets.into_iter().map(|preset| {
            let key: &'static str = match preset.id.as_str() {
                "agy" => "agy",
                "codex" => "codex",
                _ => "custom",
            };
            let selected = selected_preset == Some(preset.id.as_str());
            let already_added = profiles.iter().any(|p| p.id == preset.id);
            let label = SharedString::from(preset.label.clone());
            make_template_tab(
                key,
                label,
                selected,
                already_added,
                Some(preset),
                page.clone(),
            )
        }))
        .child(make_template_tab(
            "custom",
            t!("agent.preset_custom").into(),
            custom_selected,
            false,
            None,
            custom_page,
        ));

    let card = v_flex().w_full().pt_3().child(
        v_flex()
            .w_full()
            .when(new_open, |el| {
                el.debug_selector(|| "settings-agent-profile-editor".into())
            })
            .rounded(px(10.))
            .border_1()
            .border_color(colors.border)
            .bg(colors.elevated)
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_wrap()
                    .px_3p5()
                    .py_2p5()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(colors.border.opacity(0.65))
                    .child(
                        div()
                            .font_medium()
                            .text_color(colors.ink)
                            .child(t!("agent.new_profile_heading")),
                    )
                    .child(preset_tabs),
            )
            .child(
                v_flex()
                    .px_3p5()
                    .pb_3p5()
                    .pt_3()
                    .bg(colors.soft.opacity(0.4))
                    .child(render_agent_profile_form(
                        "__new__",
                        mount_live_inputs,
                        false,
                        form,
                        None,
                        page,
                        None,
                        colors,
                        cx,
                    )),
            ),
    );

    v_flex()
        .debug_selector(|| "settings-agent-new-card".into())
        .child(
            Collapsible::new()
                .motion_id("settings-agent-new-profile")
                .open(new_open)
                .content(card),
        )
}

impl SettingsPage {
    pub(super) fn probe_agent_profiles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profiles = self.draft.read(cx).agent.effective_profiles();
        self.agent_probing = true;
        self.agent_probe_task = cx.spawn_in(window, async move |this, cx| {
            let results = blocking::unblock(move || {
                let env = crate::process::shell_environment();
                probe_profiles(&profiles, env.as_deref())
            })
            .await;
            _ = this.update(cx, |page, cx| {
                page.agent_probing = false;
                page.agent_probes = results;
                cx.notify();
            });
        });
    }

    pub(super) fn apply_new_profile_preset(
        &mut self,
        preset: Option<AgentProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_profile_error = None;
        self.agent_new_profile_open = true;
        self.agent_editing_id = Some(String::new());
        self.agent_last_edited_id = None;
        if let Some(preset) = preset {
            self.agent_new_preset = Some(preset.id.clone());
            let existing = self.draft.read(cx).agent.effective_profiles();
            let unique_id = unique_preset_id(&preset.id, &existing);
            self.agent_profile_protocol = preset.protocol;
            self.agent_profile_id
                .update(cx, |s, cx| s.set_value(unique_id, window, cx));
            self.agent_profile_label
                .update(cx, |s, cx| s.set_value(preset.label, window, cx));
            self.agent_profile_command
                .update(cx, |s, cx| s.set_value(preset.command, window, cx));
            let args = format_args(&preset.args);
            self.agent_profile_args
                .update(cx, |s, cx| s.set_value(args, window, cx));
            let env = format_env_pairs(&preset.env);
            self.agent_profile_env
                .update(cx, |s, cx| s.set_value(env, window, cx));
        } else {
            self.agent_new_preset = None;
            self.agent_profile_protocol = AgentProtocol::Acp;
            self.agent_profile_id
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_label
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_command
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_args
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agent_profile_env
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    pub(super) fn begin_edit_agent_profile(
        &mut self,
        profile: Option<AgentProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_profile_error = None;
        if let Some(profile) = profile {
            self.agent_editing_id = Some(profile.id.clone());
            self.agent_last_edited_id = Some(profile.id.clone());
            self.agent_profile_protocol = profile.protocol;
            self.agent_profile_id
                .update(cx, |s, cx| s.set_value(profile.id, window, cx));
            self.agent_profile_label
                .update(cx, |s, cx| s.set_value(profile.label, window, cx));
            self.agent_profile_command
                .update(cx, |s, cx| s.set_value(profile.command, window, cx));
            let args = format_args(&profile.args);
            self.agent_profile_args
                .update(cx, |s, cx| s.set_value(args, window, cx));
            let env = format_env_pairs(&profile.env);
            self.agent_profile_env
                .update(cx, |s, cx| s.set_value(env, window, cx));
        } else {
            self.apply_new_profile_preset(None, window, cx);
            return;
        }
        cx.notify();
    }

    pub(super) fn save_agent_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let env_raw = self.agent_profile_env.read(cx).value().to_string();
        let env = match parse_env_pairs(&env_raw) {
            Ok(env) => env,
            Err(error) => {
                self.agent_profile_error = Some(error);
                cx.notify();
                return;
            }
        };
        let label = {
            let raw = self.agent_profile_label.read(cx).value().trim().to_owned();
            if raw.is_empty() { id.clone() } else { raw }
        };
        let args_raw = self.agent_profile_args.read(cx).value().to_string();
        let args = shlex::split(&args_raw)
            .unwrap_or_else(|| args_raw.split_whitespace().map(str::to_owned).collect());
        let profile = AgentProfile {
            id: id.clone(),
            label,
            protocol: self.agent_profile_protocol,
            command,
            args,
            env,
        };
        let previous_edit = self.agent_editing_id.take();
        self.agent_last_edited_id = None;
        self.agent_new_profile_open = false;
        self.agent_new_preset = None;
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

    pub(super) fn remove_agent_profile(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.update(cx, |draft, cx| {
            draft.agent.profiles.remove(id);
            if draft.agent.default == id {
                draft.agent.default = "pi".into();
            }
            cx.notify();
        });
        if self.agent_editing_id.as_deref() == Some(id) {
            self.agent_editing_id = None;
            self.agent_profile_error = None;
        }
        if self.agent_last_edited_id.as_deref() == Some(id) {
            self.agent_last_edited_id = None;
        }
        self.probe_agent_profiles(window, cx);
    }

    fn provider_form_state(&self) -> ProviderFormState {
        ProviderFormState {
            base: self.ai_base.clone(),
            model: self.ai_model.clone(),
            key: self.ai_key.clone(),
            saving: self.ai_saving,
            fetching: self.ai_fetching_models,
            models: self.ai_models.as_ref().map(|(state, _)| state.clone()),
            models_error: self.ai_models_error.clone(),
        }
    }

    fn render_provider_settings_body(
        state: &ProviderFormState,
        page: WeakEntity<Self>,
        colors: Palette,
    ) -> AnyElement {
        let busy = state.saving || state.fetching;
        let fetch_page = page.clone();
        let field = |selector: &'static str, label: SharedString, input| {
            v_flex()
                .debug_selector(move || selector.into())
                .gap_1()
                .child(render_field_label(label, colors))
                .child(input)
        };
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_size(DESCRIPTION_FONT_SIZE)
                    .text_color(colors.muted)
                    .child(t!("ai.provider_description").into_owned()),
            )
            .child(field(
                "ai-base-url",
                t!("ai.base_url").into(),
                Input::new(&state.base)
                    .small()
                    .disabled(busy)
                    .aria_label(t!("ai.base_url")),
            ))
            .child(field(
                "ai-api-key",
                t!("ai.api_key").into(),
                Input::new(&state.key)
                    .small()
                    .disabled(busy)
                    .content_type(InputContentType::Password)
                    .aria_label(t!("ai.api_key")),
            ))
            .child(
                v_flex()
                    .debug_selector(|| "ai-model-id".into())
                    .gap_1()
                    .child(render_field_label(t!("ai.model").into(), colors))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Input::new(&state.model)
                                    .small()
                                    .flex_1()
                                    .min_w_0()
                                    .disabled(state.saving)
                                    .aria_label(t!("ai.model")),
                            )
                            .child(
                                action_button("ai-fetch-models")
                                    .debug_selector(|| "ai-fetch-models".into())
                                    .secondary()
                                    .small()
                                    .label(t!("ai.fetch_models"))
                                    .loading(state.fetching)
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        _ = fetch_page.update(cx, |page, cx| {
                                            page.fetch_ai_models(window, cx);
                                        });
                                    }),
                            ),
                    )
                    .when_some(state.models.as_ref(), |view, models| {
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
            .when_some(state.models_error.clone(), |view, error| {
                view.child(
                    div()
                        .text_size(DESCRIPTION_FONT_SIZE)
                        .text_color(colors.muted)
                        .child(error),
                )
            })
            .child(
                div().flex().justify_end().child(
                    action_button("ai-save-provider")
                        .debug_selector(|| "ai-save-provider".into())
                        .primary()
                        .small()
                        .label(t!("ai.save_provider"))
                        .loading(state.saving)
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            _ = page.update(cx, |page, cx| page.save_ai_provider(window, cx));
                        }),
                ),
            )
            .into_any_element()
    }

    /// Keeps standalone provider settings available for focused AI provider unit tests.
    #[cfg(test)]
    pub(super) fn provider_settings(&self, page: WeakEntity<Self>) -> SettingItem {
        let state = self.provider_form_state();
        SettingItem::render(move |_, _, cx| {
            let colors = Palette::for_mode(cx.theme().mode);
            Self::render_provider_settings_body(&state, page.clone(), colors)
        })
        .keywords([t!("ai.base_url"), t!("ai.api_key"), t!("ai.model")])
    }

    pub(super) fn ai_and_agents_page(&self, page: WeakEntity<Self>, cx: &App) -> SettingPage {
        let default = Config::default();
        let agent_settings = &self.draft.read(cx).agent;
        let profiles = agent_settings.effective_profiles();
        let default_id = agent_settings.default.clone();
        let configured_overrides: HashSet<String> =
            agent_settings.profiles.keys().cloned().collect();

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
        let editing_id = self.agent_editing_id.clone();
        let last_edited_id = self.agent_last_edited_id.clone();
        let new_open = self.agent_new_profile_open;
        let new_preset = self.agent_new_preset.clone();
        let form = AgentProfileFormHandles {
            id: self.agent_profile_id.clone(),
            label: self.agent_profile_label.clone(),
            command: self.agent_profile_command.clone(),
            args: self.agent_profile_args.clone(),
            env: self.agent_profile_env.clone(),
            protocol: self.agent_profile_protocol,
            error: self.agent_profile_error.clone(),
        };
        let profiles_page = page.clone();

        let profiles_item = SettingItem::render(move |_, window, cx| {
            let colors = Palette::for_mode(cx.theme().mode);
            let probe_page = profiles_page.clone();
            let add_page = profiles_page.clone();
            let available_count = profiles
                .iter()
                .filter(|profile| {
                    probes
                        .iter()
                        .any(|probe| probe.profile_id == profile.id && probe.available)
                })
                .count();
            let total_count = profiles.len();

            let inline_status = if probing {
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_size(DESCRIPTION_FONT_SIZE)
                    .text_color(colors.muted)
                    .child(Spinner::new().with_size(px(11.)))
                    .child(t!("agent.probe_checking"))
                    .into_any_element()
            } else {
                div()
                    .text_size(DESCRIPTION_FONT_SIZE)
                    .text_color(colors.muted)
                    .child(format!(
                        "· {}",
                        t!(
                            "agent.available_count",
                            available = available_count,
                            total = total_count
                        )
                    ))
                    .into_any_element()
            };

            let mount_new_live = new_open || (editing_id.is_none() && last_edited_id.is_none());

            v_flex()
                .debug_selector(|| "settings-agent-profiles".into())
                .gap_2p5()
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .font_medium()
                                        .text_color(colors.ink)
                                        .child(t!("agent.profiles_heading")),
                                )
                                .child(inline_status),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    quiet_button("settings-agent-probe-refresh")
                                        .debug_selector(|| "settings-agent-probe-refresh".into())
                                        .small()
                                        .icon(Icon::new(IconName::RefreshCw).size(px(12.)))
                                        .tooltip(t!("agent.probe_recheck"))
                                        .disabled(probing)
                                        .on_click(move |_, window, cx| {
                                            _ = probe_page.update(cx, |page, cx| {
                                                page.probe_agent_profiles(window, cx);
                                            });
                                        }),
                                )
                                .child(
                                    action_button("settings-agent-add-profile")
                                        .debug_selector(|| "settings-agent-add-profile".into())
                                        .secondary()
                                        .small()
                                        .toggled(new_open)
                                        .icon(Icon::new(IconName::Plus).size(px(12.)))
                                        .label(t!("agent.add_profile"))
                                        .on_click(move |_, window, cx| {
                                            _ = add_page.update(cx, |page, cx| {
                                                if page.agent_new_profile_open {
                                                    page.agent_new_profile_open = false;
                                                    page.agent_new_preset = None;
                                                    if page.agent_editing_id.as_deref() == Some("")
                                                    {
                                                        page.agent_editing_id = None;
                                                    }
                                                    page.agent_profile_error = None;
                                                    cx.notify();
                                                } else {
                                                    page.apply_new_profile_preset(None, window, cx);
                                                }
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.elevated)
                        .overflow_hidden()
                        .children(profiles.iter().enumerate().map(|(index, profile)| {
                            let is_open =
                                !new_open && editing_id.as_deref() == Some(profile.id.as_str());
                            let mount_live = is_open
                                || (editing_id.is_none()
                                    && !new_open
                                    && last_edited_id.as_deref() == Some(profile.id.as_str()));
                            let probe = probes.iter().find(|p| p.profile_id == profile.id);
                            render_profile_card(
                                index,
                                profile,
                                probe,
                                probing,
                                is_open,
                                mount_live,
                                configured_overrides.contains(&profile.id),
                                default_id == profile.id,
                                &form,
                                profiles_page.clone(),
                                colors,
                                window,
                                cx,
                            )
                        })),
                )
                .child(render_new_profile_card(
                    new_open,
                    mount_new_live,
                    new_preset.as_deref(),
                    &profiles,
                    &form,
                    profiles_page.clone(),
                    colors,
                    cx,
                ))
        })
        .keywords([
            t!("agent.profiles_heading"),
            t!("agent.profile_command"),
            t!("agent.add_profile"),
            t!("ai.agents_page"),
            Cow::Borrowed("Antigravity"),
            Cow::Borrowed("Codex"),
            Cow::Borrowed("ACP"),
            Cow::Borrowed("Pi RPC"),
        ]);

        let ai_provider_open = self.ai_provider_open;
        let configured_model = self.draft.read(cx).ai.model.clone();
        let configured_base = self.draft.read(cx).ai.base_url.clone();
        let provider_state = self.provider_form_state();
        let provider_page = page;
        let provider_item = SettingItem::render(move |_, window, cx| {
            let colors = Palette::for_mode(cx.theme().mode);
            let toggle_page = provider_page.clone();
            let subtitle = provider_subtitle(&configured_model, &configured_base);
            let chevron = render_animated_chevron(
                "settings-ai-provider-chevron",
                ai_provider_open,
                colors,
                window,
                cx,
            );

            let header = h_flex()
                .id("settings-ai-provider-toggle")
                .debug_selector(|| "settings-ai-provider-toggle".into())
                .cursor_pointer()
                .px_3p5()
                .py_2p5()
                .gap_3()
                .items_center()
                .justify_between()
                .hover(move |style| style.bg(colors.hover.opacity(0.55)))
                .on_click(move |_, _, cx| {
                    _ = toggle_page.update(cx, |page, cx| {
                        page.ai_provider_open = !page.ai_provider_open;
                        cx.notify();
                    });
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .font_medium()
                                .text_color(colors.ink)
                                .child(t!("ai.provider_heading")),
                        )
                        .child(
                            div()
                                .text_size(DESCRIPTION_FONT_SIZE)
                                .text_color(colors.muted)
                                .truncate()
                                .child(subtitle),
                        ),
                )
                .child(chevron);

            let body = v_flex()
                .w_full()
                .px_3p5()
                .pb_3p5()
                .pt_3()
                .bg(colors.soft.opacity(0.55))
                .border_t_1()
                .border_color(colors.border.opacity(0.65))
                .child(Self::render_provider_settings_body(
                    &provider_state,
                    provider_page.clone(),
                    colors,
                ));

            v_flex()
                .debug_selector(|| "settings-ai-provider-card".into())
                .rounded(px(10.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.elevated)
                .overflow_hidden()
                .child(
                    Collapsible::new()
                        .motion_id("settings-ai-provider-collapsible")
                        .open(ai_provider_open)
                        .child(header)
                        .content(body),
                )
        })
        .keywords([
            t!("ai.provider_heading"),
            t!("ai.base_url"),
            t!("ai.api_key"),
            t!("ai.model"),
            t!("ai.page"),
        ]);

        SettingPage::new(t!("ai.agents_page"))
            .description(t!("ai.agents_page_description"))
            .group(
                SettingGroup::new()
                    .title(t!("agent.section_title"))
                    .item(
                        setting_item(t!("agent.default_profile"), default_field)
                            .description(t!("agent.default_profile_description").into_owned()),
                    )
                    .item(
                        setting_item(
                            t!("agent.font_size"),
                            self.size(default.agent.font_size, |c| &mut c.agent.font_size),
                        )
                        .description(t!("agent.font_size_description").into_owned()),
                    )
                    .item(profiles_item),
            )
            .group(
                SettingGroup::new()
                    .title(t!("ai.section_title"))
                    .item(setting_item(
                        t!("ai.translate_hover"),
                        self.switch(default.ai.auto_translate, |config| {
                            &mut config.ai.auto_translate
                        }),
                    ))
                    .item(provider_item),
            )
    }
}
