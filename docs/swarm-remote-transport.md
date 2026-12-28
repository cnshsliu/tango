# Swarm Phase 3 remote-node transport adapter

2026-12-27 · implementation file: `crates/tango-swarm/src/remote_transport.rs`

This adapter gives remote Workers an authenticated path to the local Swarm
Runtime without exposing SQLite, the Runtime socket, a shell, or a new network
listener. It uses OpenSSH as the transport and treats the remote gateway as a
narrow forced command.

## Transport decision

Use the system OpenSSH transport:

- Authentication is user-provisioned SSH keys already trusted by the operator.
- Each remote node gets its own SSH public key and dedicated forced command.
- The forced command passes the trusted node id into the runtime gateway.
- The gateway is only reachable through the SSH session; no TCP port is opened.
- The gateway reads JSONL from stdin and writes JSONL to stdout.
- No SQL is used by the transport adapter; all persistence is owned by the
  Runtime and reached through `Client::connect_local(root)`.

The gateway and client are strict about framing and method allowlists. The
transport is fail-closed: malformed JSONL, oversized frames, disallowed methods,
identity mismatches, and session-pin violations terminate the gateway process.

## Roles

### Runtime side

The binary module exposes:

```rust
pub fn gateway(root: &tango_swarm::paths::SwarmRoot, node: &str) -> Result<(), String>
```

`gateway()` is expected to be invoked by the main CLI when OpenSSH runs the
forced command for a remote node. The CLI wiring should treat `node` as the
trusted identity and should not accept identity material from stdin params as
authoritative.

The gateway allows exactly six inbound JSONL methods:

```text
remote.connect
remote.claim
remote.heartbeat
remote.finish
remote.fail
remote.disconnect
```

For every forwarded request, the gateway removes any client-provided `nodeId`
and injects the trusted `nodeId` supplied by the forced command. The gateway
also enforces session pinning:

1. `remote.connect` must be the first allowed request.
2. The Runtime result for `remote.connect` must contain a valid `sessionId`.
3. All subsequent methods must provide the same `sessionId`.
4. Successful `remote.finish`, `remote.fail`, or `remote.disconnect` marks the
   SSH transport session terminal; later requests are rejected.

Runtime RPC errors are mapped to bounded public errors:

```json
{"id":2,"ok":false,"error":"transport: runtime_error","code":"CONFLICT"}
```

The adapter never copies Runtime error details, paths, tokens, or SQL state into
the SSH response.

### Worker side

The worker connects through a preconfigured SSH alias:

```rust
let mut node = remote_transport::Channel::open("swarm-node-1")?;
let connected = node.request("remote.connect", serde_json::json!({}))?;
let session_id = connected["sessionId"].clone();
let claimed = node.request(
    "remote.claim",
    serde_json::json!({ "sessionId": session_id }),
)?;
let heartbeat = node.request(
    "remote.heartbeat",
    serde_json::json!({ "sessionId": session_id }),
)?;
let done = node.request(
    "remote.finish",
    serde_json::json!({ "sessionId": session_id, "result": "ok" }),
)?;
node.cleanup()?;
```

`Channel::open()` launches only:

```text
ssh <host>
```

with a fixed option set that requests no pty, no agent forwarding, no X11
forwarding, no port forwarding, `BatchMode=yes`, and strict host-key checking.
It rejects host aliases containing shell-like punctuation, spaces, slashes, or a
leading hyphen so the alias cannot become an option-injection vector.

## JSONL wire format

Each request is one JSON object per line:

```json
{"id":1,"method":"remote.connect","params":{"claimCount":1}}
```

Each successful response:

```json
{"id":1,"ok":true,"result":{"sessionId":"session-123"}}
```

Each bounded failure response:

```json
{"id":2,"ok":false,"error":"transport: session mismatch","code":"SESSION_MISMATCH"}
```

Limits:

- 1 MiB per JSONL line.
- 900 KiB for forwarded RPC params after sanitization.
- object keys must be simple `A-Za-z0-9_-` identifiers.
- strings must not contain control characters except `\n`, `\r`, and `\t`.
- nested values are depth-bounded and array/object size-bounded.
- `nodeId` and `sessionId` cannot be supplied by the remote worker.
- reserved keys such as `token`, `auth`, `secret`, `password`, `identity_file`,
  `authorized_keys`, `command`, `shell`, `path`, and `swarmroot` are rejected.

## Deployment

### 1. Runtime account boundary

Create a dedicated OS account for remote gateway commands. It should not be an
interactive login account and should not own unrelated files.

Example Linux:

```sh
sudo useradd \
  --system \
  --home-dir /var/lib/tango-swarm-node \
  --shell /usr/sbin/nologin \
  --create-home \
  tango-swarm-node
```

Example macOS service user is usually created with `dscl`; the same boundary
applies: no interactive shell, no admin group, no general file-system access.

The gateway process must be able to:

- execute the Swarm binary;
- read `<root>/auth.token`;
- connect to the local Runtime endpoint resolved from the same `<root>`.

It must not be able to:

- read/write SQLite directly;
- spawn arbitrary commands;
- allocate a pty or shell;
- forward ports;
- impersonate another node id.

The local gateway is a trusted process. Running it as the Runtime owner does
not enforce filesystem separation from SQLite. For that separation, provision
a distinct account with access to the endpoint and token but not the database.
Never copy the Runtime token to a worker. The forced command restricts the SSH
peer; it does not confine a compromised local gateway.

### 2. Per-node SSH key and forced command

Create one SSH key pair per remote worker node. Keep the private key on that
node only. Put the public key in the runtime account's `authorized_keys` with a
forced command that pins the node id:

```text
command="/usr/local/bin/tango-swarm remote-gateway --root /var/lib/tango-swarm-node/swarm --node node-1",restrict,no-port-forwarding,no-pty,no-user-rc ssh-ed25519 AAAAC3... swarm-node-1
```

For a second node, append a separate key line with `--node node-2`.

OpenSSH options:

- `command=...` overrides any client command.
- `restrict` disables forwarding, pty, user RC, and other sshd features.
- `no-port-forwarding`, `no-pty`, and `no-user-rc` are redundant but make intent
  explicit.

The CLI must dispatch `remote-gateway` to `remote_transport::gateway(root, node)`
and propagate only a generic exit status. Do not expose an interactive shell
mode for this command.

### 3. Worker SSH config

On the worker machine, configure a strict host alias. The `Channel` adds its
own fixed options, but the alias should pin identity and known_hosts:

```sshconfig
Host swarm-node-1
  HostName runtime.example
  Port 22
  User tango-swarm-node
  IdentityFile ~/.ssh/swarm_nodes/node-1_ed25519
  IdentitiesOnly yes
  StrictHostKeyChecking yes
  UserKnownHostsFile ~/.ssh/swarm_known_hosts
```

Before first use, verify the runtime server key out of band and add it to
`swarm_known_hosts`. Strict host-key checking means unknown server keys fail;
this is the desired fail-closed behavior.

### 4. Runtime method contract

The gateway forwards these methods to the local Runtime:

| Worker method      | Gateway behavior                                                         |
| ------------------ | ------------------------------------------------------------------------ |
| `remote.connect`   | Forward sanitized params with trusted `nodeId`; store returned `sessionId`. |
| `remote.claim`     | Require matching `sessionId`; forward sanitized params.                  |
| `remote.heartbeat` | Require matching `sessionId`; forward sanitized params.                  |
| `remote.finish`    | Require matching `sessionId`; forward sanitized params; end session.     |
| `remote.fail`      | Require matching `sessionId`; forward sanitized params; end session.     |
| `remote.disconnect`| Require matching `sessionId`; forward sanitized params; end session.     |

The Runtime still owns authorization for leases, task state, and persistence.
The gateway only enforces transport identity and session pinning for the SSH
connection.

## Testing

Unit tests in `remote_transport.rs` cover:

- method allowlist enforcement before any RPC is forwarded;
- trusted `nodeId` overwrite of client-provided identity;
- session pinning after `remote.connect`;
- terminal behavior after `remote.finish`;
- reserved-key and nested-param rejection;
- line-size limits;
- response parsing and request-id pinning;
- fixed SSH argv construction and host-alias validation.

Run the transport unit tests after wiring the module into `src/main.rs`:

```text
mod remote_transport;
```

Place it beside the existing binary modules, then run:

```sh
cargo test -p tango-swarm --bin tango-swarm-runtime remote_transport
```
