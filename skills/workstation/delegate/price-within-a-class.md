# Price within a cost class

A cost class says who pays, not how much. Claude, Vibe and OpenCode Go are all `subsidised`, and the gateway lists
most of their prices as `unknown`, so the class order above does not stop a costly pick. Rank within a class by
what a run costs, cheapest first:

1. Flash models on Vibe or OpenCode Go: GLM Flash and DeepSeek Flash.
2. The larger open models: GLM 5.3 and Mistral Large.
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
