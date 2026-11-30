use std::sync::Arc;

use anyhow::Result;
use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    Point, TestAppContext, TestDispatcher, VisualTestContext, point, px, size,
};
use gpui_component::Root;

use super::{LocatorLayout, Workspace, WorkspaceView};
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

#[test]
fn locator_layout_drag_persists_and_fits_smaller_windows() -> Result<()> {
    let cx = &mut TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo)?;
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()?
            .success()
    );
    let repository = Arc::new(Repository::open(&repo)?);
    let state = temp.path().join("state");
    let store = Arc::new(Store::new(state.clone())?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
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
