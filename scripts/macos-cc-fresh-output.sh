#!/bin/sh
# Unlink the linker's -o target before cc writes it.
#
# On macOS, `ld -o tango-tui` overwrites the existing Mach-O in place. If tango is
# running from that vnode, AMFI invalidates the code signature: the process is
# SIGKILL'd (`killed`) and every later exec of that path dies the same way
# (crash report: "Code Signature Invalid") until the file is replaced or
# `codesign --force -s -` rewrites it. Removing the path first makes ld create
# a new inode; the running process keeps the old (deleted) one until it exits.
set -e
out=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "-o" ]; then
    out=$arg
  fi
  prev=$arg
done
if [ -n "$out" ] && [ -e "$out" ]; then
  rm -f "$out"
fi
exec "${MACOS_CC:-cc}" "$@"
