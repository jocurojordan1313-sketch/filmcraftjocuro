//! "Gimme that!" panel (Bin Goblin's Yoink): paste links, pick what to keep, and download them with the yt-dlp
//! installed on this computer into a bin of the project. The panel only fills in
//! `yoink.download`, so the CLI, MCP and the control channel do the same thing; how each link is
//! going comes from `yoink.status`'s source, the session's Yoink jobs.
//!
//! Automation ids: `yoink.links`, `yoink.mode`, `yoink.quality`, `yoink.audioFormat`,
//! `yoink.more` (twirl), `yoink.trimStart`, `yoink.trimEnd`, `yoink.cookies`, `yoink.playlist`,
//! `yoink.bin`, `yoink.folder`, `yoink.download`, `yoink.cancel`, `yoink.reveal`, `yoink.tools`,
//! `yoink.link.<n>`.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use craft::theme::Variant;
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, FieldLayout, Gap, Props as _, Show as _, ShowContainer as _, Sizing};
use craft::ui::display::{Progress, Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::notices::{Notice, NoticeLayout};
use craft::ui::pickers::Select;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::sections::{FooterEdge, Panel, Section};
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use filmcraft_engine::yoink::{self, LinkState};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::FilmcraftApp;

/// What the Yoink panel holds between frames (UI state, serde so agents can read it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct YoinkDraft {
    /// The pasted links, one per line.
    pub links: String,
    /// "video", "audio" or "both".
    pub mode: String,
    /// "720", "1080", "1440", "2160" or "best".
    pub quality: String,
    /// "m4a", "mp3" or "wav".
    pub audio_format: String,
    pub trim_start: String,
    pub trim_end: String,
    /// "none" or a browser.
    pub cookies: String,
    pub playlist: bool,
    /// The bin downloads go into.
    pub bin: String,
    /// The folder downloads are saved in; empty: `~/Movies/Gimme That Downloads`.
    pub folder: String,
    pub more_open: bool,
    /// The job the panel last started (the panel shows the latest Yoink job, whoever started it).
    pub job: Option<u64>,
}

impl Default for YoinkDraft {
    fn default() -> Self {
        Self {
            links: String::new(),
            mode: "video".into(),
            quality: "1080".into(),
            audio_format: "m4a".into(),
            trim_start: String::new(),
            trim_end: String::new(),
            cookies: "none".into(),
            playlist: false,
            bin: yoink::DEFAULT_BIN.into(),
            folder: String::new(),
            more_open: false,
            job: None,
        }
    }
}

impl YoinkDraft {
    /// `yoink.download`'s parameters for what the panel shows.
    pub fn params(&self) -> serde_json::Value {
        let mut p = json!({
            "urls": yoink::links_in(&self.links),
            "mode": self.mode,
            "quality": self.quality,
            "audioFormat": self.audio_format,
            "cookies": self.cookies,
            "playlist": self.playlist,
            "bin": self.bin.trim(),
        });
        for (key, value) in [("trimStart", &self.trim_start), ("trimEnd", &self.trim_end), ("folder", &self.folder)] {
            if !value.trim().is_empty() {
                p[key] = json!(value.trim());
            }
        }
        p
    }
}

/// One link's line in the panel.
struct LinkView {
    url: String,
    state: LinkState,
}

/// The panel's last job: its links, whether it still runs, and its first file.
struct JobView {
    links: Vec<LinkView>,
    running: bool,
    first_file: Option<String>,
}

fn job_view(app: &FilmcraftApp, id: u64) -> Option<JobView> {
    let j = app.session.yoink_jobs.iter().find(|j| j.job == id)?;
    let links: Vec<LinkView> =
        j.links.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().map(|l| LinkView { url: l.url.clone(), state: l.state.clone() }).collect();
    let running = app.session.jobs.iter().find(|x| x.id == id).is_some_and(|x| !x.progress.finished.load(Ordering::Relaxed));
    let first_file = links.iter().find_map(|l| match &l.state {
        LinkState::Done { files } => files.first().cloned(),
        _ => None,
    });
    Some(JobView { links, running, first_file })
}

enum Action {
    Download,
    Cancel,
    Reveal(String),
}

/// Shows the Yoink panel.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let missing = yoink::Tools::find().missing();
    // the latest download, whether the panel, the CLI or an agent started it
    let shown = app.session.yoink_jobs.last().map(|j| j.job);
    let view = shown.and_then(|id| job_view(app, id));
    let running = view.as_ref().is_some_and(|v| v.running);
    if running {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    let default_folder = yoink::default_folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let d = &mut app.ui.yoink;
    let links = yoink::links_in(&d.links).len();
    let can_start = links > 0 && missing.is_none() && !running;
    let mut actions = Vec::new();
    let footer = std::cell::Cell::new(None);
    let modes = [
        Entry::new("video".to_string(), tl!("Video (MP4)").to_owned()),
        Entry::new("audio".to_string(), tl!("Audio only").to_owned()),
        Entry::new("both".to_string(), tl!("Video + separate audio").to_owned()),
    ];
    let qualities = [("720", "720p"), ("1080", "1080p"), ("1440", "1440p"), ("2160", "4K"), ("best", tl!("Best available"))]
        .map(|(id, label)| Entry::new(id.to_string(), label.to_owned()));
    let formats = [("m4a", "M4A"), ("mp3", "MP3"), ("wav", "WAV")].map(|(id, label)| Entry::new(id.to_string(), label.to_owned()));
    let browsers =
        [("none", tl!("Don't use cookies")), ("chrome", "Chrome"), ("safari", "Safari"), ("firefox", "Firefox"), ("edge", "Edge"), ("brave", "Brave")]
            .map(|(id, label)| Entry::new(id.to_string(), label.to_owned()));
    Panel::new(tl!("Gimme that!"))
        .footer_edge(FooterEdge::Spaced)
        .footer(|ui, _| {
            Row::new().fill_width().show(ui, |ui, _| {
                if running {
                    if Button::new(tl!("Cancel")).sizing(Sizing::FillWidth).automation_key("yoink.cancel").show(ui).clicked() {
                        footer.set(Some(false));
                    }
                } else {
                    let label = match links {
                        0 | 1 => tl!("Download").to_string(),
                        n => tlf!("Download {n} links", n),
                    };
                    if Button::new(label)
                        .variant(Variant::PRIMARY)
                        .enabled(can_start)
                        .sizing(Sizing::FillWidth)
                        .automation_key("yoink.download")
                        .show(ui)
                        .clicked()
                    {
                        footer.set(Some(true));
                    }
                }
            });
        })
        .show(ui, |ui, _| {
            Stack::new().gap(Gap::Section).show(ui, |ui, _| {
                // the name, with what it does on a held hover
                let heading = ui.scope(|ui| {
                    Text::new(tl!("Gimme that!")).role(TypeRole::BodyStrong).show(ui);
                });
                hover_description(ui.ctx(), ui.scope_id(), heading.response.rect, 0.0, description());
                if let Some(m) = &missing {
                    Notice::new(Tone::Warn, m.clone()).layout(NoticeLayout::Inline).automation_key("yoink.tools").show(ui);
                }
                TextField::new(tl!("Links"), Bind::bound(&mut d.links))
                    .lines(4)
                    .sizing(Sizing::FillWidth)
                    .placeholder(tl!("Paste links here, one per line"))
                    .automation_key("yoink.links")
                    .show(ui);
                if let Some(v) = &view {
                    for (n, l) in v.links.iter().enumerate() {
                        Stack::new().fill_width().automation_key(format!("yoink.link.{n}")).show(ui, |ui, _| {
                            Text::new(l.url.clone()).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                            match &l.state {
                                LinkState::Waiting => {
                                    Text::new(tl!("Waiting…")).show(ui);
                                }
                                LinkState::Working { percent, status } => {
                                    Progress::new(percent.map_or(0.0, |p| (p / 100.0) as f32)).show(ui);
                                    Text::new(status.clone()).role(TypeRole::Caption).show(ui);
                                }
                                LinkState::Done { files } => {
                                    let text = match files.len() {
                                        1 => tl!("Downloaded").to_string(),
                                        n => tlf!("Downloaded {n} files", n),
                                    };
                                    Notice::new(Tone::Good, text).layout(NoticeLayout::Inline).show(ui);
                                }
                                LinkState::Failed { error } => {
                                    Notice::new(Tone::Bad, error.clone()).layout(NoticeLayout::Inline).show(ui);
                                }
                            }
                        });
                    }
                    if let Some(f) = &v.first_file
                        && !v.running
                        && Button::new(tl!("Show in Finder")).automation_key("yoink.reveal").show(ui).clicked()
                    {
                        actions.push(Action::Reveal(f.clone()));
                    }
                }
                Field::new(tl!("Download")).layout(FieldLayout::Above).show(ui, |ui, _| {
                    Select::new(tl!("Download"), Bind::bound(&mut d.mode), &modes).sizing(Sizing::FillWidth).automation_key("yoink.mode").show(ui);
                });
                if d.mode == "audio" {
                    Field::new(tl!("Audio format")).layout(FieldLayout::Above).show(ui, |ui, _| {
                        Select::new(tl!("Audio format"), Bind::bound(&mut d.audio_format), &formats)
                            .sizing(Sizing::FillWidth)
                            .automation_key("yoink.audioFormat")
                            .show(ui);
                    });
                } else {
                    Field::new(tl!("Highest quality")).layout(FieldLayout::Above).show(ui, |ui, _| {
                        Select::new(tl!("Highest quality"), Bind::bound(&mut d.quality), &qualities)
                            .sizing(Sizing::FillWidth)
                            .automation_key("yoink.quality")
                            .show(ui);
                    });
                }
                Section::new(tl!("More options")).quiet_header().open(Bind::bound(&mut d.more_open)).automation_key("yoink.more").show(ui, |ui, _| {
                    Stack::new().fill_width().gap(Gap::Section).show(ui, |ui, _| {
                        Field::new(tl!("Only part of it (start and end)")).layout(FieldLayout::Above).show(ui, |ui, _| {
                            Row::new().fill_width().show(ui, |ui, _| {
                                TextField::new(tl!("Start at"), Bind::bound(&mut d.trim_start))
                                    .placeholder(tl!("Start, e.g. 1:05"))
                                    .sizing(Sizing::FillWidth)
                                    .automation_key("yoink.trimStart")
                                    .show(ui);
                                TextField::new(tl!("End at"), Bind::bound(&mut d.trim_end))
                                    .placeholder(tl!("End, e.g. 2:30"))
                                    .sizing(Sizing::FillWidth)
                                    .automation_key("yoink.trimEnd")
                                    .show(ui);
                            });
                        });
                        Field::new(tl!("Use cookies from")).layout(FieldLayout::Above).show(ui, |ui, _| {
                            Select::new(tl!("Use cookies from"), Bind::bound(&mut d.cookies), &browsers)
                                .sizing(Sizing::FillWidth)
                                .automation_key("yoink.cookies")
                                .show(ui);
                        });
                        Checkbox::new(Bind::bound(&mut d.playlist)).label(tl!("Download whole playlists")).automation_key("yoink.playlist").show(ui);
                        Field::new(tl!("Bin")).layout(FieldLayout::Above).show(ui, |ui, _| {
                            TextField::new(tl!("Bin"), Bind::bound(&mut d.bin)).sizing(Sizing::FillWidth).automation_key("yoink.bin").show(ui);
                        });
                        Field::new(tl!("Save in folder")).layout(FieldLayout::Above).show(ui, |ui, _| {
                            TextField::new(tl!("Save in folder"), Bind::bound(&mut d.folder))
                                .placeholder(default_folder.clone())
                                .sizing(Sizing::FillWidth)
                                .automation_key("yoink.folder")
                                .show(ui);
                        });
                    });
                });
            });
        });
    match footer.get() {
        Some(true) => actions.push(Action::Download),
        Some(false) => actions.push(Action::Cancel),
        None => {}
    }
    for a in actions {
        match a {
            Action::Download => match app.session.execute("yoink.download", app.ui.yoink.params()) {
                Ok(r) => {
                    app.ui.yoink.job = r["job"].as_u64();
                    app.ui.yoink.links.clear();
                    app.ui.status = tl!("Gimme that!: downloading…").into();
                }
                Err(e) => app.ui.status = e.to_string(),
            },
            Action::Cancel => {
                if let Some(job) = shown
                    && let Err(e) = app.session.execute("jobs.cancel", json!({"job": job}))
                {
                    app.ui.status = e.to_string();
                }
            }
            Action::Reveal(f) => request_open(ui.ctx(), OpenRequest::Reveal(PathBuf::from(f))),
        }
    }
}

/// How long the pointer rests on the name before its description shows (seconds).
pub const DESCRIPTION_DELAY: f64 = 1.0;
/// How long the description stays before it fades (seconds).
pub const DESCRIPTION_HOLD: f64 = 5.0;
/// How long the fade takes (seconds).
const DESCRIPTION_FADE: f64 = 0.5;

/// The description's opacity `rested` seconds after the pointer came to rest on the name: hidden for
/// [`DESCRIPTION_DELAY`], shown for [`DESCRIPTION_HOLD`], then faded out; it comes back only on a new hover.
pub fn description_opacity(rested: f64) -> f32 {
    let shown = rested - DESCRIPTION_DELAY;
    if shown < 0.0 {
        0.0
    } else if shown < DESCRIPTION_HOLD {
        1.0
    } else {
        (1.0 - (shown - DESCRIPTION_HOLD) / DESCRIPTION_FADE).clamp(0.0, 1.0) as f32
    }
}

/// What "Gimme that!" is, shown on a held hover wherever its name appears.
pub fn description() -> &'static str {
    tl!("YouTube and social media downloader")
}

/// Shows `text` under `rect` once the pointer has rested on it for a second, fading it after five.
/// `key` keeps each place's hover timing apart; `below` is the room left under `rect` for what else shows there.
pub fn hover_description(ctx: &egui::Context, key: egui::Id, rect: egui::Rect, below: f32, text: &str) {
    let id = key.with("yoink.description");
    let now = ctx.input(|i| i.time);
    if !ctx.pointer_hover_pos().is_some_and(|p| rect.contains(p)) {
        ctx.data_mut(|d| d.remove::<f64>(id));
        return;
    }
    let since = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || now));
    let rested = now - since;
    let alpha = description_opacity(rested);
    // frame by frame until it has faded: a timed repaint alone can be held back while the window is in the background
    if rested < DESCRIPTION_DELAY + DESCRIPTION_HOLD + DESCRIPTION_FADE {
        ctx.request_repaint();
    }
    if alpha <= 0.0 {
        return;
    }
    egui::Area::new(id.with("area")).order(egui::Order::Tooltip).fixed_pos(rect.left_bottom() + egui::vec2(0.0, 4.0 + below)).interactable(false).show(
        ctx,
        |ui| {
            ui.multiply_opacity(alpha);
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                Text::new(text.to_string()).role(TypeRole::Caption).show(ui);
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_description_waits_a_second_stays_five_then_fades() {
        assert_eq!(description_opacity(0.0), 0.0);
        assert_eq!(description_opacity(0.99), 0.0);
        assert_eq!(description_opacity(1.0), 1.0);
        assert_eq!(description_opacity(5.9), 1.0);
        let mid = description_opacity(6.25);
        assert!(mid > 0.0 && mid < 1.0, "{mid}");
        assert_eq!(description_opacity(6.5), 0.0);
        assert_eq!(description_opacity(60.0), 0.0);
    }
}
