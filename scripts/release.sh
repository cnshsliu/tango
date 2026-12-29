#!/bin/sh
# Local only. Cargo owns lockfiles. Never commit, tag or push here.
set -eu
cd "$(dirname "$0")/.."
unset CARGO_TARGET_DIR
die() { echo "release: $*" >&2; exit 1; }
version_of() { awk '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^version = "/ {gsub(/"/,"",$3); print $3; exit}' "$1"; }
notes() {
  file="docs/releases/v$v.md"
  [ -s "$file" ] || die "missing $file"
  awk -v v="$v" 'NR==1 && $0!="# tango v"v {exit 1}
    /^## English$/ {en=NR; next} /^## 中文$/ {zh=NR; next}
    NF && !/^#/ {if(zh) b++; else if(en) a++}
    END {if(!en || zh<=en || !a || !b) exit 1}' "$file" || die "expected title, English and 中文 notes in $file"
}
# The root, independent TUI and desktop each have a Cargo.lock. Use the Cargo
# resolver rather than editing lock entries or refreshing unrelated packages.
locks() {
  for dir in . tui desktop/src-tauri; do
    [ -s "$dir/Cargo.lock" ] || die "missing $dir/Cargo.lock"
  done
}
check() {
  notes
  locks
  for file in crates/*/Cargo.toml tui/Cargo.toml desktop/src-tauri/Cargo.toml; do
    [ "$(version_of "$file")" = "$v" ] || die "expected $v in $file"
  done
  grep -Fq "  \"version\": \"$v\"" desktop/src-tauri/tauri.conf.json || die "expected $v in tauri.conf.json"
  for dir in . tui desktop/src-tauri; do
    # resolve the full graph; --no-deps skips lockfile validation. Restrict
    # platform downloads to the local host instead of every possible target.
    cargo metadata --manifest-path "$dir/Cargo.toml" --format-version 1 --locked --filter-platform "$host" >/dev/null
  done
  echo "release: check ok (version $v)"
}
stage=''
cleanup() { if [ -n "$stage" ]; then rm -rf "$stage"; fi; }
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
case "${1:-}" in
  prepare|check)
    [ "$#" -le 2 ] || die 'expected [X.Y.Z]'
    if [ "$1" = prepare ]; then [ -n "${2:-}" ] || die 'prepare requires X.Y.Z'; fi
    v=${2:-$(version_of tui/Cargo.toml)}; v=${v#v}
    case "$v" in *[!0-9.]*|'') die 'expected X.Y.Z';; esac
    printf '%s\n' "$v" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' || die 'expected X.Y.Z'
    host=$(rustc -vV | awk '/^host:/{print $2}')
    if [ "$1" = check ]; then check; exit; fi
    notes
    locks
    stage=$(mktemp -d "${TMPDIR:-/tmp}/tango-version.XXXXXX")
    # Resolve against a staged manifest tree first. A failed resolution never
    # leaves a half-bumped checkout. No source, caches or credentials copied.
    for f in Cargo.toml Cargo.lock crates/*/Cargo.toml tui/Cargo.toml tui/Cargo.lock desktop/src-tauri/Cargo.toml desktop/src-tauri/Cargo.lock desktop/src-tauri/tauri.conf.json; do
      mkdir -p "$stage/$(dirname "$f")"
      case "$f" in
        */Cargo.toml)
          mkdir -p "$stage/$(dirname "$f")/src"
          touch "$stage/$(dirname "$f")/src/lib.rs" "$stage/$(dirname "$f")/src/main.rs"
          awk -v v="$v" '/^\[package\]/{p=1} /^\[/ && !/^\[package\]/{p=0}
            p && /^version = "/ {$0="version = \""v"\""; found++} {print} END {if(found!=1)exit 1}' "$f" > "$stage/$f" ;;
        *.json) awk -v v="$v" '/^  "version": "/ {sub(/: "[^"]*"/, ": \""v"\""); found++} {print} END {if(found!=1)exit 1}' "$f" > "$stage/$f" ;;
        *) cp "$f" "$stage/$f" ;;
      esac
    done
    for dir in . tui desktop/src-tauri; do
      cargo update --offline --workspace --manifest-path "$stage/$dir/Cargo.toml"
    done
    for f in Cargo.lock crates/*/Cargo.toml tui/Cargo.toml tui/Cargo.lock desktop/src-tauri/Cargo.toml desktop/src-tauri/Cargo.lock desktop/src-tauri/tauri.conf.json; do
      if ! cmp -s "$stage/$f" "$f"; then cp "$stage/$f" "$f"; echo "updated $f"; fi
    done ;;
  build|install)
    bins='tango-serve tango-acp tango-guard tango-swarm-runtime'
    tui=tui/target/release/tango-tui
    if [ "$1" = build ]; then
      [ "$#" -eq 1 ] || die 'build takes no arguments'
      cargo build --release --locked --workspace
      cargo build --release --locked --manifest-path tui/Cargo.toml
      [ "$("$tui" --version)" = "$(version_of tui/Cargo.toml)" ] || die 'wrong TUI version'
      dest=target/release
      names=tango-tui
    else
      [ "$#" -eq 3 ] && [ "$2" = --bin-dir ] && [ -n "$3" ] || die 'install --bin-dir DIR required'
      dest=$3
      names="tango tang tango-tui $bins"
    fi
    for f in "$tui" $(for b in $bins; do echo target/release/"$b"; done); do
      [ -x "$f" ] || die "missing $f"
    done
    mkdir -p "$dest"
    stage=$(mktemp -d "$dest/.tango-install.XXXXXX")
    for b in $names; do
      [ ! -d "$dest/$b" ] || die "directory at $dest/$b"
      case "$b" in tango|tang|tango-tui) src=$tui;; *) src=target/release/$b;; esac
      cp "$src" "$stage/$b"
    done
    for b in $names; do mv -f "$stage/$b" "$dest/$b"; done ;;
  *) die 'use prepare X.Y.Z | check [X.Y.Z] | build | install --bin-dir DIR' ;;
esac
