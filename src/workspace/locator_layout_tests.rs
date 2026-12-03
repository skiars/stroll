use std::{path::Path, sync::Arc, time::Duration};

use anyhow::Result;
use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    Point, TestAppContext, TestDispatcher, VisualTestContext, point, px, size,
};
use gpui_component::Root;
use rust_i18n::t;

use super::{
    LocatorLayout, SEARCH_STATUS_DELAY, SEARCH_STATUS_MIN_VISIBLE, Workspace, WorkspaceView,
};
use crate::{
    config::ConfigFile,
    repository::{Repository, Store},
};

fn redraw(visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn bounds(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    visual.debug_bounds(selector).unwrap()
}

fn drag(visual: &mut VisualTestContext, start: Point<Pixels>, delta: Point<Pixels>) {
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for fraction in [0.5, 1.] {
        visual.simulate_mouse_move(
            start + delta * fraction,
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        redraw(visual);
    }
}

fn double_click(visual: &mut VisualTestContext, position: Point<Pixels>) {
    visual.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        click_count: 2,
        ..Default::default()
    });
    visual.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        click_count: 2,
        ..Default::default()
    });
    redraw(visual);
}

fn workspace_window(
    cx: &mut TestAppContext,
    store: Arc<Store>,
    config: ConfigFile,
    repository: Arc<Repository>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let entity = cx.new(|cx| {
            let mut workspace =
                Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            workspace.repository = Some(repository);
            workspace
        });
        workspace = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    (workspace.unwrap(), visual)
}

fn test_app() -> TestAppContext {
    let cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    cx
}

fn test_repository(temp: &Path) -> Result<Arc<Repository>> {
    let repo = temp.join("repo");
    std::fs::create_dir(&repo)?;
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()?
            .success()
    );
    Ok(Arc::new(Repository::open(&repo)?))
}

#[test]
fn locator_layout_drag_persists_and_fits_smaller_windows() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    let state = temp.path().join("state");
    let store = Arc::new(Store::new(state.clone())?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let (workspace, visual) =
        workspace_window(cx, store.clone(), config.clone(), repository.clone());
    visual.simulate_resize(size(px(800.), px(600.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_locator(window, cx))
    });
    redraw(visual);
    let initial = bounds(visual, "locator-panel");
    assert_eq!(initial.size, size(px(640.), px(372.)));
    assert_eq!(initial.origin.x, px(80.));

    let grip = bounds(visual, "locator-divider").center();
    let delta = point(px(32.), px(0.));
    drag(visual, grip, delta);
    assert!((bounds(visual, "locator-divider").center().x - grip.x - delta.x).abs() <= px(1.));
    assert_eq!(store.locator_layout()?, LocatorLayout::default());
    visual.simulate_mouse_up(grip + delta, MouseButton::Left, Modifiers::none());
    let split = store.locator_layout()?.split.unwrap();
    assert!((split - 0.48).abs() < 0.002);

    let corner = bounds(visual, "locator-resize-corner");
    assert_eq!(corner.size, size(px(18.), px(18.)));
    assert_eq!(corner.right(), initial.right() - px(1.));
    assert_eq!(corner.bottom(), initial.bottom() - px(1.));
    let corner = corner.center();
    let delta = point(px(48.), px(38.));
    drag(visual, corner, delta);
    assert_eq!(
        bounds(visual, "locator-panel").size,
        size(px(688.), px(410.))
    );
    assert_eq!(store.locator_layout()?.size, None);
    visual.simulate_mouse_up(corner + delta, MouseButton::Left, Modifiers::none());
    let saved = LocatorLayout {
        size: Some((688., 410.)),
        split: Some(split),
    };
    assert_eq!(store.locator_layout()?, saved);

    visual.simulate_resize(size(px(640.), px(500.)));
    redraw(visual);
    let fitted = bounds(visual, "locator-panel");
    assert_eq!(fitted.size.width, px(616.));
    assert!(fitted.bottom() <= px(488.));
    assert!(visual.debug_bounds("locator-divider").is_none());
    assert_eq!(store.locator_layout()?, saved);
    visual.simulate_resize(size(px(800.), px(600.)));
    redraw(visual);
    assert_eq!(
        bounds(visual, "locator-panel").size,
        size(px(688.), px(410.))
    );
    assert!(visual.debug_bounds("locator-divider").is_some());

    let reopened = Arc::new(Store::new(state)?);
    let (workspace, visual) = workspace_window(cx, reopened, config, repository);
    visual.simulate_resize(size(px(1180.), px(780.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_text_locator(window, cx))
    });
    redraw(visual);
    let panel = bounds(visual, "locator-panel");
    assert_eq!(panel.size, size(px(688.), px(410.)));
    let grip = bounds(visual, "locator-divider").center();
    assert!((grip.x - panel.left() - panel.size.width * split).abs() <= px(2.));

    double_click(visual, grip);
    assert_eq!(
        store.locator_layout()?,
        LocatorLayout {
            split: None,
            ..saved
        }
    );
    let corner = bounds(visual, "locator-resize-corner").center();
    double_click(visual, corner);
    assert_eq!(
        bounds(visual, "locator-panel").size,
        size(px(800.), px(480.))
    );
    assert_eq!(store.locator_layout()?, LocatorLayout::default());
    Ok(())
}

#[test]
fn locator_text_search_places_options_in_the_field_and_help_in_the_footer() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        test_repository(temp.path())?,
    );
    visual.simulate_resize(size(px(1050.), px(650.)));
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.open_text_locator(window, cx)));
    redraw(visual);
    let field = bounds(visual, "locator-query");
    let mut trailing = field.center().x;
    for selector in ["find-case", "find-whole-word", "find-regex"] {
        let option = bounds(visual, selector);
        assert!(field.contains(&option.center()));
        assert!(option.left() >= trailing);
        trailing = option.right();
    }
    let footer = bounds(visual, "locator-footer");
    let status = bounds(visual, "locator-status");
    let help = bounds(visual, "locator-help");
    assert!(footer.contains(&status.center()) && footer.contains(&help.center()));
    assert!(status.right() < help.left());
    visual.update(|window, cx| {
        workspace
            .read(cx)
            .locator
            .inputs()
            .help_focus
            .clone()
            .focus(window, cx);
    });
    redraw(visual);
    let help_popup = bounds(visual, "locator-keyboard-help");
    assert!(help_popup.bottom() <= footer.top());

    visual.simulate_resize(size(px(475.), px(650.)));
    redraw(visual);
    let field = bounds(visual, "locator-query");
    let trigger = bounds(visual, "find-options-trigger");
    assert!(field.contains(&trigger.center()));
    assert!(visual.debug_bounds("find-case").is_none());
    visual.simulate_click(trigger.center(), Modifiers::none());
    redraw(visual);
    assert!(visual.debug_bounds("locator-keyboard-help").is_none());
    let regex = bounds(visual, "find-regex");
    visual.simulate_click(regex.center(), Modifiers::none());
    redraw(visual);
    visual.update(|_, cx| assert!(workspace.read(cx).locator_tab().query.regex));
    visual.simulate_keystrokes("escape");
    redraw(visual);
    assert!(visual.debug_bounds("find-options-actions").is_none());
    assert!(visual.debug_bounds("locator-panel").is_some());
    Ok(())
}

#[test]
fn locator_status_waits_and_holds_across_batches_and_restarts() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        test_repository(temp.path())?,
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_text_locator(window, cx);
            this.locator_tab_mut().query.query = "test".into();
            this.locator.busy = true;
            this.locator_search_started(cx);
        });
    });
    let status = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| workspace.read(cx).locator_status_text())
    };
    let executor = visual.executor();
    let advance = |duration| {
        executor.advance_clock(duration);
        while executor.tick() {}
    };
    let step = Duration::from_millis(1);
    advance(SEARCH_STATUS_DELAY - step);
    assert_eq!(status(visual), "");
    advance(step);
    assert_eq!(status(visual), t!("locator.searching"));

    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.locator.busy = false;
            this.locator.streaming = true;
            this.locator_set_items(vec![super::Entry::file("first.txt".into())]);
            this.notify_locator(cx);
        });
    });
    assert_eq!(status(visual), t!("locator.searching"));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.locator.streaming = false;
            this.notify_locator(cx);
            this.locator.busy = true;
            this.locator.status.started = None;
            this.notify_locator(cx);
        });
    });
    advance(SEARCH_STATUS_MIN_VISIBLE - step);
    assert_eq!(status(visual), t!("locator.searching"));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.locator.busy = false;
            this.notify_locator(cx);
        });
    });
    assert_eq!(status(visual), t!("locator.searching"));
    advance(step);
    assert_eq!(status(visual), t!("locator.matches_one"));
    Ok(())
}
