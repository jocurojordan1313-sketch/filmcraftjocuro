//! Bin Goblin's transcript clean-up: pauses shortened to a natural length, filler words, curse
//! words (bleeped, muted or cut) and stretched-out words, each with settings that are remembered.
//!
//! The defaults follow speech research: listeners rate pauses of about 0.6 s as the most natural
//! between phrases, and conversational English words last about 0.25 to 0.4 s, phrase-final ones
//! longer. So pauses over 0.8 s become 0.6 s, and a word held longer than 1 s is shortened.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use filmcraft_edit as edit;
use filmcraft_edit::transcript::{self as tx, SeqWord};
use filmcraft_project::{ItemId, TrackId};
use filmcraft_time::{TICKS_PER_SECOND, Tick, TimeRange};

use crate::commands::{CommandSpec, bad, bool_p, f64_p, str_p};
use crate::{EngineError, Result, Session};

/// The clean-up settings (Settings file key `textCleanup`): what the dialogs start from, and what
/// they last ran with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CleanupPrefs {
    /// Pauses longer than this (seconds) are shortened.
    pub pause_longer_than: f64,
    /// What a shortened pause is left at (seconds), split evenly around the cut.
    pub pause_target: f64,
    /// Filler words and phrases ("you know"), case and punctuation ignored.
    pub fillers: Vec<String>,
    /// Curse words: a word, `word*` (starts with), or `*word*` (contains).
    pub curse_words: Vec<String>,
    /// `bleep`, `mute` or `remove`.
    pub curse_action: String,
    /// The bleep's sound file; empty = the built-in 1 kHz tone.
    pub bleep_sound: String,
    /// The bleep's level in dB (0 = as recorded).
    pub bleep_gain_db: f64,
    /// Words held longer than this (seconds) are shortened to it.
    pub word_max: f64,
}

impl Default for CleanupPrefs {
    fn default() -> Self {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect();
        Self {
            pause_longer_than: 0.8,
            pause_target: 0.6,
            fillers: words(&["um", "umm", "uh", "uhm", "erm", "er", "ah", "hmm", "mm", "mhm", "mm-hmm", "mmhmm", "ha", "haha", "ha-ha"]),
            curse_words: words(&[
                "*fuck*",
                "shit*",
                "bullshit",
                "horseshit",
                "bitch*",
                "ass",
                "asshole*",
                "dumbass",
                "jackass",
                "dick",
                "dickhead*",
                "cunt*",
                "damn*",
                "goddamn*",
                "bastard*",
                "piss*",
                "cock",
                "prick",
                "twat*",
                "wanker*",
                "bollocks",
            ]),
            curse_action: "bleep".into(),
            bleep_sound: String::new(),
            bleep_gain_db: -6.0,
            word_max: 1.0,
        }
    }
}

const PAUSES: &str = "transcript.removePauses";
const CURSES: &str = "transcript.cleanCurseWords";
const LONG: &str = "transcript.shortenLongWords";

fn secs(t: Tick) -> f64 {
    t.0 as f64 / TICKS_PER_SECOND as f64
}

/// A list parameter: a JSON list of strings, or one string separated by commas or new lines.
fn list_p(p: &Value, key: &str) -> Option<Vec<String>> {
    let v = p.get(key)?;
    let items: Vec<String> = match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Value::String(s) => s.split([',', '\n']).map(str::to_string).collect(),
        _ => return None,
    };
    Some(items.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
}

/// Save changed settings when the call asks (`"remember": true`, which the dialogs send).
fn remember(s: &mut Session, p: &Value, change: impl FnOnce(&mut CleanupPrefs)) {
    if !bool_p(p, "remember").unwrap_or(false) {
        return;
    }
    let mut prefs = s.prefs.clone();
    change(&mut prefs.text_cleanup);
    if prefs != s.prefs
        && let Err(e) = s.set_prefs(prefs)
    {
        log::warn!("could not save the clean-up settings: {e}");
    }
}

fn positive(p: &Value, key: &str, cmd: &str, fallback: f64) -> Result<f64> {
    match f64_p(p, key) {
        None => Ok(fallback),
        Some(v) if (0.0..=60.0).contains(&v) => Ok(v),
        Some(_) => Err(bad(cmd, format!("`{key}` is seconds, 0 to 60"))),
    }
}

fn remove_ranges(s: &mut Session, label: &str, ranges: Vec<TimeRange>) -> Result<Value> {
    let ranges = tx::merge_ranges(ranges);
    let n = ranges.len();
    if n == 0 {
        return Ok(json!({"removed": 0, "seconds": 0.0}));
    }
    let total = s.edit_sequence(label, |q, ctx, _| Ok(tx::ripple_delete_ranges(q, ranges, ctx)))?;
    Ok(json!({"removed": n, "ticks": total.0, "seconds": secs(total)}))
}

/// Remove Pauses: every pause longer than `minSeconds` is shortened to `targetSeconds`.
/// `keepSeconds` (what stays on each side) is the older way to say the target.
pub(crate) fn remove_pauses(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.prefs.text_cleanup.clone();
    let min = positive(p, "minSeconds", PAUSES, d.pause_longer_than)?;
    let target = match f64_p(p, "keepSeconds") {
        Some(_) => positive(p, "keepSeconds", PAUSES, 0.0)? * 2.0,
        None => positive(p, "targetSeconds", PAUSES, d.pause_target)?,
    };
    if target > min {
        return Err(bad(PAUSES, "the length pauses are shortened to must not be longer than the pauses it shortens"));
    }
    let words = crate::transcript::sequence_words(s);
    let ranges = tx::find_pauses(&words, Tick::from_seconds_f64(min), Tick::from_seconds_f64(target / 2.0), s.sequence_rate());
    let out = remove_ranges(s, "Remove Pauses", ranges)?;
    remember(s, p, |c| {
        c.pause_longer_than = min;
        c.pause_target = target;
    });
    Ok(out)
}

/// Remove Filler Words: `fillers` (a list, or one comma-separated string), else the saved list.
pub(crate) fn remove_fillers(s: &mut Session, p: &Value) -> Result<Value> {
    let fillers = list_p(p, "fillers").unwrap_or_else(|| s.prefs.text_cleanup.fillers.clone());
    let words = crate::transcript::sequence_words(s);
    let hits = tx::find_fillers(&words, &fillers);
    let ranges = tx::filler_ranges(&words, &hits, s.sequence_rate());
    let out = remove_ranges(s, "Remove Filler Words", ranges)?;
    remember(s, p, |c| c.fillers = fillers);
    Ok(out)
}

/// Whether the normalized word `w` matches the pattern (`word`, `word*`, `*word*`, `*word`).
pub fn curse_match(pattern: &str, w: &str) -> bool {
    let pat = pattern.trim().to_lowercase();
    let core = pat.trim_matches('*');
    if core.is_empty() || w.is_empty() {
        return false;
    }
    match (pat.starts_with('*'), pat.ends_with('*')) {
        (true, true) => w.contains(core),
        (false, true) => w.starts_with(core),
        (true, false) => w.ends_with(core),
        (false, false) => w == core,
    }
}

/// The words that match one of the curse-word patterns, in order.
pub fn find_curses(words: &[SeqWord], patterns: &[String]) -> Vec<usize> {
    (0..words.len())
        .filter(|&i| {
            let w = words[i].normalized();
            patterns.iter().any(|p| curse_match(p, &w))
        })
        .collect()
}

/// A word's span in the sequence, on frames: from its start to its end, kept off its neighbours.
fn word_ranges(words: &[SeqWord], hits: &[usize], s: &Session) -> Vec<TimeRange> {
    let hits: Vec<std::ops::Range<usize>> = hits.iter().map(|&i| i..i + 1).collect();
    tx::filler_ranges(words, &hits, s.sequence_rate())
}

/// Where the built-in bleep lives, written the first time it is needed: a 1 kHz tone, 2 s,
/// 48 kHz mono, at -12 dBFS, with 5 ms fades so it starts and stops without a click.
fn builtin_bleep() -> Result<std::path::PathBuf> {
    let dir = crate::autosave::default_data_dir().ok_or_else(|| EngineError::Other("no data folder for the bleep sound".into()))?.join("bleeps");
    let path = dir.join("bleep-1khz.wav");
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::Other(format!("could not make {}: {e}", dir.display())))?;
    let rate = 48_000u32;
    let n = rate as usize * 2;
    let fade = rate as usize / 200;
    let amp = 10f64.powf(-12.0 / 20.0) * i16::MAX as f64;
    let mut data = Vec::with_capacity(n * 2);
    for i in 0..n {
        let env = (i.min(n - 1 - i) as f64 / fade as f64).min(1.0);
        let v = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / rate as f64).sin() * amp * env;
        data.extend_from_slice(&(v.round() as i16).to_le_bytes());
    }
    let mut wav = Vec::with_capacity(44 + data.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    let tmp = dir.join("bleep-1khz.wav.part");
    std::fs::write(&tmp, &wav).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| EngineError::Other(format!("could not write the bleep sound: {e}")))?;
    Ok(path)
}

/// The bleep's media item: one already imported from the same file, else imported now.
fn bleep_item(s: &mut Session, path: &std::path::Path) -> Result<ItemId> {
    let want = path.to_string_lossy().to_string();
    let existing =
        s.project.items.values().find(|it| it.as_media().is_some_and(|m| matches!(&m.media, filmcraft_project::MediaRef::File { path } if *path == want)));
    if let Some(it) = existing {
        return Ok(it.id);
    }
    let r = s.execute("file.import", json!({"paths": [want]}))?;
    let id = r["items"].as_array().and_then(|a| a.first()).and_then(Value::as_u64).ok_or_else(|| {
        let why = r["errors"].as_array().and_then(|a| a.first()).map(|e| e.to_string()).unwrap_or_default();
        EngineError::Other(format!("could not use the bleep sound {}: {why}", path.display()))
    })?;
    let item = ItemId(id);
    let (_, has_audio) = s.project.source_streams(item);
    if !has_audio {
        return Err(bad(CURSES, "the bleep sound file has no audio"));
    }
    Ok(item)
}

/// Turn the sound off under `ranges` on every unlocked audio track: the clips are cut at each
/// range's ends and the pieces inside switched off. Returns the pieces switched off.
fn mute_ranges(s: &mut Session, ranges: &[TimeRange]) -> Result<usize> {
    let ranges = ranges.to_vec();
    s.edit_sequence("Mute Curse Words", move |q, ctx, _| {
        let tracks: Vec<TrackId> = q.audio_tracks.iter().filter(|t| !t.locked).map(|t| t.id).collect();
        let mut n = 0;
        for r in &ranges {
            edit::razor(q, &tracks, r.start, ctx);
            edit::razor(q, &tracks, r.end(), ctx);
            for t in q.audio_tracks.iter_mut().filter(|t| tracks.contains(&t.id)) {
                for it in t.items.iter_mut().filter(|it| it.enabled && it.start >= r.start && it.end() <= r.end()) {
                    it.enabled = false;
                    n += 1;
                }
            }
        }
        Ok(n)
    })
}

/// Bleep, mute or remove curse words. `words` (patterns), `action` (`bleep`, `mute`, `remove`),
/// `sound` (a file; empty = the built-in tone) and `gainDb`; anything left out is the saved setting.
pub(crate) fn clean_curse_words(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.prefs.text_cleanup.clone();
    let patterns = list_p(p, "words").unwrap_or(d.curse_words.clone());
    let action = str_p(p, "action").map(str::to_string).unwrap_or(d.curse_action.clone());
    if !matches!(action.as_str(), "bleep" | "mute" | "remove") {
        return Err(bad(CURSES, "`action` is bleep, mute or remove"));
    }
    let sound = str_p(p, "sound").map(str::to_string).unwrap_or(d.bleep_sound.clone());
    let gain = f64_p(p, "gainDb").unwrap_or(d.bleep_gain_db).clamp(-60.0, 12.0);
    let words = crate::transcript::sequence_words(s);
    let hits = find_curses(&words, &patterns);
    let found: Vec<String> = hits.iter().map(|&i| words[i].text.clone()).collect();
    let ranges = tx::merge_ranges(word_ranges(&words, &hits, s));
    let result = if ranges.is_empty() {
        json!({"words": 0})
    } else if action == "remove" {
        let mut r = remove_ranges(s, "Remove Curse Words", ranges)?;
        r["words"] = json!(found.len());
        r
    } else if action == "mute" {
        let muted = mute_ranges(s, &ranges)?;
        json!({"words": found.len(), "muted": muted})
    } else {
        let path = if sound.trim().is_empty() { builtin_bleep()? } else { std::path::PathBuf::from(sound.trim()) };
        if !path.is_file() {
            return Err(bad(CURSES, format!("the bleep sound {} isn't there", path.display())));
        }
        s.edit_group("Bleep Curse Words", |s| {
            let item = bleep_item(s, &path)?;
            let length = s.project.item(item).map(|it| it.duration()).filter(|d| *d > Tick::ZERO).unwrap_or(Tick::from_seconds_f64(1.0));
            // whole frames, so the pieces of a long word sit back to back without overlapping
            let rate = s.sequence_rate();
            let length = rate.snap(length).max(rate.frame_duration());
            mute_ranges(s, &ranges)?;
            // the first bleep makes the Bleeps track; the rest are copies of it on that track
            let first = ranges[0];
            let placed = s.execute(
                "timeline.place",
                json!({"item": item.0, "audioTrack": "new", "video": false, "time": first.start.0, "sourceIn": 0, "duration": rate.snap(first.duration.min(length)).max(rate.frame_duration()).0}),
            )?;
            let clip = placed["clips"].as_array().and_then(|a| a.first()).and_then(Value::as_u64).map(filmcraft_project::ClipId);
            let clip = clip.ok_or_else(|| EngineError::Other("the bleep could not be placed".into()))?;
            s.edit_sequence("Bleeps", |q, ctx, _| {
                let Some((tid, template)) = q.find_item(clip).map(|(t, it)| (t, it.clone())) else { return Ok(()) };
                let Some(track) = q.audio_tracks.iter_mut().find(|t| t.id == tid) else { return Ok(()) };
                track.name = "Bleeps".into();
                for it in track.items.iter_mut().filter(|it| it.id == clip) {
                    it.gain_db = gain;
                }
                let mut add = Vec::new();
                for (k, r) in ranges.iter().enumerate() {
                    // a word longer than the sound gets the sound again, back to back
                    let mut at = r.start;
                    let mut first_piece = k == 0;
                    while at < r.end() {
                        let len = rate.snap((r.end() - at).min(length)).max(rate.frame_duration());
                        if !first_piece {
                            let mut it = template.clone();
                            it.id = filmcraft_project::ClipId(ctx.alloc());
                            it.start = at;
                            it.duration = len;
                            it.source_in = Tick::ZERO;
                            it.link = None;
                            it.gain_db = gain;
                            add.push(it);
                        }
                        first_piece = false;
                        at += len;
                    }
                }
                track.items.extend(add);
                track.items.sort_by_key(|it| it.start);
                Ok(())
            })
        })?;
        json!({"words": found.len(), "bleeped": ranges.len(), "sound": path.to_string_lossy()})
    };
    remember(s, p, |c| {
        c.curse_words = patterns;
        c.curse_action = action;
        c.bleep_sound = sound;
        c.bleep_gain_db = gain;
    });
    let mut result = result;
    result["found"] = json!(found);
    Ok(result)
}

/// Shorten words held longer than `maxSeconds`: the held part is cut from the word's second half,
/// so its start and its ending stay. A word held more than twice the limit keeps its first half,
/// so it can stay a little over the limit.
pub(crate) fn shorten_long_words(s: &mut Session, p: &Value) -> Result<Value> {
    let max = positive(p, "maxSeconds", LONG, s.prefs.text_cleanup.word_max)?;
    if max < 0.2 {
        return Err(bad(LONG, "`maxSeconds` must be at least 0.2"));
    }
    let rate = s.sequence_rate();
    let words = crate::transcript::sequence_words(s);
    // the word's ending (its last consonant) stays; the stretch is cut just before it, and after
    // the word's middle, so the transcript keeps the word
    let tail = Tick::from_seconds_f64((max / 3.0).min(0.25));
    let mut ranges = Vec::new();
    let mut found = Vec::new();
    for w in &words {
        let len = w.end - w.start;
        if secs(len) <= max {
            continue;
        }
        let mid = Tick(w.start.0 + len.0 / 2);
        let a = rate.snap((w.start + Tick::from_seconds_f64(max) - tail).max(mid)) + rate.frame_duration();
        let b = rate.snap(w.end - tail);
        if b > a {
            ranges.push(TimeRange::from_bounds(a, b));
            found.push(w.text.clone());
        }
    }
    let mut out = remove_ranges(s, "Shorten Long Words", ranges)?;
    remember(s, p, |c| c.word_max = max);
    out["found"] = json!(found);
    Ok(out)
}

/// `textCleanup.get`: the saved settings and the built-in defaults, for the dialogs.
fn get(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!({"settings": s.prefs.text_cleanup, "defaults": CleanupPrefs::default()}))
}

/// `textCleanup.reset`: back to the built-in defaults.
fn reset(s: &mut Session, _: &Value) -> Result<Value> {
    let mut prefs = s.prefs.clone();
    prefs.text_cleanup = CleanupPrefs::default();
    s.set_prefs(prefs).map_err(|e| EngineError::Other(e.to_string()))?;
    Ok(json!({"settings": s.prefs.text_cleanup}))
}

fn has_transcript(s: &Session) -> std::result::Result<(), String> {
    if crate::transcript::sequence_words(s).is_empty() { Err("the sequence has no transcript yet; transcribe it first".into()) } else { Ok(()) }
}

fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}

pub fn commands() -> Vec<CommandSpec> {
    type Run = fn(&mut Session, &Value) -> Result<Value>;
    type Enabled = fn(&Session) -> std::result::Result<(), String>;
    let spec = |id: &'static str, label: &'static str, menu: &'static [&'static str], params: &'static str, enabled: Enabled, run: Run, journal: bool| {
        CommandSpec { id, label, menu, shortcut: None, params, enabled, run, journal, named: crate::commands::NamedKeys::NONE }
    };
    vec![
        spec(
            CURSES,
            "Bleep Curse Words…",
            &["Sequence", "Transcript"],
            r#"{"words":[str]|str?,"action":"bleep|mute|remove"?,"sound":path?,"gainDb":f?,"remember":bool?}"#,
            has_transcript,
            clean_curse_words,
            true,
        ),
        spec(LONG, "Shorten Long Words…", &["Sequence", "Transcript"], r#"{"maxSeconds":f?,"remember":bool?}"#, has_transcript, shorten_long_words, true),
        spec("textCleanup.get", "Clean-Up Settings", &[], "{}", always, get, false),
        spec("textCleanup.reset", "Reset Clean-Up Settings", &[], "{}", always, reset, true),
    ]
}
