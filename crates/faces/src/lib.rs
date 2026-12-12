//! On-device face detection and smoothed face paths, for reframing a picture around a speaker.
//!
//! - [`Detector`] finds faces in a picture with UltraFace RFB-320 (Linzaer, MIT licence; see
//!   `model/README.md`), run in plain Rust on the CPU: no runtime library, nothing downloaded.
//!   The model ships inside the crate as `model/ultraface-rfb.bgfd`, converted from the original
//!   ONNX file by `model/convert.py`.
//! - [`track`] follows one person through the detections of a clip ([`track::subject`]) and turns
//!   their face centre into a calm camera path ([`track::camera_path`]): small movements are
//!   ignored, larger ones become smooth glides, and the path is thinned to the few points that
//!   keyframes need ([`track::simplify`]).
//!
//! Positions are fractions of the picture (0 = left or top edge, 1 = right or bottom edge), so they
//! hold at any resolution.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod net;
#[cfg(test)]
mod tests;
pub mod track;

use std::sync::OnceLock;

use net::{LEVELS, Net, Tensor};

/// A face: the centre and size of its box, as fractions of the picture, and the detector's
/// confidence (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub score: f32,
}

impl Face {
    fn corners(&self) -> (f32, f32, f32, f32) {
        (self.x - self.w / 2.0, self.y - self.h / 2.0, self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    /// Overlap of two boxes: shared area over combined area, 0..1.
    pub fn iou(&self, o: &Face) -> f32 {
        let (a0, a1, a2, a3) = self.corners();
        let (b0, b1, b2, b3) = o.corners();
        let iw = (a2.min(b2) - a0.max(b0)).max(0.0);
        let ih = (a3.min(b3) - a1.max(b1)).max(0.0);
        let inter = iw * ih;
        let union = self.w * self.h + o.w * o.h - inter;
        if union > 0.0 { inter / union } else { 0.0 }
    }
}

/// The face detector. [`Detector::builtin`] loads the bundled model once.
pub struct Detector {
    net: Net,
}

/// The bundled model (see `model/README.md`).
const MODEL: &[u8] = include_bytes!("../model/ultraface-rfb.bgfd");

/// Anchor box sizes per output level, in network input pixels, and each level's stride. These come
/// with the model (UltraFace's published prior boxes).
const MIN_BOXES: [&[f32]; LEVELS] = [&[10.0, 16.0, 24.0], &[32.0, 48.0], &[64.0, 96.0], &[128.0, 192.0, 256.0]];
const CENTER_VARIANCE: f32 = 0.1;
const SIZE_VARIANCE: f32 = 0.2;

/// Longer side of the picture the network sees. Faces down to about 3% of the picture height are
/// found at this size.
pub const INPUT_LONG_SIDE: usize = 320;
/// Faces less sure than this are dropped. Real faces in test footage score above 0.9; glare and
/// shelf clutter reached 0.8.
pub const MIN_SCORE: f32 = 0.85;
/// Width over height, in pixels, a face box may have. Faces are a little taller than wide; the
/// false boxes seen on sunsets and shelves were much wider.
const FACE_ASPECT: (f32, f32) = (0.45, 1.25);
const NMS_IOU: f32 = 0.3;

impl Detector {
    /// The bundled detector, read once. An error means the bundled model is damaged.
    pub fn builtin() -> Result<&'static Detector, String> {
        static D: OnceLock<Result<Detector, String>> = OnceLock::new();
        D.get_or_init(|| Detector::from_bytes(MODEL)).as_ref().map_err(Clone::clone)
    }

    /// A detector from a `.bgfd` model file's bytes.
    pub fn from_bytes(b: &[u8]) -> Result<Detector, String> {
        Ok(Detector { net: Net::parse(b)? })
    }

    /// The faces in a `w` × `h` picture given as display-encoded (sRGB-like) RGBA values from 0 to
    /// 1, four per pixel, most confident first. A picture whose data is shorter than `w` × `h`
    /// pixels, or that is too small, is an error.
    pub fn detect(&self, rgba: &[f32], w: usize, h: usize) -> Result<Vec<Face>, String> {
        if w < 8 || h < 8 || rgba.len() < w * h * 4 {
            return Err("the picture is too small".into());
        }
        let (nw, nh) = input_size(w, h);
        let input = prepare(rgba, w, h, nw, nh);
        let heads = self.net.run(input)?;
        let mut faces = decode(&heads, nw, nh);
        faces.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(nms(faces))
    }
}

/// The network input size for a `w` × `h` picture: the longer side [`INPUT_LONG_SIDE`], the aspect
/// kept, the shorter side at least 64.
fn input_size(w: usize, h: usize) -> (usize, usize) {
    let long = w.max(h) as f64;
    let k = INPUT_LONG_SIDE as f64 / long;
    let side = |v: usize| ((v as f64 * k).round() as usize).max(64);
    (side(w), side(h))
}

/// Area-average the picture down to `nw` × `nh` and normalise as UltraFace was trained:
/// `(v·255 − 127) / 128`, channels R, G, B.
fn prepare(rgba: &[f32], w: usize, h: usize, nw: usize, nh: usize) -> Tensor {
    let mut data = vec![0.0f32; 3 * nw * nh];
    let (sx, sy) = (w as f32 / nw as f32, h as f32 / nh as f32);
    for y in 0..nh {
        let (y0, y1) = ((y as f32 * sy) as usize, (((y + 1) as f32 * sy).ceil() as usize).clamp(1, h));
        for x in 0..nw {
            let (x0, x1) = ((x as f32 * sx) as usize, (((x + 1) as f32 * sx).ceil() as usize).clamp(1, w));
            let mut acc = [0.0f32; 3];
            let mut n = 0.0f32;
            // a box of at most a few source pixels across, sampled every other pixel when large
            let step = ((x1 - x0).max(y1 - y0) / 4).max(1);
            for yy in (y0.min(h - 1)..y1).step_by(step) {
                for xx in (x0.min(w - 1)..x1).step_by(step) {
                    let p = &rgba[(yy * w + xx) * 4..][..3];
                    for c in 0..3 {
                        acc[c] += if p[c].is_finite() { p[c].clamp(0.0, 1.0) } else { 0.0 };
                    }
                    n += 1.0;
                }
            }
            for c in 0..3 {
                let v = if n > 0.0 { acc[c] / n } else { 0.0 };
                data[(c * nh + y) * nw + x] = (v * 255.0 - 127.0) / 128.0;
            }
        }
    }
    Tensor { c: 3, h: nh, w: nw, data }
}

/// Turn the head outputs into faces: softmax scores, anchor boxes decoded with the model's
/// variances. Anchors sit at the centre of each output cell (cell size = picture / cells).
fn decode(heads: &net::Heads, nw: usize, nh: usize) -> Vec<Face> {
    let mut out = Vec::new();
    for lvl in 0..LEVELS {
        let (s, b) = (&heads.scores[lvl], &heads.boxes[lvl]);
        let na = MIN_BOXES[lvl].len();
        let (fh, fw) = (s.h, s.w);
        if s.c != 2 * na || b.c != 4 * na || (b.h, b.w) != (fh, fw) || fh == 0 || fw == 0 {
            continue;
        }
        let plane = fh * fw;
        for j in 0..fh {
            for i in 0..fw {
                let cell = j * fw + i;
                for (a, mb) in MIN_BOXES[lvl].iter().enumerate() {
                    let (s0, s1) = (s.data[(2 * a) * plane + cell], s.data[(2 * a + 1) * plane + cell]);
                    let m = s0.max(s1);
                    let score = (s1 - m).exp() / ((s0 - m).exp() + (s1 - m).exp());
                    if !(score >= MIN_SCORE) {
                        continue;
                    }
                    let px = ((i as f32 + 0.5) / fw as f32).clamp(0.0, 1.0);
                    let py = ((j as f32 + 0.5) / fh as f32).clamp(0.0, 1.0);
                    let pw = (mb / nw as f32).clamp(0.0, 1.0);
                    let ph = (mb / nh as f32).clamp(0.0, 1.0);
                    let r = |k: usize| b.data[(4 * a + k) * plane + cell];
                    let x = r(0) * CENTER_VARIANCE * pw + px;
                    let y = r(1) * CENTER_VARIANCE * ph + py;
                    let w = (r(2) * SIZE_VARIANCE).exp() * pw;
                    let h = (r(3) * SIZE_VARIANCE).exp() * ph;
                    let aspect = w * nw as f32 / (h * nh as f32);
                    let face_shaped = aspect >= FACE_ASPECT.0 && aspect <= FACE_ASPECT.1;
                    if [x, y, w, h].iter().all(|v| v.is_finite()) && w > 0.0 && h > 0.0 && face_shaped {
                        out.push(Face { x, y, w, h, score });
                    }
                }
            }
        }
    }
    out
}

/// Keep the most confident of each group of overlapping boxes (input sorted, most confident
/// first). At most 64 faces are kept.
fn nms(sorted: Vec<Face>) -> Vec<Face> {
    let mut keep: Vec<Face> = Vec::new();
    for f in sorted {
        if keep.len() >= 64 {
            break;
        }
        if keep.iter().all(|k| k.iou(&f) <= NMS_IOU) {
            keep.push(f);
        }
    }
    keep
}
