#!/bin/sh
# Build Tango's installers with tauri's own bundler, for the platform this script runs on.
#
#   desktop/package.sh [--no-install-cli]
#
#   Windows  Tango_<version>_x64-setup.exe (NSIS) and Tango_<version>_x64_en-US.msi
#   Linux    Tango_<version>_amd64.deb, .AppImage and .rpm
#   macOS    Tango.app under target/ (unsigned; desktop/package-macos.sh is the one
#            that signs it and puts it in dist/)
#
# What it does, in order:
#   1. builds `tango-tui` (the TUI, which is also the CLI and serve) — release; the window's
#      build script copies it in as the app's sidecar;
#   2. finds the tauri CLI: `tauri` on PATH, else `cargo tauri`, else `@tauri-apps/cli`
#      from npm, installed under desktop/src-tauri/target/tauri-cli on first use
#      (`--no-install-cli` refuses instead of installing);
#   3. runs `tauri build` and copies everything it made into `desktop/dist/`.
#
# A cross-compile is not attempted: the bundler needs each platform's own tools (WiX and
# NSIS on Windows, linuxdeploy on Linux), so a Windows or Linux package is built on that
# platform — CI does it on a hosted runner (the `desktop-bundle` job).
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' desktop/src-tauri/Cargo.toml | head -1)
allow_cli=1
while [ $# -gt 0 ]; do
  case "$1" in
    --no-install-cli) allow_cli=0; shift ;;
    *) echo "package: unknown argument $1" >&2; exit 2 ;;
  esac
done

echo "package: building tango ($version)"
(cd tui && cargo build --release --locked)

cli="$root/desktop/src-tauri/target/tauri-cli"
if command -v tauri >/dev/null 2>&1; then
  tauri_cmd="tauri"
elif cargo tauri --version >/dev/null 2>&1; then
  tauri_cmd="cargo tauri"
elif [ "$allow_cli" = 1 ] && command -v npm >/dev/null 2>&1; then
  # npm's own `npx`/`npm exec` read `--locked` as an option of their own (npm 12), so the CLI
  # is installed into a prefix and its executable is called directly. Under `target/`, which
  # git ignores; a second run finds it there.
  if [ ! -x "$cli/node_modules/.bin/tauri" ]; then
    echo "package: no tauri CLI found; installing @tauri-apps/cli into $cli"
    mkdir -p "$cli"
    npm install --prefix "$cli" --no-audit --no-fund @tauri-apps/cli@2
  fi
  tauri_cmd="$cli/node_modules/.bin/tauri"
else
  echo "package: the tauri CLI is missing — cargo install tauri-cli --locked, or npm install -g @tauri-apps/cli" >&2
  exit 1
fi

echo "package: building the window and its installers ($tauri_cmd)"
# shellcheck disable=SC2086
(cd desktop/src-tauri && $tauri_cmd build -- --locked)

bundle="$root/desktop/src-tauri/target/release/bundle"
dist="$root/desktop/dist"
mkdir -p "$dist"
find "$bundle" -type f \( -name '*.exe' -o -name '*.msi' -o -name '*.deb' -o -name '*.AppImage' -o -name '*.rpm' -o -name '*.dmg' \) \
  -exec cp -p {} "$dist" \;
# `dist/Tango.app` belongs to desktop/package-macos.sh (signed, with its own zip): the
# unsigned app tauri just made under target/ is not copied over it
echo "package: made"
ls -lh "$dist" | sed 's/^/  /'
