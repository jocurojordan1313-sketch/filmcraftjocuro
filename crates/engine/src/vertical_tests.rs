//! Vertical multi-camera framing: placement math and the commands end to end.

use std::path::PathBuf;

use filmcraft_media::DemoScene;
use filmcraft_project::{FrameSlot, Framing, ItemId, SequenceSettings, TrackItem};
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::Session;
use crate::media_test_util::{make_movie, tmp_dir};
use crate::vertical::placement;

const WIDE: (f64, f64) = (1920.0, 1080.0);
const TALL: (f64, f64) = (1080.0, 1920.0);
const AUTO: (f64, f64) = (f64::NAN, f64::NAN);

/// The frame point a source point lands on.
fn to_frame(pl: &crate::vertical::Placement, src: (f64, f64), pt: (f64, f64)) -> (f64, f64) {
    (pl.position.0 + (pt.0 - src.0 / 2.0) * pl.scale, pl.position.1 + (pt.1 - src.1 / 2.0) * pl.scale)
}

#[test]
fn a_framed_camera_fills_the_vertical_frame_around_its_point() {
    let f = Framing { x: 0.3, y: 0.5, zoom: 1.0 };
    let pl = placement(WIDE, AUTO, TALL, 1.0, FrameSlot::Full, f).unwrap();
    // the picture covers the whole frame
    let tl = to_frame(&pl, WIDE, (0.0, 0.0));
    let br = to_frame(&pl, WIDE, WIDE);
    assert!(tl.0 <= 0.0 && tl.1 <= 0.0 && br.0 >= TALL.0 && br.1 >= TALL.1, "{tl:?} {br:?}");
    // and the framed point is in the middle
    let c = to_frame(&pl, WIDE, (0.3 * WIDE.0, 0.5 * WIDE.1));
    assert!((c.0 - TALL.0 / 2.0).abs() < 1e-6 && (c.1 - TALL.1 / 2.0).abs() < 1e-6);
    // zooming in makes it bigger
    let closer = placement(WIDE, AUTO, TALL, 1.0, FrameSlot::Full, Framing { zoom: 2.0, ..f }).unwrap();
    assert!(closer.scale > pl.scale);
    assert!(pl.crop.is_none(), "a full-frame clip is not cropped");
}

#[test]
fn a_point_at_the_edge_never_shows_past_the_picture() {
    for x in [0.0, 1.0] {
        let pl = placement(WIDE, AUTO, TALL, 1.0, FrameSlot::Full, Framing { x, y: 0.5, zoom: 1.0 }).unwrap();
        let tl = to_frame(&pl, WIDE, (0.0, 0.0));
        let br = to_frame(&pl, WIDE, WIDE);
        assert!(tl.0 <= 1e-6 && br.0 >= TALL.0 - 1e-6, "x = {x}: {tl:?} {br:?}");
    }
}

#[test]
fn stacked_halves_stay_in_their_half() {
    let f = Framing { x: 0.5, y: 0.4, zoom: 1.6 };
    for (slot, lo, hi) in [(FrameSlot::Top, 0.0, TALL.1 / 2.0), (FrameSlot::Bottom, TALL.1 / 2.0, TALL.1)] {
        let pl = placement(WIDE, AUTO, TALL, 1.0, slot, f).unwrap();
        let (top, bottom) = pl.crop.unwrap();
        // the rows left after the crop land inside the half, and fill it
        let first = to_frame(&pl, WIDE, (0.0, top * WIDE.1)).1;
        let last = to_frame(&pl, WIDE, (0.0, (1.0 - bottom) * WIDE.1)).1;
        assert!((first - lo).abs() < 1e-6 && (last - hi).abs() < 1e-6, "{slot:?}: {first}..{last}");
    }
}

#[test]
fn unusable_sizes_place_nothing() {
    assert!(placement((0.0, 1080.0), AUTO, TALL, 1.0, FrameSlot::Full, Framing::default()).is_none());
    assert!(placement(WIDE, AUTO, (f64::NAN, 1.0), 1.0, FrameSlot::Full, Framing::default()).is_none());
    // a damaged framing is brought back into range instead
    assert!(placement(WIDE, AUTO, TALL, 1.0, FrameSlot::Full, Framing { x: f64::NAN, y: 7.0, zoom: -3.0 }).is_some());
}

// ---------------------------------------------------------------- end to end

const W: u32 = 160;
const H: u32 = 90;

/// Two widescreen cameras in a multi-camera source, edited into a vertical sequence.
fn vertical_session() -> (Session, ItemId) {
    let dir = tmp_dir("mc-vertical");
    let files: Vec<PathBuf> = ["a.mov", "b.mov"].iter().map(|f| dir.join(f)).collect();
    for (f, sc) in files.iter().zip([DemoScene::OceanSunset, DemoScene::CityNight]) {
        make_movie(f, sc, W, H, 48);
    }
    let mut s = Session::default();
    let paths: Vec<String> = files.iter().map(|p: &PathBuf| p.to_string_lossy().into_owned()).collect();
    let r = s.execute("file.import", json!({"paths": paths})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    s.execute("project.select", json!({"items": items})).unwrap();
    let r = s.execute("clip.createMulticam", json!({"items": items, "method": "in", "cameraNames": "track"})).unwrap();
    let src = ItemId(r["sequence"].as_u64().unwrap());
    let mut p = (*s.project).clone();
    let edit = p.new_sequence("Short", SequenceSettings { width: 90, height: 160, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(edit);
    s.execute("source.open", json!({"item": src.0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    s.set_playhead(Tick::ZERO);
    (s, src)
}

fn v(s: &Session, track: usize) -> Vec<TrackItem> {
    s.active_sequence().unwrap().video_tracks.get(track).map(|t| t.items.clone()).unwrap_or_default()
}

fn position_x(it: &TrackItem) -> f64 {
    it.effect("motion").unwrap().vec2_at("position", Tick::ZERO).x
}

#[test]
fn framing_follows_the_camera_when_switching() {
    let (mut s, src) = vertical_session();
    // camera 1 framed on the left of its picture, camera 2 on the right
    s.execute("multicam.setFraming", json!({"camera": 1, "x": 0.2})).unwrap();
    s.execute("multicam.setFraming", json!({"camera": 2, "x": 0.8})).unwrap();
    let cam = s.project.sequence(src).unwrap().multicam.as_ref().unwrap().cameras[1].framing.unwrap();
    assert!(cam.x > 0.5, "stored on the source");
    let left = position_x(&v(&s, 0)[0]);
    assert!(left > 45.0, "the picture moves right to show its left side: {left}");
    s.execute("multicam.switchAngle", json!({"camera": 2})).unwrap();
    let right = position_x(&v(&s, 0)[0]);
    assert!(right < 45.0, "switching to camera 2 applies its framing: {right}");
    let inspect = s.execute("multicam.inspect", json!({})).unwrap();
    assert!(inspect["cameras"][1]["framing"]["x"].as_f64().unwrap() > 0.5);
    // a keyframed Position is never overwritten
    {
        let mut p = (*s.project).clone();
        let id = s.state.active_sequence.unwrap();
        let it = &mut p.sequence_mut(id).unwrap().video_tracks[0].items[0];
        let pos = it.effect_mut("motion").unwrap().param_mut("position").unwrap();
        pos.keyframes.push(filmcraft_project::Keyframe::new(Tick::ZERO, pos.value.clone()));
        s.project = std::sync::Arc::new(p);
    }
    let r = s.execute("multicam.setFraming", json!({"camera": 2, "x": 0.5})).unwrap();
    assert_eq!(r["skippedKeyframed"], 1);
    assert_eq!(position_x(&v(&s, 0)[0]), right);
    assert!(s.execute("multicam.setFraming", json!({"camera": 2, "x": 3.0})).is_err(), "out of range");
}

#[test]
fn stacking_shows_two_cameras_and_unstacking_puts_one_back() {
    let (mut s, _) = vertical_session();
    let before = s.render_program(1.0).unwrap().over_black_rgba8();
    let r = s.execute("multicam.stack", json!({"topCamera": 2, "bottomCamera": 1})).unwrap();
    let (bottom, top) = (&v(&s, 0)[0], &v(&s, 1)[0]);
    assert_eq!(bottom.multicam.unwrap().slot, FrameSlot::Bottom);
    assert_eq!((top.multicam.unwrap().slot, top.multicam.unwrap().angle), (FrameSlot::Top, 1));
    assert_eq!((top.start, top.duration), (bottom.start, bottom.duration));
    assert_eq!(r["top"]["clip"], top.id.0);
    assert!(top.link.is_none(), "the copy is not linked to the sound");
    // the picture changed and both halves are drawn
    let img = s.render_program(1.0).unwrap();
    let px = img.over_black_rgba8();
    assert_ne!(px, before);
    let row_lit = |y: usize| (0..90).any(|x| px[(y * 90 + x) * 4..][..3].iter().any(|c| *c > 8));
    assert!(row_lit(5) && row_lit(154), "top and bottom halves both show a camera");
    assert!(s.execute("multicam.stack", json!({})).is_err(), "already stacked");
    // switching while stacked keeps the clip in its half
    s.execute("multicam.switchAngle", json!({"camera": 2})).unwrap();
    assert_eq!(v(&s, 0)[0].multicam.unwrap().slot, FrameSlot::Bottom);
    s.execute("multicam.unstack", json!({"keep": "top"})).unwrap();
    assert!(v(&s, 1).is_empty(), "the top copy is gone");
    let kept = &v(&s, 0)[0];
    assert_eq!((kept.multicam.unwrap().slot, kept.multicam.unwrap().angle), (FrameSlot::Full, 1));
    assert!(kept.effect("crop").is_none(), "the half-frame crop went with it");
    let row_lit_after = {
        let px = s.render_program(1.0).unwrap().over_black_rgba8();
        (0..90).any(|x| px[(5 * 90 + x) * 4..][..3].iter().any(|c| *c > 8)) && (0..90).any(|x| px[(154 * 90 + x) * 4..][..3].iter().any(|c| *c > 8))
    };
    assert!(row_lit_after, "one camera fills the whole frame again");
}

/// A face track that sits at `x0` for the first second and at `x1` after it.
fn face_track(x0: f32, x1: f32) -> filmcraft_project::FaceTrack {
    let samples = (0..16).map(|i| [i as f32 * 0.125, if i < 8 { x0 } else { x1 }, 0.4, 0.3]).collect();
    filmcraft_project::FaceTrack { samples, dead_zone: 0.03, smoothing: 0.1 }
}

#[test]
fn a_camera_with_a_face_track_keyframes_its_clips_along_the_face() {
    let (mut s, src) = vertical_session();
    {
        let mut p = (*s.project).clone();
        p.sequence_mut(src).unwrap().multicam.as_mut().unwrap().cameras[0].faces = Some(face_track(0.3, 0.7));
        s.project = std::sync::Arc::new(p);
    }
    let r = s.execute("multicam.reframe", json!({})).unwrap();
    assert_eq!(r["reframed"], 1);
    let it = v(&s, 0)[0].clone();
    let pos = it.effect("motion").unwrap().param("position").unwrap();
    assert!(pos.keyframes.len() >= 2, "the face moved, so Position is keyframed");
    // keyframes are timed in the clip's media time, inside the part of the source it shows
    let (lo, hi) = (it.source_in, it.source_out());
    assert!(
        pos.keyframes.iter().all(|k| k.time >= lo && k.time <= hi),
        "{:?} outside {lo:?}..{hi:?}",
        pos.keyframes.iter().map(|k| k.time).collect::<Vec<_>>()
    );
    // the face moves right, so the picture moves left
    let x = |t: Tick| pos.vec2_at(t).x;
    assert!(x(it.source_in) > x(it.source_out()), "{} then {}", x(it.source_in), x(it.source_out()));
    // a keyframed clip of a following camera is still reframed (its keyframes are the follow's)
    {
        let mut p = (*s.project).clone();
        p.sequence_mut(src).unwrap().multicam.as_mut().unwrap().cameras[0].faces = Some(face_track(0.7, 0.3));
        s.project = std::sync::Arc::new(p);
    }
    s.execute("multicam.reframe", json!({})).unwrap();
    let it = v(&s, 0)[0].clone();
    let pos = it.effect("motion").unwrap().param("position").unwrap();
    assert!(pos.vec2_at(it.source_in).x < pos.vec2_at(it.source_out()).x, "the new path replaced the old keyframes");
    // stop following: the keyframes go
    s.execute("multicam.trackFaces", json!({"camera": 1, "sequence": src.0, "clear": true})).unwrap();
    let it = v(&s, 0)[0].clone();
    assert!(!it.effect("motion").unwrap().param("position").unwrap().is_animated());
    assert!(s.project.sequence(src).unwrap().multicam.as_ref().unwrap().cameras[0].faces.is_none());
}

#[test]
fn following_a_clip_without_a_face_changes_nothing() {
    let (mut s, _) = vertical_session();
    // a plain clip of generated footage (no people in it)
    let item = s.project.sequence(v(&s, 0)[0].item).unwrap().video_tracks[0].items[0].item;
    let mut p = (*s.project).clone();
    let edit = p.new_sequence("Plain", SequenceSettings { width: 90, height: 160, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(edit);
    s.execute("source.open", json!({"item": item.0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    let clip = v(&s, 0)[0].clone();
    let r = s.execute("clip.followFace", json!({"clips": [clip.id.0], "wait": true, "rate": 2})).unwrap();
    assert_eq!(r["applied"]["followed"][0]["picturesWithFace"], 0, "{r}");
    assert_eq!(r["applied"]["followed"][0]["keyframes"], 0);
    assert_eq!(v(&s, 0)[0].effects, clip.effects, "nothing was keyframed");
    assert!(s.execute("clip.followFace", json!({"clips": [clip.id.0], "zoom": 50})).is_err(), "zoom out of range");
}

#[test]
fn a_social_safe_area_moves_a_followed_face_into_the_clear_part_of_the_frame() {
    let (mut s, src) = vertical_session();
    {
        let mut p = (*s.project).clone();
        p.sequence_mut(src).unwrap().multicam.as_mut().unwrap().cameras[0].faces = Some(face_track(0.5, 0.5));
        s.project = std::sync::Arc::new(p);
    }
    s.execute("multicam.reframe", json!({})).unwrap();
    let x_at = |s: &Session| {
        let it = v(s, 0)[0].clone();
        it.effect("motion").unwrap().param("position").unwrap().vec2_at(it.source_in).x
    };
    let plain = x_at(&s);
    // the app's buttons run down the right, so the face goes a little left of centre
    let r = s.execute("sequence.setSafeArea", json!({"platform": "tiktok"})).unwrap();
    assert_eq!(r["reframedClips"], 1, "{r}");
    assert_eq!(s.active_sequence().unwrap().safe_area, Some(filmcraft_project::social::SocialPlatform::TikTok));
    assert!(x_at(&s) < plain, "{} then {}", plain, x_at(&s));
    // off: back to the plain centre
    s.execute("sequence.setSafeArea", json!({"platform": "off"})).unwrap();
    assert!((x_at(&s) - plain).abs() < 1e-6);
    assert!(s.execute("sequence.setSafeArea", json!({"platform": "myspace"})).is_err());
}
