# A delegation needs the delegate skill, and a hook says so

Agents delegated work to the model gateway without loading the `delegate` skill.
The gateway accepts a `run` or a `batch`, so the call succeeded, and it went out
wrong: no difficulty rating, so a frontier model wrote a one-line test; no
cheapest-model rule, so a paid model did work a free one covers; and no owner
interview or plan grill before a campaign. The skill is where those rules live,
and nothing made the agent read it. A rule in the agent's instructions is
advisory; a hook that runs before the tool call is not. ADR-0002 allows exactly
three hooks and says any other hook needs its own ADR. This is that ADR, for one
hook: `delegate-gate`.

## The hook

| Name | Event | Matcher | Runs before | Why it exists |
| :- | :- | :- | :- | :- |
| `delegate-gate` | `PreToolUse` | `Bash\|Monitor\|mcp__model-gateway__run\|mcp__model-gateway__batch` in Claude Code, `Bash\|mcp__model_gateway__run\|mcp__model_gateway__batch` in Codex | a gateway delegation: an MCP `run` or `batch` call, or a `Bash`, `Monitor` or Codex `shell` command running `model-gateway run\|batch` | Denies the delegation unless the session's transcript shows the `delegate` skill was loaded, and names the skill and the step it was skipped for. |

It lives in the `delegate` first-party skill, beside the rules it enforces. That
skill's `hooks/delegate-gate.sh` is a shim around the Rust `delegate-gate` crate
(`scripts/crates/delegate-gate`), which setup builds and installs with the kit's
other command-line tools (`registry/estate-tooling.yaml`, `workspace_tools:`).
The gate reads the hook payload (`tool_name`, `tool_input`, `transcript_path`
and, for a subagent, `agent_id`) and the session's transcript, and nothing else.

## What counts as evidence

One of four shapes, in the session's own transcript or a subagent's: a `Skill`
call the harness answered without an error, the human's typed `/delegate`, the
`invoked_skills` attachment the harness writes when it reloads the skill after a
compaction, or Codex's `<skill>` mention. Anything else is no evidence. A
transcript that is still being written is read again twice, 200 ms apart, before
the gate decides.

## Rules it follows

It follows every rule of ADR-0002:

- **Only in an opted-in repository.** Like the critique hooks, it is merged by
  name into Claude Code's `settings.json` and Codex's `hooks.json` and removed
  by `--uninstall`.
- **No model and no network.** It reads the command in the payload and the
  transcript on disk.
- **Well under one second.** Every other tool call returns at once, and its
  transcript is never opened; a delegation costs the two retries at most, inside
  the same 5-second `timeout` the critique hooks are registered with.
- **Fail open on its own errors.** A tool call that is not a delegation, an
  unparsable payload that names no delegation, and a `delegate-gate` binary that
  is not installed (the shim prints nothing and exits 0) all allow the call.
- **Fail closed only on an explicit decision.** It denies by printing the JSON
  `deny` and exiting 0. It denies too when the transcript cannot be read at all:
  that is not evidence the skill was loaded, and the owner's rule is that a
  delegation never goes out without it.
- **Every Claude profile.** The merge runs in the primary profile and in each
  secondary one that exists, so the personal account's delegations are gated
  too, not only the work profile's.

## Consequences

- `manifest.yaml` declares `delegate-gate` with this ADR, its `matcher` and
  `skill: delegate`. `scripts/validate_manifest.py` accepts this name with this
  ADR, and the critique names with ADR-0002.
- The `delegate` skill keeps `disable-model-invocation: true`: only the owner
  starts delegation, by typing /delegate (`$delegate` in Codex). The gate then
  sees the skill's text in the transcript and lets the session delegate; in
  every other session it refuses.
- The deny says only that delegation is not allowed and that the owner starts
  it with /delegate. It names no way to load the skill or reach the gateway,
  so a refused agent is not taught to start delegating on its own; it carries
  on without the gateway or tells the owner. No approval step outside the chat
  exists: the owner starting /delegate is the approval.
- The gateway's own `rating-required` check stays as the second layer, for every
  client without hooks: OpenCode, Vibe, Hermes and Antigravity reach the gateway
  with no gate in front of them, and the rating is the only rule that still
  binds them. A client that carries the gate gets both.
- Codex runs the gate only once the owner trusts it in `/hooks`, as with the
  critique hooks.
