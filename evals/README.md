# Evals

Agents in `rusty_agent` are defined by their evals (`docs/ARCHITECTURE.md` §8).
Each suite is a directory:

```
<suite>/
  cases/*.jsonl      # one case per line: id, task, checks, trials
  fixtures/          # pinned inputs; today, recorded model replies
```

A case:

```json
{"id": "answer-directly", "task": "What is 6 * 7?",
 "checks": [{"answer_equals": 42}, {"stopped": "final_answer"}, {"max_steps": 1}, "no_exec_errors"]}
```

Checks available in v0:

| Check | Passes when |
|---|---|
| `{"answer_equals": <json>}` | the final answer equals the value exactly |
| `{"answer_contains": "<text>"}` | the final answer is a string containing the text |
| `{"stopped": "final_answer" \| "max_steps"}` | the run stopped for that reason |
| `{"max_steps": n}` | the run took at most `n` steps |
| `"no_exec_errors"` | no execution raised |

`trials` defaults to 1 for now. Unknown fields and checks are rejected.

## Suites

- `smoke/`: the M0 suite. It runs in replay mode in `cargo test`
  (`crates/eval/tests/smoke.rs`): each case's model replies come from
  `fixtures/<id>.replies.json`, and code runs in the testkit fake guest. It
  proves the loop, protocol, case format and scorers fit together; it says
  nothing about model quality.

Live suites with real models and sandboxes arrive in M1.
