use crate::track::{PathSettings, camera_path, simplify, subject};
use crate::{Detector, Face};

fn face(x: f32, y: f32, size: f32) -> Face {
    Face { x, y, w: size, h: size * 1.3, score: 0.9 }
}

#[test]
fn bundled_model_loads_and_finds_nothing_in_a_flat_picture() {
    let d = Detector::builtin().expect("bundled model");
    let grey = vec![0.5f32; 320 * 180 * 4];
    assert!(d.detect(&grey, 320, 180).expect("runs").is_empty());
    // portrait and tiny pictures run too (the anchors follow the picture's shape)
    assert!(d.detect(&vec![0.2f32; 90 * 160 * 4], 90, 160).is_ok());
    assert!(d.detect(&[0.0; 16], 2, 2).is_err());
}

#[test]
fn damaged_model_files_are_errors_not_panics() {
    let good = include_bytes!("../model/ultraface-rfb.bgfd");
    for cut in [0, 7, 8, 12, 13, 100, 5000, good.len() / 2, good.len() - 1] {
        assert!(Detector::from_bytes(&good[..cut]).is_err(), "cut at {cut}");
    }
    let mut bad = good.to_vec();
    // first op: a convolution whose input channel count is absurd
    bad[12 + 4 + 8..12 + 4 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(Detector::from_bytes(&bad).is_err());
    let mut wrong_input = good.to_vec();
    // first convolution expects 3 channels; claim 16 and the run must refuse the picture
    wrong_input[12 + 4 + 8..12 + 4 + 12].copy_from_slice(&16u32.to_le_bytes());
    if let Ok(d) = Detector::from_bytes(&wrong_input) {
        assert!(d.detect(&vec![0.5; 64 * 64 * 4], 64, 64).is_err());
    }
}

#[test]
fn subject_is_the_person_on_screen_most() {
    // a large face all along, a small one that comes and goes, and a stray detection
    let samples: Vec<_> = (0..40)
        .map(|i| {
            let mut v = vec![face(0.3 + i as f32 * 0.002, 0.4, 0.2)];
            if i % 3 == 0 {
                v.push(face(0.8, 0.5, 0.08));
            }
            if i == 7 {
                v.push(face(0.1, 0.9, 0.05));
            }
            (i as f64 * 0.25, v)
        })
        .collect();
    let picked = subject(&samples);
    assert!(picked.iter().all(|f| f.is_some_and(|f| f.x < 0.5 && f.w > 0.1)));
}

#[test]
fn camera_holds_still_through_small_moves_and_glides_after_big_ones() {
    let times: Vec<f64> = (0..80).map(|i| i as f64 * 0.25).collect();
    // jitter within the dead zone for 10 s, then a lean to the right that stays
    let faces: Vec<_> =
        times.iter().enumerate().map(|(i, _)| Some(if i < 40 { (0.5 + if i % 2 == 0 { 0.01 } else { -0.01 }, 0.4) } else { (0.7, 0.4) })).collect();
    let path = camera_path(&times, &faces, PathSettings::default());
    assert_eq!(path.len(), times.len());
    let first: Vec<f64> = path[..30].iter().map(|p| p.1).collect();
    let spread = first.iter().cloned().fold(f64::MIN, f64::max) - first.iter().cloned().fold(f64::MAX, f64::min);
    assert!(spread < 1e-9, "the camera moved for jitter: {spread}");
    assert!((path[79].1 - 0.7).abs() < 0.01, "the camera reached the new position");
    // the move is a glide, not a cut: no step between samples takes more than a part of it
    let biggest = path.windows(2).map(|w| (w[1].1 - w[0].1).abs()).fold(0.0, f64::max);
    assert!(biggest < 0.2 * 0.5, "step {biggest}");
}

#[test]
fn missed_faces_are_bridged_and_no_face_gives_no_path() {
    let times = [0.0, 0.25, 0.5, 0.75];
    assert!(camera_path(&times, &[None, None, None, None], PathSettings::default()).is_empty());
    let path = camera_path(&times, &[None, Some((0.3, 0.3)), None, Some((0.3, 0.3))], PathSettings::default());
    assert!(path.iter().all(|p| (p.1 - 0.3).abs() < 1e-9));
}

#[test]
fn simplified_path_stays_within_tolerance() {
    let path: Vec<(f64, f64, f64)> = (0..200).map(|i| (i as f64 * 0.1, 0.5 + 0.2 * (i as f64 * 0.05).sin(), 0.4)).collect();
    let tol = 0.003;
    let kept = simplify(&path, tol);
    assert!(kept.len() < path.len() / 3);
    assert_eq!(kept.first(), path.first());
    assert_eq!(kept.last(), path.last());
    for p in &path {
        let j = kept.iter().position(|k| k.0 >= p.0).unwrap();
        let (a, b) = if j == 0 { (kept[0], kept[0]) } else { (kept[j - 1], kept[j]) };
        let f = if b.0 > a.0 { (p.0 - a.0) / (b.0 - a.0) } else { 0.0 };
        assert!((a.1 + (b.1 - a.1) * f - p.1).abs() <= tol + 1e-9);
    }
}
