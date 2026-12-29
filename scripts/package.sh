#!/bin/sh
# Assemble a tango package from a built tree: the launcher binary and the Swarm Runtime,
# plus the installers. tango-tui also runs the CLI and serve in-process; tango-swarm-runtime
# is the separate local Swarm coordinator process.
#
#   scripts/package.sh <version> <platform> <out-dir> [binary] [swarm-binary]
#   platform: darwin-arm64 | darwin-x64 | linux-x64 | linux-arm64 | windows-x64 | windows-arm64
#   binary:   default tui/target/release/tango-tui (pass the --target path for a cross build)
#   swarm-binary: default derived from binary (target/<triple>/release/tango-swarm-runtime)
# A tarball for macOS and Linux, a zip for Windows (the binaries are tango-tui.exe and
# tango-swarm-runtime.exe there; the script runs under Git Bash on the Windows runner). Prints
# the path of the package.
set -eu

version=$1
platform=$2
out=$3
binary=${4:-tui/target/release/tango-tui}

root=$(cd "$(dirname "$0")/.." && pwd)
case "$platform" in
  windows-*) exe=tango-tui.exe; swarm_exe=tango-swarm-runtime.exe ;;
  *) exe=tango-tui; swarm_exe=tango-swarm-runtime ;;
esac
swarm_binary=${5:-}
if [ -z "$swarm_binary" ]; then
  case "$binary" in
    tui/target/*)
      release_suffix=${binary#tui/target/}
      target_prefix=${release_suffix%%release/*}
      swarm_binary="target/${target_prefix}release/$swarm_exe"
      ;;
    *) swarm_binary="target/release/$swarm_exe" ;;
  esac
fi
[ -x "$root/$binary" ] || { echo "package: no binary at $binary — build first (cargo build --release in tui/)" >&2; exit 1; }
[ -x "$root/$swarm_binary" ] || { echo "package: no Swarm Runtime at $swarm_binary — build first (cargo build --release -p tango-swarm)" >&2; exit 1; }
[ -f "$root/install.sh" ] || { echo "package: install.sh missing" >&2; exit 1; }
[ -f "$root/install.ps1" ] || { echo "package: install.ps1 missing" >&2; exit 1; }

name="tango-$version-$platform"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
pkg="$stage/$name"
mkdir -p "$pkg/tui/target/release" "$pkg/target/release"
cp "$root/$binary" "$pkg/tui/target/release/$exe"
cp "$root/$swarm_binary" "$pkg/target/release/$swarm_exe"
cp "$root/install.sh" "$root/install.ps1" "$pkg/"
commit=$(git -C "$root" rev-parse --short HEAD 2>/dev/null || echo unknown)
cat > "$pkg/VERSION" <<EOF
name tango
version $version
platform $platform
commit $commit
EOF

mkdir -p "$out"
case "$platform" in
  windows-*)
    # Windows' own bsdtar writes zip by extension (-a); Git Bash's zip is not installed
    /c/Windows/System32/tar.exe -a -cf "$(cygpath -w "$out/$name.zip")" -C "$(cygpath -w "$stage")" "$name"
    echo "$out/$name.zip"
    ;;
  *)
    tar -czf "$out/$name.tar.gz" -C "$stage" "$name"
    echo "$out/$name.tar.gz"
    ;;
esac
