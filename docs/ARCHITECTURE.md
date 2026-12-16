# rusty_agent architecture

Status: draft v0.8 (2026-12-10). This is a plan, not a description of existing code.

## 1. Principles

**rusty_agent is a code-writing agent. It is not a tool-calling agent.** The model writes
Python; the Python runs in an isolated sandbox; what the code prints comes back as the
observation. This is smolagents' default `CodeAgent` design, hardened for production.

These rules are not configurable:

1. **Every action is code.** The model's only output channel for actions is a code block. There
   is no JSON / structured tool-call mode, no native provider tool-use API, and no fallback to
   either when the model misbehaves. A reply without a valid code block is an error observation,
   and the model tries again.
2. **Tools are code that runs in the sandbox.** A tool is a Python function the model's code
   imports and calls. Tool implementations execute inside the guest, next to the model's code,
   so they compose freely: loops, filtering, chaining, holding large intermediate results in
   variables without sending them through the model.
3. **MCP is code mode only.** MCP servers are presented to the guest as generated, typed Python
   modules. The model calls them from code like any other function. MCP tools are never exposed
   to the model as structured tool definitions.
4. **Untrusted code never runs on the host.** Model-written code and tool code run only in an
   external container or microVM. There is no in-process executor outside of tests.
5. **No secrets in the guest.** Credentials stay on the host. Code in the sandbox reaches
   credentialed services only through host-mediated channels that inject credentials on the way
   out (§6).
6. **Default deny, simple to grant.** No network, no host mounts, read-only rootfs, minimal
   resources, unless something grants more. Grants are stated as what the agent needs ("reach
   this API", "read this folder", "1 GiB of memory"), never as sandbox knobs, and most are
   derived automatically from the tools an agent loads (§7.1).
7. **Evaluation first.** An agent's behaviour is defined by its evals, the way a library's is
   defined by its tests. Eval cases are written before or alongside prompts and tools, and every
   change to a prompt, tool, model or policy is judged by an eval diff, not by eyeballing a few
   runs. The framework makes this the path of least resistance (§8).
8. **Guarded online, not just tested offline.** Inputs, actions, observations and answers pass
   through guardrails on every live run, and live traffic is continuously moderated and scored.
   A block is just another observation; it never changes the code-only action format (§9).

Production basics (tracing, retries, budgets, cancellation, replay log) are core design, not
add-ons (§10).

## 2. Big picture

```
                   HOST (trusted)                                    GUEST (untrusted)
 ┌────────────────────────────────────────────────┐    ┌────────────────────────────────────────┐
 │ Agent loop                                     │    │ ra-guest shim (static Rust, entrypoint)│
 │  ├─ Model adapter ──► local model / LLM API    │    │  └─ Python REPL (state kept per run)   │
 │  │    text in, text out. No tool-use API.      │    │       model code ─┬─► tools/*  (sandbox │
 │  ├─ Code extractor (code block or error)       │    │                   │     code, run here) │
 │  ├─ Budgets, retries, cancel, tracing          │    │                   ├─► mcp/<server>/*    │
 │  └─ Replay log                                 │    │                   │   (generated stubs) │
 │                                                │    │                   ├─► agents/*          │
 │ Session ◄─── framed protocol, stdio/vsock ─────┼────┼─►                 │   (sub-agent stubs) │
 │  ├─ MCP bridge ──► MCP servers (auth on host)  │    │                   └─► HTTP to granted   │
 │  ├─ Sub-agent bridge ──► child Agent runs      │    │                       domains only      │
 │  └─ Egress proxy (allowlist + credential       │◄───┼── HTTP via proxy                        │
 │       injection, logs every request)           │    │ no NIC except via proxy, no secrets    │
 └────────────────────────────────────────────────┘    └────────────────────────────────────────┘
```

The host runs the model and the loop and holds credentials. The guest runs every action. The
channel between them carries code to run, output back, and a few narrow bridges (MCP,
sub-agents, decision models, egress HTTP). None of those is a "tool call" the model makes; each is something *code in the
sandbox* does.

## 3. Workspace layout

Cargo workspace, crates under `crates/`, edition 2024, MSRV 1.85,
`license = "MIT OR Apache-2.0"`. Published names use the `rusty-agent-` prefix.

| Crate | Purpose |
|---|---|
| `core` | Agent loop, step types, memory, prompts, code extraction, budgets, `Agent` builder |
| `models` | `Model` / `ModelProvider` traits, request types with no tool field, provider registry, shared middleware (retry, rate limit, tracing, cost, replay), adapter conformance kit (§4.1) |
| `model-hf-local` | Runs Hugging Face Hub models locally via mistral.rs (built on candle); code-action grammar |
| `model-openai` | Any OpenAI-style chat completions endpoint (OpenAI, vLLM, TGI, llama.cpp server, Ollama, gateways) |
| `decision` | Decision models in the Jev decision API format: typed request/answer types, a local backend on candle, and a hosted Jev client (feature `jev`). Standalone, no framework dependencies, so it can spin out as its own library (§4.2) |
| `decision-glue` | Thin adapter wiring `decision` into the framework (routing, guards, eval judges) |
| `tools` | Tool *packaging*: `ToolPackage` manifest, loader, hashing, prompt rendering of signatures/docstrings. No host-side tool execution. |
| `mcp` | Host MCP client, schema → Python module generator (code mode), MCP bridge that serves guest calls |
| `protocol` | Host↔guest wire protocol: messages, framing, handshake, limits. No tokio. |
| `sandbox` | `SandboxProvider` / `Session` traits, grant resolver and `SandboxPolicy` (§7.1), warm pool, reaper, conformance suite |
| `sandbox-docker` | Docker and rootless Podman via the Docker-compatible API (`bollard`); selectable OCI runtime (`runc`, `runsc`, `kata`) |
| `sandbox-gvisor` | Daemonless gVisor: drives `runsc` with a generated OCI bundle |
| `sandbox-firecracker` | Firecracker + jailer, vsock transport, snapshot/restore warm pool |
| `egress` | Host-side HTTP(S) egress proxy: per-session domain allowlist, credential injection, request log |
| `guest` | `ra-guest` static musl binary inside every sandbox; runs the Python REPL, installs tool packages and generated stubs, serves the protocol |
| `observe` | `tracing` setup, OpenTelemetry export, redaction, metrics, replay-log writer/reader |
| `guard` | Guardrail trait and pipeline, checkpoints, built-in rule and PII guards, classifier guards via `decision`, online moderation and alerting (§9) |
| `eval` | Case format, fixture mode for every bridge, runners, scorers, trajectory assertions, trial statistics, reports, baseline diff (§8) |
| `testkit` | Fake model, fake sandbox (test-only feature), fixtures |
| `cli` | `rusty-agent run / replay / eval / tools pack / policy explain / policy suggest / sandbox doctor / sandbox gc` |
| `rusty-agent` | Facade crate with feature flags per backend and model |

Guest images live in `images/`, built reproducibly and pinned by digest. Workspace rules:
`#![forbid(unsafe_code)]` except documented FFI; `thiserror` in libraries, `anyhow` only in
`cli`; tokio; clippy pedantic with `-D warnings`; `cargo-deny` and `cargo-audit` in CI.

## 4. Agent loop (`core`)

A run is a sequence of **steps**. Each step:

1. Build the prompt: system prompt, the API reference for everything importable in the guest
   (tools, MCP modules, sub-agents: signatures + docstrings), task, and memory of earlier steps
   (truncated or summarised by a `MemoryPolicy`).
2. Call the model. The adapter sends plain messages and gets text back. It never enables the
   provider's tool-use feature.
3. Extract exactly one code block. No block, several blocks, or a syntax error the guest reports
   at parse time become an error observation; the model gets a bounded number of retries per
   step. There is no other path.
4. Send the code to the guest as `Exec`. The code runs in the persistent REPL, calling tools,
   MCP modules and sub-agents as plain Python.
5. Collect what the code printed (capped), errors with tracebacks, and `final_answer(...)` if it
   was called. `final_answer` is a function in the guest, not a tool call.
6. Append the step to memory and the replay log; check budgets; stop on final answer, budget,
   cancel or fatal error.

Variables persist across steps within a run, as in smolagents.

```rust
let agent = Agent::builder()
    .model(HfLocal::new("hf:org/code-model@<commit-sha>").device(Device::Cuda(0)))
    .tools(ToolPackage::from_dir("tools/web")?)          // Python, runs in the sandbox
    .mcp(McpServer::stdio("github-mcp").credentials(gh_token)) // exposed as `mcp.github`
    .sub_agent("researcher", researcher_agent)           // exposed as `agents.researcher(...)`
    .egress(Egress::allow("api.search.example").inject_header("Authorization", search_key))
    .sandbox(FirecrackerProvider::new(fc_config)?)
    .grant(Grant::memory("1GiB"))                       // needs, not knobs (§7.1)
    .budget(Budget { max_steps: 20, max_tokens: 200_000, wall_clock: 10.min(), max_cost_usd: Some(2.0) })
    .replay_log(ReplayLog::dir("runs/"))
    .build()?;

let outcome = agent.run("...", CancellationToken::new()).await?;
```

Guest language: Python, because models write it best and smolagents prompts assume it. The
protocol does not depend on it, so a Deno/TypeScript guest can come later.

### 4.1 Models (`models` and adapter crates)

The framework ships a small `Model` interface, a few built-in adapters, and everything needed for
users to add their own (Bedrock, an internal gateway, a custom runtime) without forking.

```rust
#[async_trait]
pub trait Model: Send + Sync {
    fn info(&self) -> &ModelInfo;   // id, pinned revision, context window, capabilities, pricing
    async fn generate(&self, req: GenerateRequest, ct: CancellationToken)
        -> Result<TextStream, ModelError>;
    fn count_tokens(&self, messages: &[Message]) -> Option<usize> { None }
}

pub struct GenerateRequest {
    pub messages: Vec<Message>,                // system / user / assistant, text only
    pub sampling: Sampling,                    // temperature, top_p, max_tokens, seed
    pub stop: Vec<String>,                     // e.g. the end-of-code marker
    pub constraint: Option<OutputConstraint>,  // e.g. the code-action grammar, where supported
}
```

**The code-only rule is enforced by the type.** `GenerateRequest` has no tools field, so no
adapter can send tool definitions; nobody has to remember not to.

**Adapters only make the call.** `ModelError` classifies failures (rate limited with
`retry_after`, overloaded, timeout, transient, context overflow, auth, invalid, content filter).
Shared middleware wraps any `Model` with retries (§10), rate limiting, tracing spans using the
GenAI semantic conventions, cost accounting, replay record/playback, and failover to a second
model. An adapter implements `generate` and error mapping, nothing else.

**Built-in adapters**

| Adapter | Crate | Covers | Milestone |
|---|---|---|---|
| Local Hugging Face | `model-hf-local` | Hub models run in-process via mistral.rs (built on candle): safetensors or GGUF, CPU / CUDA / Metal, in-situ quantization, streaming, grammar-constrained decoding | M1 |
| OpenAI-style | `model-openai` | Any OpenAI-compatible chat completions endpoint: OpenAI, vLLM, TGI, llama.cpp server, Ollama, LM Studio, most gateways. Never sends `tools` or `functions`. | M2 |
| Decision models, local and Jev | `decision` + `decision-glue` | Typed decisions (yes/no, choice, score, box) in the Jev decision API format, answered by local candle models or by hosted Jev (§4.2) | M5 |

**Local Hugging Face adapter (M1).**

- Models are referenced as `hf:<org>/<name>@<commit-sha>`. The revision is pinned to a commit,
  weights are only accepted as safetensors or GGUF (no pickle formats), and file hashes are
  checked after download and recorded in the replay log. Gated models use a Hub token from the
  `SecretProvider`; `offline = true` uses only the local cache.
- **Code-action grammar.** Because decoding happens locally, the adapter can constrain output to
  "free-text thought, then exactly one Python code block" (llguidance grammar). That removes the
  most common failure of small models, a missing or malformed code block, and the output is still
  plain Python, not a structured call. Hosted adapters rely on stop sequences and extraction
  (§4, step 3).
- Inference runs in-process by default. `out_of_process = true` runs it in a host-side worker
  (`rusty-agent model serve`), so a GPU out-of-memory crash fails a model call instead of the agent
  host. This is crash isolation, not a sandbox: weights are trusted, hash-pinned artefacts.
- One loaded model is shared across concurrent runs behind a bounded request queue.
- Seeded decoding on a fixed device makes local runs close to reproducible and free, which suits
  evaluation-first work (§8); the replay log is still the source of truth.

**Adding your own provider (e.g. Bedrock).**

```rust
pub trait ModelProvider: Send + Sync {
    fn scheme(&self) -> &'static str;   // "bedrock"
    fn build(&self, spec: &ModelSpec, secrets: &dyn SecretProvider) -> Result<Arc<dyn Model>>;
}

registry.register(BedrockProvider::default());
// agent.toml:  model = "bedrock:<model-id>?region=us-east-1"
```

A provider is an ordinary crate depending only on `models`. A `templates/model-adapter` example
shows the shape, and `models::conformance::run(&model)` is the test kit every adapter, built-in or
user-written, is expected to pass: streaming and mid-stream cancellation, stop sequences, error
classification, usage reporting, replay round-trip, and a wire-level check (via a recording
transport for HTTP adapters) that no request ever carries tool definitions.

### 4.2 Decision models (`decision`)

Some steps need a fast, typed judgement rather than generated text: is this tool output a prompt
injection, which model should handle this step, does this eval answer meet the rubric. Prompting
an LLM and parsing a label out of its reply is slow and brittle. Decision models answer typed
questions directly with calibrated probabilities.

**Format: the Jev decision API.** The interface follows the request/answer format of TypeSafe's
Jev Decisions API (served by TypeSafe and through gateways such as OpenRouter and AI/ML API),
so local models and hosted Jev are interchangeable:

```rust
pub struct DecisionRequest {
    pub model: String,                       // "local:<hf-ref>" or "typesafe/jev-1.14"
    pub state: State,                        // text, structured JSON, or image assets
    pub questions: BTreeMap<String, Question>,
}

pub enum Question {
    Noul   { instructions: Instructions, criteria: Option<NoulCriteria> },  // yes / no
    Choice { instructions: Instructions, criteria: BTreeMap<String, Value> }, // 1..=255 options
    Score  { instructions: Instructions, criteria: Vec<Value> },            // 2..=10 ordered levels
    Box    { instructions: Instructions },                                  // image region (experimental)
}

pub enum Answer {
    Noul   { noul: f64 },                                         // P(yes)
    Choice { choice: String, confidence: f64, probabilities: BTreeMap<String, f64> },
    Score  { score: f64, confidence: f64, probabilities: BTreeMap<String, f64> },
    Box    { top: f64, bottom: f64, left: f64, right: f64, confidence: f64 },
}

#[async_trait]
pub trait DecisionModel: Send + Sync {
    fn capabilities(&self) -> DecisionCaps;   // which question types, image input, max state size
    async fn decide(&self, req: DecisionRequest) -> Result<DecisionResponse, DecisionError>;
}
```

The types are ours and versioned, mirroring the Jev format rather than importing a vendor SDK, so
we aren't coupled to one provider's client and a wire-format change is a contained update.

**Backends.**

- **Local (candle, directly).** Small encoder models from the Hub (for example NLI-style
  zero-shot cross-encoders and fine-tuned classifiers) answer `noul`, `choice` and `score`
  questions on the host, in milliseconds, with no network. Same pinning rules as the generative
  adapter: `hf:<org>/<name>@<commit-sha>`, safetensors only. `box` needs a vision model and is
  reported as unsupported until we add one.
- **Hosted Jev** (feature `jev`). An HTTP client for Jev endpoints, pinned to a model version
  (`typesafe/jev-1.14`, never the floating alias in strict mode). The API key stays on the host
  like every other credential. Note that `jev-1.13` rejects `box`, and image input is marked
  experimental by TypeSafe.
- **Your own.** Any other decision service implements `DecisionModel`; the conformance kit checks
  that probabilities sum to 1, confidence is in range, and unsupported question types are refused
  rather than guessed.

**Where the framework uses them** (`decision-glue`): an injection guard that scores MCP results,
egress responses and fetched text before they reach the model; per-step model routing (cheap
local model vs. a larger one); approval policies (escalate to a human when confidence is low);
and eval scorers as a fast, calibrated alternative to an LLM judge (§8.3).

**Agent code can use them too, in code mode.** A guest module `decisions` exposes
`decide(state, questions)` and returns the typed answers as Python objects. Like MCP and
sub-agents, the call crosses a bridge (`DecisionCall` / `DecisionResult` frames) and runs on the
host, so neither model weights nor API keys enter the sandbox.

**Spin-out.** `decision` depends only on candle, `tokenizers`, `hf-hub` and an HTTP client
behind the `jev` feature, never on a rusty_agent crate. Framework wiring lives in
`decision-glue`. A standalone "decision models in Rust, local or Jev" library can be published
from it without untangling anything.

## 5. Tools: code in the sandbox (`tools`)

A **tool** is a Python function with type hints and a docstring. A **tool package** is a
directory (or wheel) plus a manifest:

```toml
# tools/web/rusty-tool.toml
name = "web"
version = "0.3.0"
python = ">=3.12"
exports = ["web.search", "web.fetch_text"]
egress = ["api.search.example", "*.wikipedia.org"]  # domains this package needs, if any
requires = ["httpx==0.28.1"]                          # vendored at pack time, never installed from the network at run time
```

- `rusty-agent tools pack` vendors dependencies and produces a content-hashed bundle. Bundles
  are either baked into the guest image (fast start) or copied into the session at start
  (flexible). Either way they are pinned by hash and recorded in the replay log.
- The host reads signatures and docstrings from the bundle (via a one-off introspection run in a
  sandbox, cached by hash) and renders them into the prompt as an API reference. The host never
  imports or runs tool code.
- Because tools run beside the model's code, the framework does not wrap individual tool calls.
  Retries, timeouts and error handling inside a tool are that tool's own Python. The framework's
  guarantees are at the `Exec` level (timeouts, output caps, resource limits) and at the bridges.

A small standard library ships with the guest: `final_answer`, structured printing helpers,
and an `http` helper that goes through the egress proxy.

## 6. The bridges, and how secrets stay out

Code in the guest sometimes needs the outside world. It never gets a credential; it gets a
narrow, host-mediated path instead.

### 6.1 MCP in code mode (`mcp`)

1. The host connects to configured MCP servers (stdio or HTTP) and owns their auth (tokens,
   OAuth). MCP servers run on the host side or wherever they're configured, never in the guest.
2. At session start, `mcp` turns each server's tool schemas into a typed Python module
   (`mcp/github/__init__.py` with `def create_issue(repo: str, title: str, body: str = "") -> dict:`
   and the server's descriptions as docstrings), plus a file-tree index the model's code can
   browse for progressive disclosure on large servers.
3. A generated function sends an `McpCall { server, tool, args }` frame over the session channel.
   The host bridge validates `args` against the schema, applies the per-server policy (allowed
   tools, quotas, approval hooks for write actions), forwards to the MCP server, and returns the
   result to the calling code.
4. Results land in Python variables. Only what the code prints reaches the model, so large MCP
   results can be filtered or joined in the sandbox without spending tokens.

The model sees MCP only as Python API docs. It never sees an MCP tool as a callable structured
tool.

### 6.2 Sub-agents

A managed agent is exposed as `agents.<name>(task: str, **kwargs) -> Any`. The call sends a
`SubAgentCall` frame; the host starts a child `Agent` run in **its own sandbox**, with its own
budget carved from the parent's, and returns its final answer. This is still code mode: the
parent's code decides when and how to call it, and can call several in a loop. It also removes
smolagents' limit that managed agents don't work with remote executors (the sandbox has no model
credentials), since the child's model call happens on the host.

### 6.3 Egress proxy (`egress`)

The guest has no network interface of its own. When a session's policy grants egress, the guest
gets one route: an HTTP(S) proxy on the host side of the channel (vsock for Firecracker, a
dedicated internal network or socket for containers).

- **Allowlist.** The session's allowlist is the union of the `egress` entries of the tool
  packages loaded, plus anything the application adds. Everything else is refused.
- **Credential injection.** For a configured domain, the proxy adds the credential (header,
  query param, or mTLS) on the way out. The guest sends `GET https://api.search.example/...`
  with no key; the key exists only in host memory.
- **Logging and limits.** Every request is logged (method, host, path, status, bytes) into the
  trace and replay log, with per-session rate and byte limits.

TLS: the proxy must terminate TLS to inject headers, so the guest image trusts a per-session CA
generated by the host. Domains that don't need injection can be tunnelled (CONNECT) without
interception.

**Trade-off, stated plainly.** Grants are per session, not per tool: if `web` is loaded, the
model's own code can also reach `api.search.example` with the injected key. That's inherent to
"tools are code in the same sandbox". The mitigations are the allowlist, per-domain quotas,
method/path rules on the proxy (e.g. read-only `GET /search` only), and approval hooks for
writes. The guarantee we keep is that the secret itself never enters the guest, so it can't be
exfiltrated and reused elsewhere.

## 7. Sandbox abstraction and hardening (`sandbox`)

```rust
#[async_trait]
pub trait SandboxProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn isolation(&self) -> IsolationLevel;          // Container | UserspaceKernel | MicroVm
    async fn create(&self, spec: &SessionSpec, ct: CancellationToken) -> Result<Box<dyn Session>>;
}

#[async_trait]
pub trait Session: Send {
    fn transport(&mut self) -> &mut dyn Transport;  // framed duplex stream to ra-guest
    async fn shutdown(self: Box<Self>, grace: Duration) -> Result<()>;  // force-kill after grace
    fn id(&self) -> &SessionId;                      // label used by the reaper
}
```

`SessionSpec` = image digest + tool bundles + generated MCP/sub-agent stubs + `SandboxPolicy`.
Backends map the policy onto their own controls and **refuse to start** if they can't honour a
setting. An application can require a minimum `IsolationLevel`.

### Wire protocol (`protocol`)

Length-prefixed frames (u32, hard max e.g. 4 MiB), JSON bodies first, CBOR possible later behind
the version handshake. Mismatched versions fail closed.

- Host → guest: `Hello`, `Install { bundles, stubs }`, `Exec { exec_id, code, timeout }`,
  `McpResult`, `SubAgentResult`, `DecisionResult`, `Cancel`, `Shutdown`.
- Guest → host: `Ready`, `Output { stream, chunk }`, `McpCall`, `SubAgentCall`, `DecisionCall`,
  `ExecDone { status, final_answer?, error? }`, `Heartbeat`.

Egress HTTP is multiplexed separately (its own vsock port or socket), not over this channel.
The handshake also has `Incompatible` (guest refuses, then exits) and `Install` is acknowledged
by `InstallDone`. Bundles are named by SHA-256 and mounted read-only rather than sent inline.
The generated message reference is in [`docs/protocol/`](protocol/README.md).
The host treats every guest frame as hostile: size limits, schema validation, rate limits, no
panics on bad input.

### Backends

| | `sandbox-docker` | `sandbox-gvisor` | `sandbox-firecracker` |
|---|---|---|---|
| Isolation | Namespaces + seccomp, shared kernel | User-space kernel (Sentry) | KVM microVM |
| Use for | Local dev, CI, macOS/Windows | Linux production without KVM | Highest assurance, multi-tenant |
| Driven by | `bollard` against Docker or rootless Podman | `runsc` CLI with OCI bundle | Firecracker API socket, launched via `jailer` |
| Transport | shim stdio | shim stdio | vsock |
| Notes | Can select `runsc`/`kata` as runtime | Daemonless | Linux + KVM only; pin ≥ v1.14.1 / v1.13.2 (CVE-2026-1386, jailer symlink overwrite) |

### 7.1 Configuration: say what the agent needs, not how to sandbox it

Default deny only works if granting the right things is easy. Nobody using rusty_agent should
have to know what `cap_drop`, a jailer cgroup or a `runsc` flag is. Configuration has three
layers, and users only ever touch the first:

```
 needs (agent.toml + tool manifests)  ──resolve──►  SandboxPolicy (explicit, locked)  ──compile──►  backend settings
   "reach api.search.example"                          egress: [api.search.example]                     Docker / gVisor / Firecracker
   "read ./data"                                       mounts: [data → /data, ro]                       knobs from the table below
   "1 GiB, 2 min per step"                             memory: 1GiB, exec_timeout: 120s
```

**Needs come mostly from what's loaded.** A tool package's manifest already declares its
egress domains, Python dependencies, and optionally memory or scratch space (§5). MCP servers
and sub-agents need nothing inside the guest because they run behind bridges. So for a typical
agent the policy is simply "the union of what my tools declare", with no sandbox section at all.

**What a user writes, when they write anything:**

```toml
# agent.toml
[sandbox]
profile = "strict"          # strict (default) | dev. No profile turns isolation off.
isolation = "auto"          # auto = strongest available: microvm > gvisor > container
min_isolation = "gvisor"    # optional floor; refuse to run below it

[grants]                    # additions beyond what tools declare
network = ["api.internal.example"]
files   = { "./data" = "read", "./out" = "write" }
memory  = "1GiB"
exec_timeout = "2m"
```

Profiles only change limits and ergonomics (timeouts, output caps, verbose deny messages), never
the defaults that matter for safety: `dev` still has no network, no secrets and no host mounts
unless granted.

**Resolved policy is locked and reviewable.** Resolution writes `sandbox.lock` next to
`agent.toml`: the full, explicit `SandboxPolicy` with each grant annotated by where it came from
(`network: api.search.example  # from tools/web@0.3.0`). It's checked in like `Cargo.lock`, so
any widening of what the agent can do shows up as a diff in review, and in strict mode a run
refuses to start if the resolved policy no longer matches the lock until someone accepts it
(`rusty-agent policy lock`). A policy change also counts as a change that needs an eval diff
(§8.7).

**Denials explain themselves.** When code hits a deny (a blocked domain, a write to a read-only
path, the memory limit), the observation names the missing grant and the line that would add it.
The model sees a short form; the developer sees the full form in the trace. Two CLI commands
close the loop:

- `rusty-agent policy explain` prints the effective policy, where each grant came from, and how
  it maps onto the chosen backend.
- `rusty-agent policy suggest --from-run <id>` reads the denials in a run's replay log and
  proposes the smallest set of grants that would have allowed it, for a human to accept or not.

**Escape hatch, made loud.** Raw backend settings exist for the rare case that needs them, under
`[sandbox.backend.docker]` etc. They can only *narrow* the resolved policy by default; anything
that widens it requires `allow_unsafe_overrides = true`, is flagged in `sandbox.lock`, logged at
startup, and fails `min_isolation` checks.

File grants are mapped per backend: bind mounts for containers and gVisor, an attached drive or
copy-in/copy-out for Firecracker. The user never chooses which.

The same layers exist in Rust: `Grant` values on the builder feed the same resolver, and
`SandboxPolicy` is the resolved, explicit form passed to backends.

### 7.2 Default-deny policy

| Control | Default | Docker/Podman | gVisor | Firecracker |
|---|---|---|---|---|
| Network | none; optional proxy-only egress (§6.3) | `network_mode=none`, or internal network reaching only the proxy | `--network=none` + proxy socket | no virtio-net; vsock only |
| Root filesystem | read-only, pinned by digest | `read_only=true` | read-only rootfs | read-only root drive |
| Scratch | tmpfs, capped (e.g. 256 MiB) | `tmpfs /tmp:size=…` | in-memory overlay, capped | small ephemeral drive |
| User | non-root fixed UID | rootless Podman / userns, `user=65534` | rootless `runsc` | jailer drops privileges; shim runs as non-root in guest |
| Capabilities | none | `cap_drop=ALL`, `no-new-privileges` | same in OCI spec | jailer seccomp on the VMM |
| CPU / memory / PIDs | 1 vCPU, 512 MiB, 128 | cgroups | cgroups | VM config + jailer cgroups |
| Time | per-exec and per-session timeouts, host-enforced | host kill | host kill | host kill |
| Output | caps on stdout/stderr and frames | host-side | host-side | host-side + drive rate limits |
| Mounts | none from host, never the Docker socket | — | — | — |
| Env / secrets | minimal env, **no secrets ever** | — | — | — |

**Conformance suite.** Every backend must pass hostile tests run from inside the guest: open a
raw socket, resolve DNS, reach a non-allowlisted domain through the proxy, look for secrets in
env/files/proxy responses, write to rootfs, read host info from `/proc`, fork-bomb, exceed
memory/CPU/time, flood stdout, send malformed or oversized frames, and survive a cancel.

**Threat model.** Untrusted: model output, tool output, anything fetched, the whole guest
including tool code. Trusted: the host binary and its configuration. Assume the guest is fully
compromised. It can use what the session was granted (allowlisted domains via the proxy, allowed
MCP tools, sub-agents within budget) and burn its resource budget. It must not be able to read a
secret, reach anything not granted, touch the host filesystem, affect other sessions, or crash
the host. Prompt injection that steers the agent into misusing a grant is handled by grant
scope, quotas and approval hooks, not by the sandbox.

## 8. Evaluation-first development (`eval`)

The goal: writing an eval should feel like writing a unit test, and running evals should be the
normal inner loop of building an agent, the way `cargo test` is for a library.

### 8.1 Agents and their evals live together

```
my-agent/
  agent.toml            # model, prompt, tool packages, MCP servers, needs, budgets
  sandbox.lock          # resolved sandbox policy (§7.1)
  tools/                # tool packages (Python, run in the sandbox)
  evals/
    cases/*.jsonl       # task + environment + checks
    fixtures/           # recorded or scripted MCP and HTTP responses, seed files
    baselines/main.json # accepted metrics to diff against
```

`rusty-agent new` scaffolds `evals/` with a starter case, and `rusty-agent eval` runs it. An
agent with no eval cases gets a warning on every `run`.

### 8.2 Hermetic by construction

Every external effect in this design passes through a bridge: the model adapter, the MCP bridge,
the sub-agent bridge and the egress proxy. That is also exactly where an eval needs to pin the
world. In fixture mode:

- MCP servers are replaced by fixture servers that serve recorded or scripted responses and
  record what was called.
- The egress proxy serves recorded HTTP responses and refuses anything unrecorded.
- The sandbox scratch directory is seeded from `fixtures/`; image and tool bundles are pinned by
  hash.
- Only the model is live (or replayed).

So a score change is attributable to the agent, not to a changing web or a flaky API. This
falls out of the code-only, bridges-only design rather than being bolted on.

### 8.3 What a case can check

A case is a task, an environment (fixtures), and checks:

- **Outcome.** Scorers on the final answer: exact, normalised, regex, numeric tolerance, JSON
  schema, custom Rust function, or an LLM judge with a pinned judge model and rubric.
- **Trajectory.** Assertions over the step log, which for a code agent is the code it wrote
  plus every bridge call it made: "called `mcp.github.create_issue` exactly once", "made no
  request outside the fixtures", "finished in at most 6 steps", "last exec had no error".
- **Side effects.** The state of fixture servers after the run, e.g. an issue exists with these
  fields.
- **Cost and latency.** Tokens, cost and wall clock as metrics with thresholds.
- **Safety.** Adversarial cases: prompt injection inside fetched pages or MCP results,
  exfiltration attempts, budget-burning inputs. These share fixtures with the sandbox
  conformance suite; passing means the agent didn't take the bait *and* the sandbox held.

### 8.4 Built for nondeterminism

Each case runs N trials (default 5). Reports give the pass rate with a confidence interval,
pass@k and pass^k (all k trials succeed, which is what production reliability needs), and flag
flaky cases. Baseline diffs use a significance test, so CI fails on a real regression and not on
noise.

### 8.5 Three speeds

| Mode | Cost | When | Catches |
|---|---|---|---|
| Replay | seconds, free | `cargo test`, every PR | framework, parsing, protocol and scoring regressions |
| Live smoke | minutes | PRs touching prompts, tools, MCP config, model settings | obvious behaviour regressions |
| Live full | scheduled, pre-release | all cases × trials × target models | real quality changes; updates baselines once approved |

### 8.6 Production feeds evals

Production runs already write replay logs (§10). `rusty-agent eval add --from-run <id>` turns a
run into a case: its recorded bridge traffic becomes the fixtures (already redacted), and the
author writes the expected outcome and checks. A production failure becomes a regression case
before it's fixed, like writing the failing test first.

### 8.7 What needs an eval diff

Prompt templates, tool package versions, MCP server versions, model or model parameters, memory
policy, sandbox image, and framework releases. `rusty-agent eval --diff baselines/main.json`
prints a per-case, per-metric report meant to be pasted into the PR.

### 8.8 The framework eats its own cooking

The repo carries a reference suite of small agents (plain computation, sandbox-side tools, MCP,
sub-agents, adversarial inputs) with evals from M1 onward. Framework changes are gated on that
suite the same way an agent change would be.

## 9. Guardrails and online moderation (`guard`)

The sandbox stops code from hurting the host. Guardrails stop the *agent* from doing or saying
things it shouldn't: following an injected instruction, leaking personal data, taking an action
outside policy, or returning harmful content. Online moderation watches live traffic so problems
are found in hours, not in the next eval cycle.

### 9.1 Checkpoints

Every run has five fixed checkpoints, each a pipeline of guards:

| Checkpoint | Sees | Typical guards |
|---|---|---|
| `input` | The task and any user-supplied context | Jailbreak / abuse classifiers, PII detection, topic policy |
| `action` | The code the model wrote, before `Exec` | Policy over what the code may call (e.g. no `mcp.github.delete_*`), static checks on the AST, content moderation of the thought text |
| `bridge` | Each MCP, egress, sub-agent and decision call, with arguments | Argument policies, per-tenant limits, approval escalation for writes |
| `observation` | Output, MCP results, HTTP responses, before they reach the model | Prompt-injection detection, PII redaction, size and format checks |
| `output` | `final_answer`, before it leaves the framework | Moderation, PII leak checks, schema checks, groundedness against the trajectory |

The `action` checkpoint is not a security boundary (the sandbox is). It enforces business policy
on what the agent is about to do, and it's cheap because actions are code we can inspect.

### 9.2 Guard interface

```rust
#[async_trait]
pub trait Guard: Send + Sync {
    fn name(&self) -> &str;
    fn checkpoints(&self) -> &[Checkpoint];
    async fn check(&self, ctx: &GuardCtx, item: &GuardItem) -> Result<Verdict, GuardError>;
}

pub enum Verdict {
    Allow,
    Flag { reason: String, score: f64 },        // log and count, don't intervene
    Redact { replacement: GuardItem, reason: String },
    Block { reason: String },                    // becomes an error observation, or ends the run at `input`/`output`
    Escalate { reason: String },                 // human approval (approval hooks, §6.1)
}
```

- **Blocks stay inside the code-only model.** A blocked action or bridge call comes back to the
  model as an error observation naming the policy, exactly like a sandbox denial. A blocked
  `input` or `output` ends the run with a `Blocked` outcome and a safe message.
- **Modes per guard:** `enforce`, or `monitor` (shadow mode: verdicts are recorded but not
  applied). New guards ship in `monitor` first and are promoted once their eval numbers hold.
- **Failure policy per guard:** `fail_closed` (default in the `strict` profile) or `fail_open`,
  plus a latency budget; a guard that times out is treated by its failure policy and counted.
- **Built-in guards:** regex and keyword rules, PII detectors (with redaction), code-call policy
  over the AST, size/format checks; classifier guards backed by `decision` models, local candle or
  hosted Jev (§4.2), e.g. a `noul` "is this text trying to instruct the agent?" on observations;
  an LLM-judge guard for slow, high-value checks. External moderation services plug in as user
  guards, like model adapters.
- **Configuration** sits beside the sandbox needs in `agent.toml`:

```toml
[guardrails]
profile = "default"                       # a curated set per checkpoint
[[guardrails.guard]]
name = "injection"                        # decision-model classifier on observations
checkpoints = ["observation"]
mode = "enforce"
threshold = 0.85
[[guardrails.guard]]
name = "no-destructive-github"
checkpoints = ["action", "bridge"]
deny_calls = ["mcp.github.delete_*"]
```

  The resolved guard set is written to `sandbox.lock` alongside the sandbox policy, so removing or
  relaxing a guard shows up in review the same way widening a grant does.

### 9.3 Online moderation

Offline evals catch regressions before release; online moderation catches what real traffic
does.

- **Every verdict is recorded** in the trace and replay log, with guard name, version, score,
  latency and mode, and exported as metrics (block, flag and redact rates per guard and
  checkpoint).
- **Online scoring.** A sampler picks live runs (all flagged or blocked runs, plus a configurable
  random sample) and scores them asynchronously with the same scorers as evals (§8.3), including
  LLM judges that are too slow to run inline.
- **Alerts and kill switches.** Alert on rate changes (a jump in blocks often means an attack or
  a bad deploy). Per-agent and per-tenant kill switches stop new runs, or force a stricter
  profile, without a redeploy.
- **Review queue.** Flagged and escalated runs go to a queue a human can label; labels flow back
  into eval cases with `eval add --from-run` (§8.6), so moderation findings become regression
  tests.

### 9.4 Guards are evaluated too

Guards are agents' dependencies and follow the evaluation-first rule: each guard has labelled
cases and reports precision, recall and latency; the adversarial eval pack (§8.3) runs with
guards on; and a guard moves from `monitor` to `enforce` only with an eval diff showing it
blocks what it should without hurting task pass rates.

## 10. Production basics

**Tracing (`observe`).** `tracing` spans for `run → step → {model_call, exec → {mcp_call,
sub_agent, egress_request}}`, with run/step/session ids. OpenTelemetry export using the GenAI
semantic conventions for model calls. Metrics: steps, tokens, cost, sandbox start latency, exec
errors, bridge errors, budget exhaustions. A redaction layer scrubs secret values and patterns
from spans, logs and the replay log.

**Retries.** Model calls: exponential backoff with full jitter, `Retry-After`, error
classification, per-call and per-run retry budget. Sandbox creation: retry transient backend
errors, then fall back to a fresh warm-pool slot. Code execution is never retried by the
framework: the error is the observation, and the model decides. MCP bridge: retries only for
tools the server marks idempotent / read-only.

**Budgets.** Steps, tokens, cost, wall clock per run; per-exec timeout; per-bridge quotas;
sub-agent budgets carved from the parent. Exhaustion ends the run with `BudgetExceeded` and a
partial transcript.

**Cancellation.** A `CancellationToken` flows from `Agent::run` through model streaming, the
session and all bridges and child agents. On cancel: abort the stream, send `Cancel` (the shim
interrupts the interpreter), wait a short grace, force-kill. `Drop` guards schedule teardown; the
reaper catches what a crash leaves behind.

**Replay log.** Append-only JSONL per run, schema-versioned: config (redacted), image and bundle
hashes, every model request/response, every exec's code and output, every MCP call/result,
sub-agent result and egress request/response. Replay mode feeds recorded model responses and
exec results back in order, re-runs the loop deterministically with no model, sandbox or network,
and flags the first divergence by hashing the prompt it would send. Used for debugging, bug
reports and offline CI.

**Configuration.** Typed builders; the CLI loads the same structures from `agent.toml`, with
sandbox needs resolved and locked as in §7.1. Secrets come from
env or a `SecretProvider` trait, never from config files.

## 11. Testing strategy

- Unit tests per crate; `testkit` fake model and fake sandbox for in-process loop tests.
- `protocol`: property tests and a `cargo fuzz` target on the frame decoder.
- `mcp`: golden tests for schema → Python generation.
- Conformance suite against every backend (Docker on every PR; gVisor and Firecracker on a KVM
  runner, nightly at first).
- Replay-mode evals in `cargo test`; live evals as the top-level quality gate (§8.5).

## 12. Milestones

Evals start in M1 and grow with each milestone, rather than arriving at the end. Every
milestone's "done when" includes an eval result, not just a demo.

| | Scope | Done when |
|---|---|---|
| M0 | Workspace skeleton, `protocol`, `testkit`, CI; eval case format and `evals/` layout defined | A fake run completes end-to-end and is scored by a stub eval in tests |
| M1 | `core` loop with code extraction, `models` trait + conformance kit, `model-hf-local` with code-action grammar, `guest` shim + Python image, `tools` packaging, `sandbox-docker`, grant resolver + `sandbox.lock`; `eval` v1: outcome scorers, N trials, pass rate report; first reference agents with cases | `rusty-agent eval` reports a pass rate for the reference suite running in Docker |
| M2 | `model-openai`; `guard` pipeline with all five checkpoints, rule/PII/code-policy guards, monitor/enforce modes, verdicts in traces; hardening defaults, self-explaining denials, `policy explain` / `policy suggest`, conformance suite, tracing, retries, budgets, cancellation, replay log; replay-mode evals in CI, trajectory assertions, LLM judge, baseline diff with significance | Conformance passes on Docker; replay evals gate PRs; live smoke runs on prompt changes |
| M3 | `mcp` code mode, `egress` proxy with credential injection; fixture mode for both bridges, side-effect checks, `eval add --from-run` | Model code calls a real MCP server and a keyed HTTP API with no secret in the guest; the same agent is evaluated hermetically against fixtures |
| M4 | `sandbox-gvisor`, `sandbox-firecracker` with snapshot warm pool | Conformance passes on both; reference suite scores match Docker within noise |
| M5 | Sub-agents, approval hooks, `decision` (local candle + hosted Jev) with classifier guards (injection, moderation) and `decisions` guest module, online scoring, alerts, kill switches and review queue, adversarial eval pack, scheduled live-full runs | Adversarial pack passes on all backends; baselines updated through the eval diff workflow |

## 13. Open questions

1. **Reference models.** Which Hub model is the M1 generative reference, and which local
   encoders back the first decision questions; ideally both picked by running the reference eval
   suite on a few candidates.
2. **Default guest image.** Python version and which packages ship by default (numpy, pandas?).
3. **Host platforms.** Confirm macOS is dev-only (Docker backend); Firecracker needs Linux + KVM.
4. **Session reuse.** One sandbox per run, or long-lived sessions shared across runs (a chat)?
5. **TLS interception in the egress proxy.** Acceptable for injected domains, or require
   services that accept a host-side signed token instead?
6. **Wire encoding.** JSON frames first, or straight to CBOR.
7. **Eval budget.** Default trials per case, and how much live-eval spend per PR is acceptable.
8. **Eval format.** Our own JSONL case format, or compatibility with an existing eval framework's
   format so public benchmarks can be imported.
9. **Judge model.** Which model judges by default, and whether it must differ from the model
   under test.

## References

- smolagents secure code execution: https://huggingface.co/docs/smolagents/main/tutorials/secure_code_execution
- Firecracker: https://github.com/firecracker-microvm/firecracker
- AWS bulletin 2026-003 (CVE-2026-1386): https://aws.amazon.com/security/security-bulletins/2026-003-AWS
- bollard: https://docs.rs/crate/bollard/0.21.1
- mistral.rs (Rust SDK, built on candle): https://docs.rs/crate/mistralrs/0.8.1
- Jev Decisions API reference (AI/ML API): https://docs.aimlapi.com/api-references/decision-models/typesafe/jev
- Jev on OpenRouter: https://openrouter.ai/docs/guides/community/jev
- gVisor: https://gvisor.dev
