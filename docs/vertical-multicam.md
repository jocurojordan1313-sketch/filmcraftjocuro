# Vertical multi-camera framing

Widescreen cameras cut into a vertical (9:16) sequence, each camera framed on its own subject, plus
stacked two-camera shots. The commands live in `crates/engine/src/vertical.rs`.

## Using it

1. Create the multi-camera source sequence as usual (Clip ▸ Create Multi-Camera Source Sequence…).
2. Make a vertical sequence (for example 1080 × 1920) and edit the multi-camera clip into it.
3. Put the playhead on the clip, press the key of a camera (1–9) and choose **Camera Framing…**
   (Clip ▸ Multi-Camera, or the Program monitor's settings menu). Set the horizontal and vertical
   centre of the window and the zoom. Do the same for every camera.
4. Switch cameras as before (keys 1–9 stopped or while playing, Ctrl+1–9). Every switch frames the
   new piece with its camera's framing.
5. For a two-person shot, put the playhead on a piece and choose **Stack Two Cameras…**: that piece
   shows one camera in the bottom half, and a copy on the first free track above shows another
   camera in the top half. **Unstack Cameras** puts one camera back on the whole frame.

## How it works

- A camera's framing (`Camera::framing`: centre `x`, `y` from 0 to 1, `zoom` from 1 to 10) is stored
  on the multi-camera source, so every clip of that camera frames the same way, in every sequence.
- A multi-camera clip has a slot (`MulticamSel::slot`: `full`, `top` or `bottom`). Reframing sets the
  clip's Motion Position and Scale so the picture fills its slot around the framing point, never
  showing past the picture's edge; stacked clips also get a Crop (Top and Bottom) so each stays in
  its half.
- A clip whose Position, Scale or Anchor Point is keyframed is never reframed, so hand-made moves
  stay. A full-frame clip of a camera without framing keeps its own Motion, as before.
- Framing is applied to the active sequence when it is set and to the pieces each switch changes.
  Run `multicam.reframe` in another sequence that uses the same source to update it.

## Commands

| Id | Parameters | |
|---|---|---|
| `multicam.setFraming` | `camera` (1-based) or `angle`, `x`, `y`, `zoom`, `clear`, `sequence` | store a camera's framing and reframe the active sequence |
| `multicam.reframe` | `clips` | apply the framing again |
| `multicam.stack` | `topCamera`/`topAngle`, `bottomCamera`/`bottomAngle`, `clip`, `time` | stacked two-camera shot |
| `multicam.unstack` | `keep` (`top` or `bottom`), `clip`, `time` | back to one camera |

`multicam.inspect` reports each camera's `framing` and the clip's `slot`. Agents reach the commands
through `filmcraft-cli mcp` like any other command, and scripts through `filmcraft-cli run`, with
lines such as `{"id":"multicam.setFraming","params":{"camera":1,"x":0.3}}`.

## Following faces

Instead of a fixed framing point, a camera can follow its speaker's face: see
[face-follow.md](face-follow.md) (`multicam.trackFaces`).
