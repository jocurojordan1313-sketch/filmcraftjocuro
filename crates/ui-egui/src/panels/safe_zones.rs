//! Social Safe Zones: a Program monitor overlay that shades where a short-video app draws its
//! own interface over a vertical (9:16) video (the account name and caption at the bottom, the
//! like and share buttons down the right, the tabs at the top), so titles and faces can be kept
//! clear of them.
//!
//! The areas are our own approximations, drawn as plain shapes from published guidance for
//! 1080 × 1920 uploads (platform ad-spec pages and creator guides, which differ by a few per cent
//! and change as the apps do); no platform artwork is used. They are meant as a guide, not a
//! promise: keep important things a little inside the outline.
//!
//! Commands: `view.socialSafeZones.<id>` shows a platform's zones (`tiktok`, `reels`, `shorts`),
//! `view.socialSafeZones.off` hides them; `view.socialSafeZones` toggles the last one shown.

pub use filmcraft_project::social::{SocialPlatform, Zones};

/// The overlay's shapes over the picture `pic`: the rectangles the app covers, and the outline of
/// what stays clear (its right edge steps in where the button column starts).
pub fn zone_shapes(pic: egui::Rect, z: Zones) -> (Vec<egui::Rect>, Vec<egui::Pos2>) {
    if !pic.is_positive() || !pic.min.is_finite() || !pic.max.is_finite() {
        return (Vec::new(), Vec::new());
    }
    let (x0, y0, pw, ph) = (pic.left(), pic.top(), pic.width(), pic.height());
    let x = |f: f32| x0 + pw * f.clamp(0.0, 1.0);
    let y = |f: f32| y0 + ph * f.clamp(0.0, 1.0);
    let (top, bottom) = (y(z.top), y(1.0 - z.bottom));
    let (left, right, column) = (x(z.left), x(1.0 - z.right), y(z.right_from).clamp(top, bottom));
    let covered = vec![
        egui::Rect::from_min_max(pic.min, egui::pos2(pic.right(), top)),
        egui::Rect::from_min_max(egui::pos2(pic.left(), bottom), pic.max),
        egui::Rect::from_min_max(egui::pos2(pic.left(), top), egui::pos2(left, bottom)),
        egui::Rect::from_min_max(egui::pos2(right, column), egui::pos2(pic.right(), bottom)),
    ];
    let outline = vec![
        egui::pos2(left, top),
        egui::pos2(pic.right(), top),
        egui::pos2(pic.right(), column),
        egui::pos2(right, column),
        egui::pos2(right, bottom),
        egui::pos2(left, bottom),
        egui::pos2(left, top),
    ];
    (covered, outline)
}

/// Paint the platform's zones over the picture `pic`, with its name inside the clear area. Both
/// the shading and the outline mark the edge, so colour is not the only signal.
pub fn paint(ui: &egui::Ui, pic: egui::Rect, platform: SocialPlatform) {
    let p = ui.painter().with_clip_rect(pic);
    let (covered, outline) = zone_shapes(pic, platform.zones());
    for r in covered {
        p.rect_filled(r, 0.0, egui::Color32::from_black_alpha(120));
    }
    // a dark line under a light one reads on bright and dark footage alike
    p.line(outline.clone(), egui::Stroke::new(3.0, egui::Color32::from_black_alpha(160)));
    p.line(outline.clone(), egui::Stroke::new(1.0, egui::Color32::from_white_alpha(220)));
    if let (Some(a), Some(b)) = (outline.first(), outline.get(4)) {
        let label = tlf!("Social safe zones: {platform}", platform = platform.label());
        crate::automation::access_region(ui, "program.socialSafeZones", egui::Rect::from_two_pos(*a, *b), &label);
    }
    if let Some(at) = outline.first() {
        let text = tlf!("{platform} safe area", platform = platform.label());
        let font = egui::FontId::proportional((pic.height() / 50.0).clamp(9.0, 14.0));
        let at = *at + egui::vec2(4.0, 4.0);
        p.text(at + egui::vec2(1.0, 1.0), egui::Align2::LEFT_TOP, &text, font.clone(), egui::Color32::from_black_alpha(200));
        p.text(at, egui::Align2::LEFT_TOP, &text, font, egui::Color32::from_white_alpha(235));
    }
}

#[cfg(test)]
mod tests {
    use super::{SocialPlatform, zone_shapes};

    #[test]
    fn covered_areas_stay_on_the_picture_and_clear_of_its_middle() {
        let pic = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(270.0, 480.0));
        for p in SocialPlatform::ALL {
            let (covered, outline) = zone_shapes(pic, p.zones());
            assert!(!covered.is_empty() && outline.len() > 4, "{p:?}");
            for r in &covered {
                assert!(pic.contains_rect(*r), "{p:?}: {r:?} leaves the picture");
                assert!(!r.contains(pic.center()), "{p:?}: the middle of the frame is covered");
            }
            // the outline is the edge of what stays clear: inside the picture, clear of every band
            assert!(outline.iter().all(|q| pic.expand(0.01).contains(*q)));
            assert_eq!(SocialPlatform::from_id(p.id()), Some(p));
        }
        // a picture that isn't there draws nothing
        assert!(zone_shapes(egui::Rect::NOTHING, SocialPlatform::TikTok.zones()).0.is_empty());
    }
}
