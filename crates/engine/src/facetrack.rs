//! Face-following reframing: find the speaker's face over time and keep it framed, with a calm
//! camera path (small leans are ignored, larger moves become smooth glides).
//!
//! | Id | |
//! |---|---|
//! | `multicam.trackFaces` | find the main face of each camera of a multi-camera source over its whole length; its clips then follow the face whenever they are reframed (every switch, `multicam.reframe`) |
//! | `clip.followFace` | find the main face of ordinary clips and keyframe their Motion so the face stays framed in the sequence (a 9:16 sequence from widescreen footage, for example) |
//! | `sequence.setSafeArea` | set the short-video app a sequence is made for (`platform`: `tiktok`, `reels`, `shorts` or `off`): followed faces are framed again inside the area its interface leaves clear, and the Program monitor shades the rest |
//!
//! Both analyse in a background job (`jobs.list` shows it, `jobs.cancel` stops it; `wait: true`
//! runs it before answering), at `rate` pictures a second (4 by default). The detector is
//! `filmcraft-faces` (UltraFace, run on the CPU; nothing leaves the computer). The face track of a
//! camera is saved with the project ([`FaceTrack`]); the keyframes of a followed clip are ordinary
//! Position keyframes the user can edit afterwards.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use filmcraft_project::social::SocialPlatform;
use filmcraft_project::{ClipId, FaceTrack, ItemId, MediaRef, Sequence, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, bool_p, f64_p, has_seq, item_p};
use crate::multicam::{angle_p, multicam_clip_at};
use crate::{EngineError, Result, Session};

pub fn commands() -> Vec<CommandSpec> {
    let spec =
        |id, label, menu, params, run| CommandSpec { id, label, menu, shortcut: None, params, enabled: has_seq, run, journal: true, named: NamedKeys::NONE };
    vec![
        spec(
            "multicam.trackFaces",
            "Follow Faces",
            &["Clip", "Multi-Camera"],
            r#"{"camera":1..16 (shown order)|"angle":0-based?,"sequence":id?,"clear":bool?,"rate":0.5..15=4,"deadZone":0..0.3?,"smoothing":0..5?,"wait":bool=false}"#,
            track_faces,
        ),
        spec(
            "clip.followFace",
            "Follow Face",
            &["Clip", "Video Options"],
            r#"{"clips":[id]?,"zoom":1..10=1,"rate":0.5..15=4,"deadZone":0..0.3?,"smoothing":0..5?,"wait":bool=false}"#,
            follow_face,
        ),
        spec("sequence.setSafeArea", "Frame for Social App", &[], r#"{"platform":"tiktok|reels|shorts|off","sequence":id?}"#, set_safe_area),
    ]
}

/// Pictures analysed per second unless `rate` says otherwise.
const DEFAULT_RATE: f64 = 4.0;
/// Longest stretch analysed per camera or clip (3 hours at the default rate).
const MAX_SAMPLES: usize = 43_200;

// ---------------------------------------------------------------- paths

/// The camera path of a face track: (time, x, y) per sample, fractions of the picture. Empty when
/// no face was found.
pub(crate) fn camera_path(track: &FaceTrack) -> Vec<(f64, f64, f64)> {
    let mut times = Vec::with_capacity(track.samples.len());
    let mut faces = Vec::with_capacity(track.samples.len());
    for s in &track.samples {
        if !s.iter().all(|v| v.is_finite()) {
            continue;
        }
        if times.last().is_some_and(|t| f64::from(s[0]) <= *t) {
            continue;
        }
        times.push(f64::from(s[0]));
        faces.push((s[3] > 0.0).then(|| (f64::from(s[1]).clamp(0.0, 1.0), f64::from(s[2]).clamp(0.0, 1.0))));
    }
    let settings = filmcraft_faces::track::PathSettings {
        dead_zone: if track.dead_zone.is_finite() { f64::from(track.dead_zone).clamp(0.0, 0.5) } else { 0.03 },
        smoothing: if track.smoothing.is_finite() { f64::from(track.smoothing).clamp(0.0, 10.0) } else { 0.45 },
    };
    filmcraft_faces::track::camera_path(&times, &faces, settings)
}

/// The path's point at `t` (linear between samples, held past the ends).
fn path_at(path: &[(f64, f64, f64)], t: f64) -> Option<(f64, f64)> {
    let first = path.first()?;
    let i = path.partition_point(|p| p.0 <= t);
    Some(match (i.checked_sub(1).and_then(|j| path.get(j)), path.get(i)) {
        (Some(a), Some(b)) if b.0 > a.0 => {
            let f = (t - a.0) / (b.0 - a.0);
            (a.1 + (b.1 - a.1) * f, a.2 + (b.2 - a.2) * f)
        }
        (Some(a), _) => (a.1, a.2),
        (None, _) => (first.1, first.2),
    })
}

/// Where the face is over a clip, as keyframe points: (keyframe time, x, y). The clip
/// shows source time `item.source_time_at` (media time, or the multi-camera source's time), which
/// is what the path is in. Thinned to the points straight ramps need (a 0.2 % tolerance).
pub(crate) fn clip_points(item: &TrackItem, path: &[(f64, f64, f64)]) -> Vec<(Tick, f64, f64)> {
    if path.is_empty() || item.duration.0 <= 0 {
        return Vec::new();
    }
    let dur = item.duration.seconds();
    let step = 0.25;
    let n = ((dur / step).ceil() as usize).clamp(1, MAX_SAMPLES);
    let mut pts = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let tau = (k as f64 * step).min(dur);
        let src = item.source_time_at(item.start + Tick::from_seconds_f64(tau)).seconds();
        if let Some((x, y)) = path_at(path, src) {
            pts.push((tau, x, y));
        }
    }
    // keyframes are timed in the clip's media time (what `effect_time_at` evaluates them at)
    let mut keys: Vec<(Tick, f64, f64)> = filmcraft_faces::track::simplify(&pts, 0.002)
        .into_iter()
        .map(|(tau, x, y)| (item.effect_time_at(item.start + Tick::from_seconds_f64(tau)), x, y))
        .collect();
    keys.sort_by_key(|k| k.0);
    keys.dedup_by_key(|k| k.0);
    keys
}

// ---------------------------------------------------------------- analysis

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Faces in a rendered picture (linear light, premultiplied RGBA).
fn faces_in(img: &filmcraft_render::Image) -> Vec<filmcraft_faces::Face> {
    let Ok(d) = filmcraft_faces::Detector::builtin() else { return Vec::new() };
    let px: Vec<f32> = img
        .px
        .chunks_exact(4)
        .flat_map(|p| {
            let a = if p[3] > 1e-6 { p[3] } else { 1.0 };
            [filmcraft_color::linear_to_srgb(p[0] / a), filmcraft_color::linear_to_srgb(p[1] / a), filmcraft_color::linear_to_srgb(p[2] / a), 1.0]
        })
        .collect();
    d.detect(&px, img.w, img.h).unwrap_or_default()
}

/// The main face at each sample time, as a [`FaceTrack`]'s samples.
fn track_samples(detections: &[filmcraft_faces::track::Detections]) -> Vec<[f32; 4]> {
    let subject = filmcraft_faces::track::subject(detections);
    detections
        .iter()
        .zip(subject)
        .map(|((t, _), f)| match f {
            Some(f) => [*t as f32, f.x, f.y, f.h],
            None => [*t as f32, 0.0, 0.0, 0.0],
        })
        .collect()
}

/// Analyse `n` pictures `1 / rate` apart starting at `t0` (seconds), reading each with `picture`.
/// `None` when stopped.
fn analyse(
    n: usize,
    t0: f64,
    rate: f64,
    progress: &filmcraft_export::Progress,
    name: &str,
    picture: impl Fn(f64) -> Option<filmcraft_render::Image>,
) -> Option<Vec<filmcraft_faces::track::Detections>> {
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        if progress.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let t = t0 + k as f64 / rate;
        let faces = picture(t).map(|img| faces_in(&img)).unwrap_or_default();
        out.push((t, faces));
        let done = progress.done.fetch_add(1, Ordering::Relaxed) + 1;
        *lock(&progress.status) = format!("{name}: picture {} of {n} ({done} in all)", k + 1);
    }
    Some(out)
}

/// The scale to read pictures at so the longer side is about 640 pixels (twice what the detector
/// uses, so its averaging sees real detail).
fn analysis_scale(w: u32, h: u32) -> f32 {
    (640.0 / w.max(h).max(1) as f32).min(1.0)
}

fn rate_p(p: &Value, cmd: &str) -> Result<f64> {
    match f64_p(p, "rate") {
        None => Ok(DEFAULT_RATE),
        Some(r) if r.is_finite() && (0.5..=15.0).contains(&r) => Ok(r),
        Some(_) => Err(bad(cmd, "`rate` must be from 0.5 to 15 pictures a second")),
    }
}

/// `deadZone` and `smoothing`, when given (checked).
fn path_settings_p(p: &Value, cmd: &str) -> Result<(Option<f32>, Option<f32>)> {
    let get = |k: &str, hi: f64| -> Result<Option<f32>> {
        match p.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(_) => match f64_p(p, k) {
                Some(v) if v.is_finite() && (0.0..=hi).contains(&v) => Ok(Some(v as f32)),
                _ => Err(bad(cmd, format!("`{k}` must be a number from 0 to {hi}"))),
            },
        }
    };
    Ok((get("deadZone", 0.3)?, get("smoothing", 5.0)?))
}

fn new_track(samples: Vec<[f32; 4]>, dz: Option<f32>, sm: Option<f32>) -> FaceTrack {
    FaceTrack { samples, dead_zone: dz.unwrap_or(FaceTrack::DEFAULT_DEAD_ZONE), smoothing: sm.unwrap_or(FaceTrack::DEFAULT_SMOOTHING) }
}

/// What a finished job applies.
enum Found {
    /// Face tracks for the cameras of a multi-camera source: (angle, track).
    Cameras { source: ItemId, tracks: Vec<(u32, FaceTrack)> },
    /// Face tracks (in each clip's source time) for clips of a sequence, and the zoom to frame them at.
    Clips { seq: ItemId, tracks: Vec<(ClipId, FaceTrack)>, zoom: f64 },
}

/// A running face analysis; applied by [`poll`] when it finishes.
pub struct PendingFaces {
    job: u64,
    epoch: u64,
    found: Arc<Mutex<Option<Found>>>,
}

fn offline(s: &Session, item: ItemId) -> bool {
    s.project
        .item(item)
        .and_then(|i| i.as_media())
        .is_some_and(|m| m.offline || matches!(&m.media, MediaRef::File { path } if !std::path::Path::new(path).exists()))
        || s.media.offline_status(item).is_some()
}

/// Start the job: `run` fills `found` (or leaves it empty when stopped or failed). Runs before
/// answering with `wait` (and always in the browser build, which has no worker threads).
fn start(
    s: &mut Session,
    p: &Value,
    label: String,
    total: u64,
    found: Arc<Mutex<Option<Found>>>,
    run: impl FnOnce(&filmcraft_export::Progress) + Send + 'static,
) -> Result<Value> {
    let id = s.next_job_id();
    let job = crate::Job::new(id, label, crate::JobKind::Other);
    job.progress.total.store(total, Ordering::Relaxed);
    let prog = job.progress.clone();
    let res = job.result.clone();
    let t0 = web_time::Instant::now();
    let found_for_run = found.clone();
    let work = move || {
        run(&prog);
        let secs = t0.elapsed().as_secs_f64();
        let done = prog.done.load(Ordering::Relaxed);
        let r = if lock(&found_for_run).is_some() {
            *lock(&prog.status) = format!("Tracked faces in {done} picture(s) ({secs:.1}s)");
            Ok(filmcraft_export::Report { frames: done, seconds: secs, render_fps: done as f64 / secs.max(1e-6), ..Default::default() })
        } else {
            *lock(&prog.status) = "Stopped: nothing was changed".into();
            Err("stopped".to_string())
        };
        *lock(&res) = Some(r);
        prog.finished.store(true, Ordering::Relaxed);
    };
    let work = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), work);
    s.jobs.push(job);
    s.face_jobs.push(PendingFaces { job: id, epoch: s.document_epoch, found });
    let wait = bool_p(p, "wait").unwrap_or(false);
    let mut out = json!({"job": id, "pictures": total});
    if wait || cfg!(target_arch = "wasm32") {
        work();
        out["applied"] = poll_one(s, id).unwrap_or(Value::Null);
        if let Some(Err(e)) = s.jobs.iter().find(|j| j.id == id).and_then(|j| lock(&j.result).clone()) {
            return Err(EngineError::Other(e));
        }
    } else {
        std::thread::Builder::new().name("filmcraft-faces".into()).spawn(work).map_err(|e| EngineError::Other(e.to_string()))?;
        out["poll"] = json!("jobs.list");
        out["cancel"] = json!("jobs.cancel");
    }
    Ok(out)
}

// ---------------------------------------------------------------- multicam.trackFaces

fn track_faces(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "multicam.trackFaces";
    let source = match item_p(p, "sequence") {
        Some(i) => i,
        None => multicam_clip_at(s, s.playhead()).map(|c| c.1.item).ok_or_else(|| bad(cmd, "need `sequence` (or a multi-camera clip at the playhead)"))?,
    };
    let q = s.project.sequence(source).ok_or_else(|| bad(cmd, "no such sequence"))?.clone();
    let mc = q.multicam.as_ref().ok_or_else(|| bad(cmd, "not a multi-camera source sequence"))?;
    let angles: Vec<u32> = if p.get("camera").is_some() || p.get("angle").is_some() {
        vec![angle_p(s, p, source, cmd)?]
    } else {
        (0..mc.cameras.len() as u32).filter(|a| mc.cameras[*a as usize].video_track.is_some()).collect()
    };
    if angles.iter().any(|a| mc.cameras.get(*a as usize).is_none_or(|c| c.video_track.is_none())) {
        return Err(bad(cmd, "that camera has no picture"));
    }
    let (dz, sm) = path_settings_p(p, cmd)?;
    if bool_p(p, "clear").unwrap_or(false) {
        let active = s.state.active_sequence;
        let r = s.edit("Stop Following Faces", |pr, _| {
            if let Some(mc) = pr.sequence_mut(source).and_then(|q| q.multicam.as_mut()) {
                for a in &angles {
                    if let Some(c) = mc.cameras.get_mut(*a as usize) {
                        c.faces = None;
                    }
                }
            }
            if let Some(seq) = active.filter(|id| *id != source).and_then(|id| pr.sequence_mut(id)) {
                for it in seq.video_tracks.iter_mut().filter(|t| !t.locked).flat_map(|t| t.items.iter_mut()) {
                    if it.item == source && it.multicam.is_some_and(|m| angles.contains(&m.angle)) {
                        crate::vertical::unfollow(it);
                    }
                }
            }
            Ok(reframe_active(pr, active, source))
        })?;
        return Ok(json!({"cleared": angles, "reframed": r}));
    }
    // only the tracking settings changed: keep the samples, recompute the paths
    if (dz.is_some() || sm.is_some())
        && bool_p(p, "reuse").unwrap_or(true)
        && angles.iter().all(|a| mc.cameras[*a as usize].faces.is_some())
        && p.get("rate").is_none()
    {
        let active = s.state.active_sequence;
        let r = s.edit("Face Following Settings", |pr, _| {
            if let Some(mc) = pr.sequence_mut(source).and_then(|q| q.multicam.as_mut()) {
                for a in &angles {
                    if let Some(f) = mc.cameras.get_mut(*a as usize).and_then(|c| c.faces.as_mut()) {
                        f.dead_zone = dz.unwrap_or(f.dead_zone);
                        f.smoothing = sm.unwrap_or(f.smoothing);
                    }
                }
            }
            Ok(reframe_active(pr, active, source))
        })?;
        return Ok(json!({"updated": angles, "reframed": r}));
    }
    let rate = rate_p(p, cmd)?;
    let dur = q.duration().seconds();
    if !(dur > 0.0) {
        return Err(bad(cmd, "the multi-camera source is empty"));
    }
    let n = ((dur * rate).ceil() as usize).clamp(1, MAX_SAMPLES);
    let names: Vec<String> = angles.iter().map(|a| mc.cameras[*a as usize].name.clone()).collect();
    let project = s.project.clone();
    let provider = s.media.provider(project.clone(), s.services.clone());
    let scale = analysis_scale(q.settings.width, q.settings.height);
    let found = Arc::new(Mutex::new(None));
    let slot = found.clone();
    let label = format!("Following faces in {}", s.project.item(source).map(|i| i.name.clone()).unwrap_or_default());
    let total = (n * angles.len()) as u64;
    let run_angles = angles.clone();
    let run = move |prog: &filmcraft_export::Progress| {
        let mut tracks = Vec::new();
        for (a, name) in run_angles.iter().zip(&names) {
            let picture = |t: f64| filmcraft_render::camera_picture(&project, &q, *a, Tick::from_seconds_f64(t), &provider, scale);
            let Some(det) = analyse(n, 0.0, rate, prog, name, picture) else { return };
            tracks.push((*a, new_track(track_samples(&det), dz, sm)));
        }
        *lock(&slot) = Some(Found::Cameras { source, tracks });
    };
    let mut out = start(s, p, label, total, found, run)?;
    out["cameras"] = json!(angles);
    Ok(out)
}

/// Reframe the active sequence (unless it is the source itself) after a camera's face track
/// changed: its clips of that source follow the new path.
fn reframe_active(pr: &mut filmcraft_project::Project, active: Option<ItemId>, source: ItemId) -> usize {
    let Some(seq_id) = active.filter(|id| *id != source) else { return 0 };
    let snap = pr.clone();
    let Some(seq) = pr.sequence_mut(seq_id) else { return 0 };
    let only: Vec<ClipId> = seq.video_tracks.iter().flat_map(|t| t.items.iter()).filter(|i| i.item == source && i.multicam.is_some()).map(|i| i.id).collect();
    crate::vertical::reframe(&snap, seq, Some(&only), false).framed
}

// ---------------------------------------------------------------- clip.followFace

/// The clips `clips` names, else the selected video clips of the active sequence.
fn target_clips(s: &Session, p: &Value, cmd: &str) -> Result<Vec<TrackItem>> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let ids: Vec<ClipId> = match p.get("clips").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect(),
        None => s.state.selection.clone(),
    };
    let clips: Vec<TrackItem> = q.video_tracks.iter().flat_map(|t| t.items.iter()).filter(|i| ids.contains(&i.id)).cloned().collect();
    if clips.is_empty() {
        return Err(bad(cmd, "select the video clips to follow (or pass `clips`)"));
    }
    Ok(clips)
}

fn follow_face(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "clip.followFace";
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let clips = target_clips(s, p, cmd)?;
    if let Some(c) = clips.iter().find(|c| c.multicam.is_some_and(|m| m.enabled)) {
        return Err(bad(cmd, format!("{} is a multi-camera clip: use Follow Faces (multicam.trackFaces) on its cameras", c.name)));
    }
    for c in &clips {
        if filmcraft_render::source_size(&s.project, c.item).is_none() {
            return Err(bad(cmd, format!("{} has no picture to follow", c.name)));
        }
        if offline(s, c.item) {
            return Err(bad(cmd, format!("{}'s media is offline: relink it first", c.name)));
        }
    }
    let zoom = match f64_p(p, "zoom") {
        None => 1.0,
        Some(z) if z.is_finite() && (1.0..=filmcraft_project::Framing::MAX_ZOOM).contains(&z) => z,
        Some(_) => return Err(bad(cmd, "`zoom` must be from 1 to 10")),
    };
    let (dz, sm) = path_settings_p(p, cmd)?;
    let rate = rate_p(p, cmd)?;
    let counts: Vec<usize> = clips.iter().map(|c| ((c.duration.seconds() * rate).ceil() as usize).clamp(1, MAX_SAMPLES)).collect();
    let project = s.project.clone();
    let seq: Sequence = project.sequence(seq_id).ok_or(EngineError::NoSequence)?.clone();
    let provider = s.media.provider(project.clone(), s.services.clone());
    let found = Arc::new(Mutex::new(None));
    let slot = found.clone();
    let total = counts.iter().sum::<usize>() as u64;
    let label = if clips.len() == 1 { format!("Following the face in {}", clips[0].name) } else { format!("Following faces in {} clips", clips.len()) };
    let ids: Vec<u64> = clips.iter().map(|c| c.id.0).collect();
    let run = move |prog: &filmcraft_export::Progress| {
        let mut tracks = Vec::new();
        for (c, n) in clips.iter().zip(counts) {
            let scale = filmcraft_render::source_size(&project, c.item).map_or(0.25, |(w, h)| analysis_scale(w, h));
            // sample on the timeline, record the clip's source time (what the path is keyed by)
            let picture = |t: f64| filmcraft_render::clip_picture(&project, &seq, c, c.start + Tick::from_seconds_f64(t), &provider, scale);
            let Some(det) = analyse(n, 0.0, rate, prog, &c.name, picture) else { return };
            let det: Vec<_> = det.into_iter().map(|(t, f)| (c.source_time_at(c.start + Tick::from_seconds_f64(t)).seconds(), f)).collect();
            let mut samples = track_samples(&det);
            // a reversed clip runs backwards through its media: the path needs rising times
            samples.sort_by(|a, b| a[0].total_cmp(&b[0]));
            tracks.push((c.id, new_track(samples, dz, sm)));
        }
        *lock(&slot) = Some(Found::Clips { seq: seq_id, tracks, zoom });
    };
    let mut out = start(s, p, label, total, found, run)?;
    out["clips"] = json!(ids);
    Ok(out)
}

/// Keyframe the clips' Motion so their face stays framed: Position follows the camera path; Scale
/// fills the frame times `zoom`.
fn apply_clips(s: &mut Session, seq_id: ItemId, tracks: Vec<(ClipId, FaceTrack)>, zoom: f64) -> Result<Value> {
    let project = s.project.clone();
    let mut report = Vec::new();
    s.edit("Follow Face", |pr, _| {
        let mut saved = Vec::new();
        let seq = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let frame = (seq.settings.width as f64, seq.settings.height as f64);
        let seq_par = filmcraft_project::sane_par(seq.settings.par);
        let safe = seq.safe_area;
        for (id, track) in &tracks {
            let path = camera_path(track);
            let found = track.samples.iter().filter(|s| s[3] > 0.0).count();
            let Some((_, it)) = seq.find_item_mut(*id) else { continue };
            let Some(src) = filmcraft_render::source_size(&project, it.item) else { continue };
            let src_par = filmcraft_render::source_par(&project, it.item).map_or(seq_par, filmcraft_project::sane_par);
            let par = filmcraft_project::par_ratio(src_par) / filmcraft_project::par_ratio(seq_par);
            let keys = crate::vertical::follow(it, (src.0 as f64, src.1 as f64), frame, par, zoom, &path, safe);
            let (item, span) = (it.item, clip_span(it));
            saved.push((item, span, track.clone()));
            report.push(json!({"clip": id.0, "keyframes": keys, "picturesWithFace": found, "pictures": track.samples.len()}));
        }
        // keep what was found, so the framing can follow again (Social Safe Zones) without
        // looking at the pictures again
        for (item, span, track) in saved {
            merge_track(pr.face_tracks.entry(item).or_default(), span, track);
        }
        Ok(())
    })?;
    Ok(json!({"followed": report}))
}

/// The media time a clip shows, in seconds (start, end).
fn clip_span(it: &TrackItem) -> (f64, f64) {
    let (a, b) = (it.source_time_at(it.start).seconds(), it.source_time_at(it.start + it.duration).seconds());
    (a.min(b), a.max(b))
}

/// Put `new` (samples over `span`, media seconds) into a media item's saved track: samples it
/// covers are replaced, the rest are kept.
fn merge_track(saved: &mut FaceTrack, span: (f64, f64), new: FaceTrack) {
    let (a, b) = (new.samples.first().map_or(span.0, |s| f64::from(s[0]).min(span.0)), new.samples.last().map_or(span.1, |s| f64::from(s[0]).max(span.1)));
    saved.samples.retain(|s| f64::from(s[0]) < a || f64::from(s[0]) > b);
    saved.samples.extend(new.samples);
    saved.samples.sort_by(|x, y| x[0].total_cmp(&y[0]));
    saved.dead_zone = new.dead_zone;
    saved.smoothing = new.smoothing;
}

// ---------------------------------------------------------------- sequence.setSafeArea

fn set_safe_area(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "sequence.setSafeArea";
    let seq_id = match item_p(p, "sequence") {
        Some(id) => id,
        None => s.state.active_sequence.ok_or(EngineError::NoSequence)?,
    };
    if s.project.sequence(seq_id).is_none() {
        return Err(bad(cmd, "no such sequence"));
    }
    let platform = match p.get("platform").and_then(Value::as_str) {
        None | Some("off") => None,
        Some(id) => Some(SocialPlatform::from_id(id).ok_or_else(|| bad(cmd, format!("unknown platform `{id}` (tiktok, reels, shorts, off)")))?),
    };
    let mut framed = 0;
    let mut followed = 0;
    s.edit("Social Safe Zones", |pr, _| {
        let tracks = pr.face_tracks.clone();
        let snapshot = pr.clone();
        let seq = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        seq.safe_area = platform;
        framed = crate::vertical::reframe(&snapshot, seq, None, false).framed;
        followed = refollow(&snapshot, seq, &tracks);
        Ok(())
    })?;
    Ok(json!({"sequence": seq_id.0, "platform": platform.map(SocialPlatform::id), "reframedClips": framed, "followedClips": followed}))
}

/// Frame the followed ordinary clips of `seq` again (their Position is keyframed and their media
/// has a saved face track) for the sequence's Social Safe Zones, keeping each clip's zoom. How
/// many it framed.
fn refollow(project: &filmcraft_project::Project, seq: &mut Sequence, tracks: &std::collections::BTreeMap<ItemId, FaceTrack>) -> usize {
    let frame = (seq.settings.width as f64, seq.settings.height as f64);
    let seq_par = filmcraft_project::sane_par(seq.settings.par);
    let safe = seq.safe_area;
    let mut n = 0;
    for tr in seq.video_tracks.iter_mut().filter(|t| !t.locked) {
        for it in tr.items.iter_mut().filter(|i| !i.multicam.is_some_and(|m| m.enabled)) {
            let Some(track) = tracks.get(&it.item).filter(|t| t.found_any()) else { continue };
            let pos = it.effect("motion").and_then(|m| m.param("position"));
            if !pos.is_some_and(filmcraft_project::Param::is_animated) {
                continue;
            }
            let Some(src) = filmcraft_render::source_size(project, it.item) else { continue };
            let src = (src.0 as f64, src.1 as f64);
            let src_par = filmcraft_render::source_par(project, it.item).map_or(seq_par, filmcraft_project::sane_par);
            let par = filmcraft_project::par_ratio(src_par) / filmcraft_project::par_ratio(seq_par);
            // the zoom the clip has now: its Scale over the scale that just fills the frame
            let fill = (frame.0 / (src.0 * par)).max(frame.1 / src.1);
            let scale = it.effect("motion").and_then(|m| m.param("scale")).map(|p| p.value_at(Tick(0)));
            let zoom = match scale {
                Some(filmcraft_project::ParamValue::Float(v)) if fill > 0.0 => (v / 100.0 / fill).clamp(1.0, filmcraft_project::Framing::MAX_ZOOM),
                _ => 1.0,
            };
            let path = camera_path(track);
            if crate::vertical::follow(it, src, frame, par, zoom, &path, safe) > 0 {
                n += 1;
            }
        }
    }
    n
}

// ---------------------------------------------------------------- poll

/// Apply finished analyses (one undo step each). Called once per UI frame from
/// [`Session::poll_persistence`] and after runs with `wait`.
pub fn poll(s: &mut Session) {
    let ids: Vec<u64> = s.face_jobs.iter().map(|j| j.job).collect();
    for id in ids {
        poll_one(s, id);
    }
}

/// Apply the job `id` if it finished: what it changed, or `None` (still running, stopped, or
/// nothing found to apply).
fn poll_one(s: &mut Session, id: u64) -> Option<Value> {
    let i = s.face_jobs.iter().position(|j| j.job == id)?;
    let job = s.jobs.iter().find(|j| j.id == id);
    if !job.is_none_or(|j| j.progress.finished.load(Ordering::Relaxed)) {
        return None;
    }
    let cancelled = job.is_some_and(|j| j.progress.cancel.load(Ordering::Relaxed));
    let pj = s.face_jobs.remove(i);
    let found = lock(&pj.found).take().filter(|_| !cancelled)?;
    if pj.epoch != s.document_epoch {
        s.error_toast("multicam.trackFaces", "Follow Faces: the project was replaced; nothing was changed");
        return None;
    }
    let r = match found {
        Found::Cameras { source, tracks } => apply_cameras(s, source, tracks),
        Found::Clips { seq, tracks, zoom } => apply_clips(s, seq, tracks, zoom),
    };
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            s.error_toast("multicam.trackFaces", format!("Follow Faces: {e}"));
            None
        }
    }
}

fn apply_cameras(s: &mut Session, source: ItemId, tracks: Vec<(u32, FaceTrack)>) -> Result<Value> {
    let active = s.state.active_sequence;
    let summary: Vec<Value> = tracks
        .iter()
        .map(|(a, t)| json!({"angle": a, "pictures": t.samples.len(), "picturesWithFace": t.samples.iter().filter(|s| s[3] > 0.0).count()}))
        .collect();
    let none_found: Vec<u32> = tracks.iter().filter(|(_, t)| !t.found_any()).map(|(a, _)| *a).collect();
    let reframed = s.edit("Follow Faces", |pr, _| {
        let mc = pr.sequence_mut(source).and_then(|q| q.multicam.as_mut()).ok_or_else(|| bad("multicam.trackFaces", "the multi-camera source is gone"))?;
        for (a, t) in tracks {
            if let Some(c) = mc.cameras.get_mut(a as usize) {
                c.faces = t.found_any().then_some(t);
            }
        }
        Ok(reframe_active(pr, active, source))
    })?;
    let mut v = json!({"cameras": summary, "reframed": reframed});
    if !none_found.is_empty() {
        v["noFaceFound"] = json!(none_found);
    }
    Ok(v)
}
