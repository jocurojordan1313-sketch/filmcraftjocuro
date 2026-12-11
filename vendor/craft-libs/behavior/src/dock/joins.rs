//! Floating windows joined side by side into one frame ([`Floating::joined`]).
//!
//! A window with no link has a frame of its own. Windows can join it, each after the one it names, so a frame shows
//! a row of columns in reading order: the first window's column, then each joined window's. The first window's
//! `rect` is the whole frame; a joined window's `rect` is the cell its column takes in it, and its width is the
//! column's. The first column takes what the joined ones leave of the frame.
//!
//! Every other rule of a floating window still holds for each window of a row: a group, a column and a window are
//! named by a panel as before. Taking the last group out of a window of a row closes the gap: the frame narrows by
//! that column, and when the first window goes, the next one takes over the frame.

use std::collections::{HashMap, HashSet};

use emath::{Rect, pos2};

use super::{groups::Moving, layout::Layout, node::Floating, policy::DockError};

/// The narrowest share of a frame the first column keeps before every column of the row shares the frame evenly.
const LEAST_FIRST_SHARE: f32 = 0.1;

impl<P> Layout<P> {
    /// The windows that show in the frame of the window at `first`, by index in reading order: `first` itself, then
    /// each window joined after it. Empty when `first` is no index or a joined window, which has no frame of its own.
    pub fn joined_row(&self, first: usize) -> Vec<usize> {
        let Some(window) = self.floating.get(first) else { return Vec::new() };
        if window.joined.is_some() {
            return Vec::new();
        }
        let mut row = vec![first];
        let mut last = window.id;
        while row.len() <= self.floating.len() {
            match self.floating.iter().position(|window| window.joined == Some(last)) {
                Some(next) if !row.contains(&next) => {
                    row.push(next);
                    last = self.floating[next].id;
                }
                _ => break,
            }
        }
        row
    }

    /// The index of the window whose frame shows the window at `index`: the first window of its row.
    pub fn frame_of(&self, index: usize) -> Option<usize> {
        let ids: HashMap<u64, usize> = self.floating.iter().enumerate().map(|(at, window)| (window.id, at)).collect();
        let mut at = index;
        for _ in 0..=self.floating.len() {
            match self.floating.get(at)?.joined {
                None => return Some(at),
                Some(id) => at = *ids.get(&id)?,
            }
        }
        None
    }

    /// The width in points of each column of the frame of `first` ([`Self::joined_row`]), in reading order, when the
    /// frame is `width` points wide: each joined column at its share of the frame by its `rect`, the first column
    /// the rest. When the first column would keep less than a tenth of the frame, every column takes an even share.
    pub fn row_widths(&self, first: usize, width: f32) -> Vec<f32> {
        let row = self.joined_row(first);
        let Some(frame) = self.floating.get(first).map(|window| window.rect.width()) else { return Vec::new() };
        if row.len() < 2 || !(frame.is_finite() && frame > 0.0 && width.is_finite() && width > 0.0) {
            return vec![width.max(0.0); row.len()];
        }
        let joined: Vec<f32> = row[1..].iter().map(|at| self.floating[*at].rect.width()).collect();
        let sum: f32 = joined.iter().sum();
        let even = || vec![width / row.len() as f32; row.len()];
        if !sum.is_finite() || joined.iter().any(|w| !w.is_finite() || *w <= 0.0) || frame - sum < frame * LEAST_FIRST_SHARE {
            return even();
        }
        let scale = width / frame;
        std::iter::once((frame - sum) * scale).chain(joined.iter().map(|w| w * scale)).collect()
    }

    /// The cell of each column of the frame of `first` in `room`, the part of the frame its columns share, by index
    /// in reading order, mirrored when `rtl`.
    pub fn row_cells(&self, first: usize, room: Rect, rtl: bool) -> Vec<(usize, Rect)> {
        let row = self.joined_row(first);
        let widths = self.row_widths(first, room.width());
        let mut x = 0.0;
        row.into_iter()
            .zip(widths)
            .map(|(at, width)| {
                let (from, to) = if rtl { (room.right() - x - width, room.right() - x) } else { (room.left() + x, room.left() + x + width) };
                x += width;
                (at, Rect::from_min_max(pos2(from, room.top()), pos2(to, room.bottom())))
            })
            .collect()
    }

    /// The width of the column of the window at `index`: a joined window's cell, or the first column's share of its
    /// frame.
    pub(super) fn window_column_width(&self, index: usize) -> Option<f32> {
        let window = self.floating.get(index)?;
        if window.joined.is_some() {
            return Some(window.rect.width());
        }
        self.row_widths(index, window.rect.width()).first().copied()
    }

    /// Drops every link that names no other window, a second link to one window, and each loop, so every window is
    /// the first of a row or joined into exactly one; then puts each joined window's `rect` at its cell.
    pub(super) fn repair_joins(&mut self) {
        let ids: HashMap<u64, usize> = self.floating.iter().enumerate().map(|(at, window)| (window.id, at)).collect();
        let mut named = HashSet::new();
        for window in &mut self.floating {
            if let Some(id) = window.joined
                && (id == window.id || !ids.contains_key(&id) || !named.insert(id))
            {
                window.joined = None;
            }
        }
        for start in 0..self.floating.len() {
            let mut at = start;
            let mut steps = 0usize;
            while let Some(id) = self.floating[at].joined {
                steps += 1;
                match ids.get(&id) {
                    Some(next) if steps <= self.floating.len() => at = *next,
                    _ => {
                        self.floating[start].joined = None;
                        break;
                    }
                }
            }
        }
        self.sync_joins();
    }

    /// Puts each joined window's `rect` at its cell of its frame, in reading order, so it keeps its place should it
    /// take over the frame.
    pub(super) fn sync_joins(&mut self) {
        for first in 0..self.floating.len() {
            let frame = self.floating[first].rect;
            for (at, cell) in self.row_cells(first, frame, false).into_iter().skip(1) {
                if cell.width() > 0.0 {
                    self.floating[at].rect = cell;
                }
            }
        }
    }

    /// Removes the window at `index` and closes its gap: the frame of its row narrows by its column, and when it is
    /// the first window, the next one takes over the frame, its OS window record and its edge.
    pub(super) fn remove_window(&mut self, index: usize) -> Option<Floating<P>> {
        if index >= self.floating.len() {
            return None;
        }
        let first = self.frame_of(index);
        let width = self.window_column_width(index);
        let removed = self.floating.remove(index);
        let next = self.floating.iter().position(|window| window.joined == Some(removed.id));
        match (removed.joined, next) {
            // The first window of a row: the next one takes over its frame, without the removed column.
            (None, Some(next)) => {
                let cut = width.unwrap_or(0.0).clamp(0.0, removed.rect.width());
                let rect = Rect::from_min_max(pos2(removed.rect.min.x + cut, removed.rect.min.y), removed.rect.max);
                let taker = &mut self.floating[next];
                taker.joined = None;
                taker.edge = removed.edge;
                if rect.width() > 0.0 {
                    taker.rect = rect;
                }
                taker.native = removed.native.clone().map(|mut native| {
                    native.normal.pos[0] += cut;
                    native.normal.size[0] = (native.normal.size[0] - cut).max(1.0);
                    if let Some(position) = native.position_px.as_mut() {
                        position[0] = position[0].saturating_add((cut * native.scale).round() as i32);
                    }
                    native
                });
            }
            (Some(before), next) => {
                if let Some(next) = next {
                    self.floating[next].joined = Some(before);
                }
                // The frame narrows by the removed column.
                let first = first.map(|first| if first > index { first - 1 } else { first });
                if let (Some(first), Some(width)) = (first, width)
                    && let Some(frame) = self.floating.get_mut(first)
                    && frame.rect.width() - width > 1.0
                {
                    frame.rect.max.x -= width;
                    widen_native(frame, -width);
                }
            }
            (None, None) => {}
        }
        self.sync_joins();
        Some(removed)
    }

    /// Joins the moving column to the row of the window at `anchor`, as a new window beside the anchor's column:
    /// after it in reading order, or before it. The frame widens by the new column, which is as wide as it was where
    /// it came from, or else as the anchor's column. The frame keeps its window, so its OS window stays: a column
    /// joined before the first one takes the first window's place in the frame, and the first column moves into the
    /// new window after it.
    pub(super) fn join_window(&mut self, anchor: usize, moving: Moving<P>, after: bool, id: u64) -> Result<(), DockError> {
        let first = self.frame_of(anchor).ok_or(DockError::MissingTarget)?;
        let anchor_width = self.window_column_width(anchor).ok_or(DockError::MissingTarget)?;
        let width = moving.column.width.filter(|width| width.is_finite() && *width > 0.0).unwrap_or(anchor_width);
        let mut column = moving.into_window_column();
        column.iconic = false;
        let anchor_id = self.floating[anchor].id;
        let frame = self.floating[first].rect;
        let cell = Rect::from_min_max(pos2(frame.max.x, frame.min.y), pos2(frame.max.x + width, frame.max.y));
        if after || self.floating[anchor].joined.is_some() {
            let joined = if after { Some(anchor_id) } else { self.floating[anchor].joined };
            let follower = self.floating.iter().position(|window| window.joined == joined && joined.is_some() && window.id != id);
            let follower = if after { follower } else { Some(anchor) };
            if let Some(follower) = follower {
                self.floating[follower].joined = Some(id);
            }
            self.floating.push(Floating { joined, ..Floating::new(id, column, cell) });
        } else {
            // Before the first column: the new column takes the first window's place, and the first column moves into
            // a new window right after it, at its own width.
            let old = std::mem::replace(&mut self.floating[anchor].column, column);
            let follower = self.floating.iter().position(|window| window.joined == Some(anchor_id));
            if let Some(follower) = follower {
                self.floating[follower].joined = Some(id);
            }
            let moved = Rect::from_min_max(pos2(frame.max.x, frame.min.y), pos2(frame.max.x + anchor_width, frame.max.y));
            self.floating.push(Floating { joined: Some(anchor_id), ..Floating::new(id, old, moved) });
        }
        if let Some(window) = self.floating.get_mut(first) {
            window.rect.max.x += width;
            widen_native(window, width);
        }
        self.sync_joins();
        Ok(())
    }
}

/// Widens the OS window record of `window` by `by` points (narrows it for a negative `by`), so an open OS window
/// takes the frame's new width: an open OS window shows at its record's size.
fn widen_native<P>(window: &mut Floating<P>, by: f32) {
    if let Some(native) = window.native.as_mut()
        && by.is_finite()
    {
        native.normal.size[0] = (native.normal.size[0] + by).max(1.0);
    }
}
