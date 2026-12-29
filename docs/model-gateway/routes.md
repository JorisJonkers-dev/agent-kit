# Model routes: addresses, chains, harnesses and providers

Status: **accepted** (2026-11-30). It describes the target layout after Pi is retired and the
model gateway, not the caller, picks the harness. Implemented in the gateway: the data model, the planner (`plan`,
`models --json`) and the chain runner with its report and events (`run` by address). Pi is deleted from the gateway, critique and setup (ADR-0021). The LiteLLM keys are not yet; the `paid/` change in LiteLLM is JorisJonkers-dev/litellm#269. The owner's decisions are listed at the end.

## 1. The rules this layout follows

- **The caller names a model and a pricing, never a harness.** The gateway decides which client
  (harness) runs, through which LiteLLM group, on which account.
- **Vibe plan accounts (`vibe`, `vibe-study`) are used only by the Vibe CLI.** The gateway
  hands each plan's key to the CLI, which talks to Mistral directly: `vibe-study` first, then `vibe`.
  The LiteLLM group `vibe/<model>` holds the same keys, but Mistral bills it as API use.
- **General Mistral API keys (`vibe-api`, `vibe-study-api`) may be used by any harness.** They
  are reachable as `vibe-api/<model>`, which shares both keys (vibe-study-api first). OpenCode is
  the harness that uses them.
- **OpenCode keys (OpenCode Go, OpenCode Zen free models) are used only by OpenCode.** OpenCode is
  the default harness for everything that is not Vibe-plan work. Pi is deleted.
- **Everything but the Vibe plans stays in LiteLLM.** No key is removed. Separation is by group name, access group
  and virtual key.
- **Fallthrough is dynamic and always reported.** When a step cannot serve, the gateway moves to
  the next step and records which steps it tried, which one served and why each other one did not.
- Unchanged: free models only for public repositories and public data; OpenRouter only for `:free`
  ids; Claude only on its own subscription, never on a LiteLLM workstation key; no Codex; one
  spend cap per account, however many groups the account appears in.

## 2. Invocation

```
model-gateway run --json '{"workflow": "w", "model": "paid/deepseek-flash", "mode": "write",
                           "effort": "high", "repo": "/path", "prompt": "..."}'
```

| Field | Meaning |
|---|---|
| `model` | An address: `<pricing>/<model>` or a tier name (section 6). |
| `mode` | `read-only` or `write`. Steps that cannot serve the mode are skipped. |
| `effort` | One of the levels `models --json` lists for that address. Steps whose known levels do not include it are skipped; steps with unknown levels are planned, marked `effort_unverified`. |
| `repo` | Decides the data scope. A private repo skips every free step. |

Address grammar:

```
address  := pricing "/" model        # paid/deepseek-flash, free/glm-flash, auto/deepseek-flash
          | tier                     # tier-review, tier-free, ... (section 6)
          | harness ":" pricing "/" model   # optional filter, see below
pricing  := free | paid | auto | local
model    := family alias (deepseek-flash, glm-flash, mistral-large, ...) | exact id (deepseek-v4.1-flash)
```

- `opencode:paid/<m>` and `vibe:paid/<m>` are **filters**, not launcher choices. The chain is walked
  in the same order, but only that client's steps take part. They exist for tests and overrides.
- Pi is deleted: a `pi` harness prefix, a Pi client and `--harness pi` no longer exist and are refused as unknown harnesses.
- `claude` and `hermes` are not chain members. They are used only when the caller names
  them explicitly with `client` and `model`, as today (section 7). `agy` is a chain step only for
  `gemini-*` models and cannot be pinned with a harness prefix.

Dry run, with no model call:

```
model-gateway plan --json '{"model": "paid/deepseek-flash", "mode": "write", "repo": "/path"}'
```

It prints the chain with each step marked `planned` or `skipped (reason)`.

## 3. Steps: harness, provider and account

A **step** is one way to run a model: a client, the route it uses, and the accounts behind it.
Every chain in this document is built from these steps.

| Step | Harness | Provider inside the harness | LiteLLM group (virtual key) | Accounts behind it, in order | Upstream | Cost class | Data |
|---|---|---|---|---|---|---|---|
| `vibe-study` | Vibe CLI | `mistral` (direct, `MISTRAL_STUDY_API_KEY`) | none | vibe-study | Mistral (Study Vibe plan) | subsidised | any repo policy allows |
| `vibe-plan` | Vibe CLI | `mistral` (direct, `MISTRAL_PERSONAL_API_KEY`) | none | vibe | Mistral (personal Vibe plan) | subsidised | any repo policy allows |
| `vibe-proxy` (in no chain) | Vibe CLI | Vibe home `vibe-litellm` (proxy) | `vibe/<m>` (`LITELLM_VIBE_CLI_KEY`) | vibe-study, then vibe | Mistral, billed as API use | metered-personal | any repo policy allows |
| `go` | OpenCode | `litellm-opencode-go` | `opencode-go/<m>` (`LITELLM_OPENCODE_KEY`) | opencode-go | OpenCode Go | subsidised | any repo policy allows |
| `vibe-api` | OpenCode | `litellm-vibe-api` | `vibe-api/<m>` (`LITELLM_OPENCODE_KEY`) | vibe-study-api, then vibe-api | Mistral API | metered-personal | any repo policy allows |
| `free-proxy` | OpenCode | `litellm-free` | `free/<m>` (`LITELLM_FREE_KEY`) | every free account that serves `<m>` (about 30 providers: Groq, Cloudflare, Z.ai, Google AI Studio, Kilo, OVH, NVIDIA, OpenRouter `:free`, Poe, Inferbase, ...) | those providers | free | public only |
| `free-zen` | OpenCode | `opencode` (Zen, direct) | none | OpenCode Zen free | OpenCode Zen | free | public only |
| `free-router` | OpenCode | `litellm-free` | `free-router/openrouter` (`LITELLM_FREE_KEY`) | OpenRouter `openrouter/free` | OpenRouter | free | public only |
| `agy` | Antigravity | its own Google sign-in | none | Google | Google | subsidised | inline content only |
| `local` | OpenCode | `litellm-local` | `local/<m>` (`LITELLM_LOCAL_KEY`) | local models | this machine | free | any |

Notes:
- Inside one LiteLLM group, the account order is LiteLLM's own `order`. A spent or rate-limited
  account cools down, and the next account in that group serves within the same request. So
  `vibe-api/<m>` already falls from vibe-study-api to vibe-api before the gateway sees a failure.
- A Vibe plan is spent only straight at Mistral. Mistral bills a Vibe key that any other program
  sends, the proxy included, as API use: on 2026-12-29 the same accounts answered in the Vibe CLI and
  were refused through the proxy with 402 `billing_api_budget_exhausted`. So the plans are two steps,
  one per account, and the gateway falls from Study to personal itself. It reads the step's key from
  the secret store, hands it to Vibe for that run only, and declares the model to Vibe. A plan without
  a key is skipped as `not-signed-in`, a used-up one as `rate-limited`.
- Caps per account (enforced once per account in LiteLLM `account_budget.py`): vibe-study 127/month,
  vibe 255/month, vibe-study-api 12.70/month, vibe-api 25.50/month, opencode-go 40 USD per 30 days.
- `go` reaches Go through the proxy, not directly. The proxy counts the spend, and the sandbox needs
  no extra egress host. A direct sign-in remains a break-glass option only.

## 4. Chains per pricing

```
free/<m> : free-proxy → free-zen
paid/<m> : vibe-study → vibe-plan → go → vibe-api          (agy first for gemini-*, inline only)
auto/<m> : free-proxy → free-zen → vibe-study → vibe-plan → go → vibe-api      (public data only)
local/<m>: local
```

A step appears in a model's chain only when that step can serve the model. The gateway reads this
from the catalogue (`runs_on` per model). Steps that cannot serve the model are reported as
`not-served`; they are not errors.

## 5. Chains per model family

What `models --json` will report: one entry per canonical model. Each entry lists its family
aliases, the addresses it accepts (`free/`, `paid/`, `auto/`), the resolved chain for each
address, and the effort levels each step accepts.

| Address | Chain (harness / group) | Notes |
|---|---|---|
| `paid/deepseek-flash` (deepseek-v4.1-flash) | Vibe CLI on the Study plan, then on the personal plan → OpenCode `opencode-go/deepseek-v4.1-flash` → OpenCode `vibe-api/deepseek-v4.1-flash` | All four steps serve it. |
| `paid/glm-flash` (glm-5.3-flash) | Vibe CLI on both plans → OpenCode `opencode-go/` → OpenCode `vibe-api/` | All four steps serve it. |
| `paid/glm` (glm-5.3) | Vibe CLI on both plans → OpenCode `vibe-api/glm-5.3` | `go` is `not-served`. Exact name only (opt-in), never through an alias. |
| `paid/mistral-large`, `paid/mistral-flash`, `paid/mistral-medium`, `paid/mistral-small`, `paid/codestral`, `paid/ministral-*`, `paid/magistral-*`, `paid/mistral-vibe-cli-*` | Vibe CLI on both plans → OpenCode `vibe-api/<m>` | Go does not serve Mistral models. |
| `paid/kimi-k2.7-code`, `paid/qwen3.8-flash`, `paid/minimax-m3.1-flash`, `paid/mimo-v2.6-flash`, `paid/mimo-v2.6-pro`, `paid/gpt-6-luna`, `paid/hy3`, `paid/hy4-preview`, `paid/longcat-2.5`, `paid/muse-spark-*`, `paid/step-5-preview`, `paid/gemini-decision-1`, `paid/jev-1.14.0` | OpenCode `opencode-go/<m>` | Go only. A one-step chain: a Go outage fails with a report, never a silent model change. |
| `paid/gemini-flash`, `paid/gemini-pro` | Antigravity (inline only) | With a `repo`, the step is skipped as `inline-only`, and the run is refused. |
| `free/<m>` (glm-5.3-flash, deepseek-v4.1-flash, glm-4.7-flash, gpt-oss-120b, gemma-4-31b-it, nemotron-*, qwen3.8-27b, mistral-small, gemini-*-flash, hy4-flash, mimo-v2.6-flash, beam-*, ...) | OpenCode `free/<m>` → OpenCode Zen `<m>-free` where Zen lists it | Public data only. Never falls to a paid step. |
| `auto/<m>` | The `free/<m>` chain, then the `paid/<m>` chain | A model with no free copy starts at the paid half; a model with no paid copy ends after the free half. Public data only. |
| `local/<m>` | OpenCode `local/<m>` | Explicit only, never part of `auto/`. |
| Mistral non-chat (embeddings, OCR, moderation, transcription) | Not gateway runs. Direct callers use `vibe-api/<m>`. | Not in `paid/`. |
| `claude-*` | Claude Code only, on its subscription (section 7) | Never a chain step. |

### Example report

`paid/deepseek-flash`, run in write mode, where the Vibe plans are spent:

```json
"chain": {
  "address": "paid/deepseek-flash", "model": "deepseek-v4.1-flash", "mode": "write", "effort": "high",
  "steps": [
    {"step": "vibe-study", "client": "vibe", "route": "direct:mistral/deepseek-v4-1-flash-1017",
     "state": "failed", "reason": "rate-limited"},
    {"step": "vibe-plan", "client": "vibe", "route": "direct:mistral/deepseek-v4-1-flash-1017",
     "state": "failed", "reason": "rate-limited"},
    {"step": "go", "client": "opencode", "route": "proxy:opencode-go/deepseek-v4.1-flash",
     "account": "opencode-go", "state": "served", "effort_passed": "high"},
    {"step": "vibe-api", "client": "opencode", "state": "not-reached"}
  ],
  "served": {"step": "go", "client": "opencode", "account": "opencode-go", "cost_class": "subsidised"},
  "fell_through": true
}
```

One-line summary: `paid/deepseek-flash: vibe-study (rate-limited) → vibe-plan (rate-limited) → go served`.

Step states: `served`, `failed`, `skipped`, `not-reached`. Skip reasons:

| Reason | When |
|---|---|
| `not-served` | The step cannot serve this model. |
| `mode` | The step's client cannot run this mode (for example, no read-only confinement). |
| `inline-only` | The run has a `repo` and the step is `agy`. |
| `data-scope` | A free step with a private repo, or a step the repository policy refuses. |
| `effort` | The step's levels are known and the requested effort is not among them. A step whose levels are unknown is planned and the effort is passed through, marked `effort_unverified`. |
| `cap` | The account's cap or allowance is reached (checked before launching). A metered step whose accounts all declare a cap, as `vibe-api` does, needs no price estimate: the caps bound it, and it is skipped only once the ledger shows them reached. |
| `unavailable` | The step failed recently with an auth or model-unavailable error. |
| `not-signed-in` | The CLI is signed out (checked without a model call). |

Run events: `chain` (the plan, first), `step.start`, `step.skip`, `step.fail`, `retry`,
`fallback` (from, to, reason) and `step.served`.

## 6. Tiers (gateway chains instead of LiteLLM groups)

The LiteLLM `tier-*` groups, the `vibe-tier/*` and `opencode-go-tier/*` copies, and the tier keys
are removed. A tier becomes a gateway chain that may change model along the way. A tier is the only
place where a fallthrough changes the model.

| Tier | Chain |
|---|---|
| `tier-vibe` | Vibe CLI deepseek-flash, glm-flash, mistral-small on the Study plan, then on the personal plan → OpenCode `opencode-go/` then `vibe-api/` for deepseek-flash, glm-flash |
| `tier-go-cheap` | OpenCode `opencode-go/` deepseek-flash, glm-flash, mimo-v2.6-flash → OpenCode `vibe-api/` deepseek-flash, glm-flash |
| `tier-strong-open` | Vibe CLI glm-5.3 on the Study plan, then on the personal plan → OpenCode `opencode-go/` gpt-6-luna (kimi-k3.1-pro and qwen4-max are not deployed today, so they are skipped as `not-served`) → `tier-vibe` |
| `tier-review` | OpenCode `free/` nemotron-3-ultra-550b-a55b, gemma-4-31b-it, glm-4.7-flash, gpt-oss-120b (public only) → Vibe CLI flash models on the Study plan, then on the personal plan → OpenCode `opencode-go/` qwen3.8-flash, minimax-m3.1-flash |
| `tier-free` | OpenCode `free/` hy4-flash, longcat-2.5, beam-1.0-501b-a23b, glm-4.7-flash, qwen3.8-27b → OpenCode `free-router/openrouter` |

## 7. The other harnesses

| Harness | Role | Reaches |
|---|---|---|
| OpenCode | Default for everything except the Vibe plans | `opencode-go/`, `vibe-api/`, `free/`, `free-router/`, `local/` through the proxy; Zen free directly |
| Vibe CLI | The `vibe-study` and `vibe-plan` steps | Mistral directly, on each plan's own key |
| Claude Code | Explicit only (`client: claude`), on its own subscription | Anthropic directly. Never a LiteLLM workstation key; the proxy's `anthropic` group stays owner-only. |
| Antigravity (`agy`) | First step of `paid/gemini-*`, inline content only | Google directly, no proxy key |
| Hermes | Explicit only | `vibe-api/`, `free/`, `local/` with its own key. Never plan or Go accounts. |
| Pi | Deleted | — |
| Codex | Banned, removed from the client list | — |

## 8. LiteLLM groups and keys

| Group | Deployments (order) | Access group | Who holds a key for it |
|---|---|---|---|
| `vibe/<m>` | vibe-study 1, vibe 2, billed as API use | `vibe-cli` | `LITELLM_VIBE_CLI_KEY` (the Vibe home `vibe-litellm`; no gateway chain) |
| `vibe-api/<m>` | vibe-study-api 1, vibe-api 2 | `vibe-api` | `LITELLM_OPENCODE_KEY` (OpenCode), Hermes key |
| `opencode-go/<m>` | opencode-go 1 | `opencode-go` | `LITELLM_OPENCODE_KEY` |
| `paid/<m>` | opencode-go 1 (where it serves the model), vibe-study-api 2, vibe-api 3. **Never a plan account** (litellm#269) | `paid` | Non-gateway callers and `auto/` only. The gateway composes `go` and `vibe-api` itself, so it can report each step. |
| `free/<m>` | all free copies | `free` | `LITELLM_FREE_KEY` (public only) |
| `auto/<m>` | free copies, then `paid/<m>` | `public-repo` | `LITELLM_AUTO_KEY` (public only) |
| `local/*` | local | `local` | `LITELLM_LOCAL_KEY`, `LITELLM_OPENCODE_KEY` |
| `claude-*` | anthropic | `anthropic` | owner only |

Removed: bare canonical groups (they let any key reach plan accounts under a neutral name),
`vibe-study/*` and `vibe-study-api/*` (callers use the shared groups), all `tier-*` groups and
copies, and the old per-route keys (vibe, vibe-study, opencode-go, paid, tier-vibe, tier-go-cheap,
tier-review). New keys get new env names, because a key minted earlier keeps its old groups.

A key in a readable secret store cannot stop another process from using it. Key scoping prevents
mistakes, and an audit callback with an alert (`vibe/*` called by anything but the Vibe CLI key)
detects misuse.

## 9. Order of work

1. LiteLLM: add `vibe/` and `vibe-api/` groups (additive). Keep plan accounts out of `paid/` (#269, done).
2. agent-kit: ADR and CONTEXT.md terms (pricing, chain, step, bound account).
3. agent-kit: data model (`accounts`, `steps`, `runs_on`, `chains`) and `models --json` / `plan` output, with no behaviour change.
4. agent-kit: effort levels per step (#1025), in parallel.
5. agent-kit: chain planner, bound-account filter, chain runner, report and events (closes #944, absorbs #896).
6. agent-kit: profiles and tiers become chains; critique triage and cold read use addresses (#881, on OpenCode); OpenCode critic kind replaces the Pi critic.
7. agent-kit: Gold Band nodes move from Pi to `vibe` or `opencode`.
8. LiteLLM: new keys, audit callback, then remove bare groups, old wildcards and tier groups.
9. agent-kit: delete Pi, its setup and code in one release; setup removes it from converged machines.
10. Docs and harness matrix.

## 10. Decisions (owner, 2026-11-30)

1. **`vibe-api` runs inside `paid/` without a price limit.** It is the last paid step, and its caps (12.70 and 25.50 per month) bound it.
2. **Go-hosted `-free` ids** (hy4-flash, longcat-2.5, beam) are served only through `free-zen` in OpenCode and dropped from LiteLLM `free/`, because they spend the Go allowance.
3. **Bare canonical names** become aliases of `paid/<m>` for one release, then are deleted.
4. **Hermes** stays, explicit only, on `vibe-api/`, `free/` and `local/`.
5. **Critique defaults (#881)**: triage and cold read use `paid/qwen3.8-flash` (Go only) for private repos and `auto/deepseek-flash` for public ones.
6. **Zen-only models** (flint, iceman, seaglass, tidepool) are addressable as `free/<name>`, with `free-zen` as their only step.
7. **Caps**: `routing.json accounts` is authoritative (Go 40 USD per 30 days, vibe 255, vibe-study 127, vibe-api 25.50, vibe-study-api 12.70 per month). Key budgets are alerts only.
