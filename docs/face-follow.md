# Follow faces and social safe zones

Two helpers for vertical (9:16) social clips made from widescreen footage.

## Follow faces

Finds the speaker's face over time and keeps it framed. The detector (`crates/faces`, UltraFace
RFB-320, MIT licence; see `crates/faces/model/README.md`) runs on the computer's processor inside
the app: nothing is downloaded or uploaded.

The framing does not chase every small movement. The face may move about 3 % of the picture (the
dead zone) before the framing follows; then it glides to the new spot over about a second
(smoothing). A face that is missed for a moment (a turned head, a hand in front) keeps the last
framing. Short misdetections are voted out by a running median.

**Multi-camera clips.** Put the playhead on a multi-camera clip in the vertical sequence and choose
Clip ▸ Multi-Camera ▸ **Follow Faces**. Every camera of its source is analysed (or the one given
by `camera`). The result is saved with the source, so every clip of that camera, in any sequence,
follows the face: switching cameras (keys 1–9, auto-switch) frames each new piece along the path,
and the path runs on across cuts. Camera Framing's zoom still applies. Position keyframes on these
clips belong to the follow: reframing replaces them. Run `multicam.trackFaces` with `clear: true`
to stop following (the clips keep the framing at their first frame).

**Ordinary clips.** Select the clips and choose Clip ▸ Video Options ▸ **Follow Face**. Their
Motion gets Scale to fill the frame (times `zoom`) and Position keyframes along the face path; they
are ordinary keyframes to edit afterwards. A rotated file (an iPhone or iPad clip stored upside
down) is analysed as it plays.

The face is placed a little above the middle of the frame, where a speaker's eyes sit
comfortably. With several people in the picture, the one on screen most (and largest) is followed.

| Id | Parameters | |
|---|---|---|
| `multicam.trackFaces` | `camera` (1-based) or `angle`, `sequence`, `rate` (pictures a second, 4), `deadZone` (0–0.3), `smoothing` (seconds), `clear`, `wait` | analyse the cameras and follow their faces; with only `deadZone`/`smoothing`, re-path the saved samples without analysing again |
| `clip.followFace` | `clips` (else the selection), `zoom` (1–10), `rate`, `deadZone`, `smoothing`, `wait` | keyframe ordinary clips to follow their face |

Both run as a background job (`jobs.list`, `jobs.cancel`); `wait: true` finishes before answering
and reports what was applied (`picturesWithFace` out of `pictures`, keyframes per clip).

## Social safe zones

Program monitor ▸ Settings (wrench) ▸ **Social Safe Zones**, or View ▸ Social Safe Zones, shades
the parts of a vertical video that TikTok, Instagram Reels or YouTube Shorts cover with their own
interface: the bands at the top and bottom (account name, caption, tabs) and the button column at
the right. Keep titles, captions and faces inside the outline.

The choice is saved with the sequence and also steers face following: followed faces (Follow
Faces on cameras, Follow Face on clips) are framed again, at once, so the face sits in the middle
of the clear width and a little above the middle of the clear height. Off frames them on the plain
frame again. With the picture already filling the frame's height, a face can only move sideways;
zoom in (Follow Face `zoom`, camera framing zoom) to give it room to move up too.

The areas are our own approximations, drawn as plain shapes from public guidance for 1080 × 1920
uploads; the apps change their layouts, so leave a little room. The numbers are in
`crates/project/src/social.rs`.

| Id | |
|---|---|
| `view.socialSafeZones.tiktok`, `.reels`, `.shorts` | show that platform's zones |
| `view.socialSafeZones.off` | hide them |
| `view.socialSafeZones` | toggle the last platform shown (`enabled` to set) |
| `sequence.setSafeArea` | the engine command behind them: `platform` (`tiktok`, `reels`, `shorts`, `off`) and `sequence`; reports `reframedClips` and `followedClips` |
