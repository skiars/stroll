use super::*;
use crate::{
    agent::protocol::{AgentEvent, AssistantBlock, ToolCallStatus, TranscriptItem},
    repository::{RecentRepository, Worktree},
    session::EditorPreviewMode,
};
use gpui::{
    HeadlessAppContext, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PartialFrame, PlatformAtlas, PlatformHeadlessRenderer, PlatformInput, Scene, ScrollDelta,
    ScrollEvent, ScrollSource, TouchPhase,
};
use gpui_component::Root;
use gpui_wgpu::WgpuHeadlessRenderer;
use std::{cell::Cell, time::Instant};

const WINDOW_SIZE: Size<Pixels> = size(px(1280.), px(820.));

struct BenchmarkRenderer {
    gpu: WgpuHeadlessRenderer,
    submit_ms: Rc<Cell<f64>>,
}

impl PlatformHeadlessRenderer for BenchmarkRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<image::RgbaImage> {
        self.render_scene(scene, size)?;
        Ok(image::RgbaImage::new(0, 0))
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        let start = Instant::now();
        self.gpu.render_scene(scene, size)?;
        self.submit_ms.set(start.elapsed().as_secs_f64() * 1000.);
        Ok(())
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.gpu.sprite_atlas()
    }
}

fn percentile(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.;
    }
    samples.sort_by(f64::total_cmp);
    samples[((samples.len() as f64 * p).ceil() as usize).saturating_sub(1)]
}

struct BenchApp {
    app: HeadlessAppContext,
    handle: AnyWindowHandle,
    workspace: Entity<Workspace>,
    submit_ms: Rc<Cell<f64>>,
    gpu: bool,
    _temp: tempfile::TempDir,
}

impl BenchApp {
    fn new(
        repo_builder: impl FnOnce(&Path) -> Result<()>,
        initial_file: Option<&str>,
    ) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        std::fs::create_dir_all(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        repo_builder(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["-C"])
                .arg(&root)
                .args(["config", "user.name", "Benchmark"])
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["-C"])
                .arg(&root)
                .args(["config", "user.email", "bench@example.invalid"])
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["-C"])
                .arg(&root)
                .args(["add", "-A"])
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["-C"])
                .arg(&root)
                .args(["commit", "-qm", "init"])
                .status()?
                .success()
        );

        let gpu = std::env::var_os("STROLL_SCROLL_BENCH_GPU")
            .or_else(|| std::env::var_os("STROLL_DIFF_BENCH_GPU"))
            .is_some_and(|v| v == "1");
        let submit = Rc::new(Cell::new(0.));
        let submit_clone = submit.clone();

        let mut app = HeadlessAppContext::with_platform(
            crate::test_support::text_system(true),
            Arc::new(gpui_kit_assets::AllAssets),
            move || {
                if !gpu {
                    return Ok(None);
                }
                Ok(Some(Box::new(BenchmarkRenderer {
                    gpu: WgpuHeadlessRenderer::new()?,
                    submit_ms: submit_clone.clone(),
                })))
            },
        );
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::clipboard_images::init(cx);
            cx.set_reduce_motion(true);
        });

        let config_path = temp.path().join("config.toml");
        std::fs::write(&config_path, "[lsp]\nenabled = false\n")?;
        let store = Arc::new(Store::new(temp.path().join("state"))?);
        let config = ConfigFile::load(Some(config_path));
        let mut workspace = None;
        let initial_file = initial_file.map(PathBuf::from);
        let handle = app.open_window(WINDOW_SIZE, |window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            let open_view = view.clone();
            let repo_root = root.clone();
            window.defer(cx, move |window, cx| {
                open_view.update(cx, |this, cx| {
                    this.open_repository(
                        Location {
                            root: repo_root,
                            file: initial_file,
                        },
                        window,
                        cx,
                    );
                });
            });
            cx.new(|cx| Root::new(view, window, cx))
        })?;
        let workspace = workspace.unwrap();
        let mut bench = Self {
            app,
            handle: handle.into(),
            workspace,
            submit_ms: submit,
            gpu,
            _temp: temp,
        };
        bench.settle(8)?;
        Ok(bench)
    }

    fn draw(&mut self) -> Result<()> {
        self.app.update_window(self.handle, |_, window, cx| {
            window.simulate_next_frame(cx);
        })?;
        self.app.update_window(self.handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })?;
        Ok(())
    }

    fn settle(&mut self, frames: usize) -> Result<()> {
        for _ in 0..frames {
            self.app.run_until_parked();
            self.draw()?;
        }
        Ok(())
    }

    fn measure_frames(
        &mut self,
        label: &str,
        frames: usize,
        mut dispatch: impl FnMut(usize, &mut Window, &mut App),
    ) -> Result<()> {
        let mut cpu = Vec::with_capacity(frames);
        let mut total = Vec::with_capacity(frames);
        let mut prev_partial: Option<PartialFrame> = None;
        let mut curr_partial = PartialFrame::default();
        let mut partial_some = 0usize;
        let mut separate_overlay = 0usize;
        let mut outside_reused = 0usize;

        let baseline_partial = self.app.update_window(self.handle, |_, window, _| {
            let scene = window.rendered_scene();
            let result = scene.partial_frame_with_previous(None, &mut curr_partial);
            result.is_some()
        })?;
        if baseline_partial {
            prev_partial = Some(std::mem::take(&mut curr_partial));
        }

        let (agent_renders_before, agent_row_renders_before) = self.app.update(|cx| {
            let tv = self.workspace.read(cx).agent_panel.transcript_view.read(cx);
            (tv.render_count.get(), tv.row_render_count.get())
        });

        for frame in 0..frames {
            self.app.advance_clock(Duration::from_millis(17));
            let start = Instant::now();
            self.app.update_window(self.handle, |_, window, cx| {
                dispatch(frame, window, cx);
                window.simulate_next_frame(cx);
            })?;
            let cpu_ms = start.elapsed().as_secs_f64() * 1000.;
            if self.gpu {
                self.app.update_window(self.handle, |_, window, _| {
                    window.render_to_image().unwrap();
                })?;
            }
            let (is_some, is_overlay, is_reused) =
                self.app.update_window(self.handle, |_, window, _| {
                    let scene = window.rendered_scene();
                    let result =
                        scene.partial_frame_with_previous(prev_partial.as_ref(), &mut curr_partial);
                    let reused = curr_partial.outside_reused();
                    if reused && let Some(prev) = prev_partial.as_mut() {
                        curr_partial.restore_reused_outside(prev);
                    }
                    (
                        result.is_some(),
                        result.is_some_and(|(_, _, overlay)| overlay.is_some()),
                        reused,
                    )
                })?;
            if is_some {
                partial_some += 1;
                if is_overlay {
                    separate_overlay += 1;
                }
                if is_reused {
                    outside_reused += 1;
                }
                prev_partial = Some(std::mem::take(&mut curr_partial));
            } else {
                prev_partial = None;
            }
            cpu.push(cpu_ms);
            total.push(cpu_ms + self.submit_ms.get());
            self.app.run_until_parked();
        }
        let (agent_renders_after, agent_row_renders_after) = self.app.update(|cx| {
            let tv = self.workspace.read(cx).agent_panel.transcript_view.read(cx);
            (tv.render_count.get(), tv.row_render_count.get())
        });
        let agent_renders = agent_renders_after.saturating_sub(agent_renders_before);
        let agent_row_renders = agent_row_renders_after.saturating_sub(agent_row_renders_before);
        let max_cpu = cpu.iter().copied().fold(0.0_f64, f64::max);
        let p50_cpu = percentile(&mut cpu, 0.50);
        let p95_cpu = percentile(&mut cpu, 0.95);
        let p95_total = percentile(&mut total, 0.95);
        eprintln!(
            "BENCH {label}: cpu_p50_ms={p50_cpu:.2} cpu_p95_ms={p95_cpu:.2} cpu_max_ms={max_cpu:.2} cpu_submit_p95_ms={p95_total:.2} partial_some={partial_some}/{frames} separate_overlay={separate_overlay}/{frames} outside_reused={outside_reused}/{frames} agent_transcript_renders={agent_renders} agent_row_renders={agent_row_renders}"
        );
        Ok(())
    }

    fn measure_scroll(
        &mut self,
        label: &str,
        frames: usize,
        mut pos_and_delta: impl FnMut(usize) -> (Point<Pixels>, f32),
    ) -> Result<()> {
        self.measure_frames(label, frames, |frame, window, cx| {
            let (position, distance) = pos_and_delta(frame);
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(0.), px(distance))),
                    source: ScrollSource::Pointer,
                    touch_phase: TouchPhase::Moved,
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
        })
    }

    fn main_pane_point(&mut self) -> Result<Point<Pixels>> {
        self.app.update_window(self.handle, |_, window, cx| {
            let ws = self.workspace.read(cx);
            let agent_w = ws.agent_rail_width(window);
            let tree_w = match ws.view {
                WorkspaceView::Docs => ws.docs_tree_width,
                WorkspaceView::Editor => ws.editor_tree_width,
                WorkspaceView::Git => px(240.),
            };
            let main_right = WINDOW_SIZE.width - agent_w;
            point((tree_w + main_right) * 0.5, WINDOW_SIZE.height * 0.5)
        })
    }

    fn wait_for_git_review(&mut self) -> Result<()> {
        for _ in 0..120 {
            self.app.run_until_parked();
            self.draw()?;
            let ready = self.app.update(|cx| {
                self.workspace.read(cx).git.as_ref().is_some_and(|panel| {
                    let p = panel.read(cx);
                    p.review_ready() && !p.active_diff_paths(cx).is_empty()
                })
            });
            if ready {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        anyhow::bail!("timed out waiting for git review diff to load");
    }
}

fn synthetic_rust_file(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 64);
    for i in 0..lines {
        out.push_str(&format!(
            "pub fn sample_handler_{i:04}(input: &str, count: usize) -> Option<usize> {{\n    let value = input.len().saturating_add(count + {i});\n    (value > 10).then_some(value)\n}}\n"
        ));
    }
    out
}

fn synthetic_markdown_doc(sections: usize) -> String {
    let mut out = String::from("# Architecture Overview\n\n");
    for s in 0..sections {
        out.push_str(&format!(
            "## Section {s}: Subsystem Notes\n\nParagraph {s} explains layout invalidation, `Entity::cached`, and rendering isolation with **emphasis** and [internal link](#section-0).\n\n```rust\nfn step_{s}(x: u32) -> u32 {{\n    x.wrapping_mul(31) ^ 0x55aa\n}}\n```\n\n"
        ));
    }
    out
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode scroll benchmark"]
fn locator_scroll_budget() -> Result<()> {
    let mut bench = BenchApp::new(
        |root| {
            std::fs::create_dir_all(root.join("src/deep/nested/dir"))?;
            std::fs::write(root.join("src/main.rs"), synthetic_rust_file(200))?;
            for i in 0..220 {
                std::fs::write(
                    root.join(format!("src/deep/nested/dir/mod_{i:03}.rs")),
                    synthetic_rust_file(40),
                )?;
            }
            Ok(())
        },
        Some("src/main.rs"),
    )?;

    bench.app.update_window(bench.handle, |_, window, cx| {
        window.activate_window();
        bench.workspace.update(cx, |this, cx| {
            this.open_text_locator(window, cx);
            this.locator_seed_text_results_for_bench(500, window, cx);
            this.locator_show_file_preview_for_bench(
                PathBuf::from("src/main.rs"),
                synthetic_rust_file(160),
                window,
                cx,
            );
        });
    })?;
    bench.settle(6)?;

    let (results_point, preview_point) =
        bench.app.update_window(bench.handle, |_, window, cx| {
            let ws = bench.workspace.read(cx);
            let (bounds, split) = ws.locator_geometry_for_bench(window.viewport_size());
            let split = split.unwrap_or(bounds.size.width * 0.45);
            let top = bounds.top() + px(110.);
            let res_pt = point(bounds.left() + split * 0.5, top);
            let prev_pt = point(bounds.left() + split + px(80.), top);
            (res_pt, prev_pt)
        })?;

    bench.measure_scroll("locator_results_500", 120, |f| {
        (results_point, if f < 80 { -32. } else { 32. })
    })?;
    bench.measure_scroll("locator_preview_file", 80, |f| {
        (preview_point, if f < 50 { -28. } else { 28. })
    })?;

    // Directory preview (200 entries)
    bench.app.update_window(bench.handle, |_, _, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.locator_show_dir_preview_for_bench(PathBuf::from("src/deep/nested/dir"), 200);
            cx.notify();
        });
    })?;
    bench.settle(4)?;
    bench.measure_scroll("locator_preview_dir_200", 60, |f| {
        (preview_point, if f < 40 { -24. } else { 24. })
    })?;

    // Projects mode: 60 repositories & 40 worktrees
    bench.app.update_window(bench.handle, |_, window, cx| {
        let temp_root = bench._temp.path().to_path_buf();
        bench.workspace.update(cx, |this, cx| {
            let mut recents = Vec::new();
            for i in 0..60 {
                let r = temp_root.join(format!("proj_{i:02}"));
                let c = r.join(".git");
                let entry: RecentRepository = serde_json::from_value(serde_json::json!({
                    "root": r,
                    "common_dir": c,
                }))
                .unwrap();
                recents.push(entry);
            }
            this.set_recents_for_bench(recents);
            this.open_project_locator(window, cx);
            let trees: Vec<Worktree> = (0..40)
                .map(|i| {
                    serde_json::from_value(serde_json::json!({
                        "root": temp_root.join(format!("wt_{i:02}")),
                        "reference": format!("refs/heads/feature-{i:02}"),
                        "main": i == 0,
                        "available": true,
                        "locked": false,
                        "branch": format!("feature-{i:02}"),
                    }))
                    .unwrap()
                })
                .collect();
            this.cache_current_project_worktrees(&trees);
            this.refresh_project_locator(cx);
            cx.notify();
        });
    })?;
    bench.settle(4)?;

    let (repo_pt, wt_pt) = bench.app.update_window(bench.handle, |_, window, cx| {
        let ws = bench.workspace.read(cx);
        let (bounds, _) = ws.locator_geometry_for_bench(window.viewport_size());
        let y = bounds.top() + px(130.);
        (
            point(bounds.left() + bounds.size.width * 0.25, y),
            point(bounds.left() + bounds.size.width * 0.75, y),
        )
    })?;
    bench.measure_scroll("locator_projects_repos_60", 60, |f| {
        (repo_pt, if f < 40 { -28. } else { 28. })
    })?;
    bench.measure_scroll("locator_projects_worktrees_40", 60, |f| {
        (wt_pt, if f < 40 { -28. } else { 28. })
    })?;

    Ok(())
}

fn build_dense_agent_items(turns: usize) -> Vec<TranscriptItem> {
    let md_rich = concat!(
        "Implemented the optimization across rendering layers and verified scroll invariants:\n\n",
        "| Layer | Optimization | Target |\n",
        "| --- | --- | --- |\n",
        "| Workspace | Cached pane views | Isolation |\n",
        "| Agent | Lazy TextView parse | Low CPU |\n\n",
        "```rust\nfn replay_scene(range: Range<usize>, dy: f32) {\n    scene.translate_y(range, dy);\n}\n```\n\n",
        "See [`src/workspace.rs`](src/workspace.rs) and `LineLayoutCache` for details.\n"
    );
    let mut items = Vec::with_capacity(turns * 2);
    for turn in 0..turns {
        items.push(TranscriptItem::User {
            id: format!("u-{turn}"),
            text: format!("Inspect @src/main.rs for pass {turn} and summarize changes."),
            timestamp_ms: Some(turn as u64 * 10),
        });
        let mut blocks = Vec::new();
        blocks.push(AssistantBlock::Thinking {
            thinking: format!("Analyzing turn {turn} dependencies and cached layout bounds."),
            redacted: false,
        });
        for t in 0..8 {
            blocks.push(AssistantBlock::ToolCall {
                id: format!("call-{turn}-{t}"),
                name: match t % 3 {
                    0 => "read_file",
                    1 => "bash",
                    _ => "edit_file",
                }
                .to_owned(),
                arguments: serde_json::json!({ "path": format!("src/mod_{t}.rs"), "command": "cargo test --release" }),
                arguments_raw: String::new(),
                status: ToolCallStatus::Completed,
                partial_output: None,
                output: Some(format!("ok turn {turn} step {t}\nline 2\n")),
                is_error: false,
                duration_ms: Some(15),
                repo_paths: vec!["src/main.rs".to_owned()],
            });
        }
        blocks.push(AssistantBlock::Text {
            text: if turn % 4 == 0 {
                md_rich.to_owned()
            } else {
                format!(
                    "Turn {turn} complete: updated `src/main.rs` and checked `AgentTranscriptView` cache behavior across virtualized rows."
                )
            },
        });
        items.push(TranscriptItem::Assistant {
            id: format!("a-{turn}"),
            blocks,
            model: Some("bench-model".to_owned()),
            provider: Some("bench".to_owned()),
            usage: None,
            stop_reason: Some("stop".to_owned()),
            error_message: None,
            streaming: false,
            timestamp_ms: Some(turn as u64 * 10 + 5),
            duration_ms: None,
        });
    }
    items
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode scroll benchmark"]
fn agent_dense_session_scroll_budget() -> Result<()> {
    let mut bench = BenchApp::new(
        |root| {
            std::fs::create_dir_all(root.join("src"))?;
            std::fs::write(root.join("src/main.rs"), synthetic_rust_file(200))?;
            Ok(())
        },
        Some("src/main.rs"),
    )?;

    let items = build_dense_agent_items(60);
    bench.app.update_window(bench.handle, |_, window, cx| {
        window.activate_window();
        bench.workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.apply_agent_event(AgentEvent::TranscriptReplaced(items), window, cx);
            cx.notify();
        });
    })?;
    bench.settle(8)?;

    let agent_pt = point(WINDOW_SIZE.width - px(160.), WINDOW_SIZE.height * 0.5);
    let before_y = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y
    });

    bench.measure_scroll("agent_dense_session_180", 180, |f| {
        let delta = if f < 90 {
            42.
        } else if f < 150 {
            -42.
        } else {
            16.
        };
        (agent_pt, delta)
    })?;

    let after_y = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y
    });
    assert_ne!(
        before_y, after_y,
        "agent scroll benchmark must move viewport"
    );
    Ok(())
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode scroll benchmark"]
fn split_pane_and_idle_scroll_budget() -> Result<()> {
    let mut bench = BenchApp::new(
        |root| {
            std::fs::create_dir_all(root.join("docs/sub/a/b"))?;
            for i in 0..240 {
                std::fs::write(
                    root.join(format!("docs/sub/a/b/file_{i:03}.rs")),
                    synthetic_rust_file(10),
                )?;
            }
            std::fs::write(root.join("README.md"), synthetic_markdown_doc(40))?;
            Ok(())
        },
        Some("README.md"),
    )?;

    bench.app.update_window(bench.handle, |_, window, cx| {
        window.activate_window();
        bench.workspace.update(cx, |this, cx| {
            this.set_editor_preview_mode(Path::new("README.md"), EditorPreviewMode::Split);
            cx.notify();
        });
    })?;
    bench.settle(8)?;

    let tree_pt = point(px(110.), px(320.));
    let editor_pt = point(px(460.), px(360.));
    let doc_pt = point(px(920.), px(360.));

    bench.measure_scroll("split_editor_60", 60, |f| {
        (editor_pt, if f < 40 { -24. } else { 24. })
    })?;
    bench.measure_scroll("split_docs_60", 60, |f| {
        (doc_pt, if f < 40 { -24. } else { 24. })
    })?;
    bench.measure_scroll("file_tree_240", 60, |f| {
        (tree_pt, if f < 40 { -24. } else { 24. })
    })?;

    bench.settle(4)?;
    let mut idle_frames_drawn = 0usize;
    let start = Instant::now();
    for _ in 0..40 {
        bench.app.advance_clock(Duration::from_millis(50));
        bench.app.run_until_parked();
        let req = bench
            .app
            .update_window(bench.handle, |_, window, cx| window.simulate_next_frame(cx))?;
        if req > 0 {
            idle_frames_drawn += 1;
        }
    }
    eprintln!(
        "BENCH idle_2s_wakeups: active_frames={idle_frames_drawn}/40 wall_ms={:.2}",
        start.elapsed().as_secs_f64() * 1000.
    );
    Ok(())
}

fn mutate_repo_for_diff(root: &Path, files: usize) -> Result<()> {
    for i in 0..files {
        let path = root.join(format!("src/mod_{i}.rs"));
        let original = std::fs::read_to_string(&path)?;
        let mut updated = String::with_capacity(original.len() + 2048);
        for (line_idx, line) in original.lines().enumerate() {
            if line_idx % 12 == 1 {
                updated.push_str(&format!(
                    "    // Modified in benchmark diff for file {i}, line {line_idx}\n"
                ));
                updated.push_str(&line.replace("saturating_add", "wrapping_add"));
                updated.push('\n');
            } else {
                updated.push_str(line);
                updated.push('\n');
            }
        }
        updated.push_str(&format!(
            "\n// Added benchmark tail for src/mod_{i}.rs\n{}",
            synthetic_rust_file(20)
        ));
        std::fs::write(&path, updated)?;
    }
    Ok(())
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode scroll benchmark"]
fn cross_pane_scroll_with_dense_agent_idle() -> Result<()> {
    let mut bench = BenchApp::new(
        |root| {
            std::fs::create_dir_all(root.join("src"))?;
            std::fs::write(root.join("README.md"), synthetic_markdown_doc(40))?;
            std::fs::write(root.join("src/main.rs"), synthetic_rust_file(400))?;
            for i in 0..6 {
                std::fs::write(
                    root.join(format!("src/mod_{i}.rs")),
                    synthetic_rust_file(120),
                )?;
            }
            Ok(())
        },
        Some("src/main.rs"),
    )?;
    mutate_repo_for_diff(&bench._temp.path().join("repo"), 6)?;

    let items = build_dense_agent_items(60);
    bench.app.update_window(bench.handle, |_, window, cx| {
        window.activate_window();
        bench.workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.apply_agent_event(AgentEvent::TranscriptReplaced(items), window, cx);
            cx.notify();
        });
    })?;
    bench.settle(8)?;

    // 1. Docs scroll with dense idle Agent panel
    bench.app.update_window(bench.handle, |_, window, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
            this.open_doc(PathBuf::from("README.md"), None, window, cx);
        });
    })?;
    bench.settle(10)?;
    let docs_pt = bench.main_pane_point()?;
    let docs_before = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .editor_scroll_pixels(cx)
    });
    bench.measure_scroll("docs_scroll_with_dense_agent_idle", 90, |f| {
        (docs_pt, if f < 60 { -32. } else { 32. })
    })?;
    let docs_after = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .editor_scroll_pixels(cx)
    });
    assert_ne!(
        docs_before, docs_after,
        "docs scroll benchmark must move viewport (pt={docs_pt:?})"
    );

    // 2. Editor scroll with dense idle Agent panel
    bench.app.update_window(bench.handle, |_, window, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Editor, window, cx);
            this.open_file(PathBuf::from("src/main.rs"), false, window, cx);
        });
    })?;
    bench.settle(8)?;
    let editor_pt = bench.main_pane_point()?;
    let editor_before = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .files
            .get(Path::new("src/main.rs"))
            .expect("src/main.rs open")
            .editor
            .read(cx)
            .scroll_offset()
            .y
    });
    bench.measure_scroll("editor_scroll_with_dense_agent_idle", 90, |f| {
        (editor_pt, if f < 60 { -32. } else { 32. })
    })?;
    let editor_after = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .files
            .get(Path::new("src/main.rs"))
            .expect("src/main.rs open")
            .editor
            .read(cx)
            .scroll_offset()
            .y
    });
    assert_ne!(
        editor_before, editor_after,
        "editor scroll benchmark must move viewport (pt={editor_pt:?})"
    );

    // 3. Git review diff scroll with dense idle Agent panel
    bench.app.update_window(bench.handle, |_, window, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Git, window, cx);
        });
    })?;
    bench.wait_for_git_review()?;
    bench.settle(6)?;
    let git_pt = bench.main_pane_point()?;
    let git_before = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .git
            .as_ref()
            .expect("git panel open")
            .read(cx)
            .session(cx)
            .and_then(|s| s.diff)
            .map(|d| (d.path, d.line, d.inset.to_bits()))
    });
    bench.measure_scroll("git_scroll_with_dense_agent_idle", 90, |f| {
        (git_pt, if f < 60 { -36. } else { 36. })
    })?;
    let git_after = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .git
            .as_ref()
            .expect("git panel open")
            .read(cx)
            .session(cx)
            .and_then(|s| s.diff)
            .map(|d| (d.path, d.line, d.inset.to_bits()))
    });
    assert_ne!(
        git_before, git_after,
        "git scroll benchmark must move diff viewport (pt={git_pt:?}, before={git_before:?}, after={git_after:?})"
    );

    // 4. Locator drag with dense idle Agent panel
    bench.app.update_window(bench.handle, |_, window, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Editor, window, cx);
            this.open_text_locator(window, cx);
            this.locator_seed_text_results_for_bench(500, window, cx);
            this.locator_show_file_preview_for_bench(
                PathBuf::from("src/main.rs"),
                synthetic_rust_file(160),
                window,
                cx,
            );
        });
    })?;
    bench.settle(6)?;
    let before_bounds = bench.app.update_window(bench.handle, |_, window, cx| {
        bench
            .workspace
            .read(cx)
            .locator_geometry_for_bench(window.viewport_size())
            .0
    })?;
    // `locator-drag-handle` is 36px tall in the header between the tabs and the two right-hand 16px icon buttons.
    let start_pt = point(
        before_bounds.right() - px(80.),
        before_bounds.top() + px(18.),
    );
    let dx = if before_bounds.left() > px(150.) {
        -2.0
    } else {
        2.0
    };
    let dy = if before_bounds.top() > px(120.) {
        -1.5
    } else {
        1.5
    };
    bench.app.update_window(bench.handle, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: start_pt,
                modifiers: Modifiers::none(),
                button: MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    })?;
    let mut final_pt = start_pt;
    bench.measure_frames(
        "locator_drag_with_dense_agent_idle",
        60,
        |frame, window, cx| {
            let step = (frame + 1) as f32;
            final_pt = point(start_pt.x + px(dx * step), start_pt.y + px(dy * step));
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: final_pt,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::none(),
                }),
                cx,
            );
        },
    )?;
    bench.app.update_window(bench.handle, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: final_pt,
                modifiers: Modifiers::none(),
                button: MouseButton::Left,
                click_count: 1,
            }),
            cx,
        );
    })?;
    let after_bounds = bench.app.update_window(bench.handle, |_, window, cx| {
        bench
            .workspace
            .read(cx)
            .locator_geometry_for_bench(window.viewport_size())
            .0
    })?;
    assert_ne!(
        before_bounds.origin, after_bounds.origin,
        "locator drag benchmark must move locator origin (start_pt={start_pt:?}, before={before_bounds:?}, after={after_bounds:?})"
    );

    Ok(())
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode scroll benchmark"]
fn cross_pane_scroll_with_dense_agent_streaming() -> Result<()> {
    let mut bench = BenchApp::new(
        |root| {
            std::fs::create_dir_all(root.join("src"))?;
            std::fs::write(root.join("README.md"), synthetic_markdown_doc(40))?;
            std::fs::write(root.join("src/main.rs"), synthetic_rust_file(400))?;
            Ok(())
        },
        Some("src/main.rs"),
    )?;

    let items = build_dense_agent_items(60);
    let mut stream_text = String::from("Streaming incremental benchmark output:\n\n");
    let stream_id = "stream-bench-1".to_owned();
    let stream_item = TranscriptItem::Assistant {
        id: stream_id.clone(),
        blocks: vec![AssistantBlock::Text {
            text: stream_text.clone(),
        }],
        model: Some("bench-model".to_owned()),
        provider: Some("bench".to_owned()),
        usage: None,
        stop_reason: None,
        error_message: None,
        streaming: true,
        timestamp_ms: Some(9_999),
        duration_ms: None,
    };
    bench.app.update_window(bench.handle, |_, window, cx| {
        window.activate_window();
        bench.workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.apply_agent_event(AgentEvent::TranscriptReplaced(items), window, cx);
            this.apply_agent_event(AgentEvent::MessageStarted { item: stream_item }, window, cx);
            cx.notify();
        });
    })?;
    bench.settle(8)?;

    // 1. Editor scroll while Agent streams every 2nd frame
    let editor_pt = bench.main_pane_point()?;
    let editor_before = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .files
            .get(Path::new("src/main.rs"))
            .expect("src/main.rs open")
            .editor
            .read(cx)
            .scroll_offset()
            .y
    });
    let ws = bench.workspace.clone();
    bench.measure_frames(
        "editor_scroll_with_dense_agent_streaming",
        60,
        |frame, window, cx| {
            let delta = if frame < 40 { -32. } else { 32. };
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: editor_pt,
                    delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                    source: ScrollSource::Pointer,
                    touch_phase: TouchPhase::Moved,
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
            if frame % 2 == 0 {
                stream_text.push_str(&format!(
                    "- chunk {frame}: updated layout token `row_{frame}` and flushed scene segment.\n"
                ));
                ws.update(cx, |this, cx| {
                    this.apply_agent_event(
                        AgentEvent::MessageUpdated {
                            id: stream_id.clone(),
                            blocks: vec![AssistantBlock::Text {
                                text: stream_text.clone(),
                            }],
                            usage: None,
                        },
                        window,
                        cx,
                    );
                });
            }
        },
    )?;
    let editor_after = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .files
            .get(Path::new("src/main.rs"))
            .expect("src/main.rs open")
            .editor
            .read(cx)
            .scroll_offset()
            .y
    });
    assert_ne!(
        editor_before, editor_after,
        "streaming editor scroll benchmark must move viewport (pt={editor_pt:?})"
    );

    // 2. Docs scroll while Agent streams every 2nd frame
    bench.app.update_window(bench.handle, |_, window, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
            this.open_doc(PathBuf::from("README.md"), None, window, cx);
        });
    })?;
    bench.settle(10)?;
    let docs_pt = bench.main_pane_point()?;
    let docs_before = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .editor_scroll_pixels(cx)
    });
    bench.measure_frames(
        "docs_scroll_with_dense_agent_streaming",
        60,
        |frame, window, cx| {
            let delta = if frame < 40 { -32. } else { 32. };
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: docs_pt,
                    delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                    source: ScrollSource::Pointer,
                    touch_phase: TouchPhase::Moved,
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
            if frame % 2 == 0 {
                stream_text.push_str(&format!(
                    "- docs chunk {frame}: appended paragraph with `Entity::cached_movable` note.\n"
                ));
                ws.update(cx, |this, cx| {
                    this.apply_agent_event(
                        AgentEvent::MessageUpdated {
                            id: stream_id.clone(),
                            blocks: vec![AssistantBlock::Text {
                                text: stream_text.clone(),
                            }],
                            usage: None,
                        },
                        window,
                        cx,
                    );
                });
            }
        },
    )?;
    let docs_after = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .editor_scroll_pixels(cx)
    });
    assert_ne!(
        docs_before, docs_after,
        "streaming docs scroll benchmark must move viewport (pt={docs_pt:?})"
    );

    Ok(())
}

fn synthetic_large_tables_markdown() -> String {
    let mut out = String::from(
        "# 延后缺陷清单（Deferred Defects）\n\n本清单记录编译器、标准库、响应式运行时与 UI 宿主层已知的非 P0 阻塞性缺陷。\n\n## 待处理清单\n\n",
    );
    out.push_str(
        "| ID | 模块 / 类别 | 严重度 | 位置 | 现象与复现 | 根因 | 暂不阻塞原因 | 建议修复 |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|\n");
    for i in 0..59 {
        out.push_str(&format!(
            "| `DEF-{i:03}` | 编译器 / 降级 | P2 | [file_{i}.rs](src/file_{i}.rs#L{i}) · `crates/core/mod_{i}.rs` | `cargo test -p core --lib` 在 `foo_{i}` 与 `bar_{i}` 处存在既有漂移，通过 `option_{i}` 与 `--depth 2048` 复现，涉及 `Reachable::new` 与 `Op::Call`。 | 局部 `step_{i}` 捕获 `borrow_roots` 与 `frames`，导致 `Action::Return` 发射冗余 `AuxChunk::Coerce` 且未校验 `from_nt.ir != to_nt.ir`。 | 核心回归与 [tests.rs](src/tests.rs#L10) 全绿，暂不阻塞主线。 | 调整 `step_{i}` 或统一 `from_word` 位宽与 `align 8` 约束。 |\n"
        ));
    }
    out.push_str("\n## 已收敛 / 已关闭\n\n");
    out.push_str("| ID | 模块 / 类别 | 问题描述 | 关闭依据与验证 |\n");
    out.push_str("|---|---|---|---|\n");
    for i in 0..69 {
        out.push_str(&format!(
            "| `DEF-{:03}` | 运行时 / 调度 | `SchedulerCore::requests_{i}` 与 `Path::diff_chunk_{i}` 在 `wave_depth > 0` 时出现延迟回收与 `phi ptr` 豁免。 | 已在 [owner.rs](src/owner.rs#L{i}) 补齐 `on_dispose` 与 `StackRelease` 校验，`cargo test --release --locked` 全绿。 |\n",
            i + 200
        ));
    }
    out
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode scroll benchmark"]
fn large_markdown_table_scroll_budget() -> Result<()> {
    let md_content = if let Ok(path) = std::env::var("STROLL_BENCH_MD_PATH") {
        std::fs::read_to_string(&path).map_err(|error| {
            anyhow::anyhow!("failed to read STROLL_BENCH_MD_PATH={path}: {error}")
        })?
    } else {
        synthetic_large_tables_markdown()
    };
    let mut bench = BenchApp::new(
        |root| {
            std::fs::create_dir_all(root.join("docs"))?;
            std::fs::write(root.join("docs/deferred-defects.md"), md_content)?;
            Ok(())
        },
        None,
    )?;

    // 1. Docs view scroll through Table 1, boundary, Table 2, and back up
    bench.app.update_window(bench.handle, |_, window, cx| {
        window.activate_window();
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
            this.open_doc(PathBuf::from("docs/deferred-defects.md"), None, window, cx);
        });
    })?;
    bench.settle(12)?;
    let docs_pt = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .scroll_viewport_center(cx)
    });
    let (docs_start_ix, docs_items, docs_before, docs_max_offset) = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .scroll_list_item(cx)
    });
    let mut docs_max_ix = docs_start_ix;
    let mut docs_max_scroll = docs_before;
    let docs_step = ((f32::from(docs_max_offset) + 600.) / 120.).max(96.);
    let docs_ws = bench.workspace.clone();
    bench.measure_frames("large_table_docs_scroll", 180, |f, window, cx| {
        let (ix, _, y, _) = docs_ws
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .scroll_list_item(cx);
        docs_max_ix = docs_max_ix.max(ix);
        docs_max_scroll = docs_max_scroll.max(y);
        let delta = if f < 120 { -docs_step } else { docs_step };
        window.dispatch_event(
            PlatformInput::Scroll(ScrollEvent {
                position: docs_pt,
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                source: ScrollSource::Pointer,
                touch_phase: TouchPhase::Moved,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    })?;
    let (docs_end_ix, _, docs_after, _) = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .doc
            .as_ref()
            .expect("docs reader open")
            .read(cx)
            .scroll_list_item(cx)
    });
    docs_max_ix = docs_max_ix.max(docs_end_ix);
    docs_max_scroll = docs_max_scroll.max(docs_after);
    eprintln!(
        "BENCH large_table_docs_scroll coverage: items={docs_items} start_ix={docs_start_ix} max_ix={docs_max_ix} max_scroll_px={:.1} max_offset_px={:.1} step_px={docs_step:.1}",
        f32::from(docs_max_scroll),
        f32::from(docs_max_offset),
    );
    assert!(
        docs_max_scroll > docs_before,
        "large table docs scroll benchmark must move viewport"
    );
    assert!(
        docs_max_ix > 3,
        "large table docs scroll benchmark must cross Table 1 -> Table 2 boundary (max_ix={docs_max_ix})"
    );

    // 2. Editor Split preview scroll on the same document
    bench.app.update_window(bench.handle, |_, window, cx| {
        bench.workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Editor, window, cx);
            this.open_file(PathBuf::from("docs/deferred-defects.md"), false, window, cx);
            this.set_editor_preview_mode(
                Path::new("docs/deferred-defects.md"),
                EditorPreviewMode::Split,
            );
            cx.notify();
        });
    })?;
    bench.settle(12)?;
    let split_preview_pt = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .active_markdown_preview()
            .expect("split preview reader open")
            .read(cx)
            .scroll_viewport_center(cx)
    });
    let (split_start_ix, split_items, split_before, split_max_offset) = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .active_markdown_preview()
            .expect("split preview reader open")
            .read(cx)
            .scroll_list_item(cx)
    });
    let mut split_max_ix = split_start_ix;
    let mut split_max_scroll = split_before;
    let split_step = ((f32::from(split_max_offset) + 600.) / 120.).max(96.);
    let split_ws = bench.workspace.clone();
    bench.measure_frames("large_table_split_preview_scroll", 180, |f, window, cx| {
        let (ix, _, y, _) = split_ws
            .read(cx)
            .active_markdown_preview()
            .expect("split preview reader open")
            .read(cx)
            .scroll_list_item(cx);
        split_max_ix = split_max_ix.max(ix);
        split_max_scroll = split_max_scroll.max(y);
        let delta = if f < 120 { -split_step } else { split_step };
        window.dispatch_event(
            PlatformInput::Scroll(ScrollEvent {
                position: split_preview_pt,
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                source: ScrollSource::Pointer,
                touch_phase: TouchPhase::Moved,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    })?;
    let (split_end_ix, _, split_after, _) = bench.app.update(|cx| {
        bench
            .workspace
            .read(cx)
            .active_markdown_preview()
            .expect("split preview reader open")
            .read(cx)
            .scroll_list_item(cx)
    });
    split_max_ix = split_max_ix.max(split_end_ix);
    split_max_scroll = split_max_scroll.max(split_after);
    eprintln!(
        "BENCH large_table_split_preview_scroll coverage: items={split_items} start_ix={split_start_ix} max_ix={split_max_ix} max_scroll_px={:.1} max_offset_px={:.1} step_px={split_step:.1}",
        f32::from(split_max_scroll),
        f32::from(split_max_offset),
    );
    assert!(
        split_max_scroll > split_before,
        "large table split preview scroll benchmark must move viewport"
    );
    assert!(
        split_max_ix > 3,
        "large table split preview scroll benchmark must cross Table 1 -> Table 2 boundary (max_ix={split_max_ix})"
    );

    Ok(())
}
