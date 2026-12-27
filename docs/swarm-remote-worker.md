# Swarm Phase 3 remote worker (untrusted-node claim loop)

2026-12-27 · implementation file: `crates/tango-swarm/src/remote_worker.rs` (binary module)
· companion: `docs/swarm-remote-transport.md` (the OpenSSH gateway this talks to)

`remote_worker.rs` is the machine that *does* remote work. It runs on a workstation
or VPS that has no Swarm Runtime, no SQLite and no credentials: it dials the runtime
account over a pre-provisioned SSH alias, registers itself as a one-slot node, claims
one task, runs **one command the operator wrote in its own config file**, uploads the
`report.md` artifact, and reconnects for the next claim until it is stopped.

```text
operator config ──command──▶ remote_worker ──ssh──▶ per-node forced command
      (local, trusted)          │                     remote_transport::gateway
                                │                     (trusted nodeId, session pin)
                                ▼
                        sandboxed child            Runtime (leases, tasks, CAS,
                     (no network, no env leaks)     budget, deliverables) — the only authority
```

## What this module is *not*

| Temptation | Reality here |
| --- | --- |
| "The assignment should say what to run" | Never. Only `command` from the operator's config is executed. An assignment carrying a command/path/credential key is refused. |
| "Keep a worker database of tasks" | No SQLite, no object store, no runtime socket, no auth/member token. The worker holds only `sessionId` + `leaseId` + `fencingToken` in memory. |
| "Stream the command's output back" | stdout/stderr are `Stdio::null()`. Nothing the command prints is captured or transmitted; only `report.md` is. |
| "Give the worker a retry loop for finish" | If `remote.finish` is not accepted the session errors out and the lease is left for the coordinator's sweep. The worker never re-claims on a new session to smuggle an unproven report. |
| "Run unconfined when the sandbox is missing" | It refuses to start, and refuses the claim if confinement cannot be applied. |

## Trust model

* **Wire input is untrusted.** `parse_claim` / `parse_inputs` are the only readers of
  coordinator responses. Ids must be path-safe components, the lease/fencing evidence
  must be present and sane, and `inputs[].digest` must equal `sha256(reportText)`
  before a claim is accepted. `write_inputs` then reads each materialized file back and
  re-hashes it, so the bytes the command sees are the digest-verified bytes.
* **No command-shaped keys.** `FORBIDDEN_ASSIGNMENT_KEYS` /
  `FORBIDDEN_ASSIGNMENT_PREFIXES` reject `command`, `cmdLine`, `shell`, `argv`, `script*`,
  `exec*`, `path`, `cwd`, `dir`, `home*`, `projectRoot`, `workspacePath`, `token`,
  `secret*`, `ssh*`, `socket*`, `endpoint`, `db*`, `sqlite*`, `nodeId`, `sessionId`,
  `uri`, `url`, `env` and friends — by exact match and by prefix, case-insensitively.
  Benign descriptors (`workspaceKind`, `risk`, `acceptance`, `deliverableId`, `title`,
  `description`, `attempt`, `inputs`) stay allowed; a test pins both directions.
* **No identity from the wire.** The worker never sends `nodeId`; the gateway injects the
  trusted one and pins `sessionId` to the value it returned from `remote.connect`.
* **Selectors bind the work.** Optional `swarmId` / `memberId` in the config are sent as
  the claim filter *and* re-checked against the assignment: a node scoped to one swarm
  refuses another's task instead of running it.
* **Local paths come from local config.** `scratch` (with `~` expanded from `HOME` /
  `USERPROFILE` only) is the single filesystem anchor; the workspace layout is
  `task_workspace::ensure_general_workspace`, the same link-safe containment check the
  local Runtime uses, so a claim can never name a directory.
* **The config file must be a regular file**, not a symlink, ≤ 256 KiB, and unknown keys
  are rejected so a typo cannot silently drop a selector or a budget cap.
* **Environment.** The child is built by `sandbox::shell_command_with_workspace` and then
  passed through `agent_relay::sanitize_agent_environment`: `env_clear` plus an allowlist
  (`PATH`, `PATHEXT`, `SystemRoot`/`ComSpec`, `TMPDIR`/`TEMP`/`TMP`, OS/arch), with
  `HOME`/`USERPROFILE` redirected into the per-claim `.worker-home` and `TANGO_HOME`
  removed outright, so the child is never mistaken for a runtime-backed agent. No `SSH_*`,
  no `TANGO_*`, no cloud/gateway keys survive. The child is given **no** lease proof, so it
  has no way to speak for the session.
* **Network.** The command runs inside a profile that denies network (`sandbox-exec`,
  `bwrap --unshare-net`, or AppContainer). The worker itself opens no sockets: `ssh` is
  the only program it starts, and the child cannot reach it (its stdin is null, not the
  channel).

## Protocol used

One SSH session = one `Channel` = one runtime session = at most one claim.

| Call | Params sent | Expected result |
| --- | --- | --- |
| `remote.connect` | `capabilities`, `os`, `arch`, `sandboxEnforced`, `cpuCores: 1`, `maxConcurrency: 1` | `{sessionId, nodeId}` |
| `remote.claim` | `sessionId`, optional `swarmId`, `memberId`, `reserveCny` | `{assignment: null \| {taskId, swarmId, memberId, attempt, title, description, leaseId, fencingToken, inputs[]}}` |
| `remote.heartbeat` | `sessionId`, `leaseId`, `fencingToken` | directives (`stopWorkers`, `releaseLeases`, `drain`) |
| `remote.finish` | `sessionId`, `leaseId`, `fencingToken`, `reportText` | ok |
| `remote.fail` | `sessionId`, `leaseId`, `fencingToken`, `reason` (≤ 512 B, never output) | ok |
| `remote.disconnect` | `sessionId` | ok — ends the session, which releases any lease it held |

`sandboxEnforced` is `true` only because `run` refuses to start when
`sandbox::status().available` is false, and the claim is failed if
`shell_command_with_workspace` cannot actually confine the child. Outbound params are
locally size-checked (`MAX_WIRE_PARAMS_BYTES` = 768 KiB) and control-char-checked before
being sent, because the transport's reaction to an oversized or unclean frame is to end
the gateway session — that would cost the report, not just the request.

## Session flow

```text
Channel::open(host)
  remote.connect ──────────────────────────── sessionId, nodeId
  remote.claim ─┬─ assignment null ─▶ remote.disconnect ─▶ sleep claimIdleSeconds
                ├─ refused/unsafe ──▶ remote.disconnect ─▶ Failed(reason)
                └─ accepted
                     prepare claim: <scratch>/workspaces/<swarm>/<task>/<attempt>
                       ├ remove stale report.md (refuse if it is a link/not a file)
                       ├ clear + recreate dependencies/  (verified input copies)
                       └ create .worker-home (private HOME for the child)
                     ManagedChild::spawn(sandboxed command)   stdin/out/err = null
                       loop: try_wait · heartbeat every heartbeatSeconds · time cap · stop flag
                         fenced / timeout / non-zero exit ─▶ terminate tree ─▶ remote.fail
                         channel dies ─▶ terminate tree ─▶ abandon (Err, coordinator sweeps)
                     exit 0 ─▶ capture report.md ─▶ remote.finish {reportText}
  Channel::cleanup()   (logs "ssh session ended uncleanly" if the gateway exits non-zero)
```

Reconnect: `1s → 2s → 4s → 8s → 16s → 30s` cap, reset to `1s` after any session that
completed its protocol exchange. `SIGINT`/`SIGTERM` set a stop flag polled by the claim
loop and the child loop; on stop mid-command the tree is terminated and
`remote.disconnect` is attempted so the coordinator releases the lease at once.

## Per-claim workspace and the command contract

```text
<scratch>/workspaces/<swarmId>/<taskId>/<attempt>/
├── dependencies/            verified upstream reports: report-<taskId>.md (0600)
├── .worker-home/            the child's HOME (0700)
└── report.md                what the command must write to succeed   ← the deliverable
```

`dependencies/` deliberately matches the directory a *local* general-work worker gets for
its dependency handoff, so one operator command works on either side.

Environment handed to the command (all of it):

| Variable | Meaning |
| --- | --- |
| `SWARM_TASK_ID`, `SWARM_SWARM_ID`, `SWARM_MEMBER_ID`, `SWARM_ATTEMPT` | claim identity |
| `SWARM_TASK_TITLE`, `SWARM_TASK_DESCRIPTION` | sanitized (control chars → spaces) and capped at 4 KiB / 16 KiB |
| `SWARM_WORKSPACE` | absolute path of the attempt workspace (also the child's `cwd`) |
| `SWARM_INPUTS_DIR` | absolute path of `dependencies/` |
| `SWARM_REPORT_PATH` | absolute path of `report.md` — write here or the task fails |
| `SWARM_SANDBOX_BACKEND` | `sandbox-exec` / `bwrap` / `appcontainer` |

A successful claim requires `report.md`: a plain, non-link, non-empty, UTF-8 file ≤ 256 KiB
in the workspace root, containing no control characters other than `\n`, `\r`, `\t`.
Zero exit code **and** a valid artifact are both required. If the command prints to stdout
instead, that output is discarded — that is the intended contract, matching the local
worker prompt ("console output is not a report").

## Wiring (coordinator side, done by the operator)

`crates/tango-swarm/src/cli.rs` already parses `remote-worker`:

```text
tango-swarm-runtime remote-worker --host <ssh-alias> --config <worker.json> [--once]
```

The two lines it needs in `crates/tango-swarm/src/main.rs` (beside `mod remote_transport;`)
are these — both are already present in the tree as of this writing, so wiring a fresh
checkout means adding exactly them and nothing else:

```rust
mod remote_worker;

// in run_command(command), beside the Command::RemoteGateway arm:
Command::RemoteWorker { host, config, once } => {
    if let Err(error) = remote_worker::run(&host, &config, once) {
        eprintln!("tango-swarm-runtime: {error}");
        return EXIT_ERROR;
    }
    EXIT_OK
}
```

`run` returns `Ok(())` only when the loop was stopped cleanly (or, with `--once`, when a
session completed and the task was not reported as failed); `Err` carries the reason and
maps to `EXIT_ERROR`. Nothing else in the crate needs to change: `remote_worker` depends
on `remote_transport::Channel`, `task_workspace`, `worker_guard::ManagedChild`,
`agent_relay::sanitize_agent_environment` and `tango_swarm::sandbox` only.

## Worker config reference

```json
{
  "command": "sh -c 'cat \"$SWARM_INPUTS_DIR\"/*.md > sources.md; my-summarizer > \"$SWARM_REPORT_PATH\"'",
  "scratch": "~/swarm-worker",
  "capabilities": ["general", "research"],
  "swarmId": "swarm-1",
  "memberId": "member-1",
  "reserveCny": 20,
  "heartbeatSeconds": 5,
  "claimIdleSeconds": 2,
  "maxCommandSeconds": 3600
}
```

| Key | Required | Default | Bounds / notes |
| --- | --- | --- | --- |
| `command` | yes | – | 1..=65536 bytes, shell text, control-char-clean. The only thing ever executed. |
| `scratch` | yes | – | absolute (or `~`-prefixed), not a filesystem root, becomes 0700 if missing, never a symlink |
| `capabilities` | no | `["general"]` | ≤ 32 entries, each ≤ 64 B, `[A-Za-z0-9._-]`; clamped to the node admission by the Runtime |
| `swarmId` | no | none (unfiltered) | plain identifier; also re-checked against each assignment |
| `memberId` | no | none (unfiltered) | plain identifier; also re-checked against each assignment |
| `reserveCny` | no | none | finite, 0..=1 000 000; held as a budget reservation for the claim |
| `heartbeatSeconds` | no | 5 | 0..=30; `0` clamps to 1 s (must stay well under the node lease TTL) |
| `claimIdleSeconds` | no | 2 | 0..=300; sleep after a session that claimed nothing |
| `maxCommandSeconds` | no | 3600 | 0..=86400; hard cap, the tree is killed and the task failed when exceeded |

Unknown keys, a blank command, a relative scratch, a hostile selector or a non-finite
budget are all load-time errors — the worker never runs on a half-parsed config.

## Operator setup

1. **Coordinator side** (see `docs/swarm-remote-transport.md`): one SSH key per node, a
   `command="… remote-gateway --root <runtime root> --node <id>",restrict,no-pty,no-user-rc`
   forced command, and `node.admit` for that node id with the capability/sandbox ceiling.
   The gateway account needs the Runtime root (0700) and nothing else.
2. **Worker side**: an SSH alias pinning the identity and the server key. `Channel::open`
   adds `BatchMode=yes`, `StrictHostKeyChecking=yes`, `ForwardAgent=no`, `ForwardX11=no`,
   `ClearAllForwardings=yes`, `-T`, and validates the alias itself, but it cannot pin a key
   or a `known_hosts` file — that belongs in `~/.ssh/config`:

   ```sshconfig
   Host swarm-node-1
     HostName runtime.example
     User tango-swarm-node
     IdentityFile ~/.ssh/swarm_nodes/node-1_ed25519
     IdentitiesOnly yes
     StrictHostKeyChecking yes
     UserKnownHostsFile ~/.ssh/swarm_known_hosts
   ```

   The host alias must match `[A-Za-z0-9._:-]`, ≤ 253 bytes, no leading `-`.
3. **Verify the sandbox first**: `tango-swarm-runtime doctor --json` (or the
   `sandbox.status` RPC) must report `available: true`. On Linux that means `bwrap` with
   usable user namespaces; on macOS `sandbox-exec`; on Windows the AppContainer path.
4. **Probe with one session**, then serve:

   ```sh
   tango-swarm-runtime remote-worker --host swarm-node-1 --config ~/worker.json --once
   tango-swarm-runtime remote-worker --host swarm-node-1 --config ~/worker.json
   ```

   Run it under a supervisor (`launchd`, `systemd`) — it is designed to be the only worker
   process for that scratch directory and that node id, one slot per process. Prune
   `<scratch>/workspaces` yourself when you no longer need the evidence; the worker leaves
   attempt directories in place for inspection and reuses them for a retried attempt (after
   deleting any stale `report.md`).

## Testing

Unit tests live in `remote_worker.rs` and drive the real `drive`/`execute_command` loop
through a scripted `MockRpc`, so the SSH transport is the only thing not exercised:

```sh
cargo test -p tango-swarm --bin tango-swarm-runtime remote_worker
```

Coverage: config parsing/bounds/symlink rejection/`~` expansion; outbound param shape
(one slot, no identity, no reserved keys); assignment refusal for tampered digests,
traversal ids and command-shaped keys; selector scoping; stale/symlinked `report.md`;
input materialization and re-hashing; env sanitization (no `SSH_*`, no `TANGO_*`, no token,
private HOME inside the workspace); the full no-work / refused / finished / no-report /
non-zero-exit / fenced / dead-channel / timed-out / drained sessions; process-group
termination of a sleeping child *and* its grandchild; the command time cap; and a
confinement check that an escape attempt writes nothing outside the attempt directory.

Two tests that must spawn a confined child print a `SKIPPING` line and return early when no
OS sandbox is available on the test host — check for that line rather than trusting a green
run. Beyond the unit tests, the end-to-end check is:

```sh
# coordinator
tango-swarm-runtime node.admit --identity swarm-node-1 --require-confined …   # see remote docs
# worker
tango-swarm-runtime remote-worker --host swarm-node-1 --config ~/worker.json --once
tango-swarm-runtime status --json    # node online, sandboxEnforced true, maxConcurrency 1
```

## Known limits

* One claim in flight per process (`cpuCores: 1`, `maxConcurrency: 1`); raise it by running
  more worker processes with more node ids, not by widening this loop.
* The claim loop is pull-based (`remote.claim` on a fresh session every
  `claimIdleSeconds` when idle). There is no push channel back into the worker.
* A report lost because `remote.finish` failed is not re-sent; the coordinator's
  disconnect sweep requeues the task and the next attempt re-runs the command.
* `sandboxEnforced` is a node-level claim from `sandbox::status()`; per-task risk gating
  and the admission ceiling stay the coordinator's decision, as documented in
  `docs/swarm-remote-transport.md`.
