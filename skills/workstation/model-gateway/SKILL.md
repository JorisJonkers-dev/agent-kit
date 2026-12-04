---
name: model-gateway
description: Holds the model gateway's runner and its shipped defaults; it is not a workflow of its own, since the delegate skill drives it.
---

# model-gateway

This folder is what the model gateway runs on. It does nothing on its own: an
agent calls the runner, and the `delegate` skill is what
teaches an orchestrator to plan with it. The runner answers these questions:
`models`, which client models this machine can use right now; `catalog`, every canonical model the proxy serves with what serves it and what it costs; `usage`, what
each client can do now and what it has spent; `run`, one delegation to one of
them; `batch`, a whole plan of delegations in one call; `ps`, `status`, `logs`, `tail`, `cancel` and `gc`, what the runs are doing and the means to end them; `workflow`, the life of the piece of work a delegation belongs to; and
`grant`, the owner's permission to spend their employer's money on one of
them.

## Use the MCP tools first, the command line as the fallback

Setup registers the gateway's MCP server (`model-gateway mcp`, the `model-gateway` entry) for Claude Code,
Codex and the other clients it configures, so its tools are in your session: `models`, `catalog`,
`usage`, `run`, `batch`, `result`, `answer`, `cancel`, `workflow`, `worktrees_clean`, `ps`, `status`,
`logs` and `tail`. Each has an input and an output schema, and answers with structured content.
`run` and `batch` start the work detached and return the run or batch id at once; follow it with
`ps` or `status` (filter by `workflow`, `state` or `batch`), then read `result` (the final result
document, with the worktree, branch, staged files, check, brief and inner check of a writing run) and
`answer` (just the model's final text; `cancel` and `worktrees_clean` with `all` need `confirm: true`), instead of blocking in a shell or digging through
`output.json`. Use the command line below only when the tools are not listed in your session. A
delegate never has this server: the gateway strips it from every client config it prepares and
refuses a run that would carry it (`gateway-mcp-in-sandbox`, [failures.md](failures.md)).

## Choosing a worker

The `delegate` skill holds the rules; this is the short form for any agent that calls the gateway.

- Rate the task first, and pick the lowest-tier model that covers it, never a model above its tier.
- Cost class is not price: Claude, Vibe and OpenCode Go are all `subsidised`. A Claude Opus writing run
  costs tens of dollars; a GLM Flash or DeepSeek Flash run costs under one.
- The default writer is a Flash model on Vibe or OpenCode Go, with `check`, `repair` and `inner_check`.
- A strong Claude model is a short read-only plan or an `advisor`, or the writer of a frontier task, and
  then only after the owner hears the expected cost.
- Run each `check` stage once on the `base` before launching.
- Pass `"escalate": false` on a Claude run: the default climb moves Sonnet on to Opus.

The MCP server sends the same rules as its instructions when a session connects.

## What is in here

- The runner is the Rust `model-gateway` command on PATH (setup builds it with
  `scripts/install-model-gateway-rust.sh`); this folder holds only its defaults,
  pinned in `manifest.yaml`'s `model_gateway.files`.
- `defaults.json` — the shipped defaults: the clients on this machine, the
  client models each offers with their family, difficulty tier and capability
  notes, and the caps and thresholds a delegation is held to.
- `defaults.schema.json` — the JSON Schema `defaults.json` is validated
  against. The Python asset validators check the shipped file against it, so a
  broken default fails CI rather than a delegation.

The runner reads `defaults.json` from the folder it sits in, so the two always
travel together.

## Core commands (the command line, when the tools are not there)

```sh
model-gateway models [--free]                        # client models usable now, with tier and cost class
model-gateway catalog [--free]                       # every canonical model the proxy serves
model-gateway usage --json '{"days": 7}'             # what each client can do now and has spent
model-gateway run   --input run.json                 # one delegation, one result (optional "effort": a level `models` lists)
model-gateway batch --input plan.json                # a whole plan in one call
model-gateway ps | status RUN | tail | logs RUN      # what the runs are doing
model-gateway cancel RUN                             # end a run
```

Every command also takes its input inline as `--json '{...}'`; a `run` or `batch` input carries the `rating` each delegation must have (run.md, "Rating the task").

Models are named by address: `free/<model>`, `paid/<model>`, `auto/<model>`,
`<harness>:<pricing>/<model>` or a `tier-*` name. Each command's input, output
and refusal codes are in the part files below. Read the part you need, not all
of them. "Above" and "below" in a part file mean that file, or the order of
this list.

## Where each part lives

| Question | File |
| --- | --- |
| Which client models exist, their tiers, addresses, the live LiteLLM catalogue | [models.md](models.md) |
| What `catalog` and `usage` report | [catalog-and-usage.md](catalog-and-usage.md) |
| The `run` command: input, waiting for a free model, tiers, refusals | [run.md](run.md) |
| Sandboxes (`sbx`), launch per client, run results, process groups | [sandbox.md](sandbox.md) |
| The event log, `ps`, `status`, `tail`, `logs`, `cancel` | [events-and-status.md](events-and-status.md) |
| A delegation fails or cannot start; web tools in a Vibe run | [failures.md](failures.md) |
| Writing runs and worktrees | [writing-runs.md](writing-runs.md) |
| The language guides a writing run's brief carries | [guide-rust.md](guide-rust.md), [guide-typescript.md](guide-typescript.md), [guide-python.md](guide-python.md), [guide-go.md](guide-go.md), [guide-ruby.md](guide-ruby.md), [guide-kotlin.md](guide-kotlin.md) |
| `batch` and the `workflow` commands | [batch.md](batch.md) |
| Watching a batch as an orchestrator (the commands, in order) | [watching-a-batch.md](watching-a-batch.md) |
| `grant`: spending an employer's money | [grants.md](grants.md) |
| Delegation profiles, roles, harnesses, tiers | [profiles-and-tiers.md](profiles-and-tiers.md) |
| The data policy and the machine override | [policy.md](policy.md) |
