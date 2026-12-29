#!/bin/sh
# Exercise Cargo's actual resolver with three local dependency graphs, no network.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/tango-release-tests.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/scripts" "$tmp/docs/releases"
cp scripts/release.sh "$tmp/scripts/"
cd "$tmp"
export CARGO_NET_OFFLINE=true
printf '[workspace]\nmembers=["crates/*"]\nresolver="2"\n' > Cargo.toml
for d in crates/core tui desktop/src-tauri; do
  mkdir -p "$d/src"
  touch "$d/src/lib.rs"
  printf '[package]\nname = "fixture-%s"\nversion = "1.0.0"\nedition = "2021"\n' "${d##*/}" > "$d/Cargo.toml"
  case "$d" in tui) prefix=..;; desktop/*) prefix=../..;; *) continue;; esac
  printf '[workspace]\n[dependencies]\nfixture-core = { path = "%s/crates/core" }\n' "$prefix" >> "$d/Cargo.toml"
done
for dir in . tui desktop/src-tauri; do cargo generate-lockfile --manifest-path "$dir/Cargo.toml"; done
printf '{\n  "version": "1.0.0"\n}\n' > desktop/src-tauri/tauri.conf.json
if sh scripts/release.sh prepare 1.1.0 2>/dev/null; then exit 1; fi
grep -q '1.0.0' tui/Cargo.toml
printf '# tango v1.1.0\n## English\nTest\n## 中文\n测试\n' > docs/releases/v1.1.0.md
cp tui/Cargo.lock stale
sh scripts/release.sh prepare 1.1.0
sh scripts/release.sh check v1.1.0
cp stale tui/Cargo.lock
if sh scripts/release.sh check 1.1.0 2>/dev/null; then echo 'stale TUI lock accepted'; exit 1; fi
mkdir -p bin
printf 'old' > bin/tango
if sh scripts/release.sh install --bin-dir "$tmp/bin" 2>/dev/null; then exit 1; fi
[ "$(cat bin/tango)" = old ]
mkdir -p target/release tui/target/release
for f in target/release/tango-serve target/release/tango-guard target/release/tango-acp target/release/tango-swarm-runtime tui/target/release/tango-tui; do
  echo "$f" > "$f"; chmod +x "$f"
done
sh scripts/release.sh install --bin-dir "$tmp/bin"
cmp bin/tango tui/target/release/tango-tui
cmp bin/tango-swarm-runtime target/release/tango-swarm-runtime
echo 'release fixtures passed'
