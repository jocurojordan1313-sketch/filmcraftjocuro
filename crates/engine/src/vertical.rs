//! Vertical multi-camera framing: widescreen cameras cut into a vertical (9:16) or any other
//! shape of sequence, each camera framed on its own subject, and stacked two-camera shots.
//!
//! | Id | |
//! |---|---|
//! | `multicam.setFraming` | store where a camera is framed (centre `x`, `y` from 0 to 1, `zoom` from 1) and reframe the active sequence's clips |
//! | `multicam.reframe` | apply the framing again: each multi-camera clip's Motion follows its camera's framing and its slot |
//! | `multicam.stack` | stacked two-camera shot: the clip at the playhead shows one camera in the bottom half, a copy on a free track above shows another in the top half |
//! | `multicam.unstack` | back to one camera on the whole frame |
//!
//! A camera's framing ([`Framing`]) is stored on the multi-camera source, so every clip of that
//! camera, in any sequence, frames the same way. Switching angles (keys 1–9, live switching, Cut to
//! Camera) reframes the clips it changes. A clip whose Position or Scale is keyframed is left alone,
//! so hand-made moves are never overwritten. Without framing, a clip on the whole frame keeps its
//! own Motion, as before.

use filmcraft_geom::Vec2;
use filmcraft_project::effect::find_effect;
use filmcraft_project::social::SocialPlatform;
use filmcraft_project::{
    ClipId, EffectInstance, FrameSlot, Framing, Param, ParamValue, Project, Sequence, Track, TrackId, TrackItem, TrackKind, par_ratio, sane_par,
};
use std::collections::HashMap;

use filmcraft_project::ItemId;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, bool_p, clip_p, f64_p, has_seq, item_p, str_p, time_p, u64_p};
use crate::multicam::{angle_p, multicam_clip_at};
use crate::{EngineError, Result, Session};

pub fn commands() -> Vec<CommandSpec> {
    let spec =
        |id, label, params, run| CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: has_seq, run, journal: true, named: NamedKeys::NONE };
    let menu = |id, label, params, run| CommandSpec { menu: &["Clip", "Multi-Camera"], ..spec(id, label, params, run) };
    vec![
        spec(
            "multicam.setFraming",
            "Set Camera Framing",
            r#"{"camera":1..16 (shown order)|"angle":0-based,"x":0..1?,"y":0..1?,"zoom":1..10?,"clear":bool?,"sequence":id?}"#,
            set_framing,
        ),
        menu("multicam.reframe", "Reframe Multi-Camera Clips", r#"{"clips":[id]?}"#, reframe_cmd),
        spec(
            "multicam.stack",
            "Stack Two Cameras",
            r#"{"topCamera":1..16|"topAngle":0-based?,"bottomCamera":1..16|"bottomAngle":0-based?,"clip":id?,"time":ticks?}"#,
            stack,
        ),
        menu("multicam.unstack", "Unstack Cameras", r#"{"keep":"top|bottom"?,"clip":id?,"time":ticks?}"#, unstack),
    ]
}

// ---------------------------------------------------------------- placement math

/// Where a clip lands: Motion's Position (sequence pixels) and Scale (a factor), and for a stacked
/// clip the share of its picture cut off at the top and bottom so it stays in its half.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    pub position: (f64, f64),
    pub scale: f64,
    pub crop: Option<(f64, f64)>,
}

/// The part of the frame a slot fills: centre and size, in sequence pixels.
fn window(slot: FrameSlot, fw: f64, fh: f64) -> (f64, f64, f64, f64) {
    match slot {
        FrameSlot::Full => (fw / 2.0, fh / 2.0, fw, fh),
        FrameSlot::Top => (fw / 2.0, fh / 4.0, fw, fh / 2.0),
        FrameSlot::Bottom => (fw / 2.0, fh * 0.75, fw, fh / 2.0),
    }
}

/// Place a `src`-sized picture (its Motion anchor at `anchor`, source pixels) so that it fills
/// `slot` of a `frame`-sized sequence, centred on the framing's point and zoomed by its zoom. The
/// window never leaves the picture: a point near an edge is moved in until the picture fills it.
/// `par` is the source's pixel aspect over the sequence's (1 for square pixels on both).
pub(crate) fn placement(src: (f64, f64), anchor: (f64, f64), frame: (f64, f64), par: f64, slot: FrameSlot, framing: Framing) -> Option<Placement> {
    let ((w, h), (fw, fh)) = (src, frame);
    if ![w, h, fw, fh, par].iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    let f = framing.sanitized();
    let (cx, cy, ww, wh) = window(slot, fw, fh);
    // sequence pixels per source pixel: `s * par` across, `s` down
    let s = (ww / (w * par)).max(wh / h) * f.zoom;
    let (hw, hh) = (ww / (2.0 * s * par), wh / (2.0 * s));
    let px = (f.x * w).clamp(hw.min(w / 2.0), (w - hw).max(w / 2.0));
    let py = (f.y * h).clamp(hh.min(h / 2.0), (h - hh).max(h / 2.0));
    let (ax, ay) = (if anchor.0.is_finite() { anchor.0 } else { w / 2.0 }, if anchor.1.is_finite() { anchor.1 } else { h / 2.0 });
    let position = (cx + (ax - px) * s * par, cy + (ay - py) * s);
    let crop = (!slot.is_full()).then(|| (((py - hh) / h).clamp(0.0, 1.0), ((h - (py + hh)) / h).clamp(0.0, 1.0)));
    Some(Placement { position, scale: s, crop })
}

// ---------------------------------------------------------------- applying it to clips

/// What [`reframe`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reframed {
    /// Clips whose Motion now follows their camera's framing.
    pub framed: usize,
    /// Clips left alone because their Position or Scale is keyframed.
    pub animated: usize,
}

/// Reframe the enabled multi-camera video clips of `seq` (only those in `only`, when given): a
/// clip in a stacked slot, or of a camera with framing, gets the Motion (and, stacked, the Crop)
/// that places it. With `force`, a clip on the whole frame of a camera without framing is placed
/// with the default framing (centred, filling the frame) instead of being left alone.
pub(crate) fn reframe(project: &Project, seq: &mut Sequence, only: Option<&[ClipId]>, force: bool) -> Reframed {
    let frame = (seq.settings.width as f64, seq.settings.height as f64);
    let seq_par = sane_par(seq.settings.par);
    let safe = seq.safe_area;
    let mut out = Reframed::default();
    // camera paths, worked out once per camera
    let mut paths: HashMap<(ItemId, u32), Vec<(f64, f64, f64)>> = HashMap::new();
    for tr in seq.video_tracks.iter_mut().filter(|t| !t.locked) {
        for it in tr.items.iter_mut() {
            if only.is_some_and(|o| !o.contains(&it.id)) {
                continue;
            }
            let Some(sel) = it.multicam.filter(|m| m.enabled) else { continue };
            let Some(nested) = project.sequence(it.item) else { continue };
            let cam = nested.multicam.as_ref().and_then(|mc| mc.cameras.get(sel.angle as usize));
            let framing = cam.and_then(|c| c.framing);
            let faces = cam.and_then(|c| c.faces.as_ref()).filter(|f| f.found_any());
            if framing.is_none() && faces.is_none() && sel.slot.is_full() && !force {
                continue;
            }
            let src = (nested.settings.width as f64, nested.settings.height as f64);
            let par = par_ratio(sane_par(nested.settings.par)) / par_ratio(seq_par);
            let path = faces.map(|f| paths.entry((it.item, sel.angle)).or_insert_with(|| crate::facetrack::camera_path(f)).clone());
            match place_clip(it, src, frame, par, sel.slot, framing.unwrap_or_default(), path.as_deref(), safe) {
                Some(true) => out.framed += 1,
                Some(false) => out.animated += 1,
                None => {}
            }
        }
    }
    out
}

fn is_animated(it: &TrackItem, effect: &str, params: &[&str]) -> bool {
    it.effect(effect).is_some_and(|e| params.iter().any(|p| e.param(p).is_some_and(Param::is_animated)))
}

/// Set one clip's Motion (and Crop) for its slot. Some(false): keyframed, left alone; None: the
/// sizes are unusable. With a face path (its camera follows a face), Position is keyframed along
/// the path: the clip's keyframes are the camera's to set, so earlier ones are replaced.
fn place_clip(
    it: &mut TrackItem,
    src: (f64, f64),
    frame: (f64, f64),
    par: f64,
    slot: FrameSlot,
    framing: Framing,
    path: Option<&[(f64, f64, f64)]>,
    safe: Option<SocialPlatform>,
) -> Option<bool> {
    let path = path.filter(|p| !p.is_empty());
    if path.is_none()
        && (is_animated(it, "motion", &["position", "scale", "scale_width", "anchor"]) || (!slot.is_full() && is_animated(it, "crop", &["top", "bottom"])))
    {
        return Some(false);
    }
    let anchor = it.effect("motion").map(|m| m.vec2_at("anchor", filmcraft_time::Tick(0))).map_or((f64::NAN, f64::NAN), |a| (a.x, a.y));
    // a face path that starts somewhere sets where the static parts (scale, crop) are worked out
    let aimed = |x: f64, y: f64| {
        let (ax, ay) = aim(src, frame, par, slot, framing.zoom, (x, y), safe);
        Framing { x: ax, y: if slot.is_full() { ay } else { framing.y }, ..framing }
    };
    let framing = match path.and_then(|p| p.first()) {
        Some(&(_, x, y)) => aimed(x, y),
        None => framing,
    };
    let pl = placement(src, anchor, frame, par, slot, framing)?;
    if it.effect("motion").is_none() {
        let m = find_effect("motion")?.instance();
        it.effects.insert(0, m);
    }
    let m = it.effect_mut("motion")?;
    m.enabled = true;
    let set = |m: &mut EffectInstance, k: &str, v: ParamValue| {
        m.params.insert(k.to_string(), Param::new(v));
    };
    set(m, "position", ParamValue::Vec2(Vec2::new(pl.position.0, pl.position.1)));
    if let Some(path) = path {
        // stacked halves keep their height (their crop is worked out for it); the whole frame
        // follows the face both ways
        let keys = crate::facetrack::clip_points(it, path);
        let m = it.effect_mut("motion")?;
        let pos = m.params.get_mut("position")?;
        for (t, x, y) in keys {
            if let Some(p) = placement(src, anchor, frame, par, slot, aimed(x, y)) {
                pos.put_keyframe(t, ParamValue::Vec2(Vec2::new(p.position.0, p.position.1)));
            }
        }
    }
    let m = it.effect_mut("motion")?;
    set(m, "scale", ParamValue::Float(pl.scale * 100.0));
    set(m, "scale_width", ParamValue::Float(pl.scale * 100.0));
    set(m, "uniform_scale", ParamValue::Bool(true));
    it.scale_to_frame = false;
    if let Some((top, bottom)) = pl.crop {
        if it.effect("crop").is_none() {
            it.effects.push(find_effect("crop")?.instance());
        }
        let c = it.effect_mut("crop")?;
        c.enabled = true;
        set(c, "top", ParamValue::Float(top * 100.0));
        set(c, "bottom", ParamValue::Float(bottom * 100.0));
    }
    Some(true)
}

/// The framing point (the picture point the window is centred on) that puts a face whose centre
/// is at (`x`, `y`) (fractions of the picture) where `safe` wants it in the window: a little above
/// the middle, and with a platform, inside the area its interface leaves clear
/// ([`SocialPlatform::face_aim`]). A stacked half only moves across.
fn aim(src: (f64, f64), frame: (f64, f64), par: f64, slot: FrameSlot, zoom: f64, (x, y): (f64, f64), safe: Option<SocialPlatform>) -> (f64, f64) {
    let ((w, h), (fw, fh)) = (src, frame);
    let (_, _, ww, wh) = window(slot, fw, fh);
    if ![w, h, ww, wh, par].iter().all(|v| v.is_finite() && *v > 0.0) {
        return (x, y);
    }
    let s = (ww / (w * par)).max(wh / h) * Framing { x: 0.5, y: 0.5, zoom }.sanitized().zoom;
    // the window's size as a fraction of the picture
    let (window_w, window_h) = ((ww / (s * par) / w).min(1.0), (wh / s / h).min(1.0));
    let (ax, ay) = SocialPlatform::face_aim(safe);
    let x = (x - (ax - 0.5) * window_w).clamp(0.0, 1.0);
    if !slot.is_full() {
        return (x, y);
    }
    (x, (y - (ay - 0.5) * window_h).clamp(0.0, 1.0))
}

/// Keyframe an ordinary clip's Motion so it fills the frame (times `zoom`) around a face path
/// (in the clip's media time): Position follows the path; Scale stays. The keyframes it made, 0
/// when the path is empty (the clip is then left as it was).
pub(crate) fn follow(
    it: &mut TrackItem,
    src: (f64, f64),
    frame: (f64, f64),
    par: f64,
    zoom: f64,
    path: &[(f64, f64, f64)],
    safe: Option<SocialPlatform>,
) -> usize {
    if path.is_empty() {
        return 0;
    }
    unfollow(it);
    if let Some(m) = it.effect_mut("motion") {
        for k in ["position", "scale", "scale_width", "anchor"] {
            if let Some(p) = m.params.get_mut(k) {
                p.keyframes.clear();
            }
        }
    }
    let framing = Framing { x: 0.5, y: 0.5, zoom }.sanitized();
    match place_clip(it, src, frame, par, FrameSlot::Full, framing, Some(path), safe) {
        Some(true) => it.effect("motion").and_then(|m| m.param("position")).map_or(0, |p| p.keyframes.len()),
        _ => 0,
    }
}

/// Take face-following keyframes off a clip's Position, keeping the value at its start.
pub(crate) fn unfollow(it: &mut TrackItem) {
    if let Some(p) = it.effect_mut("motion").and_then(|m| m.params.get_mut("position"))
        && p.is_animated()
    {
        p.value = p.value_at(filmcraft_time::Tick(0));
        p.keyframes.clear();
    }
}

/// Take a stacked clip's half-frame Crop off: the Top and Bottom it was given go back to 0, and a
/// Crop left doing nothing at all is removed.
fn drop_stack_crop(it: &mut TrackItem) {
    let Some(c) = it.effect_mut("crop") else { return };
    for k in ["top", "bottom"] {
        c.params.insert(k.to_string(), Param::new(ParamValue::Float(0.0)));
    }
    let idle = c.params.iter().all(|(k, p)| match &p.value {
        ParamValue::Float(v) => !p.is_animated() && (*v == 0.0 || !matches!(k.as_str(), "left" | "top" | "right" | "bottom" | "feather")),
        _ => !p.is_animated(),
    }) && c.masks.is_empty();
    if idle {
        it.effects.retain(|e| e.effect != "crop");
    }
}

fn report(r: Reframed) -> Value {
    json!({"reframed": r.framed, "skippedKeyframed": r.animated})
}

// ---------------------------------------------------------------- commands

fn framing_json(f: Option<Framing>) -> Value {
    f.map_or(Value::Null, |f| json!({"x": f.x, "y": f.y, "zoom": f.zoom}))
}

fn unit_p(p: &Value, k: &str, lo: f64, hi: f64, cmd: &str) -> Result<Option<f64>> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => match f64_p(p, k) {
            Some(v) if v.is_finite() && (lo..=hi).contains(&v) => Ok(Some(v)),
            _ => Err(bad(cmd, format!("`{k}` must be a number from {lo} to {hi}"))),
        },
    }
}

fn set_framing(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "multicam.setFraming";
    let source = match item_p(p, "sequence") {
        Some(i) => i,
        None => multicam_clip_at(s, s.playhead()).map(|c| c.1.item).ok_or_else(|| bad(cmd, "need `sequence` (or a multi-camera clip at the playhead)"))?,
    };
    let q = s.project.sequence(source).ok_or_else(|| bad(cmd, "no such sequence"))?;
    if q.multicam.is_none() {
        return Err(bad(cmd, "not a multi-camera source sequence"));
    }
    let angle = angle_p(s, p, source, cmd)? as usize;
    let (x, y, zoom) = (unit_p(p, "x", 0.0, 1.0, cmd)?, unit_p(p, "y", 0.0, 1.0, cmd)?, unit_p(p, "zoom", 1.0, Framing::MAX_ZOOM, cmd)?);
    let clear = bool_p(p, "clear").unwrap_or(false);
    let active = s.state.active_sequence;
    let (framing, r) = s.edit("Set Camera Framing", |pr, _| {
        let cam = pr
            .sequence_mut(source)
            .and_then(|q| q.multicam.as_mut())
            .and_then(|mc| mc.cameras.get_mut(angle))
            .ok_or_else(|| bad(cmd, format!("no angle {angle}")))?;
        if cam.video_track.is_none() {
            return Err(bad(cmd, "that camera has no picture"));
        }
        cam.framing = if clear {
            None
        } else {
            let f = cam.framing.unwrap_or_default();
            Some(Framing { x: x.unwrap_or(f.x), y: y.unwrap_or(f.y), zoom: zoom.unwrap_or(f.zoom) }.sanitized())
        };
        let framing = cam.framing;
        let mut r = Reframed::default();
        if let Some(seq_id) = active.filter(|id| *id != source) {
            let snap = pr.clone();
            if let Some(seq) = pr.sequence_mut(seq_id) {
                r = reframe(&snap, seq, None, false);
            }
        }
        Ok((framing, r))
    })?;
    let mut v = report(r);
    v["angle"] = json!(angle);
    v["framing"] = framing_json(framing);
    Ok(v)
}

fn reframe_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let only: Option<Vec<ClipId>> = p.get("clips").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect());
    let project = s.project.clone();
    let r = s.edit_sequence("Reframe Multi-Camera Clips", |seq, _, _| Ok(reframe(&project, seq, only.as_deref(), false)))?;
    Ok(report(r))
}

/// The multi-camera video clip `clip`, or the one at `time` (the playhead): (track index, clip).
fn target_clip(s: &Session, p: &Value, cmd: &str) -> Result<(usize, TrackItem)> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let found = match clip_p(p, "clip") {
        Some(id) => q.video_tracks.iter().enumerate().find_map(|(i, t)| t.item(id).map(|it| (i, it.clone()))),
        None => {
            let t = time_p(s, p, "").unwrap_or(s.playhead());
            multicam_clip_at(s, t).and_then(|(tid, it)| q.video_tracks.iter().position(|t| t.id == tid).map(|i| (i, it)))
        }
    };
    let (i, it) = found.ok_or_else(|| bad(cmd, "no multi-camera clip at the playhead"))?;
    if !it.multicam.is_some_and(|m| m.enabled) {
        return Err(bad(cmd, "not an enabled multi-camera clip"));
    }
    Ok((i, it))
}

/// `<which>Camera` (1-based, shown order) or `<which>Angle` (0-based), if either is given.
fn which_angle(s: &Session, p: &Value, which: &str, source: filmcraft_project::ItemId, cmd: &str) -> Result<Option<u32>> {
    let (cam, ang) = (format!("{which}Camera"), format!("{which}Angle"));
    if let Some(a) = u64_p(p, &ang) {
        return angle_p(s, &json!({"angle": a}), source, cmd).map(Some);
    }
    if let Some(n) = u64_p(p, &cam) {
        return angle_p(s, &json!({"camera": n}), source, cmd).map(Some);
    }
    Ok(None)
}

fn stack(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "multicam.stack";
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let (ti, clip) = target_clip(s, p, cmd)?;
    let sel = clip.multicam.unwrap_or_default();
    if !sel.slot.is_full() {
        return Err(bad(cmd, "this clip is already part of a stacked shot (unstack it first)"));
    }
    let shown = s.project.sequence(clip.item).map(|q| q.cameras().shown_angles()).unwrap_or_default();
    let bottom = which_angle(s, p, "bottom", clip.item, cmd)?.unwrap_or(sel.angle);
    let top = match which_angle(s, p, "top", clip.item, cmd)? {
        Some(a) => a,
        None => shown.iter().map(|a| *a as u32).find(|a| *a != bottom).ok_or_else(|| bad(cmd, "the source has only one camera to show"))?,
    };
    let (start, end) = (clip.start, clip.end());
    let (copy_id, new_track) = s.edit("Stack Two Cameras", |pr, st| {
        let copy_id = ClipId(pr.alloc_id());
        let spare_track = TrackId(pr.alloc_id());
        let snap = pr.clone();
        let seq = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let free = |t: &Track| !t.locked && !t.items.iter().any(|i| i.start < end && i.end() > start);
        let above = (ti + 1..seq.video_tracks.len()).find(|k| free(&seq.video_tracks[*k]));
        let (dest, new_track) = match above {
            Some(k) => (k, false),
            None => {
                let n = seq.video_tracks.len();
                seq.video_tracks.push(Track::new(spare_track, TrackKind::Video, format!("Video {}", n + 1)));
                (n, true)
            }
        };
        if let Some(it) = seq.video_tracks[ti].item_mut(clip.id)
            && let Some(m) = &mut it.multicam
        {
            m.angle = bottom;
            m.slot = FrameSlot::Bottom;
        }
        let mut copy = clip.clone();
        copy.id = copy_id;
        copy.link = None;
        copy.multicam = Some(filmcraft_project::MulticamSel { enabled: true, angle: top, slot: FrameSlot::Top });
        let tr = &mut seq.video_tracks[dest];
        tr.items.push(copy);
        tr.sort();
        reframe(&snap, seq, Some(&[clip.id, copy_id]), false);
        seq.check().map_err(EngineError::Other)?;
        st.selection = vec![clip.id, copy_id];
        Ok((copy_id, new_track))
    })?;
    Ok(json!({"bottom": {"clip": clip.id.0, "angle": bottom}, "top": {"clip": copy_id.0, "angle": top}, "newTrack": new_track}))
}

fn unstack(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "multicam.unstack";
    let (_, clip) = target_clip(s, p, cmd)?;
    let slot = clip.multicam.map(|m| m.slot).unwrap_or_default();
    if slot.is_full() {
        return Err(bad(cmd, "this clip is not part of a stacked shot"));
    }
    let keep_top = match str_p(p, "keep") {
        None | Some("bottom") => false,
        Some("top") => true,
        Some(k) => return Err(bad(cmd, format!("unknown `keep` value `{k}` (top, bottom)"))),
    };
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let partner = q
        .video_tracks
        .iter()
        .flat_map(|t| t.items.iter())
        .find(|i| {
            i.id != clip.id
                && i.item == clip.item
                && i.start == clip.start
                && i.duration == clip.duration
                && i.multicam.is_some_and(|m| m.enabled && m.slot != slot && !m.slot.is_full())
        })
        .cloned();
    let (bottom, top) = match slot {
        FrameSlot::Top => (partner.clone(), Some(clip.clone())),
        _ => (Some(clip.clone()), partner.clone()),
    };
    // the bottom clip stays (it is the original, with its links); the top copy goes
    let kept = bottom.clone().or(top.clone()).ok_or_else(|| bad(cmd, "no stacked clip"))?;
    let angle = match (keep_top, &top, &bottom) {
        (true, Some(t), _) | (false, Some(t), None) => t.multicam.map(|m| m.angle).unwrap_or(0),
        (_, _, Some(b)) => b.multicam.map(|m| m.angle).unwrap_or(0),
        _ => 0,
    };
    let removed = top.as_ref().filter(|t| t.id != kept.id).map(|t| t.id);
    let project = s.project.clone();
    s.edit_sequence("Unstack Cameras", |seq, _, st| {
        for tr in seq.video_tracks.iter_mut() {
            if let Some(r) = removed {
                tr.items.retain(|i| i.id != r);
            }
            if let Some(it) = tr.item_mut(kept.id) {
                it.multicam = Some(filmcraft_project::MulticamSel { enabled: true, angle, slot: FrameSlot::Full });
                drop_stack_crop(it);
            }
        }
        reframe(&project, seq, Some(&[kept.id]), true);
        st.selection = vec![kept.id];
        Ok(())
    })?;
    Ok(json!({"clip": kept.id.0, "angle": angle, "removed": removed.map(|c| c.0)}))
}
