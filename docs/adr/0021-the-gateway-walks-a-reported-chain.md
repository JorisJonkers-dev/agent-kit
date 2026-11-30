# Callers name a pricing and a model; the gateway walks a reported chain

Decided 2026-11-30 (spec #934, issues #896 and #944). The full layout, with the owner's decisions, is
[docs/model-gateway/routes.md](../model-gateway/routes.md). ADR-0018 gave callers `free/`, `paid/` and `auto/`
addresses and let `<harness>:<pricing>/<model>` pick the harness, and the harness was mostly Pi. Pi is retired, and the
proxy can no longer be the only place that decides where a run goes: a Vibe plan account may be spent only by the Vibe
CLI, an OpenCode Go account only by OpenCode, and one proxy group that mixes them cannot say which account served a run,
or let the gateway stop a client from spending an account that is not its own.

## Decision

- **The caller names a pricing and a model, never a harness.** An address is `<pricing>/<model>` (`paid/deepseek-flash`)
  or a tier name. The gateway decides which client runs, through which proxy group, on which account.
- **The gateway walks a chain of steps and reports it.** A step is one way to run a model: a client, the route it
  uses and the accounts behind it. A pricing has a template of steps, and a model's chain is that template cut down to
  the steps that serve the model. When a step cannot serve or fails, the gateway moves to the next one. It records every
  step, which one served, and why each other one did not, as `chain` in the result and as run events. It never changes the
  model between steps of one address.
- **Accounts are bound.** The two Vibe plan accounts are used only by the Vibe CLI, through the proxy group `vibe/<model>`.
  OpenCode Go and OpenCode Zen free are used only by OpenCode. The general Mistral API keys (`vibe-api`) may be used by any
  harness, and OpenCode is the one that does. The split is made by group name and key in the proxy and by the gateway's own
  table of accounts; no key is removed.
- **Tiers become gateway chains.** A tier is the one chain that may change model along the way. The proxy's `tier-*` groups
  and keys are removed.
- **Pi is deleted in one release,** with its setup and code. Setup removes it from converged machines.
- **The data model shipped first, the runner second.** `defaults.json` states the accounts, steps, chain templates, tiers and per-model
  `runs_on`; `models --json` shows the chain per address and `plan` prints it without a model call. `run` walks the chain of an
  address (`chain_run`), reports it as `chain` and as events, and keeps a bound account bound: a swap or climb never moves a Vibe
  plan model off Vibe or a Go model off OpenCode. A run that names a client and a model behaves as before, free fallback included.

## What this supersedes

- **ADR-0018, "A pinned harness is never swapped," and its fourth address form.** `<harness>:<pricing>/<model>` stays, but as a
  filter: the same chain is walked in the same order with only that client's steps taking part. It is no longer a launcher
  choice, `pi` is no longer a harness it can name, and a run may still fall through among that client's own steps. The
  `client_pinned` flag keeps its meaning: one step, no walk.
- **ADR-0018, "`paid/<model>`, the paid routes in a fixed order," and "a spent paid budget is skipped."** The order and the skip
  now belong to the gateway's chain and its caps, not to one proxy group. The proxy's `paid/` group stays for callers that are
  not the gateway, and never holds a plan account.
- **ADR-0007, "never into a costlier class" for an address.** Inside `paid/<model>` the chain ends with `vibe-api`, which is
  metered-personal; its monthly caps and the metered-personal caps bound it, and it needs no price limit (owner decision, routes.md
  section 10). `free/` never falls to a paid step, and `auto/` and `free/` refuse a private repository as before.
- **ADR-0018's other decisions stand:** a free account that starts charging is blocked, an exhausted chain fails at once, `auto/` is
  refused outside public repositories, stalls and retention are unchanged.

## Considered options

- **Keep choosing the route in the proxy (`paid/` and `tier-*` groups).** Rejected: one request cannot be checked per account, a
  plan account sits behind a neutral name any key can reach, and the report cannot say which step served.
- **Let the caller name the harness.** Rejected: the caller would need to know which account each harness may spend, and Pi's removal
  would break every stored caller. The filter form remains for tests and overrides.
- **Fall through to a different model when a chain runs out.** Rejected for addresses: it hides a model change. Only a tier does it.
