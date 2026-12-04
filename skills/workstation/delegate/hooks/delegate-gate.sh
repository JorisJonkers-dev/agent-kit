#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# delegate-gate (docs/adr/0023-delegate-gate-hook.md): PreToolUse on Bash, Monitor
# and the gateway's own MCP tools. Hands the agent's payload to the Rust gate setup
# installs (the `delegate-gate` workspace tool, ~/.local/bin by default), which
# prints the deny the agent reads when the session's transcript shows no delegate
# skill, prints nothing otherwise, and exits 0. A gate that is not installed allows
# the call: the hook fails open (ADR-0023).
bin=${WORKSPACE_TOOLS_BIN_DIR:-$HOME/.local/bin}/delegate-gate
if [ -f "$bin" ] && [ -x "$bin" ]; then
  exec "$bin"
fi
exit 0
