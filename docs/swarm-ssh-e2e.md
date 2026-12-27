# Swarm SSH acceptance run

This is an opt-in, two-machine test. The worker runs on the invoking Unix host; the coordinator is a separate Linux machine. Neither the local IPC test nor a successful SSH login alone exercises this path.

## Prerequisites

- Build `cargo build --locked --release -p tango-swarm` from the same source on both hosts. The local worker must have a working sandbox (`sandbox-exec` on macOS, bubblewrap with usable namespaces on Linux).
- Use a dedicated, unprivileged Linux test account with an alphanumeric username and a private home at `/home/<username>`. Use a trusted SSH alias with its server key already pinned and working noninteractive authentication. The account needs `ssh-keygen`, `/usr/sbin/sshd` with inetd mode, and permission to execute the coordinator binary. The absolute binary path must have no spaces.
- Use Python 3.9+ without `-O`, `/usr/bin/ssh` and `ssh-keygen` locally. Run from the checkout root. Do not use a production Runtime root.

```sh
SWARM_TEST_BIN=target/release/tango-swarm-runtime \
  python3 scripts/swarm-ssh-e2e.py swarm-test-linux \
  /home/tester/tango/target/release/tango-swarm-runtime
```

`SWARM_TEST_BIN` defaults to the debug binary. `SWARM_TEST_SSH_OPTIONS` is for trusted operator SSH options (for example an existing jump host). Never put secret values into these arguments. Do not override host verification.

## What it proves

The operator connection creates a private temporary directory and isolated Runtime. It starts `sshd -i` over the existing authenticated stream, without listening on another port. A second SSH handshake uses an ephemeral host key pinned through the operator connection and a temporary worker key restricted to `remote-gateway --node alpha`. Neither private key is transmitted. No system SSH configuration or user `authorized_keys` is edited.

1. The actual worker connects when idle, then claims a medium-risk research task, writes `report.md` under confinement and uploads the bytes. The script checks the digest and review state, approves through a separate reviewer member, and runs a downstream worker that must copy the verified predecessor bytes. It checks the second digest and released capacity.
2. A test JSONL client on a real SSH session takes a lease, renews it, and verifies one held slot. The operator stops the Runtime and starts it again via RPC. The old channel must fail to publish or already be closed; no stale deliverable may appear. The actual worker then completes attempt 2 and the script verifies the hash of `attempt:2` and zero held slots.

Require both `PASS SSH` lines and exit status zero. The test uses `--once` for deterministic worker invocations; it is not a continuous-service soak test. The script stops its own Runtime and removes the temporary roots on normal exit or assertion failure. After a lost operator connection, inspect only the test account's newly created `swarm-test.*` directory and stop that isolated Runtime before removing it.

For scheduler semantics and separate local gateway restart tests, see [remote scheduling](swarm-remote-scheduler.md).
