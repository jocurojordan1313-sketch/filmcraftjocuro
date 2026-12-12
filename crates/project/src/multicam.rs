//! Multi-camera source sequences and merged clips.
//!
//! A **multi-camera source sequence** is an ordinary [`Sequence`] whose
//! [`Sequence::multicam`](crate::Sequence::multicam) describes its cameras: each camera (angle) is
//! one video track plus its audio tracks, with the clips already synchronised. Edited into another
//! sequence it is a nested clip; with [`TrackItem::multicam`](crate::TrackItem::multicam) enabled
//! the clip shows only the selected angle's video track (video clips) or plays the selected
//! angle's audio (audio clips, when the source switches audio), instead of the composite.
//!
//! A **merged clip** is a sequence too ([`Sequence::merged`](crate::Sequence::merged)): one video
//! clip and up to 16 separately recorded audio clips, synchronised, used like a single clip.

use serde::{Deserialize, Serialize};

use crate::{ItemId, Sequence, TrackId};

/// How a multi-camera source sequence plays audio (Create Multi-Camera Source Sequence ▸ Audio).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MulticamAudio {
    /// The audio of camera 1 (plus audio-only clips); the other cameras' audio tracks are muted.
    #[default]
    Camera1,
    /// Every camera's audio, mixed.
    AllCameras,
    /// The audio of the selected angle (plus audio-only clips): multi-camera audio clips switch
    /// with their angle.
    SwitchAudio,
}

impl MulticamAudio {
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
            "camera1" | "cam1" => Some(Self::Camera1),
            "all" | "allcameras" => Some(Self::AllCameras),
            "switch" | "switchaudio" => Some(Self::SwitchAudio),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Camera1 => "camera1",
            Self::AllCameras => "all",
            Self::SwitchAudio => "switch",
        }
    }
}

/// One camera angle of a multi-camera source sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub name: String,
    /// The angle's video track (None for an audio-only source, which is never an angle of the
    /// grid but is mixed in).
    pub video_track: Option<TrackId>,
    /// The angle's audio tracks.
    #[serde(default)]
    pub audio_tracks: Vec<TrackId>,
    /// Shown in the Multi-Camera view (Edit Cameras).
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The project item the angle was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ItemId>,
    /// Where this camera's picture is framed when its clips are reframed, typically in a vertical
    /// (9:16) sequence made from widescreen cameras. None: the clips keep their own Motion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framing: Option<Framing>,
    /// Where this camera's main face is over time (Track Faces). While it is set, reframing makes
    /// the camera's clips follow the face, on top of [`Camera::framing`]'s zoom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faces: Option<FaceTrack>,
}

/// A face track: where the main face of a camera ([`Camera::faces`]) or of a media item
/// ([`crate::Project::face_tracks`], times in media seconds) is at evenly spaced times, and how a
/// camera path follows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaceTrack {
    /// `[time, x, y, height]`: the time in seconds of the multi-camera source sequence, and the
    /// face's centre and height as fractions of the camera's picture (0 = left / top). A height of
    /// 0 marks a time where no face was found.
    pub samples: Vec<[f32; 4]>,
    /// How far the face may move, as a fraction of the picture, before the framing follows.
    #[serde(default = "FaceTrack::default_dead_zone")]
    pub dead_zone: f32,
    /// How gently the framing glides after the face, in seconds (larger is slower).
    #[serde(default = "FaceTrack::default_smoothing")]
    pub smoothing: f32,
}

impl Default for FaceTrack {
    fn default() -> Self {
        Self { samples: Vec::new(), dead_zone: Self::DEFAULT_DEAD_ZONE, smoothing: Self::DEFAULT_SMOOTHING }
    }
}

impl FaceTrack {
    pub const DEFAULT_DEAD_ZONE: f32 = 0.03;
    pub const DEFAULT_SMOOTHING: f32 = 0.45;
    fn default_dead_zone() -> f32 {
        Self::DEFAULT_DEAD_ZONE
    }
    fn default_smoothing() -> f32 {
        Self::DEFAULT_SMOOTHING
    }
    /// Whether any sample holds a face.
    pub fn found_any(&self) -> bool {
        self.samples.iter().any(|s| s[3] > 0.0 && s.iter().all(|v| v.is_finite()))
    }
}

/// A camera's framing window ([`Camera::framing`]): the point of the camera's picture kept at the
/// centre of the frame (or of its half, for a stacked clip), and how far to zoom in beyond the
/// smallest scale that fills it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Framing {
    /// Horizontal centre of the window, 0 (left edge of the picture) to 1 (right edge).
    pub x: f64,
    /// Vertical centre of the window, 0 (top) to 1 (bottom).
    pub y: f64,
    /// 1 = the picture just fills the window; 2 = twice as close.
    pub zoom: f64,
}

impl Default for Framing {
    fn default() -> Self {
        Framing { x: 0.5, y: 0.5, zoom: 1.0 }
    }
}

impl Framing {
    /// Largest zoom accepted.
    pub const MAX_ZOOM: f64 = 10.0;
    /// The same framing with every value in range (a damaged file or a careless caller can hold
    /// NaN or values outside 0..1).
    pub fn sanitized(self) -> Framing {
        let unit = |v: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
        let zoom = if self.zoom.is_finite() { self.zoom.clamp(1.0, Self::MAX_ZOOM) } else { 1.0 };
        Framing { x: unit(self.x), y: unit(self.y), zoom }
    }
}

/// Where a multi-camera clip's picture sits in the frame ([`MulticamSel::slot`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameSlot {
    /// The whole frame.
    #[default]
    Full,
    /// The top half of a stacked two-camera shot.
    Top,
    /// The bottom half of a stacked two-camera shot.
    Bottom,
}

impl FrameSlot {
    pub fn is_full(&self) -> bool {
        *self == FrameSlot::Full
    }
    pub fn name(self) -> &'static str {
        match self {
            FrameSlot::Full => "full",
            FrameSlot::Top => "top",
            FrameSlot::Bottom => "bottom",
        }
    }
}

fn yes() -> bool {
    true
}

/// [`Sequence::multicam`](crate::Sequence::multicam): what makes a sequence a multi-camera source.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MulticamSource {
    /// Angles in camera order (angle `n` = `cameras[n]`). Audio-only sources come last and have no
    /// video track.
    pub cameras: Vec<Camera>,
    pub audio: MulticamAudio,
    /// How the clips were synchronised (`in`, `out`, `timecode`, `marker`, `audio`), informational.
    #[serde(default)]
    pub sync: String,
}

impl MulticamSource {
    /// Angles that have a video track (the grid), in camera order: `(angle, camera)`.
    pub fn video_angles(&self) -> impl Iterator<Item = (usize, &Camera)> {
        self.cameras.iter().enumerate().filter(|(_, c)| c.video_track.is_some())
    }
    /// Enabled video angles: the cameras shown in the Multi-Camera view (keys 1–9 pick from these).
    pub fn shown_angles(&self) -> Vec<usize> {
        self.video_angles().filter(|(_, c)| c.enabled).map(|(i, _)| i).collect()
    }
    /// Angle whose video is on `track`.
    pub fn angle_of_video_track(&self, track: TrackId) -> Option<usize> {
        self.cameras.iter().position(|c| c.video_track == Some(track))
    }
    /// Whether an audio track belongs to a camera with video (switchable) rather than to an
    /// audio-only source.
    pub fn camera_of_audio_track(&self, track: TrackId) -> Option<usize> {
        self.cameras.iter().position(|c| c.audio_tracks.contains(&track))
    }
    /// The audio tracks that play for `angle` (None = all of them, as in a plain nest).
    /// Audio-only sources always play; camera audio follows [`MulticamAudio`].
    pub fn audible_tracks(&self, angle: Option<usize>) -> Vec<TrackId> {
        let mut v = Vec::new();
        for (i, c) in self.cameras.iter().enumerate() {
            let audio_only = c.video_track.is_none();
            let on = audio_only
                || match self.audio {
                    MulticamAudio::Camera1 => i == self.first_video_angle().unwrap_or(0),
                    MulticamAudio::AllCameras => true,
                    MulticamAudio::SwitchAudio => Some(i) == angle.or(self.first_video_angle()),
                };
            if on {
                v.extend(c.audio_tracks.iter().copied());
            }
        }
        v
    }
    pub fn first_video_angle(&self) -> Option<usize> {
        self.video_angles().map(|(i, _)| i).next()
    }
}

/// [`TrackItem::multicam`](crate::TrackItem::multicam): the angle a multi-camera clip shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MulticamSel {
    /// Multi-Camera ▸ Enable. Off: the clip plays like any nested sequence.
    pub enabled: bool,
    /// Camera index into [`MulticamSource::cameras`] (video clips: the picture; audio clips: the
    /// sound when the source switches audio).
    pub angle: u32,
    /// Where the picture sits: the whole frame, or one half of a stacked two-camera shot.
    #[serde(default, skip_serializing_if = "FrameSlot::is_full")]
    pub slot: FrameSlot,
}

/// [`Sequence::merged`](crate::Sequence::merged): what makes a sequence a merged clip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MergedClip {
    /// The video clip (None: audio-only merge).
    pub video: Option<ItemId>,
    pub audio: Vec<ItemId>,
    /// How the clips were synchronised.
    #[serde(default)]
    pub sync: String,
}

impl crate::TrackItem {
    /// The angle this clip shows when it is an enabled multi-camera clip, else None (it plays as an
    /// ordinary nest). Any nested sequence can be a multi-camera clip: without camera data its
    /// video tracks are the angles.
    pub fn multicam_angle(&self, _nested: &Sequence) -> Option<usize> {
        self.multicam.filter(|m| m.enabled).map(|m| m.angle as usize)
    }
}

impl Sequence {
    /// The cameras of this sequence used as a multi-camera source: its camera data, or for a plain
    /// sequence one camera per video track (named after the track) with all audio mixed.
    pub fn cameras(&self) -> MulticamSource {
        if let Some(m) = &self.multicam {
            return m.clone();
        }
        MulticamSource {
            cameras: self
                .video_tracks
                .iter()
                .enumerate()
                .map(|(i, t)| Camera {
                    name: t.name.clone(),
                    video_track: Some(t.id),
                    audio_tracks: self.audio_tracks.get(i).map(|a| vec![a.id]).unwrap_or_default(),
                    enabled: true,
                    source: None,
                    framing: None,
                    faces: None,
                })
                .collect(),
            audio: MulticamAudio::AllCameras,
            sync: String::new(),
        }
    }
    /// Video track index of `angle` when this sequence is used as a multi-camera source.
    pub fn angle_video_track_index(&self, angle: usize) -> Option<usize> {
        match &self.multicam {
            Some(mc) => {
                let id = mc.cameras.get(angle)?.video_track?;
                self.video_tracks.iter().position(|t| t.id == id)
            }
            None => (angle < self.video_tracks.len()).then_some(angle),
        }
    }
    /// A copy whose audio tracks are muted except those audible for `angle` (None = the source's
    /// default: camera 1, all, or the first angle when switching). Plain sequences are unchanged.
    pub fn with_angle_audio(&self, angle: Option<usize>) -> Sequence {
        let mut q = self.clone();
        if let Some(mc) = &self.multicam {
            let on = mc.audible_tracks(angle);
            for t in &mut q.audio_tracks {
                if !on.contains(&t.id) {
                    t.muted = true;
                }
            }
        }
        q
    }
}
