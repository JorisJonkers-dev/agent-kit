# Critique model measurements

Which critic models find real decision gaps, measured on one frozen decisions
packet. Measured 2026-12-01.

## Setup

- **Packet:** the foundry claims-service decision summary (663 words, 26
  decisions) and its feature statement, frozen from run
  `20261201T093711Z-decisions` before the owner answered any question.
- **Critic:** role `gap-critic`, lenses `unasked-questions` and
  `failure-modes`, the prompts of the change that adds this file. Each model
  ran alone in its own run directory through `critique fan-out`, with a
  600-second limit.
- **Ground truth:** seven gaps the owner confirmed as real, from the first
  run and its follow-up:

  | Id | Gap |
  | --- | --- |
  | G1 | The 15-minute lease contradicts the 2-minute expiry |
  | G2 | Nobody decides when an Attempt is accepted |
  | G3 | A Sync retires an item under a live claim |
  | G4 | A resolved claim's GitHub assignment and label |
  | G5 | A contributor who loses access keeps claims and tokens |
  | G6 | A refused or repeated Attempt report (stale token, duplicate) |
  | G7 | A blocker key that names no item, or a retired one |

- **Grading:** each finding was read by hand and counted as real when its
  scenario reaches a case the decisions leave open and the answer would
  change what gets built. Implementation detail a builder settles alone
  (versioning, retry policy, SSE reconnection) is not counted.

## Results

| Model | Harness | Findings | Real | Ground truth found | Cost | Time |
| --- | --- | ---: | ---: | --- | ---: | ---: |
| `mistral-large-4` | OpenCode, `litellm-vibe-api` | 8 | 8 | G1 G2 G3 G4 G5 | $0.036 | 188 s |
| `glm-5.3-flash` | OpenCode, `litellm-vibe-api` | 8 | 8 | G1 G2 G3 G4 G5 | $0.019 | 158 s |
| `deepseek-v4-1-flash` run 1 | Vibe | 7 | 7 | G1 G2 G3 G5 | $0.028 | 170 s |
| `deepseek-v4-1-flash` run 2 | Vibe | 7 | 7 | G1 G3 G5 G6 | $0.019 | 227 s |
| `deepseek-v4-1-flash` run 3 | Vibe | 8 | 8 | G2 G3 G5 G6 | $0.025 | 272 s |
| `deepseek-v4.1-flash` | OpenCode, `litellm-vibe-api` | 5 | 5 | G3 G5 G6 | $0.005 | 42 s |
| `gemma-4-31b-it` | OpenCode, free | 5 | 5 | G1 G3 G5 | $0 | 388 s |
| `nemotron-3-ultra` | OpenCode, free | 10 | 4 | G1 G5 | $0 | 188 s |
| `magistral-medium` | OpenCode, `litellm-vibe-api` | 5 | 2 | G6 | $0.135 | 92 s |
| `mistral-small-latest` | Vibe | 13 | 0 | none | $0.010 | 113 s |
| `mistral-medium` | OpenCode, `litellm-vibe-api` | no answer | | | $0.111 | 98 s |
| `gpt-oss-120b` | OpenCode, free | no answer | | | $0 | 65 s |

Mistral Small gave 12 of its 13 findings without any scenario, and quoted
text the packet does not hold in the 13th; the earlier prompts gave the same
result (0 of 8). Mistral Medium stopped after announcing its JSON, without
writing it. `gpt-oss-120b` wrote its findings as a bare JSON object without
the fence, twice; the runner now reads such a reply.

Not measured, because the route refused them at the time: the free
`gemini-3.8-flash`, `deepseek-v4-pro`, `deepseek-v4.1-flash`,
`glm-5.3-flash`, `qwen3.8-max`, `gpt-5.4` and `kimi-k3.1-pro` (free limiter),
and the OpenCode Go `glm-5.3-flash`, `qwen3.8-flash` and `minimax-m3.1-flash`
(LiteLLM cooldown). `kimi-k2.7-code` is not available on the OpenCode Go key,
and the runner does not accept the `moonshot` family.

Real gaps the first run missed, each found by at least one model here: the
gateway reports Attempts but holds no fencing token; Attempts need a gateway
ledger record in phase 3 while gateway reporting arrives in phase 4; the
claim cap counts claims or items; two overlapping Syncs; the parameters of
priority ageing; fencing per item in a claim on several items; when the
default branch's gate hash is read.

## Conclusions

- With the current prompts, `deepseek-v4-1-flash`, `glm-5.3-flash` and
  `mistral-large-4` raise almost only real gaps. The difference between them
  is recall, not precision.
- One run finds three to five of the seven known gaps, and the set changes
  from run to run: G7 appeared only in the first run. Two Flash critics of
  different families together found six of the seven, and more new gaps
  than either alone. Breadth comes from more cheap critics, not one bigger
  one.
- Mistral Small is not a gap critic. Magistral Medium costs five times a
  Flash critic for weaker findings.
- The free models that answered are usable as a third critic for public
  repositories, but the free limiter refused most of them, so a run cannot
  count on one.
- A refused or limited route used to look like a 600-second timeout; it is
  now reported as `rate-limited`.

## What changed

- Every stage's shipped roster names DeepSeek Flash and GLM Flash, with Mistral Large as
  either one's fallback; no stage names Mistral Small, and `review_routes.rs` keeps it
  out of review routes and profiles.
- The gateway's `cross-critic`, `critique`, `red-team` and `refute` profiles list DeepSeek
  Flash and GLM Flash first and Mistral Large in place of Mistral Small.
- A critic rate-limited for more than a minute, or for three retries in a row, is stopped
  and reported as `rate-limited`; an OpenCode critic that ended without its findings
  block gets one turn to write it.
