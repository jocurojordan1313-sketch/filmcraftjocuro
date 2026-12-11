//! Yoink: download videos and audio from links with the yt-dlp program installed on this computer,
//! and import what arrives into a project bin (Bin Goblin; ported from the owner's Premiere panel).
//!
//! `yoink.download {urls:[str], mode, quality, audioFormat, trimStart?, trimEnd?, cookies?,
//! playlist?, folder?, bin?, wait?}` starts a background job (`jobs.list` shows its progress,
//! `jobs.cancel` stops it). Each link is fetched in turn; each file that arrives is imported into
//! the bin `bin` ("Gimme That Downloads" unless given; "" for the project's top level), made when it is
//! missing. `yoink.status` says which helper programs were found, and how each link of the
//! running and recent jobs went.
//!
//! yt-dlp, ffmpeg and deno are outside programs, found on `PATH` and in the usual Homebrew
//! folders (an app started from the Dock gets a bare `PATH`); none of them is bundled. A missing
//! program, a refused link or no connection is an error message, never a crash.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, str_p};
use crate::{EngineError, Result, Session};

const CMD: &str = "yoink.download";
/// The bin downloads land in unless the command names another.
pub const DEFAULT_BIN: &str = "Gimme That Downloads";
/// Links one job takes at most.
const MAX_LINKS: usize = 100;
/// The longest link accepted.
const MAX_URL_LEN: usize = 4096;
/// Output lines kept per link, for the error message.
const TAIL_LINES: usize = 60;
/// The longest output line kept.
const MAX_LINE: usize = 2000;

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: CMD,
            label: "Gimme that! Download…",
            menu: &[],
            shortcut: None,
            params: r#"{"urls":[str],"mode":"video|audio|both"="video","quality":"720|1080|1440|2160|best"="1080","audioFormat":"m4a|mp3|wav"="m4a","trimStart":str?,"trimEnd":str?,"cookies":"none|chrome|safari|firefox|edge|brave"="none","playlist":bool=false,"folder":str?,"bin":str="Gimme That Downloads","wait":bool=false}"#,
            enabled: always,
            run: download,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "yoink.status",
            label: "Gimme that! Status",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: |s, _| Ok(status(s)),
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

// ---------------------------------------------------------------- options

/// What to download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// An MP4, H.264 and AAC where the site has them.
    Video,
    /// Only the sound, in [`Options::audio_format`].
    Audio,
    /// The video, and its sound as a separate M4A beside it.
    Both,
}

/// One download job's settings, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    /// The tallest picture wanted: "720", "1080", "1440", "2160", or "best".
    pub quality: &'static str,
    /// "m4a", "mp3" or "wav".
    pub audio_format: &'static str,
    pub trim_start: Option<String>,
    pub trim_end: Option<String>,
    /// The browser whose sign-in cookies yt-dlp reads, if any.
    pub cookies: Option<&'static str>,
    pub playlist: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { mode: Mode::Video, quality: "1080", audio_format: "m4a", trim_start: None, trim_end: None, cookies: None, playlist: false }
    }
}

fn pick(cmd: &str, key: &str, value: Option<&str>, allowed: &[&'static str], default: &'static str) -> Result<&'static str> {
    match value {
        None => Ok(default),
        Some(v) => allowed.iter().copied().find(|a| *a == v).ok_or_else(|| bad(cmd, format!("`{key}` must be one of {}", allowed.join(", ")))),
    }
}

/// A trim time as yt-dlp takes it: seconds, `m:ss` or `h:mm:ss`, with optional decimals.
pub fn valid_time(t: &str) -> bool {
    let (whole, frac) = match t.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (t, None),
    };
    if frac.is_some_and(|f| f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let parts: Vec<&str> = whole.split(':').collect();
    let first_ok = parts.first().is_some_and(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit()));
    let rest_ok = parts.iter().skip(1).all(|p| (1..=2).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    parts.len() <= 3 && first_ok && rest_ok
}

/// The links in `text`: whitespace-separated words starting with http:// or https://.
pub fn links_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split_whitespace() {
        let lower = w.get(..8).unwrap_or(w).to_ascii_lowercase();
        if (lower.starts_with("http://") || lower.starts_with("https://")) && w.len() <= MAX_URL_LEN && !out.iter().any(|u| u == w) {
            out.push(w.to_string());
        }
    }
    out
}

fn options_p(p: &Value) -> Result<Options> {
    let mode = match pick(CMD, "mode", str_p(p, "mode"), &["video", "audio", "both"], "video")? {
        "audio" => Mode::Audio,
        "both" => Mode::Both,
        _ => Mode::Video,
    };
    let quality = pick(CMD, "quality", str_p(p, "quality"), &["720", "1080", "1440", "2160", "best"], "1080")?;
    let audio_format = pick(CMD, "audioFormat", str_p(p, "audioFormat"), &["m4a", "mp3", "wav"], "m4a")?;
    let cookies = match pick(CMD, "cookies", str_p(p, "cookies"), &["none", "chrome", "safari", "firefox", "edge", "brave"], "none")? {
        "none" => None,
        b => Some(b),
    };
    let time = |key: &str| -> Result<Option<String>> {
        match str_p(p, key).map(str::trim).filter(|t| !t.is_empty()) {
            None => Ok(None),
            Some(t) if valid_time(t) => Ok(Some(t.to_string())),
            Some(_) => Err(bad(CMD, "trim times look like 83, 1:23 or 1:02:03")),
        }
    };
    Ok(Options {
        mode,
        quality,
        audio_format,
        trim_start: time("trimStart")?,
        trim_end: time("trimEnd")?,
        cookies,
        playlist: bool_p(p, "playlist").unwrap_or(false),
    })
}

// ---------------------------------------------------------------- helper programs

/// The folders searched for the helper programs: `PATH`, then the usual install folders.
pub fn search_path() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let extra = [
        Some(PathBuf::from("/opt/homebrew/bin")),
        Some(PathBuf::from("/usr/local/bin")),
        home.as_ref().map(|h| h.join(".local/bin")),
        home.as_ref().map(|h| h.join(".deno/bin")),
    ];
    for d in extra.into_iter().flatten().chain(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default()) {
        if !d.as_os_str().is_empty() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// The first program called `name` in `dirs`.
pub fn find_in(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    dirs.iter().map(|d| d.join(&exe)).find(|p| p.is_file())
}

/// Where each helper program is.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub ytdlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub deno: Option<PathBuf>,
}

impl Tools {
    pub fn find() -> Self {
        let dirs = search_path();
        Self { ytdlp: find_in("yt-dlp", &dirs), ffmpeg: find_in("ffmpeg", &dirs), deno: find_in("deno", &dirs) }
    }

    /// What is missing, as a message with the fix; `None` when downloads can start.
    pub fn missing(&self) -> Option<String> {
        let mut missing = Vec::new();
        if self.ytdlp.is_none() {
            missing.push("yt-dlp");
        }
        if self.ffmpeg.is_none() {
            missing.push("ffmpeg");
        }
        (!missing.is_empty())
            .then(|| format!("Gimme that! needs {} on this Mac. In Terminal, run: brew install {}, then try again.", missing.join(" and "), missing.join(" ")))
    }

    fn to_json(&self) -> Value {
        let s = |p: &Option<PathBuf>| p.as_ref().map(|p| p.to_string_lossy().into_owned());
        json!({"ytDlp": s(&self.ytdlp), "ffmpeg": s(&self.ffmpeg), "deno": s(&self.deno)})
    }
}

/// `~/Movies/Gimme That Downloads` (`~/Videos` elsewhere).
pub fn default_folder() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?);
    Some(home.join(if cfg!(target_os = "macos") { "Movies" } else { "Videos" }).join("Gimme That Downloads"))
}

// ---------------------------------------------------------------- yt-dlp

const PROGRESS_TAG: &str = "YOINK|";
const FILE_TAG: &str = "YOINKFILE|";

/// yt-dlp's arguments to fetch `url` into `folder`.
pub fn ytdlp_args(url: &str, folder: &Path, o: &Options, ffmpeg: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = [
        "--newline",
        "--no-colors",
        "--progress",
        "--no-mtime",
        "--windows-filenames",
        "--progress-template",
        "download:YOINK|%(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s",
        "--print",
        "after_move:YOINKFILE|%(filepath)s",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push("-o".into());
    a.push(folder.join("%(title).120B [%(id)s].%(ext)s").to_string_lossy().into_owned());
    a.push(if o.playlist { "--yes-playlist" } else { "--no-playlist" }.into());
    if let Some(f) = ffmpeg {
        a.push("--ffmpeg-location".into());
        a.push(f.to_string_lossy().into_owned());
    }
    if let Some(b) = o.cookies {
        a.push("--cookies-from-browser".into());
        a.push(b.into());
    }
    if o.trim_start.is_some() || o.trim_end.is_some() {
        a.push("--download-sections".into());
        a.push(format!("*{}-{}", o.trim_start.as_deref().unwrap_or("0"), o.trim_end.as_deref().unwrap_or("inf")));
        a.push("--force-keyframes-at-cuts".into());
    }
    match o.mode {
        Mode::Audio => {
            for s in ["-f", "ba/b", "-x", "--audio-format", o.audio_format] {
                a.push(s.into());
            }
        }
        Mode::Video | Mode::Both => {
            // the tallest picture up to the cap, preferring H.264 + AAC in MP4
            let sort = if o.quality == "best" { "res".to_string() } else { format!("res:{}", o.quality) };
            for s in ["-f", "bv*+ba/b", "-S", &format!("{sort},vcodec:h264,acodec:aac,ext:mp4:m4a"), "--merge-output-format", "mp4"] {
                a.push(s.to_string());
            }
        }
    }
    // the link last, after `--`, so it is never read as an option
    a.push("--".into());
    a.push(url.into());
    a
}

/// What one line of yt-dlp's output says.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// Download progress: percent (when known), and the text to show.
    Progress(Option<f64>, String),
    /// A finished file.
    File(String),
    /// Joining or converting after the download.
    Processing,
    Other,
}

pub fn parse_line(line: &str) -> Line {
    if let Some(rest) = line.strip_prefix(PROGRESS_TAG) {
        let mut parts = rest.split('|').map(str::trim);
        let pct = parts.next().unwrap_or("");
        let speed = parts.next().unwrap_or("");
        let eta = parts.next().unwrap_or("");
        let value = pct.trim_end_matches('%').trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
        return Line::Progress(value, format!("Downloading {pct} · {speed} · {eta} left"));
    }
    if let Some(f) = line.strip_prefix(FILE_TAG) {
        return Line::File(f.trim().to_string());
    }
    let processing = ["[Merger]", "[ExtractAudio]", "[VideoConvertor]", "[FixupM3u8]", "[FixupM4a]", "[ffmpeg]", "[ModifyChapters]"];
    if processing.iter().any(|p| line.starts_with(p)) {
        return Line::Processing;
    }
    Line::Other
}

/// The plain-words reason a download failed, from the end of yt-dlp's output.
pub fn explain(tail: &[String]) -> String {
    let t = tail.join("\n").to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["sign in to confirm", "confirm your age", "age-restricted", "login required", "requires authentication", "private video"]) {
        return "The site wants you signed in. Pick the browser you're logged in with under \"Use cookies from\", then try again.".into();
    }
    if has(&["no supported javascript runtime", "js runtime", "install deno"]) {
        return "YouTube needs a JavaScript helper. In Terminal, run: brew install deno, then try again.".into();
    }
    if has(&["unsupported url"]) {
        return "yt-dlp doesn't support that link.".into();
    }
    if has(&["http error 404", "http error 410"]) {
        return "That page wasn't found (404). Check the link, or open it in your browser to see if it still exists.".into();
    }
    if has(&["http error 403", "http error 429"]) {
        return "The site blocked the download. Update yt-dlp (brew upgrade yt-dlp) or use your browser's cookies.".into();
    }
    if has(&["could not copy", "cookie database", "operation not permitted"]) {
        return "Couldn't read that browser's cookies. Pick Chrome or Firefox, or give Bin Goblin Full Disk Access for Safari.".into();
    }
    if has(&["failed to resolve", "nodename nor servname", "network is unreachable", "temporary failure in name resolution", "timed out", "connection refused"])
    {
        return "Couldn't reach the site. Check your internet connection and try again.".into();
    }
    tail.iter().rev().find(|l| l.starts_with("ERROR")).or_else(|| tail.last()).cloned().unwrap_or_else(|| "yt-dlp failed.".into())
}

/// Whether `file` is inside `folder` (both resolved), so a file yt-dlp names elsewhere is never imported.
pub fn inside(folder: &Path, file: &Path) -> bool {
    match (folder.canonicalize(), file.canonicalize()) {
        (Ok(d), Ok(f)) => f.starts_with(d) && f.is_file(),
        _ => false,
    }
}

// ---------------------------------------------------------------- the job

/// How one link is going.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkState {
    Waiting,
    Working { percent: Option<f64>, status: String },
    Done { files: Vec<String> },
    Failed { error: String },
}

/// One link of a job and how it went.
#[derive(Clone, Debug)]
pub struct Link {
    pub url: String,
    pub state: LinkState,
}

/// A running or finished Yoink job: what the panel and `yoink.status` show.
pub struct YoinkJob {
    pub job: u64,
    pub folder: PathBuf,
    pub bin: String,
    pub links: Arc<Mutex<Vec<Link>>>,
    /// Files that arrived and are not imported yet ([`poll`] imports them).
    arrived: Arc<Mutex<Vec<String>>>,
    /// Files imported into the project so far.
    pub imported: usize,
    pub finished: bool,
    epoch: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Jobs kept for `yoink.status` and the panel once finished.
const KEEP_FINISHED: usize = 5;

fn download(s: &mut Session, p: &Value) -> Result<Value> {
    let urls: Vec<String> = match p.get("urls") {
        Some(Value::Array(a)) => links_in(&a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
        Some(Value::String(t)) => links_in(t),
        _ => Vec::new(),
    };
    if urls.is_empty() {
        return Err(bad(CMD, "paste at least one link (starting with http)"));
    }
    if urls.len() > MAX_LINKS {
        return Err(bad(CMD, format!("Gimme that! takes at most {MAX_LINKS} links at a time")));
    }
    let options = options_p(p)?;
    let bin = str_p(p, "bin").map(str::trim).unwrap_or(DEFAULT_BIN).to_string();
    let folder = match str_p(p, "folder").map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => PathBuf::from(f),
        None => default_folder().ok_or_else(|| EngineError::Other("Gimme that! can't find your home folder; give it a `folder`".into()))?,
    };
    if !folder.is_absolute() {
        return Err(bad(CMD, "`folder` must be a full path"));
    }
    if cfg!(target_arch = "wasm32") {
        return Err(EngineError::Other("Gimme that! runs in the desktop app only".into()));
    }
    let tools = Tools::find();
    if let Some(m) = tools.missing() {
        return Err(EngineError::Other(m));
    }
    std::fs::create_dir_all(&folder).map_err(|e| EngineError::Other(format!("Gimme that! couldn't make the folder {}: {e}", folder.display())))?;

    let id = s.next_job_id();
    let label = format!("Downloading {} link{} with Gimme that!", urls.len(), if urls.len() == 1 { "" } else { "s" });
    let job = crate::Job::new(id, label, crate::JobKind::Other);
    job.progress.total.store(urls.len() as u64 * 100, Ordering::Relaxed);
    let links: Arc<Mutex<Vec<Link>>> = Arc::new(Mutex::new(urls.iter().map(|u| Link { url: u.clone(), state: LinkState::Waiting }).collect()));
    let arrived: Arc<Mutex<Vec<String>>> = Arc::default();
    let run = {
        let (prog, res, links, arrived, folder) = (job.progress.clone(), job.result.clone(), links.clone(), arrived.clone(), folder.clone());
        move || run_job(&tools, &urls, &folder, &options, &prog, &res, &links, &arrived)
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    s.yoink_jobs.push(YoinkJob { job: id, folder: folder.clone(), bin: bin.clone(), links, arrived, imported: 0, finished: false, epoch: s.document_epoch });
    let wait = bool_p(p, "wait").unwrap_or(false);
    if wait {
        run();
        poll(s);
    } else {
        std::thread::Builder::new().name("bin-goblin-yoink".into()).spawn(run).map_err(|e| EngineError::Other(e.to_string()))?;
    }
    Ok(json!({"job": id, "folder": folder.to_string_lossy(), "bin": bin, "poll": "yoink.status", "cancel": "jobs.cancel"}))
}

type JobResult = Arc<Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>;

#[allow(clippy::too_many_arguments)]
fn run_job(
    tools: &Tools,
    urls: &[String],
    folder: &Path,
    o: &Options,
    prog: &filmcraft_export::Progress,
    res: &JobResult,
    links: &Mutex<Vec<Link>>,
    arrived: &Mutex<Vec<String>>,
) {
    let t0 = web_time::Instant::now();
    let set = |i: usize, state: LinkState| {
        if let Some(l) = lock(links).get_mut(i) {
            l.state = state;
        }
    };
    let (mut ok, mut failed, mut bytes) = (0usize, 0usize, 0u64);
    for (i, url) in urls.iter().enumerate() {
        if prog.cancel.load(Ordering::Relaxed) {
            set(i, LinkState::Failed { error: "Cancelled".into() });
            continue;
        }
        let base = i as u64 * 100;
        prog.done.store(base, Ordering::Relaxed);
        *lock(&prog.status) = format!("({}/{}) Starting…", i + 1, urls.len());
        set(i, LinkState::Working { percent: None, status: "Starting…".into() });
        let n = urls.len();
        let on_progress = |pct: Option<f64>, text: &str| {
            if let Some(p) = pct {
                prog.done.store(base + p as u64, Ordering::Relaxed);
            }
            *lock(&prog.status) = format!("({}/{n}) {text}", i + 1);
            set(i, LinkState::Working { percent: pct, status: text.to_string() });
        };
        match fetch(tools, url, folder, o, &prog.cancel, &on_progress) {
            Ok(files) => {
                bytes += files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum::<u64>();
                lock(arrived).extend(files.iter().cloned());
                set(i, LinkState::Done { files });
                ok += 1;
            }
            Err(e) => {
                set(i, LinkState::Failed { error: e });
                failed += 1;
            }
        }
        prog.done.store(base + 100, Ordering::Relaxed);
    }
    let cancelled = prog.cancel.load(Ordering::Relaxed);
    let summary = match (cancelled, ok, failed) {
        (true, _, _) => format!("Cancelled: {ok} link(s) downloaded"),
        (_, 0, _) => "Nothing was downloaded".to_string(),
        (_, _, 0) => format!("Downloaded {ok} link(s)"),
        _ => format!("Downloaded {ok} link(s), {failed} failed"),
    };
    *lock(&prog.status) = summary.clone();
    *lock(res) = Some(if ok == 0 && !cancelled {
        let first = lock(links).iter().find_map(|l| if let LinkState::Failed { error } = &l.state { Some(error.clone()) } else { None });
        Err(first.unwrap_or(summary))
    } else {
        Ok(filmcraft_export::Report {
            path: folder.to_string_lossy().into_owned(),
            frames: ok as u64,
            seconds: t0.elapsed().as_secs_f64(),
            bytes,
            ..Default::default()
        })
    });
    prog.finished.store(true, Ordering::Relaxed);
}

/// Run a helper program, feeding each output line (stdout and stderr) to `on_line` and stopping
/// it when `cancel` is set. Returns whether it succeeded, and the last lines.
fn run_program(
    program: &Path,
    args: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    mut on_line: impl FnMut(&str),
) -> std::result::Result<(bool, Vec<String>), String> {
    let path = std::env::join_paths(search_path()).ok();
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(p) = path {
        cmd.env("PATH", p);
    }
    let mut child: Child = cmd.spawn().map_err(|e| format!("couldn't start {}: {e}", program.display()))?;
    let (tx, rx) = mpsc::channel::<String>();
    let readers: Vec<_> = [child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>), child.stderr.take().map(|e| Box::new(e) as Box<dyn Read + Send>)]
        .into_iter()
        .flatten()
        .map(|r| {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(r).split(b'\n').map_while(std::result::Result::ok) {
                    let text = String::from_utf8_lossy(&line);
                    for part in text.split('\r').map(str::trim).filter(|l| !l.is_empty()) {
                        let cut: String = part.chars().take(MAX_LINE).collect();
                        if tx.send(cut).is_err() {
                            return;
                        }
                    }
                }
            })
        })
        .collect();
    drop(tx);
    let mut tail: Vec<String> = Vec::new();
    let mut killed = false;
    loop {
        if cancel.load(Ordering::Relaxed) && !killed {
            let _ = child.kill();
            killed = true;
        }
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(line) => {
                on_line(&line);
                tail.push(line);
                if tail.len() > TAIL_LINES {
                    tail.remove(0);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    for r in readers {
        let _ = r.join();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok((status.success() && !killed, tail))
}

/// Download one link; the files it produced, or why it failed.
fn fetch(
    tools: &Tools,
    url: &str,
    folder: &Path,
    o: &Options,
    cancel: &std::sync::atomic::AtomicBool,
    on_progress: &dyn Fn(Option<f64>, &str),
) -> std::result::Result<Vec<String>, String> {
    let ytdlp = tools.ytdlp.as_deref().ok_or("yt-dlp isn't installed. In Terminal, run: brew install yt-dlp")?;
    let mut files: Vec<String> = Vec::new();
    let args = ytdlp_args(url, folder, o, tools.ffmpeg.as_deref());
    let (success, tail) = run_program(ytdlp, &args, cancel, |line| match parse_line(line) {
        Line::Progress(pct, text) => on_progress(pct, &text),
        Line::File(f) => files.push(f),
        Line::Processing => on_progress(None, "Processing…"),
        Line::Other => {}
    })?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let mut files: Vec<String> = files.into_iter().filter(|f| inside(folder, Path::new(f))).collect();
    files.dedup();
    if files.is_empty() {
        return Err(if success { "yt-dlp finished but didn't report a file.".into() } else { explain(&tail) });
    }
    if o.mode == Mode::Both
        && let Some(ffmpeg) = tools.ffmpeg.as_deref()
    {
        let videos = files.clone();
        for v in videos {
            on_progress(None, "Saving the sound as its own file…");
            match extract_audio(ffmpeg, Path::new(&v), cancel) {
                Ok(a) => files.push(a),
                Err(e) => log::warn!("Yoink: no separate audio for {v}: {e}"),
            }
        }
    }
    Ok(files)
}

/// The sound of `video` as an M4A beside it: copied when it is already AAC, else encoded.
fn extract_audio(ffmpeg: &Path, video: &Path, cancel: &std::sync::atomic::AtomicBool) -> std::result::Result<String, String> {
    let out = video.with_extension("m4a");
    if out.exists() {
        return Err("an M4A of that name is already there".into());
    }
    let (v, o) = (video.to_string_lossy().into_owned(), out.to_string_lossy().into_owned());
    for codec in [&["-c:a", "copy"][..], &["-c:a", "aac", "-b:a", "256k"][..]] {
        let mut args: Vec<String> = ["-y", "-hide_banner", "-loglevel", "error", "-nostdin", "-i"].iter().map(|s| s.to_string()).collect();
        args.push(v.clone());
        args.push("-vn".into());
        args.extend(codec.iter().map(|s| s.to_string()));
        args.push(o.clone());
        if let Ok((true, _)) = run_program(ffmpeg, &args, cancel, |_| {}) {
            return Ok(o);
        }
        let _ = std::fs::remove_file(&out);
        if cancel.load(Ordering::Relaxed) {
            break;
        }
    }
    Err("ffmpeg couldn't save the sound".into())
}

// ---------------------------------------------------------------- import

/// The id of the top-level bin called `name`, made when it is missing.
fn bin_named(s: &mut Session, name: &str) -> Result<u64> {
    let found = s.project.root.children.iter().find_map(|e| match e {
        filmcraft_project::BinEntry::Bin(b) if b.name == name => Some(b.id.0),
        _ => None,
    });
    match found {
        Some(id) => Ok(id),
        None => Ok(s.edit("New Bin", |pr, _| Ok(pr.add_bin(name, None)))?.0),
    }
}

/// Import the files that arrived, and forget old finished jobs. Called once per UI frame from
/// [`Session::poll_persistence`] and after a run with `wait`.
pub fn poll(s: &mut Session) {
    for i in 0..s.yoink_jobs.len() {
        let files: Vec<String> = match s.yoink_jobs.get(i) {
            Some(j) => std::mem::take(&mut *lock(&j.arrived)),
            None => break,
        };
        let Some(j) = s.yoink_jobs.get(i) else { break };
        let (bin_name, epoch, job) = (j.bin.clone(), j.epoch, j.job);
        let finished = s.jobs.iter().find(|x| x.id == job).is_none_or(|x| x.progress.finished.load(Ordering::Relaxed));
        if !files.is_empty() {
            if epoch != s.document_epoch {
                s.error_toast(
                    CMD,
                    format!(
                        "Gimme that!: another project was opened, so {} downloaded file(s) were saved in the download folder but not added to this project",
                        files.len()
                    ),
                );
            } else {
                let bin = if bin_name.is_empty() { Ok(None) } else { bin_named(s, &bin_name).map(Some) };
                let mut q = json!({"paths": files, "imageSequence": false});
                let imported = bin.and_then(|b| {
                    if let Some(b) = b {
                        q["bin"] = json!(b);
                    }
                    s.execute("file.import", q)
                });
                match imported {
                    Ok(_) => {
                        if let Some(j) = s.yoink_jobs.get_mut(i) {
                            j.imported += files.len();
                        }
                    }
                    Err(e) => s.error_toast(CMD, format!("Gimme that!: the download worked but the import failed: {e}")),
                }
            }
        }
        if finished && let Some(j) = s.yoink_jobs.get_mut(i) {
            j.finished = true;
        }
    }
    let finished = s.yoink_jobs.iter().filter(|j| j.finished).count();
    if finished > KEEP_FINISHED {
        let mut drop = finished - KEEP_FINISHED;
        s.yoink_jobs.retain(|j| {
            let gone = j.finished && drop > 0;
            if gone {
                drop -= 1;
            }
            !gone
        });
    }
}

fn link_json(l: &Link) -> Value {
    match &l.state {
        LinkState::Waiting => json!({"url": l.url, "state": "waiting"}),
        LinkState::Working { percent, status } => json!({"url": l.url, "state": "working", "percent": percent, "status": status}),
        LinkState::Done { files } => json!({"url": l.url, "state": "done", "files": files}),
        LinkState::Failed { error } => json!({"url": l.url, "state": "failed", "error": error}),
    }
}

/// `yoink.status`: the helper programs found, the default folder, and the recent jobs' links.
pub fn status(s: &Session) -> Value {
    let jobs: Vec<Value> = s
        .yoink_jobs
        .iter()
        .map(|j| {
            json!({
                "job": j.job,
                "folder": j.folder.to_string_lossy(),
                "bin": j.bin,
                "finished": j.finished,
                "imported": j.imported,
                "links": lock(&j.links).iter().map(link_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "tools": Tools::find().to_json(),
        "folder": default_folder().map(|f| f.to_string_lossy().into_owned()),
        "jobs": jobs,
    })
}

#[cfg(test)]
mod tests;
