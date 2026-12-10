# rusty_agent architecture

Status: draft v0.1 (2026-12-10). This is a plan, not a description of existing code.

## 1. Goals and non-goals

**Goal.** A production-grade *code agent* framework in Rust, in the spirit of Hugging Face
smolagents: the model writes its actions as code, the code runs, and the results come back as
observations. Unlike smolagents, untrusted code **never** runs in the host process, and the
sandbox never holds a secret.

Design goals, in priority order:

1. **Secure by construction.** LLM-generated code, tool output and anything read from the web are
   untrusted. The only place they execute is an external container or microVM. Every capability
   (network, filesystem, tools) is off unless granted.
2. **Secrets stay on the host.** API keys, credentials and model access live in the host process.
   The guest reaches the outside world only through host-side tool RPC that the host validates
   and authorises per call.
3. **Small, legible core.** One agent loop that fits in a reader's head, like smolagents.
   Backends, models and tools are plug-ins behind traits.
4. **Operable.** Tracing, retries, budgets, cancellation, a replay log and an eval harness are
   part of the core design, not add-ons.
5. **Deterministic when it matters.** Any run can be replayed from its log without calling a
   model, a tool or a sandbox, for debugging and regression tests.

Non-goals (for now): a Python-AST "safe interpreter" like smolagents' `LocalPythonExecutor`
(we rely on real isolation instead); a hosted service; a GUI; JSON-only tool-calling agents
(may come later as a second agent type that reuses the same loop).

## 2. Big picture

```
                         HOST (trusted)                                   GUEST (untrusted)
 ┌─────────────────────────────────────────────────────────────┐   ┌───────────────────────────┐
 │  Agent loop (core)                                          │   │  ra-guest shim (PID 1 /   │
 │   ├─ Model adapter ──► LLM API   (holds API keys)           │   │  entrypoint, static Rust) │
 │   ├─ Memory / step log ──► Replay log (JSONL)               │   │   ├─ Python interpreter   │
 │   ├─ Budgets, retries, cancellation, tracing                │   │   │   (persistent REPL    │
 │   └─ Executor ─────────────┐                                │   │   │    state per session) │
 │                            ▼                                │   │   └─ generated `tools`    │
 │  Sandbox session  ◄──── framed protocol ────────────────────┼───┼─►     module: stubs that  │
 │   (Docker/Podman │ gVisor │ Firecracker)   stdio or vsock   │   │       RPC to the host     │
 │                            │                                │   └───────────────────────────┘
 │  Tool broker  ◄────────────┘  ToolCall{name,args}           │     no network, no secrets,
 │   ├─ schema validation, policy, quotas, size caps           │     read-only rootfs, tmpfs
 │   └─ Tool impls (web search, HTTP, DB, sub-agents...)       │
 └─────────────────────────────────────────────────────────────┘
```

This is smolagents' "run just the code snippets in a sandbox" approach, with its main limit
removed: smolagents' remote executors can't run managed sub-agents because the sandbox has no
model credentials. Here a sub-agent is just another **host-side tool**, so multi-agent setups
work without ever putting a key in the guest.

## 3. Workspace layout

Cargo workspace, crates under `crates/`. Published names use the `rusty-agent-` prefix; the short
names below are the directory names.

| Crate | Purpose | Depends on |
|---|---|---|
| `core` | Agent loop, step types, memory, prompts, budgets, the `Agent` builder | `tools`, `models`, `sandbox`, `protocol`, `observe` |
| `tools` | `Tool` trait, JSON-schema types, registry, tool broker and policy | `protocol` |
| `tools-macros` | `#[tool]` proc macro: derives schema + guest stub from a Rust fn | — |
| `models` | `Model` trait, request/response types, streaming, retry policy; adapters behind features (`anthropic`, `openai-compat`, `hf`, `ollama`) | `observe` |
| `protocol` | Host↔guest wire protocol: message types, framing, version handshake, limits. `no_std`-friendly, no tokio | — |
| `sandbox` | `SandboxProvider` / `Session` traits, `SandboxPolicy`, lifecycle, warm pool, reaper, **conformance test suite** | `protocol` |
| `sandbox-oci` | Docker and Podman via the Docker-compatible API (`bollard`); selectable OCI runtime (`runc`, `runsc`, `kata`) | `sandbox` |
| `sandbox-gvisor` | Daemonless gVisor: drives `runsc` directly with a generated OCI bundle | `sandbox` |
| `sandbox-firecracker` | Firecracker + jailer, vsock transport, snapshot/restore warm pool | `sandbox` |
| `guest` | `ra-guest` static musl binary that runs inside every sandbox; Python bootstrap + tool-stub generator | `protocol` |
| `observe` | `tracing` setup, OpenTelemetry export, redaction, metrics, replay-log writer/reader | — |
| `eval` | Dataset format, runners, scorers, reports, baseline comparison | `core`, `observe` |
| `testkit` | Fake model, fake sandbox (in-process, **test only**), fixtures | `core` |
| `cli` | `rusty-agent run / replay / eval / sandbox doctor / sandbox gc` | everything |
| `rusty-agent` | Facade crate re-exporting the public API with feature flags per backend/model | everything |

Guest images live in `images/` (Dockerfile / rootfs build for Firecracker), built reproducibly
and pinned by digest.

Workspace-wide rules: `#![forbid(unsafe_code)]` everywhere except where a backend truly needs
FFI (documented per crate); `thiserror` for library errors, `anyhow` only in `cli`; tokio as the
async runtime; `cargo-deny` + `cargo-audit` in CI; a declared MSRV.

## 4. Core agent loop (`core`)

A run is a state machine over **steps**. Each step:

1. Build the prompt from system prompt + task + memory (previous steps, truncated/summarised
   by a pluggable `MemoryPolicy`).
2. Call the model (streaming). Parse out a code block (```` ```py ... ``` ````); a missing or
   malformed block becomes an observation telling the model what went wrong (bounded retries).
3. Send the code to the sandbox session as `Exec`. While it runs, the guest may issue any number
   of `ToolCall`s, which the tool broker serves.
4. Collect stdout/stderr (capped), tool results, errors and an optional `final_answer`.
5. Append a `Step` record to memory and to the replay log. Check budgets. Stop if
   `final_answer` was called, a budget is exhausted, or the run was cancelled.

Optional planning steps (smolagents' `planning_interval`) are a step kind that calls the model
without executing code.

```rust
let agent = Agent::builder()
    .model(AnthropicModel::from_env()?)                // keys read on the host only
    .tool(WebSearch::new(search_key))
    .tool(sub_agent("researcher", researcher_agent))  // managed agent = host-side tool
    .sandbox(FirecrackerProvider::new(fc_config)?)
    .policy(SandboxPolicy::default())                 // default-deny, see §7
    .budget(Budget { max_steps: 20, max_tokens: 200_000, wall_clock: 10.min(), max_cost_usd: Some(2.0) })
    .replay_log(ReplayLog::file("runs/"))
    .build()?;

let outcome = agent.run("...", CancellationToken::new()).await?;
```

Key types: `Run`, `Step { kind, model_call, code, exec_result, tool_calls, usage, timings }`,
`Outcome { answer: Option<Value>, status: Finished | BudgetExceeded | Cancelled | Failed, steps }`.
State persists across steps within one run (the guest keeps a live Python REPL), matching
smolagents' behaviour where variables from step N are visible in step N+1.

**Guest language.** Python first, because models write it best and it matches smolagents
prompts. The protocol is language-neutral; a JavaScript (Deno) guest is a later addition, not a
redesign.

## 5. Tools and the host-side tool broker (`tools`)

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> &ToolSpec;   // name, description, input/output JSON schema, flags
    async fn call(&self, args: Value, ctx: ToolCtx) -> Result<Value, ToolError>;
}
```

`ToolSpec` flags: `idempotent` (safe to retry), `side_effects` (none / read / write / external),
`max_output_bytes`, `timeout`, `rate_limit`. `#[tool]` derives the schema from a typed Rust
function with `schemars` and generates the doc string the model sees.

**How a tool call works.**

1. At session start the host sends the guest the tool specs (names, signatures, docstrings —
   never implementations or credentials). The shim generates a Python module of stubs so the
   model's code can call `web_search(query="...")` naturally.
2. A stub serialises the call to a `ToolCall { call_id, name, args }` frame and blocks.
3. The **tool broker** on the host treats it as hostile input: checks the tool exists and is
   enabled for this run, validates `args` against the schema, applies policy (allowlists,
   per-tool and per-run quotas, rate limits), then runs the tool with the host's credentials
   inside a tracing span and a timeout.
4. The result is size-capped, optionally redacted, and returned as `ToolResult`. Large or binary
   results go to a host-side content-addressed blob store and the guest gets a handle.
5. `final_answer(value)` is a built-in tool the broker intercepts to end the run.

Because every outbound effect goes through the broker, the broker is also where we add human
approval hooks (`ApprovalPolicy` for `side_effects = external` tools), audit logging and
cost accounting.

## 6. Sandbox abstraction (`sandbox`)

```rust
#[async_trait]
pub trait SandboxProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn isolation(&self) -> IsolationLevel;          // Container | UserspaceKernel | MicroVm
    async fn create(&self, policy: &SandboxPolicy, ct: CancellationToken) -> Result<Box<dyn Session>>;
}

#[async_trait]
pub trait Session: Send {
    fn transport(&mut self) -> &mut dyn Transport;  // framed duplex stream to ra-guest
    async fn shutdown(self: Box<Self>, grace: Duration) -> Result<()>;  // always force-kills after grace
    fn id(&self) -> &SessionId;                      // also used as a label for the reaper
}
```

The executor in `core` only speaks `protocol` over `Transport`; it never knows which backend it
is on. A `SandboxPolicy` is declarative and backend-neutral (§7); each backend maps it onto its
own knobs and **refuses to start** if it can't honour a setting, rather than silently weakening
it.

Shared machinery: a **warm pool** (pre-created sessions, never reused across runs unless the
backend can restore a clean snapshot), and a **reaper** that finds and kills orphaned sandboxes
by label after a host crash.

**Conformance suite.** `sandbox` ships a test suite every backend must pass, including hostile
tests run from inside the guest: open a socket, resolve DNS, write to rootfs, read `/proc` for
host info, look for secrets in env and files, fork-bomb, allocate past the memory limit, spin
past the CPU/time limit, flood stdout, send oversized/malformed frames, and outlive a cancel.

### Wire protocol (`protocol`)

Length-prefixed frames (u32 length, hard max e.g. 4 MiB), JSON body for debuggability at first
(switchable to CBOR behind a version flag). First message is a version handshake; mismatches
fail closed.

Host → guest: `Hello`, `DefineTools`, `Exec { exec_id, code, timeout }`, `ToolResult`, `Cancel`, `Shutdown`.
Guest → host: `Ready`, `Output { stream, chunk }`, `ToolCall`, `ExecDone { status, final_answer?, error? }`, `Heartbeat`.

Transport per backend: Docker/Podman and gVisor use the shim's stdio (no host socket mounted
into the guest); Firecracker uses **vsock**. Nothing uses a network interface.

### Backends

| | `sandbox-oci` (Docker/Podman) | `sandbox-gvisor` | `sandbox-firecracker` |
|---|---|---|---|
| Isolation | Linux namespaces + seccomp (shared host kernel) | User-space kernel (Sentry) intercepts syscalls | Hardware virtualisation (KVM), minimal VMM |
| Use for | Local dev, CI, macOS/Windows hosts | Default for Linux production without KVM | Highest-assurance production, multi-tenant |
| Start time | ~100s of ms | ~100s of ms | ~100 ms cold; much less from snapshot |
| Driven by | `bollard` against Docker or rootless Podman socket | `runsc` CLI with generated OCI bundle | Firecracker API over its Unix socket, launched via `jailer` |
| Notes | Can also select `runsc` or `kata` as runtime, giving gVisor/Kata through Docker | Daemonless; good fit for Kubernetes-free deployments | Linux + KVM only; pin ≥ v1.14.1 / v1.13.2 (CVE-2026-1386, jailer symlink overwrite) |

`IsolationLevel` lets an application require a floor, e.g. "refuse to run on anything weaker
than `UserspaceKernel` in production".

There is **no in-process executor** in non-test builds. `testkit`'s fake sandbox is behind a
`test-only` feature and its name says so.

## 7. Default-deny hardening

`SandboxPolicy::default()` is the locked-down policy; every relaxation is an explicit, logged
builder call.

| Control | Default | Docker/Podman | gVisor | Firecracker |
|---|---|---|---|---|
| Network | **none** | `network_mode=none` | `--network=none` | no virtio-net device; vsock only |
| Root filesystem | read-only, image pinned by digest | `read_only=true` | read-only bundle rootfs | read-only root drive |
| Scratch space | tmpfs, size-capped (e.g. 256 MiB) | `tmpfs /tmp:size=…,noexec?` | overlay in memory, capped | second small ephemeral drive |
| User | non-root, fixed UID | `user=65534`, prefer rootless Podman / userns-remap | rootless `runsc` | jailer drops to unprivileged UID; guest runs shim as non-root |
| Capabilities | none | `cap_drop=ALL`, `no-new-privileges` | same in OCI spec | n/a in guest; jailer seccomp on VMM |
| Syscalls | restricted | default seccomp, tighter custom profile later | Sentry + runsc seccomp | Firecracker's built-in seccomp filters |
| CPU / memory / PIDs | 1 vCPU, 512 MiB, 128 PIDs | cgroup limits | cgroup limits | vCPU/mem config + jailer cgroups |
| Wall clock | per-exec and per-session timeouts, enforced by host | host kill | host kill | host kill |
| I/O | output caps on stdout/stderr and frames | host-side caps | host-side caps | + drive rate limiters |
| Mounts | none from host | no bind mounts, never the Docker socket | none | none |
| Env | empty except `LANG`, `PATH`, `HOME` | explicit env | explicit env | kernel cmdline carries nothing secret |
| Secrets | **never** | — | — | — |

If a task genuinely needs egress from the guest (e.g. `pip install`), the only relaxation offered
is `NetworkPolicy::EgressProxy { allow: [domains] }`: a host-side proxy with a domain allowlist,
logging every request. Even then, credentials stay on the host. The preferred answer is a
host-side tool or a pre-built image.

**Threat model, briefly.** Untrusted: model output, tool output, anything fetched, the whole
guest. Trusted: the host binary and its configuration. We assume the guest is fully compromised
and ask what it can do: it can call the tools it was granted, within their quotas, and burn its
CPU/memory/time budget. It must not be able to read secrets, reach the network, touch the host
filesystem, affect other sessions, or crash the host (all protocol input is size-checked and
schema-validated; no `unwrap` on guest data). Prompt-injection that steers the agent into
misusing a granted tool is mitigated by tool policy and approval hooks, not by the sandbox.

## 8. Production basics

**Tracing and metrics (`observe`).** `tracing` spans for `run → step → {model_call, exec,
tool_call}` with run/step/session ids. Export via OpenTelemetry using the GenAI semantic
conventions for model calls (model, tokens, latency, finish reason). Metrics: steps per run,
token and cost totals, sandbox start latency, tool error rates, budget exhaustions. A redaction
layer scrubs known secret values and configured patterns from spans, logs and the replay log.

**Retries.** In `models`: exponential backoff with full jitter, honours `Retry-After`, classifies
errors (rate limit, overload, timeout, 5xx = retryable; 4xx, content-policy = not), with a
per-call and per-run retry budget. Tools retry only if `idempotent`. Sandbox creation retries
on transient backend errors, then falls back to a fresh warm-pool slot. Code execution is never
retried automatically: the error goes back to the model as an observation.

**Budgets.** Max steps, tokens, cost, wall clock per run; per-exec timeout; per-tool quotas.
Exhaustion ends the run with `BudgetExceeded` and a partial transcript, never a panic.

**Cancellation.** A `tokio_util::sync::CancellationToken` flows from `Agent::run` through model
streaming, tool calls and the sandbox session. On cancel: abort the model stream, send `Cancel`
to the guest (which interrupts the Python interpreter), wait a short grace period, then
force-kill the sandbox. Sessions also have a `Drop` guard that schedules teardown, and the reaper
catches anything a crash leaves behind.

**Replay log.** Append-only JSONL per run (one event per line, schema-versioned): run config
(with secrets redacted), every model request and response, every exec's code and result, every
tool call and result, timings and usage. Two modes:

- *Record*: always on in production (sampling configurable).
- *Replay*: a `ReplayModel`, `ReplaySandbox` and `ReplayTools` feed recorded responses back
  in order. The loop re-runs deterministically and flags the first divergence (by hashing the
  prompt it would send). Used for debugging, bug reports and CI regression tests with no network.

**Evals (`eval`).** A dataset is a JSONL of tasks with expected answers or scorer config. Scorers:
exact/normalised match, regex, numeric tolerance, custom Rust fn, LLM-as-judge (via the same
`Model` trait). The runner executes tasks with bounded concurrency on any backend, records a
replay log per task, and reports pass rate, cost, tokens, latency and step counts, with a diff
against a stored baseline. CI runs the suite from replay logs (fast, free, deterministic); a
scheduled job runs it live against real models.

**Configuration.** Everything is set through typed builders; the CLI and services can load the
same structures from a TOML file. Secrets come from env or a `SecretProvider` trait, never from
the config file.

## 9. Testing strategy

- Unit tests per crate; `testkit` fake model + fake sandbox make the loop testable in-process.
- `protocol`: property tests and a fuzz target (`cargo fuzz`) on the frame decoder.
- `sandbox` conformance suite run against every backend in CI (Docker on every PR; gVisor and
  Firecracker on a self-hosted KVM runner, nightly at first).
- Replay-based end-to-end tests of whole runs.
- Eval suite as the top-level quality gate.

## 10. Milestones

| | Scope | Done when |
|---|---|---|
| M0 | Workspace skeleton, `protocol`, `testkit`, CI (fmt, clippy, deny, audit, tests) | Fake run completes end-to-end in tests |
| M1 | `core` loop, `tools` + `#[tool]`, one model adapter, `guest` shim + Python image, `sandbox-oci` | `rusty-agent run "…"` solves a simple task in Docker with a host-side tool |
| M2 | Hardening defaults, conformance suite incl. hostile tests, tracing/OTel, retries, budgets, cancellation, replay log | Conformance passes on Docker; a run replays offline |
| M3 | `sandbox-gvisor` | Conformance passes on gVisor |
| M4 | `sandbox-firecracker` with jailer, vsock, snapshot warm pool | Conformance passes on Firecracker; warm start measured |
| M5 | `eval` crate, sub-agents as tools, approval hooks, egress proxy | Eval report + baseline diff in CI |

## 11. Open questions

1. **License.** The repo is CC0. Rust libraries are usually MIT OR Apache-2.0 (Apache adds a
   patent grant). Decide before the first external contribution.
2. **First model provider(s)** for M1: Anthropic, an OpenAI-compatible endpoint (covers vLLM,
   Ollama, many hosts), or Hugging Face Inference to mirror smolagents.
3. **Guest image contents.** Which Python version and which packages ship in the default image
   (numpy/pandas?), given there's no network by default.
4. **Host platforms.** Firecracker needs Linux + KVM; confirm macOS is a dev-only target
   (Docker backend).
5. **Session reuse.** Is one sandbox per run enough, or do we need long-lived sessions shared by
   several runs (e.g. a chat), which changes the warm-pool and cleanup story?
6. **Wire encoding.** Start with JSON frames, or go straight to CBOR.

## References

- smolagents secure code execution guide: https://huggingface.co/docs/smolagents/main/tutorials/secure_code_execution
- Firecracker: https://github.com/firecracker-microvm/firecracker
- AWS bulletin 2026-003 (CVE-2026-1386, Firecracker jailer): https://aws.amazon.com/security/security-bulletins/2026-003-AWS
- bollard (Docker API client for Rust): https://docs.rs/crate/bollard/0.21.1
- gVisor: https://gvisor.dev
