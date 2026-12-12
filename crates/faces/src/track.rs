//! Following one person through a clip and turning their face into a calm camera path.
//!
//! 1. [`subject`] links the faces of consecutive samples into tracks (a face that overlaps or sits
//!    close to the last box of a track continues it) and keeps the track with the most face over
//!    the clip: the person who is on screen most, and largest. With one speaker that is them.
//! 2. [`camera_path`] makes the path a virtual camera follows: gaps are bridged, single-sample
//!    misdetections are voted out (a running median), and the camera only moves when the face
//!    leaves a dead zone around where it points; those moves are then eased into glides by a
//!    Gaussian. The face can lean a little without the picture moving at all.
//! 3. [`simplify`] keeps only the path points a straight-line keyframe ramp needs.

/// One sample of a clip: its time in seconds and the faces found then.
pub type Detections = (f64, Vec<crate::Face>);

/// How the camera path follows the face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathSettings {
    /// How far the face may move (fraction of the picture) before the camera follows.
    pub dead_zone: f64,
    /// How long a glide takes, roughly: the Gaussian's sigma, in seconds.
    pub smoothing: f64,
}

impl Default for PathSettings {
    fn default() -> Self {
        PathSettings { dead_zone: 0.03, smoothing: 0.45 }
    }
}

struct Track {
    last: crate::Face,
    last_index: usize,
    weight: f64,
    boxes: Vec<(usize, crate::Face)>,
}

/// Samples a track may miss (a turned head, a hand in front) and still continue.
const MAX_GAP: usize = 12;

/// Whether `f` continues a track whose last box is `last`.
fn continues(last: &crate::Face, f: &crate::Face) -> bool {
    let (dx, dy) = (f.x - last.x, f.y - last.y);
    let reach = 0.75 * last.w.max(last.h).max(f.w.max(f.h));
    last.iou(f) > 0.2 || (dx * dx + dy * dy).sqrt() < reach
}

/// The main person's face at each sample: `None` where they weren't found.
pub fn subject(samples: &[Detections]) -> Vec<Option<crate::Face>> {
    let mut tracks: Vec<Track> = Vec::new();
    for (i, (_, faces)) in samples.iter().enumerate() {
        let mut used = vec![false; tracks.len()];
        for f in faces {
            let best = tracks
                .iter()
                .enumerate()
                .filter(|(k, t)| !used[*k] && t.last_index < i && i - t.last_index <= MAX_GAP && continues(&t.last, f))
                .min_by(|(_, a), (_, b)| dist(&a.last, f).total_cmp(&dist(&b.last, f)))
                .map(|(k, _)| k);
            let weight = f64::from(f.w * f.h * f.score);
            match best {
                Some(k) => {
                    used[k] = true;
                    let t = &mut tracks[k];
                    t.last = *f;
                    t.last_index = i;
                    t.weight += weight;
                    t.boxes.push((i, *f));
                }
                None => {
                    tracks.push(Track { last: *f, last_index: i, weight, boxes: vec![(i, *f)] });
                    used.push(true);
                }
            }
        }
    }
    let mut out = vec![None; samples.len()];
    if let Some(t) = tracks.into_iter().max_by(|a, b| a.weight.total_cmp(&b.weight)) {
        for (i, f) in t.boxes {
            out[i] = Some(f);
        }
    }
    out
}

fn dist(a: &crate::Face, b: &crate::Face) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

/// The camera path: one (x, y) point, fractions of the picture, per sample time in `times`, from
/// the face centres in `faces` (same length; `None` where no face was found). Empty when no face
/// was found at all.
pub fn camera_path(times: &[f64], faces: &[Option<(f64, f64)>], s: PathSettings) -> Vec<(f64, f64, f64)> {
    let n = times.len().min(faces.len());
    if n == 0 || faces[..n].iter().all(Option::is_none) {
        return Vec::new();
    }
    let filled = bridge(&faces[..n]);
    let med: Vec<(f64, f64)> = (0..n).map(|i| median5(&filled, i)).collect();
    // the camera moves only when the face leaves the dead zone; then it points at the face
    let mut aim = med[0];
    let mut stepped = Vec::with_capacity(n);
    for &(x, y) in &med {
        if ((x - aim.0).powi(2) + (y - aim.1).powi(2)).sqrt() > s.dead_zone.max(0.0) {
            aim = (x, y);
        }
        stepped.push(aim);
    }
    let eased = gaussian(&times[..n], &stepped, s.smoothing);
    (0..n).map(|i| (times[i], eased[i].0, eased[i].1)).collect()
}

/// Gaps filled with the nearest found face (the one before, or the first one for a leading gap).
fn bridge(faces: &[Option<(f64, f64)>]) -> Vec<(f64, f64)> {
    let first = faces.iter().flatten().next().copied().unwrap_or((0.5, 0.5));
    let mut last = first;
    faces
        .iter()
        .map(|f| {
            if let Some(p) = f {
                last = *p;
            }
            last
        })
        .collect()
}

fn median5(p: &[(f64, f64)], i: usize) -> (f64, f64) {
    let lo = i.saturating_sub(2);
    let hi = (i + 3).min(p.len());
    let mut xs: Vec<f64> = p[lo..hi].iter().map(|v| v.0).collect();
    let mut ys: Vec<f64> = p[lo..hi].iter().map(|v| v.1).collect();
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    (xs[xs.len() / 2], ys[ys.len() / 2])
}

/// Gaussian smoothing over time (samples may be unevenly spaced); the ends hold their value.
fn gaussian(times: &[f64], p: &[(f64, f64)], sigma: f64) -> Vec<(f64, f64)> {
    if !(sigma > 0.0) {
        return p.to_vec();
    }
    let reach = 3.0 * sigma;
    let mut lo = 0;
    (0..p.len())
        .map(|i| {
            let t = times[i];
            while times[lo] < t - reach {
                lo += 1;
            }
            let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
            let mut k = lo;
            while k < p.len() && times[k] <= t + reach {
                let d = (times[k] - t) / sigma;
                let w = (-0.5 * d * d).exp();
                sx += w * p[k].0;
                sy += w * p[k].1;
                sw += w;
                k += 1;
            }
            if sw > 0.0 { (sx / sw, sy / sw) } else { p[i] }
        })
        .collect()
}

/// The points of `path` (time, x, y) that a straight-line ramp between keyframes needs to stay
/// within `tolerance` of every point (Ramer–Douglas–Peucker on x and y separately, the larger
/// error deciding). The first and last points are always kept.
pub fn simplify(path: &[(f64, f64, f64)], tolerance: f64) -> Vec<(f64, f64, f64)> {
    if path.len() <= 2 {
        return path.to_vec();
    }
    let mut keep = vec![false; path.len()];
    keep[0] = true;
    keep[path.len() - 1] = true;
    let mut stack = vec![(0usize, path.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (pa, pb) = (path[a], path[b]);
        let span = (pb.0 - pa.0).max(1e-12);
        let mut worst = (0.0f64, a);
        for (i, p) in path.iter().enumerate().take(b).skip(a + 1) {
            let f = ((p.0 - pa.0) / span).clamp(0.0, 1.0);
            let e = ((pa.1 + (pb.1 - pa.1) * f - p.1).abs()).max((pa.2 + (pb.2 - pa.2) * f - p.2).abs());
            if e > worst.0 {
                worst = (e, i);
            }
        }
        if worst.0 > tolerance {
            keep[worst.1] = true;
            stack.push((a, worst.1));
            stack.push((worst.1, b));
        }
    }
    path.iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| *p).collect()
}
