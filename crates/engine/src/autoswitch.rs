//! Bin Goblin: switch a multi-camera clip's angle by itself, on the rhythm of the talking.
//!
//! | Id | |
//! |---|---|
//! | `multicam.autoSwitch` | Clip ▸ Multi-Camera ▸ Auto-Switch Cameras: listen to one camera's sound, find where talking starts again after a pause, and cut to the next camera there |
//!
//! The clip at the playhead (or the first multi-camera clip of the active sequence) and the
//! multi-camera pieces of the same source right after it on its track are switched as one run, in
//! one undo step, by the same edit live switching makes ([`edit::multicam::record`]), so framing
//! and linked audio behave as they do for a live pass. Cameras take turns in camera order (or in
//! the order `cameras` lists). A shot is never shorter than `minShot` seconds, so a quick breath
//! does not flick the picture.
//!
//! Finding talking and pauses ([`talk_starts`]) is plain level detection on 10 ms windows: the
//! threshold sits between the quiet floor and the loud level of the recording, gaps shorter than
//! `minPause` count as talking, and sounds shorter than a quarter second are ignored. One speaker
//! is enough; with several people the same cuts fall at each new sentence.

use filmcraft_audio_dsp::sync::mixdown;
use filmcraft_edit as edit;
use filmcraft_edit::multicam::Cut;
use filmcraft_project::{ItemId, TrackId, TrackItem};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, f64_p, has_seq, time_p, u64_p};
use crate::multicam::{audio_partners, seq_edit};
use crate::{EngineError, Result, Session};

/// Sample rate the sound is read at for listening.
const LISTEN_RATE: u32 = 16_000;
/// Samples per level window (10 ms).
const WINDOW: usize = (LISTEN_RATE / 100) as usize;
/// Seconds of sound read at once.
const CHUNK_SECONDS: usize = 30;
/// Longest run listened to (seconds), to bound memory and time.
const MAX_SECONDS: f64 = 3.0 * 3600.0;
const LABEL: &str = "Auto-Switch Cameras";

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "multicam.autoSwitch",
        label: "Auto-Switch Cameras",
        menu: &["Clip", "Multi-Camera"],
        shortcut: None,
        params: r#"{"time":ticks?,"minShot":seconds=1.5,"minPause":seconds=0.4,"lead":seconds=0.1,"cameras":[1..16]?,"listenCamera":1..16?}"#,
        enabled: has_seq,
        run: auto_switch,
        journal: true,
        named: NamedKeys::NONE,
    }]
}

/// How talking is told from pauses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listen {
    /// A quiet stretch at least this long (seconds) is a pause.
    pub min_pause: f64,
    /// The shortest shot (seconds): a start of talking sooner than this after the last cut is skipped.
    pub min_shot: f64,
    /// How long before talking starts the cut lands (seconds), so the picture changes just ahead of the words.
    pub lead: f64,
}

impl Default for Listen {
    fn default() -> Self {
        Listen { min_pause: 0.4, min_shot: 1.5, lead: 0.1 }
    }
}

/// Level in dB of each 10 ms window of `samples`.
pub fn levels(samples: &[f32]) -> Vec<f32> {
    samples
        .chunks(WINDOW)
        .map(|w| {
            let e = w.iter().map(|x| x * x).sum::<f32>() / w.len().max(1) as f32;
            10.0 * (e.max(1e-12)).log10()
        })
        .collect()
}

fn percentile(sorted: &[f32], q: f64) -> f32 {
    let i = ((sorted.len().saturating_sub(1)) as f64 * q).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

/// Where talking starts again after a pause, in seconds from the start of `db` (levels of 10 ms
/// windows), with the cut `lead` seconds ahead and never two cuts closer than `min_shot`. The
/// talking at the very start needs no cut. `None` when the sound has no clear talking and pauses
/// (all quiet, or one steady level).
pub fn talk_starts(db: &[f32], o: Listen) -> Option<Vec<f64>> {
    let finite: Vec<f32> = db.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.len() < 10 {
        return None;
    }
    let mut sorted = finite;
    sorted.sort_by(f32::total_cmp);
    let (floor, loud) = (percentile(&sorted, 0.1), percentile(&sorted, 0.95));
    if loud - floor < 10.0 || loud < -70.0 {
        return None;
    }
    // halfway (in dB) between the quiet floor and the loud level: a room's echo and hum after the words stay below it
    let threshold = floor + 0.5 * (loud - floor);
    let win = 0.01;
    let pause = (o.min_pause / win).ceil().max(1.0) as usize;
    let blip = 25usize;
    // talking stretches: [start, end) in windows
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < db.len() {
        if db[i] > threshold {
            let s = i;
            while i < db.len() && db[i] > threshold {
                i += 1;
            }
            match runs.last_mut() {
                // a gap shorter than a pause is part of the talking
                Some(last) if s - last.1 < pause => last.1 = i,
                _ => runs.push((s, i)),
            }
        } else {
            i += 1;
        }
    }
    runs.retain(|(s, e)| e - s >= blip);
    let mut cuts: Vec<f64> = Vec::new();
    let mut last = 0.0f64;
    for (k, (s, _)) in runs.iter().enumerate() {
        let start = *s as f64 * win;
        // the talking the run begins with, or right after the start, needs no cut
        if k == 0 && start < o.min_shot {
            continue;
        }
        let prev_end = if k == 0 { 0.0 } else { runs[k - 1].1 as f64 * win };
        let at = (start - o.lead).max(prev_end).max(0.0);
        if at - last >= o.min_shot {
            cuts.push(at);
            last = at;
        }
    }
    Some(cuts)
}

fn seconds_p(p: &Value, k: &str, default: f64, lo: f64, hi: f64) -> Result<f64> {
    match f64_p(p, k) {
        None => Ok(default),
        Some(v) if v.is_finite() && (lo..=hi).contains(&v) => Ok(v),
        Some(v) => Err(bad("multicam.autoSwitch", format!("`{k}` {v} is out of range ({lo}–{hi} seconds)"))),
    }
}

/// The run to switch: the multi-camera clip at `t` (else the first of the active sequence) and the
/// pieces of the same source right after it on its track. `(track, pieces)`.
fn run_at(s: &Session, t: Option<Tick>) -> Option<(TrackId, Vec<TrackItem>)> {
    let q = s.active_sequence()?;
    let is_mc = |i: &TrackItem| i.multicam.is_some_and(|m| m.enabled) && s.project.sequence(i.item).is_some();
    let first = match t.and_then(|t| crate::multicam::multicam_clip_at(s, t)) {
        Some(found) => found,
        None => q.video_tracks.iter().find_map(|tr| tr.items.iter().filter(|i| is_mc(i)).min_by_key(|i| i.start).map(|i| (tr.id, i.clone())))?,
    };
    let track = q.track(first.0)?;
    let mut items: Vec<&TrackItem> = track.items.iter().collect();
    items.sort_by_key(|i| i.start);
    // back to the start of the contiguous run, then forward to its end
    let mut idx = items.iter().position(|i| i.id == first.1.id)?;
    while idx > 0 && items[idx - 1].end() == items[idx].start && items[idx - 1].item == first.1.item && is_mc(items[idx - 1]) {
        idx -= 1;
    }
    let mut run = vec![items[idx].clone()];
    for it in &items[idx + 1..] {
        let end = run.last().map(TrackItem::end).unwrap_or(Tick::ZERO);
        if it.start != end || it.item != first.1.item || !is_mc(it) {
            break;
        }
        run.push((*it).clone());
    }
    Some((first.0, run))
}

/// Mono sound of `angle` of the multi-camera source over the run, at [`LISTEN_RATE`], one sample
/// per run sample from the run's start (silence where the camera has no sound).
fn listen(s: &Session, source: ItemId, angle: usize, run: &[TrackItem]) -> Result<Vec<f32>> {
    let cmd = "multicam.autoSwitch";
    let nested = s.project.sequence(source).ok_or_else(|| bad(cmd, "not a multi-camera clip"))?;
    let cams = nested.cameras();
    let cam = cams.cameras.get(angle).ok_or_else(|| bad(cmd, "no such camera"))?;
    if cam.audio_tracks.is_empty() {
        return Err(bad(cmd, format!("camera “{}” has no sound to listen to (choose another with `listenCamera`)", cam.name)));
    }
    let rate = i64::from(LISTEN_RATE);
    let run_start = run[0].start;
    let run_end = run.last().map(TrackItem::end).unwrap_or(run_start);
    let total = (run_end - run_start).to_units_floor(rate).max(0) as usize;
    if total as f64 > MAX_SECONDS * rate as f64 {
        return Err(bad(cmd, "the clip is longer than three hours: cut it into parts first"));
    }
    let mut out = vec![0.0f32; total];
    for piece in run {
        if piece.speed != 1.0 || piece.reverse {
            return Err(bad(cmd, "a piece of the clip has its speed changed: auto-switching needs normal speed"));
        }
        // nested time = piece.source_in + (sequence time - piece.start)
        let (n0, n1) = (piece.source_in, piece.source_in + piece.duration);
        for tid in &cam.audio_tracks {
            let Some(tr) = nested.track(*tid) else { continue };
            for ai in tr.items.iter().filter(|a| a.enabled && a.start < n1 && a.end() > n0) {
                if ai.speed != 1.0 || ai.reverse {
                    continue;
                }
                let Some(src) = s.source(ai.item) else { continue };
                let (o0, o1) = (ai.start.max(n0), ai.end().min(n1));
                // where it lands in the run, and where it is in the media
                let at = ((o0 - piece.source_in + piece.start) - run_start).to_units_floor(rate).max(0) as usize;
                let media = (ai.source_in + (o0 - ai.start)).to_units_floor(rate);
                let len = (o1 - o0).to_units_floor(rate).max(0) as usize;
                let mut done = 0usize;
                while done < len {
                    let n = (CHUNK_SECONDS * LISTEN_RATE as usize).min(len - done);
                    let Ok(buf) = src.audio(media + done as i64, n, LISTEN_RATE) else { break };
                    let chans: Vec<&[f32]> = buf.channels.iter().map(|c| c.as_slice()).collect();
                    let part = mixdown(&chans);
                    for (k, v) in part.iter().enumerate() {
                        if let Some(slot) = out.get_mut(at + done + k) {
                            *slot += *v;
                        }
                    }
                    if part.len() < n {
                        break;
                    }
                    done += n;
                }
            }
        }
    }
    Ok(out)
}

fn auto_switch(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "multicam.autoSwitch";
    if s.mcrec.active() {
        return Err(bad(cmd, "stop multi-camera recording first"));
    }
    let o = Listen {
        min_shot: seconds_p(p, "minShot", 1.5, 0.3, 600.0)?,
        min_pause: seconds_p(p, "minPause", 0.4, 0.05, 30.0)?,
        lead: seconds_p(p, "lead", 0.1, 0.0, 2.0)?,
    };
    let t = time_p(s, p, "").or(Some(s.playhead()));
    let (video_track, run) = run_at(s, t).ok_or_else(|| EngineError::Other("there is no multi-camera clip in this sequence".into()))?;
    let source = run[0].item;
    let cams = s.project.sequence(source).map(|q| q.cameras()).ok_or_else(|| bad(cmd, "not a multi-camera clip"))?;
    let shown = cams.shown_angles();
    // cameras to take turns, as angles
    let order: Vec<u32> = match p.get("cameras").and_then(Value::as_array) {
        Some(list) => {
            let mut v = Vec::new();
            for n in list {
                let n = n.as_u64().ok_or_else(|| bad(cmd, "`cameras` lists camera numbers (1-based)"))? as usize;
                let a = shown.get(n.wrapping_sub(1)).ok_or_else(|| bad(cmd, format!("there is no camera {n} ({} shown)", shown.len())))?;
                v.push(*a as u32);
            }
            v
        }
        None => shown.iter().map(|a| *a as u32).collect(),
    };
    if order.len() < 2 {
        return Err(bad(cmd, "auto-switching needs at least two cameras to take turns"));
    }
    // the camera to listen to: the one asked for, else the first with sound
    let listen_angle = match u64_p(p, "listenCamera") {
        Some(n) => *shown.get((n as usize).wrapping_sub(1)).ok_or_else(|| bad(cmd, format!("there is no camera {n}")))?,
        None => cams.cameras.iter().position(|c| !c.audio_tracks.is_empty()).ok_or_else(|| bad(cmd, "no camera of this clip has sound to listen to"))?,
    };
    let sound = listen(s, source, listen_angle, &run)?;
    let starts = talk_starts(&levels(&sound), o)
        .ok_or_else(|| EngineError::Other("couldn't hear clear talking and pauses in this clip's sound, so nothing was switched".into()))?;
    let run_start = run[0].start;
    let run_end = run.last().map(TrackItem::end).unwrap_or(run_start);
    let rate = s.sequence_rate();
    let mut cuts = vec![Cut { time: run_start, angle: order[0], switch_audio: false }];
    for (k, sec) in starts.iter().enumerate() {
        let time = rate.snap(run_start + Tick((sec * TICKS_PER_SECOND as f64).round() as i64));
        if time <= cuts.last().map_or(run_start, |c| c.time) || time >= run_end {
            continue;
        }
        cuts.push(Cut { time, angle: order[(k + 1) % order.len()], switch_audio: false });
    }
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let partners = audio_partners(q, &run[0]);
    let mut tracks = vec![video_track];
    tracks.extend(q.audio_tracks.iter().filter(|tr| tr.items.iter().any(|i| partners.contains(&i.id))).map(|tr| tr.id));
    let media = s.media.clone();
    let points = s.edit(LABEL, |pr, _| {
        let snap = pr.clone();
        seq_edit(pr, seq_id, &media, |seq, ctx| {
            let n = edit::multicam::record(seq, &tracks, source, &cuts, run_end, ctx);
            crate::vertical::reframe(&snap, seq, None, false);
            Ok(n)
        })
    })?;
    let shots: Vec<Value> = cuts.iter().map(|c| json!({"time": c.time.0, "seconds": c.time.0 as f64 / TICKS_PER_SECOND as f64, "angle": c.angle})).collect();
    Ok(json!({"shots": shots, "cuts": cuts.len() - 1, "editPoints": points, "listenedTo": cams.cameras[listen_angle].name}))
}
