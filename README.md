# rusty_agent

A code-first agent framework for Rust, inspired by Hugging Face smolagents and
aimed at production use. Anything the agent executes runs outside the agent
process, in a container or microVM, under hard resource limits.

It is a **code-writing agent only**. The model acts by writing code, and tools
are functions that code calls inside the sandbox. MCP servers are reached the
same way ("code mode"). There is no structured tool-calling mode and no
fallback to one.

## Workspace

| Crate | Purpose |
| --- | --- |
| `rusty-agent-core` | Agent configuration and the shared error type. The agent loop lands here. |
| `rusty-agent-models` | `Model` trait, message types, and a scripted model for tests. |
| `rusty-agent-tools` | `ToolDefinition` (signature plus source code) and `Toolbox`, which renders Python stubs for the prompt and installs the tools into the sandbox as a `tools` package. |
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

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option. Crates in this repository should declare `license = "MIT OR Apache-2.0"` in their `Cargo.toml`.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
