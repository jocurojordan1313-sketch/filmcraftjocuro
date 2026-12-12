//! Background transcription and Bin Goblin's transcript clean-up.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use crate::Session;
use craft_asr::transcribe::FixedTranscriber;
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_time::Tick;

/// The demo project with a fake transcriber for its first A1 clip:
/// "Hello um this fucking class" · 1.2 s pause · "is sooo shitty ass." where "sooo" is held 1.5 s.
fn session() -> (Session, ItemId) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a = &q.audio_tracks[0].items[0];
    let (item, sin) = (a.item, a.source_in);
    let sec = |x: f64| sin + Tick::from_seconds_f64(x);
    let mut t = Transcript { language: "en".into(), ..Default::default() };
    for (text, a, b) in [
        ("Hello", 0.1, 0.3),
        ("um", 0.35, 0.55),
        ("this", 0.6, 0.75),
        ("fucking", 0.8, 1.1),
        ("class.", 1.15, 1.4),
        ("Is", 2.6, 2.75),
        ("sooo", 2.8, 4.3),
        ("shitty", 4.35, 4.6),
        ("ass.", 4.62, 4.8),
    ] {
        t.words.push(Word::new(text, sec(a), sec(b)));
    }
    t.normalize();
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(t), id: "fixed".into() }));
    (s, item)
}

fn transcribed() -> Session {
    let (mut s, item) = session();
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    s
}

fn words(s: &mut Session) -> Vec<String> {
    let r = s.execute("transcript.inspect", json!({})).unwrap();
    r["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap().to_string()).collect()
}

fn duration(s: &Session) -> f64 {
    s.active_sequence().unwrap().duration().0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64
}

/// Runs `poll_persistence` until the job has finished, at most 20 s.
fn wait_for(s: &mut Session, job: u64) {
    let t0 = std::time::Instant::now();
    loop {
        s.poll_persistence();
        let done = s.jobs.iter().find(|j| j.id == job).is_some_and(|j| j.progress.finished.load(Ordering::Acquire));
        if done && s.transcriptions.is_empty() {
            return;
        }
        assert!(t0.elapsed().as_secs() < 20, "the background transcription did not finish");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_background_transcription_saves_its_transcript_as_one_undo_step() {
    let (mut s, item) = session();
    let r = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap();
    let job = r["job"].as_u64().expect("a job id");
    assert_eq!(r["running"], true);
    wait_for(&mut s, job);
    assert!(s.project.transcripts.contains_key(&item), "saved when it finished");
    let j = s.jobs.iter().find(|j| j.id == job).unwrap();
    assert!(j.progress.error.lock().unwrap().is_none());
    assert_eq!(words(&mut s).len(), 9);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.project.transcripts.contains_key(&item), "one undo takes the transcript away");
}

/// Works until released or cancelled.
struct Held {
    release: Arc<AtomicBool>,
}

impl craft_asr::transcribe::Transcriber for Held {
    fn id(&self) -> String {
        "held".into()
    }
    fn transcribe(
        &self,
        _: &[f32],
        _: &craft_asr::transcribe::Options,
        progress: craft_asr::transcribe::ProgressFn<'_>,
    ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
        while !self.release.load(Ordering::SeqCst) {
            if !progress(0.25, "held") {
                return Err(craft_asr::transcribe::SpeechError::Io("cancelled".into()));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(craft_asr::transcribe::Transcript { language: "en".into(), words: vec![], speakers: vec![], source: self.id() })
    }
}

#[test]
fn a_cancelled_background_transcription_saves_nothing_and_the_editor_keeps_working() {
    let (mut s, item) = session();
    let release = Arc::new(AtomicBool::new(false));
    s.transcriber = Some(Arc::new(Held { release: release.clone() }));
    let r = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap();
    let job = r["job"].as_u64().unwrap();
    assert_eq!(crate::transcript::running_job(&s), Some(job));
    // the editor answers while it runs, and a second one is refused
    s.execute("sequence.inspect", json!({})).unwrap();
    assert!(s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).is_err());
    let progress = s.jobs.iter().find(|j| j.id == job).unwrap().progress.clone();
    progress.cancel.store(true, Ordering::SeqCst);
    wait_for(&mut s, job);
    assert!(!s.project.transcripts.contains_key(&item), "a cancelled transcription stores nothing");
    assert!(crate::transcript::running_job(&s).is_none());
    release.store(true, Ordering::SeqCst);
}

#[test]
fn a_transcription_for_another_project_is_not_saved() {
    let (mut s, item) = session();
    let release = Arc::new(AtomicBool::new(false));
    s.transcriber = Some(Arc::new(Held { release: release.clone() }));
    let job = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    release.store(true, Ordering::SeqCst);
    wait_for(&mut s, job);
    assert!(s.project.transcripts.is_empty(), "the other project gets nothing");
}

#[test]
fn pauses_are_shortened_to_a_natural_length_by_default() {
    let mut s = transcribed();
    let before = duration(&s);
    let r = s.execute("transcript.removePauses", json!({})).unwrap();
    // only the 1.2 s pause is longer than 0.8 s; it is left at 0.6 s
    assert_eq!(r["removed"], 1, "{r}");
    let cut = before - duration(&s);
    assert!((cut - 0.6).abs() < 0.1, "1.2 s became about 0.6 s: cut {cut}");
    assert!(s.execute("transcript.removePauses", json!({"minSeconds": 0.5, "targetSeconds": 0.9})).is_err(), "target longer than the limit");
}

#[test]
fn the_dialogs_remember_their_settings() {
    let mut s = transcribed();
    s.execute("transcript.removePauses", json!({"minSeconds": 1.0, "targetSeconds": 0.4, "remember": true})).unwrap();
    assert_eq!(s.prefs.text_cleanup.pause_target, 0.4);
    assert_eq!(s.prefs.text_cleanup.pause_longer_than, 1.0);
    s.execute("transcript.removeFillers", json!({"fillers": "um, you know", "remember": true})).unwrap();
    assert_eq!(s.prefs.text_cleanup.fillers, ["um", "you know"]);
    // without `remember` (scripts), the settings stay
    s.execute("transcript.shortenLongWords", json!({"maxSeconds": 2.0})).unwrap();
    assert_eq!(s.prefs.text_cleanup.word_max, 1.0);
    s.execute("textCleanup.reset", json!({})).unwrap();
    assert_eq!(s.prefs.text_cleanup, crate::text_cleanup::CleanupPrefs::default());
}

#[test]
fn fillers_come_from_a_list_or_a_comma_separated_string() {
    let mut s = transcribed();
    let r = s.execute("transcript.removeFillers", json!({"fillers": "hello,  um"})).unwrap();
    assert_eq!(r["removed"], 2, "{r}");
    assert!(!words(&mut s).iter().any(|w| w == "Hello" || w == "um"));
}

#[test]
fn curse_word_patterns_match_whole_words_starts_or_anywhere() {
    use crate::text_cleanup::curse_match;
    assert!(curse_match("*fuck*", "motherfucker"));
    assert!(curse_match("shit*", "shitty"));
    assert!(!curse_match("shit*", "bullshit"));
    assert!(curse_match("ass", "ass"));
    assert!(!curse_match("ass", "class"), "a plain word matches only itself");
    assert!(!curse_match("ass", "assess"));
    assert!(!curse_match("**", "anything"));
}

#[test]
fn curse_words_can_be_cut_out_or_muted() {
    let mut s = transcribed();
    let before = duration(&s);
    let r = s.execute("transcript.cleanCurseWords", json!({"action": "remove"})).unwrap();
    assert_eq!(r["words"], 3, "fucking, shitty and ass, not class: {r}");
    assert!(duration(&s) < before);
    assert_eq!(words(&mut s), ["Hello", "um", "this", "class.", "Is", "sooo"]);

    let mut s = transcribed();
    let r = s.execute("transcript.cleanCurseWords", json!({"action": "mute"})).unwrap();
    assert_eq!(r["words"], 3, "{r}");
    assert_eq!(duration(&s), before, "muting keeps the timing");
    let q = s.active_sequence().unwrap();
    assert!(q.audio_tracks.iter().flat_map(|t| &t.items).filter(|i| !i.enabled).count() >= 3, "the sound under each is off");
    q.check().unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().audio_tracks.iter().flat_map(|t| &t.items).all(|i| i.enabled), "one undo turns it back on");
}

/// A short WAV tone, for a bleep sound of the user's own.
fn tone(seconds: f64) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures/text_cleanup");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("tone-{seconds}.wav"));
    let rate = 48_000u32;
    let n = (rate as f64 * seconds) as usize;
    let data: Vec<u8> = (0..n).flat_map(|i| (((i as f64 * 0.13).sin() * 8000.0) as i16).to_le_bytes()).collect();
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    for v in [1u16, 1] {
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    for v in [2u16, 16] {
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(&path, wav).unwrap();
    path
}

#[test]
fn curse_words_are_bleeped_with_your_own_sound_on_a_bleeps_track() {
    let mut s = transcribed();
    let before = duration(&s);
    let tracks = s.active_sequence().unwrap().audio_tracks.len();
    // a 0.2 s sound: words longer than that get it again, back to back
    let sound = tone(0.2);
    let r = s.execute("transcript.cleanCurseWords", json!({"action": "bleep", "sound": sound.to_string_lossy(), "gainDb": -10.0})).unwrap();
    assert_eq!(r["words"], 3, "{r}");
    assert_eq!(duration(&s), before);
    let q = s.active_sequence().unwrap();
    assert_eq!(q.audio_tracks.len(), tracks + 1, "a new track for the bleeps");
    let bleeps = q.audio_tracks.iter().find(|t| t.name == "Bleeps").expect("the Bleeps track");
    // fucking 0.3 s → 2, shitty 0.25 s → 2, ass 0.18 s → 1 (frame-snapped, so allow one either way)
    assert!((4..=6).contains(&bleeps.items.len()), "{} bleep pieces", bleeps.items.len());
    assert!(bleeps.items.iter().all(|i| i.gain_db == -10.0 && i.duration <= Tick::from_seconds_f64(0.21)));
    q.check().unwrap();
    // the curse words' own sound is off
    let off = q.audio_tracks.iter().filter(|t| t.name != "Bleeps").flat_map(|t| &t.items).filter(|i| !i.enabled).count();
    assert!(off >= 3);
    // one undo takes it all back
    s.execute("edit.undo", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.audio_tracks.len(), tracks);
    assert!(q.audio_tracks.iter().flat_map(|t| &t.items).all(|i| i.enabled));
    // a sound file that isn't there is refused before anything changes
    assert!(s.execute("transcript.cleanCurseWords", json!({"action": "bleep", "sound": "/nowhere/bleep.wav"})).is_err());
    assert_eq!(s.active_sequence().unwrap().audio_tracks.len(), tracks);
}

#[test]
fn a_stretched_out_word_is_shortened_from_its_middle() {
    let mut s = transcribed();
    let before = duration(&s);
    let r = s.execute("transcript.shortenLongWords", json!({})).unwrap();
    assert_eq!(r["found"], json!(["sooo"]), "only the 1.5 s word is over 1 s: {r}");
    let cut = before - duration(&s);
    assert!((cut - 0.5).abs() < 0.1, "1.5 s became about 1 s: cut {cut}");
    assert_eq!(words(&mut s).len(), 9, "the word stays");
}

#[test]
fn words_are_snapped_to_the_voice_not_the_silence_after_them() {
    // 16 kHz: room hum, a 0.4 s burst of voice at 1.0 s, a click at 3.9 s, room hum to 5 s
    let rate = 16_000usize;
    let mut audio: Vec<f32> = (0..rate * 5).map(|i| ((i as f32 * 0.37).sin()) * 0.002).collect();
    for (i, x) in audio.iter_mut().enumerate().skip(rate).take(rate * 4 / 10) {
        *x = (i as f32 * 0.2).sin() * 0.3;
    }
    for x in audio.iter_mut().skip(rate * 39 / 10).take(rate / 50) {
        *x = 0.2;
    }
    let sec = Tick::from_seconds_f64;
    // the recogniser says the word runs from 0.9 s to 4.0 s
    let mut t = Transcript { language: "en".into(), words: vec![Word::new("Okay,", sec(0.9), sec(4.0))], ..Default::default() };
    crate::transcript::tighten_words(&mut t, &audio);
    let (a, b) = (t.words[0].start.0 as f64 / sec(1.0).0 as f64, t.words[0].end.0 as f64 / sec(1.0).0 as f64);
    assert!((0.9..1.0).contains(&a), "starts where the voice does: {a}");
    assert!((1.4..1.5).contains(&b), "ends where the voice does, not at the click: {b}");
    // all quiet: left as it was
    let mut q = Transcript { words: vec![Word::new("hm", sec(0.9), sec(4.0))], ..Default::default() };
    crate::transcript::tighten_words(&mut q, &vec![0.001; rate * 5]);
    assert_eq!(q.words[0].end, sec(4.0));
}
