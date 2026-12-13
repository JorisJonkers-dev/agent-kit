#!/usr/bin/env bash
# Installs mbx (mr-boxington, https://github.com/jdx/mr-boxington), the shared Rust build cache,
# with mise, puts its Cargo shim in place (`mbx setup`), and writes the environment file agent
# sessions source before running cargo.
#
#   install-mbx.sh [--check]
#
#   --check                report what would happen; change nothing.
#   AGENT_KIT_MBX_PROFILE  `many-worktrees` also applies the settings for a machine that builds
#                          many worktrees of the same repositories at once (docs/SETUP.md, "mbx").
#   AGENT_KIT_MBX_KEEP     with that profile: the checkouts whose target directories mbx keeps
#                          longest, comma-separated (`target.keep`), such as the main clone of
#                          the repository the worktrees come from.
#   MBX_AGENTS_ENV         the environment file (default ${XDG_CONFIG_HOME:-~/.config}/mbx-agents.env).
#
# The version is pinned here and installed from mise's registry (packslip, then GitHub with
# its release attestations). `mise use -g` records the pin in mise's global config.
# `mbx setup --global` writes the Cargo shim into mbx's data folder and a `[wrappers.cargo]`
# entry into mise's global config, so a plain `cargo` runs through mbx. It edits no shell file.
#
# Exit status: 0 installed, already current, or skipped (no mise); 1 a step failed; 2 bad usage.
set -eu

MBX_VERSION=2.0.1

CHECK=0
case "${1:-}" in
  --check) CHECK=1 ;;
  "") ;;
  *) echo "usage: install-mbx.sh [--check]" >&2; exit 2 ;;
esac
ENV_FILE=${MBX_AGENTS_ENV:-${XDG_CONFIG_HOME:-$HOME/.config}/mbx-agents.env}
MARKER="# Written by agent-kit (scripts/install-mbx.sh); setup rewrites it. Delete this line to keep your own."

say() { printf 'mbx: %s\n' "$*"; }

if ! command -v mise >/dev/null 2>&1; then
  say "skipped, mise is not on PATH (brew install mise, or nix-config on NixOS)"
  exit 0
fi

# Install and pin.
if mise where "mr-boxington@$MBX_VERSION" >/dev/null 2>&1; then
  say "mr-boxington $MBX_VERSION installed"
elif [ "$CHECK" = 1 ]; then
  say "would run: mise use -g mr-boxington@$MBX_VERSION"
  exit 0
else
  mise use -g "mr-boxington@$MBX_VERSION" >&2 || { say "mise use -g mr-boxington@$MBX_VERSION failed"; exit 1; }
fi
mbx_exe=$(mise which mbx --tool "mr-boxington@$MBX_VERSION" 2>/dev/null || true)
[ -n "$mbx_exe" ] && [ -x "$mbx_exe" ] || { say "mise installed mr-boxington $MBX_VERSION but has no mbx in it"; exit 1; }
"$mbx_exe" --version 2>/dev/null | grep -qx "mbx $MBX_VERSION" \
  || { say "$mbx_exe does not report mbx $MBX_VERSION"; exit 1; }

# The Cargo shim.
if env -u MISE_SHELL "$mbx_exe" setup --status >/dev/null 2>&1; then
  say "Cargo shim current"
elif [ "$CHECK" = 1 ]; then
  say "would run: mbx setup --global"
else
  env -u MISE_SHELL "$mbx_exe" setup --global </dev/null >&2 || { say "mbx setup --global failed"; exit 1; }
fi

# The settings profile for a machine with many worktrees (docs/SETUP.md, "mbx").
case "${AGENT_KIT_MBX_PROFILE:-}" in
  "") ;;
  many-worktrees)
    settings=(
      "share_workspace_root=true"
      "scheduler.tests=true"
      "scheduler.reserve_cpus=2"
      "cc_store_path_specific=false"
      "gc.max_total_size=80GiB"
      "target.evict_first=worktrees"
    )
    [ -z "${AGENT_KIT_MBX_KEEP:-}" ] || settings+=("target.keep=$AGENT_KIT_MBX_KEEP")
    for pair in "${settings[@]}"; do
      key=${pair%%=*} value=${pair#*=}
      if [ "$CHECK" = 1 ]; then
        say "would run: mbx settings set $key $value"
      else
        "$mbx_exe" settings set "$key" "$value" >/dev/null || { say "mbx settings set $key $value failed"; exit 1; }
      fi
    done
    [ "$CHECK" = 1 ] || say "applied the many-worktrees settings profile"
    ;;
  *) say "AGENT_KIT_MBX_PROFILE=${AGENT_KIT_MBX_PROFILE} is not a profile (many-worktrees)"; exit 1 ;;
esac

# The environment file agent sessions source: the shim first on PATH, one cache, and the
# smaller debug info the estate's agent builds use.
if [ "$(uname -s)" = Darwin ]; then
  shim_dir="$HOME/Library/Application Support/mbx/bin"
else
  shim_dir="${XDG_DATA_HOME:-$HOME/.local/share}/mbx/bin"
fi
content="$MARKER
# Sourced by agent sessions so every cargo runs through mbx's shim against one shared cache.
export PATH=\"$shim_dir:$(dirname "$mbx_exe"):\$PATH\"
export MBX_CACHE_DIR=\"$HOME/.cache/mbx\"
export MBX_SCHEDULER_TESTS=1
export MBX_SHARE_WORKSPACE_ROOT=1
export CARGO_PROFILE_DEV_DEBUG=line-tables-only
export CARGO_PROFILE_TEST_DEBUG=line-tables-only"
if [ -f "$ENV_FILE" ] && printf '%s\n' "$content" | cmp -s - "$ENV_FILE"; then
  say "$ENV_FILE current"
elif [ -f "$ENV_FILE" ] && ! grep -qxF "$MARKER" "$ENV_FILE"; then
  say "warning: $ENV_FILE is not agent-kit's; left as it is (move it aside to let setup write one)"
elif [ "$CHECK" = 1 ]; then
  say "would write $ENV_FILE"
else
  mkdir -p "$(dirname "$ENV_FILE")"
  printf '%s\n' "$content" > "$ENV_FILE"
  say "wrote $ENV_FILE"
fi
