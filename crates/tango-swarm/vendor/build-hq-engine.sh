#!/bin/sh
# Rebuild only when upgrading Babylon. Cargo and the dashboard run offline.
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
npm install --prefix "$tmp" --no-audit --no-fund --ignore-scripts @babylonjs/core@8.56.2 esbuild@0.25.12
cp hq-engine.mjs "$tmp/"
"$tmp/node_modules/.bin/esbuild" "$tmp/hq-engine.mjs" --bundle --format=esm --minify --legal-comments=inline --outfile="$tmp/engine.js"
gzip -n -9 -c "$tmp/engine.js" > hq-engine.js.gz
cat "$tmp/node_modules/@babylonjs/core/NOTICE.md" "$tmp/node_modules/@babylonjs/core/license.md" | tr -d '\r' > babylon-license.txt
