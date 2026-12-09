#!/bin/sh
# Build Tango.app: the window, the tango binary it runs as its sidecar, and the icon.
#
#   desktop/package-macos.sh [--identity <codesign identity>]
#
# What it does, in order:
#   1. builds `tango` (the TUI, which is also the CLI and serve) — release — and the desktop app;
#   2. assembles Tango.app/Contents: MacOS/tango-desktop, MacOS/tango (the sidecar, found next to
#      the executable at startup), Resources/icon.icns, Info.plist from packaging/Info.plist;
#   3. signs — with a Developer ID when one is in the keychain (CODESIGN_IDENTITY, or the first
#      "Developer ID Application" there), ad-hoc otherwise, so the app runs from this machine;
#   4. zips it into desktop/dist/ and prints the path.
#
# Notarization is not done here: it needs an Apple ID and an app-specific password
# (`xcrun notarytool submit … --wait`), which a build machine may not have. The signature is
# enough for the machine that built it and for an ad-hoc zipped artifact in CI.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' desktop/src-tauri/Cargo.toml | head -1)
commit=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)

identity=""
while [ $# -gt 0 ]; do
  case "$1" in
    --identity) identity=${2:?--identity needs a value}; shift 2 ;;
    *) echo "package-macos: unknown argument $1" >&2; exit 2 ;;
  esac
done
if [ -z "$identity" ]; then
  if [ -n "${CODESIGN_IDENTITY:-}" ]; then
    identity=$CODESIGN_IDENTITY
  else
    identity=$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -1)
  fi
fi
[ -n "$identity" ] || identity="-"

echo "package-macos: tango $version ($commit)"

# 1. the binaries. tui/ and desktop/ are workspaces of their own: each has its own target/.
echo "package-macos: building tango"
(cd tui && cargo build --release --locked)
echo "package-macos: building the window"
(cd desktop/src-tauri && cargo build --release --locked)

app="$root/desktop/dist/Tango.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

cp "$root/desktop/src-tauri/target/release/tango-desktop" "$app/Contents/MacOS/tango-desktop"
cp "$root/tui/target/release/tango-tui" "$app/Contents/MacOS/tango"
chmod +x "$app/Contents/MacOS/tango-desktop" "$app/Contents/MacOS/tango"
cp "$root/desktop/src-tauri/icons/icon.icns" "$app/Contents/Resources/icon.icns"

sed -e "s/__VERSION__/$version/g" -e "s/__BUILD__/$version/g" -e "s/__COMMIT__/$commit/g" \
  "$root/desktop/packaging/Info.plist" > "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

# 2. sign inside out: the sidecar first, then the app (signing the bundle seals what is in it)
sign() {
  codesign --force --timestamp=none --sign "$1" "$app/Contents/MacOS/tango" >/dev/null 2>&1
  codesign --force --timestamp=none --sign "$1" "$app/Contents/MacOS/tango-desktop" >/dev/null 2>&1
  codesign --force --timestamp=none --sign "$1" "$app" >/dev/null 2>&1
  codesign --verify --deep --strict "$app" >/dev/null 2>&1
}
echo "package-macos: signing with \"$identity\""
if sign "$identity"; then
  echo "package-macos: signature verifies"
elif [ "$identity" != "-" ]; then
  # A Developer ID is only worth what its chain is worth. On a machine where the Developer ID
  # intermediate is not trusted (a beta OS, a fresh keychain) every signature by it fails
  # verification, and an ad-hoc one is the honest fallback: it runs here, and a real notarized
  # build is the distributor's job, not this script's.
  echo "package-macos: \"$identity\" does not verify on this machine (its chain looks untrusted here)" >&2
  echo "package-macos: signing ad-hoc instead — this app runs on this machine only" >&2
  identity="-"
  sign "$identity" || { echo "package-macos: even the ad-hoc signature failed to verify" >&2; exit 1; }
  echo "package-macos: ad-hoc signature verifies"
else
  echo "package-macos: the ad-hoc signature failed to verify" >&2
  exit 1
fi

# 3. the artifact
mkdir -p "$root/desktop/dist"
out="$root/desktop/dist/Tango-$version-macos-$(uname -m).zip"
rm -f "$out"
(cd "$root/desktop/dist" && zip -qry "$out" Tango.app)
echo "$out"
