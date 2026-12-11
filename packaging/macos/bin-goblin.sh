#!/usr/bin/env bash
# Build Bin Goblin and install it as a double-clickable app on this Mac:
#
#   packaging/macos/bin-goblin.sh [--skip-build]
#
# Writes /Applications/Bin Goblin.app (BIN_GOBLIN_DEST overrides the folder), ad-hoc signed, so it is for
# this Mac only. It never touches an installed FilmCraft.app. Quit Bin Goblin first.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DEST="${BIN_GOBLIN_DEST:-/Applications}/Bin Goblin.app"
ID='local.bin-goblin'
cd "$ROOT"
if [[ "${1:-}" != --skip-build ]]; then
  cargo build --release --locked -p filmcraft -p filmcraft-cli --features filmcraft/neural-voices
fi
if pgrep -f "$DEST/Contents/MacOS/" >/dev/null; then echo "error: quit Bin Goblin first" >&2; exit 1; fi
if [[ -e "$DEST" && "$(plutil -extract CFBundleIdentifier raw -o - "$DEST/Contents/Info.plist")" != "$ID" ]]; then
  echo "error: $DEST is a different app" >&2; exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
APP="$WORK/Bin Goblin.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/filmcraft "$APP/Contents/MacOS/Bin Goblin"
cp target/release/filmcraft-cli "$APP/Contents/MacOS/filmcraft-cli"
cp assets/app-icon/bin-goblin.icns "$APP/Contents/Resources/BinGoblin.icns"
cp NOTICE LICENSE-MIT LICENSE-APACHE "$APP/Contents/Resources/"
printf 'APPL????' >"$APP/Contents/PkgInfo"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
python3 - "$VERSION" "$(git rev-parse HEAD)" "$ID" "$APP/Contents/Info.plist" <<'PY'
import plistlib, sys
version, sha, ident, out = sys.argv[1:]
text = open("packaging/macos/Info.plist.in", encoding="utf-8").read()
for key, value in (("@VERSION@", version), ("@SHORT_VERSION@", version.split("-")[0]), ("@BUILD_SHA@", sha)):
    text = text.replace(key, value)
p = plistlib.loads(text.encode())
p.update(CFBundleDisplayName="Bin Goblin", CFBundleName="Bin Goblin", CFBundleExecutable="Bin Goblin", CFBundleIdentifier=ident, CFBundleIconFile="BinGoblin",
         NSMicrophoneUsageDescription="Bin Goblin uses the microphone to record voice-over onto the timeline.")
# The official FilmCraft owns the .fcproj type; Bin Goblin can open it but doesn't take it over.
p["UTImportedTypeDeclarations"] = p.pop("UTExportedTypeDeclarations")
p["UTImportedTypeDeclarations"][0].pop("UTTypeIconFile", None)
p["CFBundleDocumentTypes"][0]["LSHandlerRank"] = "Alternate"
with open(out, "wb") as f:
    plistlib.dump(p, f)
PY
codesign --force --sign - --timestamp=none "$APP/Contents/MacOS/filmcraft-cli"
codesign --force --sign - --timestamp=none --entitlements packaging/macos/entitlements.plist "$APP"
codesign --verify --strict --deep "$APP"
rm -rf "$DEST"
ditto "$APP" "$DEST"
echo "installed $DEST ($VERSION)"
