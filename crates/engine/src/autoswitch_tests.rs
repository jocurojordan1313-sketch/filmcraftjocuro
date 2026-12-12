//! Auto-switching cameras on talking and pauses: the listening rule, and the command end to end.

use std::path::{Path, PathBuf};
use std::process::Command;

use filmcraft_project::ItemId;
use serde_json::json;

use crate::Session;
use crate::autoswitch::{Listen, levels, talk_starts};

/// Levels of `secs` seconds that are loud where `talking(t)` and quiet elsewhere (10 ms windows).
fn pattern(secs: f64, talking: impl Fn(f64) -> bool) -> Vec<f32> {
    (0..(secs * 100.0) as usize).map(|i| if talking(i as f64 / 100.0) { -20.0 + (i % 7) as f32 } else { -65.0 + (i % 3) as f32 }).collect()
}

#[test]
fn a_cut_lands_just_before_talking_starts_again_after_each_pause() {
    // talk 2 s, pause 1 s, repeated
    let db = pattern(12.0, |t| t % 3.0 < 2.0);
    let cuts = talk_starts(&db, Listen::default()).unwrap();
    assert_eq!(cuts.len(), 3, "{cuts:?}");
    for (c, want) in cuts.iter().zip([3.0, 6.0, 9.0]) {
        assert!((c - (want - 0.1)).abs() < 0.02, "{cuts:?}");
    }
}

#[test]
fn short_breaths_are_not_pauses_and_shots_keep_their_minimum_length() {
    // 0.2 s gaps inside talking: one long stretch, no cuts
    let db = pattern(10.0, |t| t % 1.0 < 0.8);
    assert_eq!(talk_starts(&db, Listen::default()).unwrap(), Vec::<f64>::new());
    // talk 0.6 s, pause 0.6 s: a cut every 1.2 s would be too quick at a 1.5 s minimum shot
    let db = pattern(12.0, |t| t % 1.2 < 0.6);
    let cuts = talk_starts(&db, Listen::default()).unwrap();
    assert!(!cuts.is_empty());
    assert!(cuts.windows(2).all(|w| w[1] - w[0] >= 1.5 - 1e-9), "{cuts:?}");
    assert!(cuts[0] >= 1.5 - 1e-9, "the first shot is long enough too: {cuts:?}");
}

#[test]
fn silence_or_a_steady_sound_has_nothing_to_switch_on() {
    assert_eq!(talk_starts(&vec![-90.0; 500], Listen::default()), None);
    assert_eq!(talk_starts(&vec![-20.0; 500], Listen::default()), None);
    assert_eq!(talk_starts(&[], Listen::default()), None);
    assert_eq!(talk_starts(&[f32::NAN; 50], Listen::default()), None);
}

#[test]
fn levels_are_ten_millisecond_windows_in_db() {
    let loud = vec![0.5f32; 1600];
    let l = levels(&loud);
    assert_eq!(l.len(), 10);
    assert!((l[0] - 20.0 * 0.5f32.log10()).abs() < 0.01);
    assert!(levels(&[0.0; 160])[0] < -100.0, "silence is very low, not minus infinity");
}

fn ff(ffmpeg: &Path, args: &[&str]) -> bool {
    Command::new(ffmpeg).args(["-v", "error", "-y"]).args(args).status().map(|s| s.success()).unwrap_or(false)
}

/// Two 10 s cameras with the same sound: noise for 2 s, quiet for 1 s, over and over.
fn cameras() -> Option<(PathBuf, PathBuf)> {
    let ffmpeg = filmcraft_testkit::ffmpeg_or_skip("autoswitch fixtures")?;
    let dir = filmcraft_testkit::fixtures_dir("autoswitch");
    let cam = |name: &str, src: &str| {
        filmcraft_testkit::fixtures::generate(&dir.join(name), |tmp| {
            let t = tmp.to_string_lossy();
            let video = format!("{src}=s=320x180:r=24:d=10");
            ff(
                &ffmpeg,
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    &video,
                    "-f",
                    "lavfi",
                    "-i",
                    "anoisesrc=d=10:c=pink:r=48000:a=0.3:s=5",
                    "-filter:a",
                    "volume='if(lt(mod(t\\,3)\\,2)\\,1\\,0.001)':eval=frame",
                    "-c:v",
                    "mjpeg",
                    "-q:v",
                    "8",
                    "-c:a",
                    "pcm_s16le",
                    "-ac",
                    "1",
                    "-shortest",
                    &t,
                ],
            )
        })
    };
    Some((cam("talkA.mov", "testsrc2")?, cam("talkB.mov", "smptebars")?))
}

#[test]
fn auto_switch_takes_turns_at_each_pause_in_one_undo_step() {
    let Some((a, b)) = cameras() else { return };
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    s.execute("project.select", json!({"items": items})).unwrap();
    let mc = s.execute("clip.createMulticam", json!({"items": items, "method": "in", "name": "Talk"})).unwrap();
    let source = mc["sequence"].as_u64().unwrap();
    s.execute("file.newSequence", json!({"name": "Vertical", "width": 1080, "height": 1920, "fps": 24})).unwrap();
    s.execute("timeline.place", json!({"item": source, "track": "V1", "seconds": 0, "insert": false})).unwrap();
    let before = s.project.clone();
    let out = s.execute("multicam.autoSwitch", json!({})).unwrap();
    assert_eq!(out["cuts"], 3, "{out}");
    let q = s.active_sequence().unwrap();
    let mut pieces: Vec<_> = q.video_tracks[0].items.iter().filter(|i| i.item == ItemId(source)).collect();
    pieces.sort_by_key(|i| i.start);
    assert_eq!(pieces.len(), 4, "four shots");
    let angles: Vec<u32> = pieces.iter().map(|i| i.multicam.unwrap().angle).collect();
    assert_eq!(angles, vec![0, 1, 0, 1], "the cameras take turns");
    for (p, want) in pieces[1..].iter().zip([3.0, 6.0, 9.0]) {
        let at = p.start.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
        assert!((at - (want - 0.1)).abs() < 0.1, "cut at {at}, wanted about {want}");
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.sequence(s.state.active_sequence.unwrap()), before.sequence(s.state.active_sequence.unwrap()), "one undo step");
}

#[test]
fn auto_switch_needs_a_multicam_clip_and_sane_settings() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Empty"})).unwrap();
    assert!(s.execute("multicam.autoSwitch", json!({})).is_err());
    assert!(s.execute("multicam.autoSwitch", json!({"minShot": -1})).is_err());
}
