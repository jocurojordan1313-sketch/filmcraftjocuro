# Patched craft-libs crates (Bin Goblin)

These folders are copies of three crates from [storytold/craft-libs](https://github.com/storytold/craft-libs) at
rev `f9bc79a98c309c908380f4b75015384ba6ccc324` (the rev the root `Cargo.toml` pins), with one change: floating
windows that join side by side. The root `Cargo.toml` swaps them in through
`[patch."https://github.com/storytold/craft-libs"]`, so every crate of the build uses them in place of the
originals. They are not workspace members (`exclude = ["vendor"]`).

| Folder | Upstream crate |
|---|---|
| `behavior` | `crates/behavior` (`craft-behavior`): the dock model |
| `ui-panels` | `crates/ui-panels` (`craft-ui-panels`): drop zones and drop marks |
| `ui-patterns` | `crates/ui-patterns` (`craft-ui-patterns`): the dock area that draws floating windows |

Licence: MIT OR Apache-2.0, as upstream (`LICENSE-MIT`, `LICENSE-APACHE` here; copyright the ArtCraft Team and the
craft-libs contributors). Each `Cargo.toml` spells out what upstream inherits from its workspace; the
`ui-panels` and `ui-patterns` tests and stories stay upstream, and `behavior` keeps its tests.

## The change

`joined-floating-windows.patch` is the whole change against the upstream rev, for review and for carrying it to a
newer rev.

- `Floating::joined` (behavior `dock/node.rs`, `dock/joins.rs`): a floating window can join another's frame; its
  column shows beside that window's columns, in one OS window. Saved layouts without the field load as before; a
  link to a missing window, or a loop, loads as a window of its own.
- `DockPlacement::Join { after }` and `DockPlacement::for_zone_joining`: a drop on the start or end side of a floating
  group joins a column there; the frame widens by it, and narrows again when a column leaves.
- `DockConfig::join_floating_sides` (ui-panels, default off): floating groups take drops on their sides, marked by a
  band along that side. Bin Goblin turns it on in `crates/ui-egui/src/dock_ui.rs`.
- The dock area (ui-patterns) draws a frame's columns side by side and closes them together.

## Moving to a newer craft-libs rev

When the root `Cargo.toml` moves its craft-libs rev: copy the three crates from the new rev over these folders
(keeping these `Cargo.toml` files, updated for any new dependency), apply `joined-floating-windows.patch`, fix what no
longer applies, and run `cargo test --manifest-path vendor/craft-libs/behavior/Cargo.toml dock`. If upstream ever
ships side-by-side floating windows itself, delete this folder and the `[patch]` section instead.
