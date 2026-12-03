# Employer repositories reach only the employer's clients

Decided 2026-12-03. Until now a repository owned by the `nedap` GitHub organisation sent nothing to any client of
the model gateway: `DENIED_OWNER` in `git_remote.rs` turned it into its own data scope, and the policy refused every
client model for it, whatever its visibility or an allowlist entry said. That kept employer code away from personal
and free providers, and it also kept it away from the two clients the employer pays for: Codex on the employer's
OpenAI account and Claude Code on the employer's Claude account. Code sent to those stays inside the employer's own
contracts, so the owner could not delegate nedap work through the gateway at all.

## Decision

- **Employer code goes only to employer-paid clients, and the code names them.** `EMPLOYER_CLIENTS` in
  `employer.rs` is `["codex", "claude"]`. No other client may ever be permitted for a nedap repository. The list is
  never derived from a cost class or a binary: `claude` and `claude-personal` are both `subsidised` and both run the
  `claude` program, and only the client name tells the employer's account from the owner's own.
- **`claude-personal` is excluded although it shares the binary.** It is Claude Code signed in to the owner's
  personal account (`~/.claude-personal`, see `claude_accounts.rs`), so nedap code must never reach it:
  not as a run, not in an escalation, and not as an advisor.
- **The opt-in is off by default.** It is the machine's own setting, `settings.employer_repositories` in
  `~/.config/agent-kit/model-gateway.json`:
  `{"nedap": {"clients": ["codex", "claude"], "code": true, "history": false}}`. Without it a nedap repository sends
  nothing, as before, so a fresh machine keeps the hard deny. The shipped `defaults.json` may not state it, so no
  release can turn it on. A client in `clients` that is not an employer client is an `invalid-config` error, never a
  setting quietly ignored. `history` is false unless the opt-in says otherwise.
- **With the opt-in on,** a client in both the employer list and the opt-in's `clients` may carry code as `code`
  says and history as `history` says. Every other client gets nothing, exactly as before, and a client on a
  public-only route stays refused. The policy line says so: `a nedap repository: only the employer's clients (codex,
  claude)`.
- **Codex still needs a grant.** Codex is `metered-employer`, and the policy does not touch the grant check: a Codex
  run from a nedap repository is refused `no-grant` without a live grant for its workflow (ADR-0008), and is held to
  the grant's cap and time. `claude` is subsidised and needs none.
- **There is no fallback to any other client.** The retry, the climb, the fall-through, the free fallback, a chain
  and an advisor all ask the same data policy. A chain's steps run on Vibe, OpenCode, Antigravity and the local route,
  none of them an employer client, so a chain address from a nedap repository has no step to try. A run that cannot
  start on an employer client ends there.

## Consequences

- The owner can delegate nedap work to `codex:<model>` and `claude:<model>` once this machine opts in, and only
  there. A profile used from a nedap repository keeps only its Codex and Claude models.
- Which account `claude` bills is a convention of this machine, not something the gateway can verify: `claude` is the
  work profile (`~/.claude`, the `Claude Code-credentials` keychain item, or the gateway's own
  `CLAUDE_CODE_OAUTH_TOKEN`), and the gateway never reads the personal profile's login for it. The opt-in is the
  owner's statement that this profile is signed in to the employer's account.
- `data_scope: "public"` still never overrules a nedap repository.
