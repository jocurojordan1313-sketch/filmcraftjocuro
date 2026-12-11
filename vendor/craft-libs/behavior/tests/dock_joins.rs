//! Floating windows joined side by side into one frame.

use craft_behavior::Axis;
use craft_behavior::dock::{Action, Column, DockEdge, DockError, DockPlacement, DockSide, Floating, Group, Layout, Node, SplitSize, Target};
use emath::{Rect, pos2, vec2};

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

fn frame() -> Rect {
    rect(100.0, 100.0, 300.0, 400.0)
}

/// Frame tabs [1]; an end dock with a column of [2] 200 points wide; a floating window 101 of [6].
fn layout() -> Layout<u32> {
    let dock = Node::dock(DockEdge::End, vec![Column::new(vec![Group::new(vec![2], 0)]).with_width(200.0)]);
    let root = Node::split(Axis::X, SplitSize::FixedSecond(300.0), Node::tabs(vec![1], 0), dock);
    Layout::new(Some(root), vec![Floating::single(101, vec![6], 0, frame())])
}

fn window_of(layout: &Layout<u32>, panel: u32) -> usize {
    layout.floating.iter().position(|window| window.contains(&panel)).unwrap()
}

/// The panels of each column of the frame that shows `panel`, in reading order.
fn row(layout: &Layout<u32>, panel: u32) -> Vec<Vec<u32>> {
    let first = layout.frame_of(window_of(layout, panel)).unwrap();
    layout.joined_row(first).into_iter().map(|at| layout.floating[at].panels().copied().collect()).collect()
}

fn frame_rect(layout: &Layout<u32>, panel: u32) -> Rect {
    layout.floating[layout.frame_of(window_of(layout, panel)).unwrap()].rect
}

#[test]
fn a_drop_on_a_floating_windows_side_joins_a_column_only_when_asked() {
    let layout = layout();
    for side in [DockSide::Start, DockSide::End] {
        assert_eq!(DockPlacement::for_zone(&layout, &6, side), Err(DockError::InvalidPlacement), "{side:?}");
    }
    assert_eq!(DockPlacement::for_zone_joining(&layout, &6, DockSide::End, true), Ok(DockPlacement::join(true)));
    assert_eq!(DockPlacement::for_zone_joining(&layout, &6, DockSide::Start, true), Ok(DockPlacement::join(false)));
    // Only a floating anchor joins: a docked one keeps its own placements.
    assert_eq!(DockPlacement::for_zone_joining(&layout, &2, DockSide::End, true), DockPlacement::for_zone(&layout, &2, DockSide::End));
    let mut docked = layout.clone();
    assert_eq!(docked.apply(Action::move_group(6, Target::at(2, DockPlacement::join(true)))), Err(DockError::InvalidPlacement));
}

#[test]
fn a_column_joined_after_widens_the_frame_and_leaving_narrows_it_again() {
    let mut layout = layout();
    let before = frame_rect(&layout, 6);
    layout.apply(Action::move_group(2, Target::at(6, DockPlacement::join(true)))).unwrap();
    assert_eq!(row(&layout, 6), vec![vec![6], vec![2]]);
    let widened = frame_rect(&layout, 6);
    assert_eq!(widened.min, before.min, "the frame keeps its place");
    assert!(widened.width() > before.width(), "the frame widens by the joined column");
    assert_eq!(layout.floating[layout.frame_of(window_of(&layout, 2)).unwrap()].id, 101, "the frame keeps its window");
    let cells = layout.row_cells(layout.frame_of(window_of(&layout, 6)).unwrap(), widened, false);
    assert!(cells[0].1.right() <= cells[1].1.left() + 0.01, "the joined column shows after the first one");

    layout.apply(Action::move_group(2, Target::new_dock(DockEdge::End))).unwrap();
    assert_eq!(row(&layout, 6), vec![vec![6]]);
    assert!((frame_rect(&layout, 6).width() - before.width()).abs() < 0.01, "the frame narrows back by the column");
}

#[test]
fn a_column_joined_before_the_first_takes_its_place_and_the_frame_keeps_its_window() {
    let mut layout = layout();
    layout.apply(Action::move_group(2, Target::at(6, DockPlacement::join(false)))).unwrap();
    assert_eq!(row(&layout, 6), vec![vec![2], vec![6]]);
    assert_eq!(layout.floating[window_of(&layout, 2)].id, 101, "the frame's window, and its OS window, stay");
}

#[test]
fn when_the_first_column_leaves_the_next_takes_over_the_frame() {
    let mut layout = layout();
    layout.apply(Action::move_panel(1, Target::at(6, DockPlacement::join(true)))).unwrap();
    layout.apply(Action::move_panel(2, Target::at(1, DockPlacement::join(true)))).unwrap();
    assert_eq!(row(&layout, 6), vec![vec![6], vec![1], vec![2]]);
    let joined = frame_rect(&layout, 6);
    layout.apply(Action::close(6)).unwrap();
    assert_eq!(row(&layout, 1), vec![vec![1], vec![2]]);
    let taken = frame_rect(&layout, 1);
    assert!(taken.width() < joined.width(), "the frame narrows by the first column");
    assert_eq!(taken.right(), joined.right(), "the columns that stay keep their place");
}

#[test]
fn joined_windows_save_and_load_and_a_bad_link_loads_as_a_window_of_its_own() {
    let mut layout = layout();
    layout.apply(Action::move_group(2, Target::at(6, DockPlacement::join(true)))).unwrap();
    let saved = serde_json::to_string(&layout).unwrap();
    let back: Layout<u32> = serde_json::from_str(&saved).unwrap();
    assert_eq!(back, layout, "the link is saved");

    // A file from before joined windows has no link, and every window keeps its own frame.
    let older = r#"{"root": null, "floating": [{"id": 5, "panels": [6], "active": 0, "rect": [100.0, 100.0, 300.0, 400.0]}]}"#;
    let older: Layout<u32> = serde_json::from_str(older).unwrap();
    assert_eq!(older.floating[0].joined, None);

    // A link to no window, a loop and a link that does not parse load as windows of their own.
    let bad = r#"{"root": null, "floating": [
        {"id": 1, "column": {"groups": [{"panels": [1], "active": 0}]}, "rect": [0.0, 0.0, 100.0, 100.0], "joined": 9},
        {"id": 2, "column": {"groups": [{"panels": [2], "active": 0}]}, "rect": [0.0, 0.0, 100.0, 100.0], "joined": 3},
        {"id": 3, "column": {"groups": [{"panels": [3], "active": 0}]}, "rect": [0.0, 0.0, 100.0, 100.0], "joined": 2},
        {"id": 4, "column": {"groups": [{"panels": [4], "active": 0}]}, "rect": [0.0, 0.0, 100.0, 100.0], "joined": "x"}
    ]}"#;
    let mut bad: Layout<u32> = serde_json::from_str(bad).unwrap();
    assert!(bad.validate().is_ok());
    assert_eq!(bad.floating[0].joined, None, "a link to no window");
    assert_eq!(bad.floating[3].joined, None, "a link that does not parse");
    let frames = (0..bad.floating.len()).filter(|at| !bad.joined_row(*at).is_empty()).count();
    assert!(frames >= 3, "the loop is broken into a row with a frame");
    assert!(bad.apply(Action::move_floating(2, rect(10.0, 10.0, 200.0, 200.0))).is_ok());
}
