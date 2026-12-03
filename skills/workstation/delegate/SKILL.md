---
name: delegate
description: Use when planning work to hand to other model clients through the model gateway, with minimal Claude tokens. Rate each task's difficulty, split it, pick the cheapest model that covers it, send one batch and verify what comes back.
disable-model-invocation: true
---

# delegate

You are the **orchestrator**. This skill is how you plan work that other model
clients carry out through the model gateway: Vibe, Antigravity, OpenCode, Hermes, Claude Code and, with the owner's
grant, Codex. Cheap,
already-paid-for clients do the work; you spend few tokens planning and checking it.

**Docker Sandboxes (`sbx`) are required.** Every worker runs in its own sandbox, with no fallback
(ADR-0019). A machine without a working `sbx` refuses each launch with `sandbox-unavailable` before anything
is made; the fix is `brew trust docker/tap && brew install docker/tap/sbx`, then `sbx login`. Do not work
around the refusal with another backend: `AGENT_KIT_SANDBOX` stays unset, and `confine` is retired.
Antigravity is refused (`sandbox-unsupported`) because no sandbox can hold its sign-in; pick another client.

The gateway's commands, fields and error codes live in
[`../model-gateway/SKILL.md`](../model-gateway/SKILL.md). This skill does not
repeat them; read that file for anything not shown here.

## Plan first: `models` and `usage`

A campaign, as [`interview-and-grill.md`](interview-and-grill.md) defines it (one definition, there), starts
with the owner interview and ends its planning with the plan grill, both in that file; any other plan skips them.

The first step of every plan is to read what is available today. Do this before
rating anything.

```sh
model-gateway models --json '{"repo": "<repo root>"}'
model-gateway usage --json '{}'
```

- `models` lists the client models this repository may reach, each with its
  cost class, difficulty tier and capability notes. Pass `repo` so the data
  policy applies.
- `usage` shows each client's availability and plan limits. Read its
  `warnings`. When a client is at 80% of a plan window, move its work to
  another client in the same or a cheaper cost class, or keep it.
- A model with `"tier": null` is never picked: nobody has judged what it
  handles well.
- Each model's `effort` says which reasoning levels it is known to accept, which are
  `settable_now` and whether it `can_set_now` (or `unknown`, or `unsupported`). Ask for an
  effort only with a level listed in `settable_now`; the rules are in [after-choosing-the-model.md](after-choosing-the-model.md).
- `models` also lists the delegation `profiles`, each with the models it leaves
  for this repository (cheapest first) or the reason it leaves none. A profile
  owns the allowed models and the tool scope; name one as `profile` on the run
  and plan from its models. A `narrow` refusal names its reason.
- The delegation roles are profiles: `research`, `implement`, `critique`,
  `red-team`, `refute` and `triage`. Name the role and the harness, and the
  gateway picks the cheapest model the role leaves on that harness:
  `model-gateway run --profile red-team --harness opencode --json '{"workflow": "...", "mode": "read-only", "prompt": "...", "repo": "<repo root>", "narrow": {"writer_family": "<the writer's family>"}}'`.
  OpenCode is the default harness; `--harness` takes `claude`, `codex`, `agy`, `vibe`,
  `hermes` or `opencode`.
  A role with `exclude_writer_family` (`critique`, `red-team`, `refute`) needs
  `narrow.writer_family`. `red-team` is adversarial and read-only: it reports
  evidence of what breaks, not fixes. Every role is deny-all on tools, capped per
  run, and cut by the data policy: a repository GitHub does not say is public
  never reaches a free model, which `research` and `triage` list for public-data
  work only.

## Choose by tier

A LiteLLM tier is the unit you plan with: you name the tier and LiteLLM walks its chain, so you never pick the
model. Read the tier names and chains in `registry/litellm-tiers.json`; the gateway runs one with
`model-gateway run --tier <tier> --json '{...}'` (a tier is not combined with `client`, `model`, `profile` or
`harness`; an unknown tier is `unknown-tier`; `batch` takes `client` and `model`, so a tier delegation is a
`run`).

| Work | Tier |
|---|---|
| Public reading and trivial summaries; research first | `tier-free` |
| Routine implementation with tests, and `/tdd` | `tier-go-cheap` |
| Research when the free tier cannot answer | `tier-vibe` |
| Review, critique and `/code-review` | `tier-review` |
| Open-weight work above `tier-go-cheap`; an escalation | `tier-strong-open` (refused with `tier-key-missing` until a key is provisioned) |

When a review names its models instead of a tier (a critique stage, the `cross-critic` profile), take DeepSeek
Flash and GLM Flash, and Mistral Large when the writer's family is one of those two; never Mistral Small, which
measured as no use to a critic. The critique README's "Choosing critics" says why.

Move up one tier only with a reason you can write down, and never to a costlier ceiling than the task needs. The
free tiers are public-data only: the data policy keeps a repository's code off them, so a private task goes to
`tier-vibe` or `tier-go-cheap`. The run writes its routing record on its ledger line (`$XDG_STATE_HOME/agent-kit/model-gateway/ledger.jsonl`, else `~/.local/state/agent-kit/model-gateway/ledger.jsonl`; the line whose `run_id` is the run's): `tier`, `harness`, `served_model`, `attempted_fallbacks`, `fallback_fired`, `cost_usd` and `routing_capture`. Read that line instead of guessing, and say in your report which tier ran, which model served it and whether a fallback fired. A `null` field is reported as unknown, with the `routing_capture` that explains it.
Claude Code stays the interactive author and the orchestrator that rules on findings. Never send Claude traffic through LiteLLM: a tier run takes no `client`, `model`, `profile` or `harness`, so it cannot name a Claude model.

## Choose the model

For each task, pick the cheapest cost class whose model covers its tier, in this
order: free, then subsidised, then metered-personal, then metered-employer. A request for
free models only sets `free_only: true`, which refuses anything that is not `free` rather than
falling back.

- A model covers a tier when its own tier is at least the task's.
- Prefer OpenCode. Within a class, take an OpenCode model over any other client
  whose model covers the tier: OpenCode runs in a Docker Sandbox with only its working directory, on a
  LiteLLM route's own budget. Take another client only when no OpenCode model covers
  the tier or the family the task needs. `free/<model>` (OpenCode on `litellm-free`) is the route the data
  policy never lists for a repository GitHub does not say is public: use it only for public-data work,
  a task with no private `repo` and nothing private in the prompt. It runs free models only, each named `free/<model>` (the proxy
  tries every free copy, never a paid one): the first choice for such a task, and the
  gateway refuses a billed model on it.
- `auto/<model>` (or a family alias `auto/glm-flash`) tries every free copy, then `paid/<model>`:
  public data only, when an answer is needed after the free copies are gone and paid spend is fine.
- Within one class, choose by the models' capability notes, excluding any `opencode/...` model (only `litellm-opencode-go/...`) and any free model that is not
  `litellm-free`'s `free/<model>`, except OpenCode's `opencode/<id>-free` models (public data
  only; prefer `opencode:free/deepseek-v4.1-flash` and `opencode:free/hy4-flash`, which
  keep nothing and train on nothing), and never a model with `tier: null`.
- metered-employer (Codex) is not a routine last rung. It is eligible only when a live
  grant already covers the workflow, obtained by asking the owner first.
  Otherwise skip that rung and follow "When nothing covers a tier".
- Move work to another client only within the same or a cheaper cost class, never
  up a cost class because a client is busy, slow or near its limit. There is no
  acceptable reason to move up a cost class: the gateway will not do it and
  neither will you.

## Price within a cost class

A cost class says who pays, not how much. Claude, Vibe and OpenCode Go are all `subsidised`, and the gateway lists
most of their prices as `unknown`, so the class order above does not stop a costly pick. Rank within a class by
what a run costs, cheapest first:

1. Flash models on Vibe or OpenCode Go: `zai-glm-5-3-flash`, `deepseek-v4-1-flash-1017`, `litellm-opencode-go/...` Flash.
2. The larger open models: `glm-5-3`, `mistral-large-*`.
3. Claude Haiku, then Sonnet.
4. Claude Opus.

Measured on 2026-12-03: a GLM Flash writing run cost $0.81 to $1.01, and a read-only Opus plan cost $1.65.
One Opus writing run, at high effort, cost $11 per round and $22.82 in all, and failed. That task was a
well-briefed change to a public repository, and a Flash worker could have done it for under a dollar.

- Pick the lowest-tier model that covers the task, never one above the task's tier. A routine task goes to a
  routine model even when a frontier model is free to pick.
- The default writer is a Flash model, with a `check`, `repair` rounds and an `inner_check`. Add an `advisor`
  when it may loop.
- A strong Claude model enters as a short call: a read-only plan before the first attempt, or the advisor
  after a failed check. It writes only a frontier task, and only after you tell the owner the expected cost.
- Who owns the repository does not raise the tier. A public or personal repository needs no strong model
  for that reason, and a nedap repository is limited to the clients `policy.md` allows, still the cheapest
  that covers the task.
- `escalate` defaults to `true`, and its climb stays in the cost class, so a failed Claude Sonnet run moves on
  to Claude Opus by itself (seen on 2026-12-03: a Sonnet plan that could not launch was retried on Opus).
  Pass `"escalate": false` on any Claude run, or an escalation ladder with `stop_at`, unless Opus is meant.
- Before you launch a writing run, run each `check` stage once on the `base`. A stage that already fails
  there (for example `cargo fmt --check` on a crate that is not formatted) burns every repair round.

## Read next

The rest of this skill is split into part files in this folder. Open the one you need; the rules in them are part of this skill.

- [`rating-and-splitting.md`](rating-and-splitting.md): Rate each task; Splitting tasks
- [`interview-and-grill.md`](interview-and-grill.md): Interview the owner first; Grill the plan
- [`after-choosing-the-model.md`](after-choosing-the-model.md): When nothing covers a tier; Send one batch; Verify results; Claude subagents and the Workflow tool; Money rules
