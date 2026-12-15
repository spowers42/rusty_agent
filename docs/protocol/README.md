# Host↔guest wire protocol (v1)

The JSON Schemas in this directory are generated from the types in
`crates/protocol` and checked by its tests, so they cannot drift:

- [`host-to-guest.schema.json`](host-to-guest.schema.json): `HostMessage`
- [`guest-to-host.schema.json`](guest-to-host.schema.json): `GuestMessage`

Regenerate after changing a message type:

```sh
UPDATE_PROTOCOL_SCHEMA=1 cargo test -p rusty-agent-protocol schema
```

## Framing

Each frame is a 4-byte big-endian body length followed by a UTF-8 JSON body.
Lengths of 0 or above the negotiated cap (default 4 MiB, ceiling 16 MiB) are
fatal, and are rejected from the header alone. Every body is an object with a
`"type"` tag; unknown types and unknown fields are rejected.

## Conversation

```
host                                   guest
 │ hello {versions, encodings, limits}   │
 │──────────────────────────────────────►│
 │◄──────────────────────────────────────│ ready {version, encoding, guest}
 │                                       │   (or incompatible, then exit)
 │ install {bundles, stubs}              │
 │──────────────────────────────────────►│
 │◄──────────────────────────────────────│ install_done {error?}
 │ exec {exec_id, code, timeout_ms}      │
 │──────────────────────────────────────►│
 │◄──────────────────────────────────────│ output {exec_id, stream, chunk}*
 │◄──────────────────────────────────────│ mcp_call | sub_agent_call | decision_call
 │ mcp_result | sub_agent_result | ...   │
 │──────────────────────────────────────►│
 │◄──────────────────────────────────────│ exec_done {status, final_answer?, error?}
 │ shutdown {grace_ms}                   │
 │──────────────────────────────────────►│
```

`heartbeat {seq}` may arrive any time after `ready`. `cancel {exec_id}`
interrupts a running `exec`; the guest still answers with `exec_done`.

## What the host enforces

`HostSession` treats every guest frame as hostile and closes the session on
the first violation (the caller then kills the sandbox):

- version and encoding must be ones the host offered;
- messages must fit the session state (no `exec_done` before `ready`, no
  bridge call outside an execution, no output for another execution);
- bridge call ids strictly increase, at most `max_pending_calls` in flight;
  calls still pending at `exec_done` are abandoned and their answers refused;
- server, agent and keyword names are Python identifiers, MCP tool names
  match `[A-Za-z0-9_.-]{1,128}`;
- inbound frames are rate-limited by count (default 1000/s, burst 2000) and
  by bytes (default 8 MiB/s);
- `exec_done` carries `error` exactly when `status` is not `ok`;
- decode errors are escaped and cut to 200 characters, so guest bytes cannot
  forge or flood host logs;
- output is capped per execution (default 1 MiB), cut on a UTF-8 boundary;
- heartbeat sequence numbers strictly increase.

`final_answer` is `null` when the code never called `final_answer(...)` and
`{"value": ...}` when it did, so `final_answer(None)` is not lost.

Tool bundles are not sent over this channel. `install` names them by SHA-256;
the backend mounts them read-only and the guest verifies each hash before
importing. Egress HTTP also uses its own channel, not this one.
