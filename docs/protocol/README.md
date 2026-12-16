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

## Message notes

`final_answer` is `null` when the code never called `final_answer(...)` and
`{"value": ...}` when it did, so `final_answer(None)` is not lost.

Tool bundles are not sent over this channel. `install` names them by SHA-256;
the backend mounts them read-only and the guest verifies each hash before
importing. Egress HTTP also uses its own channel, not this one.
