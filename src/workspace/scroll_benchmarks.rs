use super::*;
use crate::{
    agent::protocol::{AgentEvent, AssistantBlock, ToolCallStatus, TranscriptItem},
    repository::{RecentRepository, Worktree},
    session::EditorPreviewMode,
};
use gpui::{
    HeadlessAppContext, Modifiers, PlatformAtlas, PlatformHeadlessRenderer, PlatformInput, Scene,
    ScrollDelta, ScrollEvent, ScrollSource, TouchPhase,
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

    fn measure_scroll(
        &mut self,
        label: &str,
        frames: usize,
        mut pos_and_delta: impl FnMut(usize) -> (Point<Pixels>, f32),
    ) -> Result<()> {
        let mut cpu = Vec::with_capacity(frames);
        let mut total = Vec::with_capacity(frames);
        for frame in 0..frames {
            self.app.advance_clock(Duration::from_millis(17));
            let (position, distance) = pos_and_delta(frame);
            let start = Instant::now();
            self.app.update_window(self.handle, |_, window, cx| {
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
                window.simulate_next_frame(cx);
            })?;
            let cpu_ms = start.elapsed().as_secs_f64() * 1000.;
            if self.gpu {
                self.app.update_window(self.handle, |_, window, _| {
                    window.render_to_image().unwrap();
                })?;
            }
            cpu.push(cpu_ms);
            total.push(cpu_ms + self.submit_ms.get());
            self.app.run_until_parked();
        }
        let max_cpu = cpu.iter().copied().fold(0.0_f64, f64::max);
        let p50_cpu = percentile(&mut cpu, 0.50);
        let p95_cpu = percentile(&mut cpu, 0.95);
        let p95_total = percentile(&mut total, 0.95);
        eprintln!(
            "BENCH {label}: cpu_p50_ms={p50_cpu:.2} cpu_p95_ms={p95_cpu:.2} cpu_max_ms={max_cpu:.2} cpu_submit_p95_ms={p95_total:.2}"
        );
        Ok(())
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
