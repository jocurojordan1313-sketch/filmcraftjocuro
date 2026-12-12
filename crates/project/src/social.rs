//! Social Safe Zones: where a short-video app draws its own interface over a vertical (9:16)
//! video (the tabs at the top, the account name and caption at the bottom, the like and share
//! buttons down the right). The Program monitor shades them, and a sequence set to a platform
//! ([`crate::Sequence::safe_area`]) frames followed faces inside the clear area.
//!
//! The areas are our own approximations from published guidance for 1080 × 1920 uploads
//! (platform ad-spec pages and creator guides, which differ by a few per cent and change as the
//! apps do). They are a guide: keep important things a little inside the outline.

use serde::{Deserialize, Serialize};

/// The platforms whose zones can be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SocialPlatform {
    TikTok,
    Reels,
    Shorts,
}

/// Where an app's interface covers a 9:16 video, as fractions of the picture: bands at the top
/// and bottom, a margin at the left, and the button column at the right, which starts
/// `right_from` down the picture and runs into the bottom band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zones {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
    pub right_from: f32,
}

/// Pixels of a 1080 × 1920 upload as a fraction of its width or height.
/// Where a face sits down the clear area: 12 % of its height above the middle.
const FACE_HEIGHT: f64 = 0.38;

const fn w(px: f32) -> f32 {
    px / 1080.0
}
const fn h(px: f32) -> f32 {
    px / 1920.0
}

impl SocialPlatform {
    pub const ALL: [SocialPlatform; 3] = [SocialPlatform::TikTok, SocialPlatform::Reels, SocialPlatform::Shorts];

    pub fn id(self) -> &'static str {
        match self {
            SocialPlatform::TikTok => "tiktok",
            SocialPlatform::Reels => "reels",
            SocialPlatform::Shorts => "shorts",
        }
    }

    pub fn from_id(id: &str) -> Option<SocialPlatform> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    /// The platform's name: it identifies whose layout is drawn (the feature itself is Social
    /// Safe Zones).
    pub fn label(self) -> &'static str {
        match self {
            SocialPlatform::TikTok => "TikTok",
            SocialPlatform::Reels => "Instagram Reels",
            SocialPlatform::Shorts => "YouTube Shorts",
        }
    }

    /// Where a followed face's centre goes, as fractions of the frame: in the middle of the clear
    /// width, and a little above the middle of the clear height, where a speaker's eyes sit
    /// comfortably. `None` (no platform) is the plain frame.
    pub fn face_aim(platform: Option<SocialPlatform>) -> (f64, f64) {
        let z = platform.map_or(Zones { top: 0.0, bottom: 0.0, left: 0.0, right: 0.0, right_from: 1.0 }, SocialPlatform::zones);
        let (l, r) = (f64::from(z.left), 1.0 - f64::from(z.right));
        let (t, b) = (f64::from(z.top), 1.0 - f64::from(z.bottom));
        ((l + r) / 2.0, t + FACE_HEIGHT * (b - t))
    }

    /// The covered areas (see the module docs for where the numbers come from).
    pub fn zones(self) -> Zones {
        match self {
            SocialPlatform::TikTok => Zones { top: h(130.0), bottom: h(380.0), left: w(60.0), right: w(140.0), right_from: h(760.0) },
            SocialPlatform::Reels => Zones { top: h(220.0), bottom: h(420.0), left: w(60.0), right: w(130.0), right_from: h(900.0) },
            SocialPlatform::Shorts => Zones { top: h(150.0), bottom: h(380.0), left: w(48.0), right: w(130.0), right_from: h(860.0) },
        }
    }
}
