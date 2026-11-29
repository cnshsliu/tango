#!/bin/bash
# launchd wrapper for `tango task run --loop`.
# launchd does not inherit the shell environment, and none is needed: tango reads API keys from
# ~/.tango/env itself (plain KEY=VALUE lines, chmod 600), e.g. TKNET_API_KEY=..., and reads the
# file again whenever it changes — so an edited key reaches the running daemon without a restart.
# Sourcing the file here instead would freeze the keys of one moment as the daemon's environment.
set -u
export PATH="/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
exec /opt/homebrew/bin/tango task run --loop
