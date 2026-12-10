# rusty_agent

A code-first agent framework for Rust, inspired by Hugging Face smolagents and
aimed at production use. Anything the agent executes runs outside the agent
process, in a container or microVM, under hard resource limits.

## Workspace

| Crate | Purpose |
| --- | --- |
| `rusty-agent-core` | Agent configuration and the shared error type. The agent loop lands here. |
| `rusty-agent-models` | `Model` trait, message types, and a scripted model for tests. |
| `rusty-agent-tools` | `Tool` trait, `ToolSpec` (JSON Schema arguments), and `ToolRegistry`. |
| `rusty-agent-sandbox` | `Executor` trait, `ExecutionRequest`/`ExecutionOutput`, `ResourceLimits` (CPU, memory, wall time, PIDs, output size, network). |
| `rusty-agent-sandbox-docker` | Docker/Podman backend. **Stub:** builds the hardened `run` arguments; execution is not implemented yet. |

Sandbox defaults are restrictive: no network, 1 CPU, 512 MiB, 30 s, 64
processes, 1 MiB of output per stream.

## Development

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Minimum supported Rust version: 1.85 (edition 2024).
