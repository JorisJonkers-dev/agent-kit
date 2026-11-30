#!/usr/bin/env bash
# Installs the Rust critique runner (the release's prebuilt one when the source matches a
# release, scripts/prebuilt-tools.sh, else a build of this kit's cargo workspace)
# where the critique skill's launcher (skills/workstation/critique/critique) looks
# for it (~/.local/share/agent-kit/critique/critique). There is no other runner: until it is installed the launcher says so and
# exits 127. A build that fails leaves the installed binary as it was.
#
# The same build makes agent-launcher, which the runner starts every confined critic
# through (`agent-launcher confine`, docs/RUST.md); it is installed on PATH as
# ~/.local/bin/agent-launcher. Without it a confined critic is unavailable, never
# started unconfined.
#
#   --check                    report what would happen; build nothing.
#   KIT_ROOT                   the kit (default: this script's parent).
#
# Exit status: 0 installed, already current, or skipped (no cargo, no workspace); 1 the build or the smoke check failed.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
KIT=${KIT_ROOT:-$(dirname "$HERE")}
# Where the launcher looks (skills/workstation/critique/critique reads the same place).
DEST_DIR=${XDG_DATA_HOME:-$HOME/.local/share}/agent-kit/critique
MANIFEST=$KIT/scripts/Cargo.toml
CHECK=0
case "${1:-}" in
  "") ;;
  --check) CHECK=1 ;;
  *) echo "usage: install-critique-rust.sh [--check]" >&2; exit 2 ;;
esac

say() { printf 'critique runner (rust): %s\n' "$*"; }

# The release's prebuilt tools, when the source matches a release (scripts/prebuilt-tools.sh);
# otherwise the build below. A failed release install builds nothing.
# shellcheck disable=SC1091
. "$HERE/prebuilt-tools.sh"
rc=0
prebuilt_gate "critique runner (rust)" "$CHECK" critique agent-launcher || rc=$?
[ "$rc" = 10 ] || exit "$rc"

if [ ! -f "$MANIFEST" ]; then say "skipped, no cargo workspace at $MANIFEST"; exit 0; fi
if ! command -v cargo >/dev/null 2>&1; then say "skipped, cargo is not on PATH; no runner is installed (the node runners are gone)"; exit 0; fi
if [ "$CHECK" = 1 ]; then say "would build and install $DEST_DIR/critique"; exit 0; fi

target=${CARGO_TARGET_DIR:-$KIT/scripts/target}
# From the kit, so cargo reads the workspace whatever the caller's directory.
cd "$KIT"
if ! cargo build --release --locked -p critique -p agent-launcher --manifest-path "$MANIFEST" >&2; then
  say "the build failed; the installed runner is unchanged"
  exit 1
fi
built=$target/release/critique
[ -x "$built" ] || { say "the build left no $built"; exit 1; }
# The smoke check: the binary starts and answers --help before it replaces anything.
"$built" --help >/dev/null 2>&1 || { say "the new binary does not answer --help; the installed runner is unchanged"; exit 1; }
# agent-launcher, beside the runner's own install and before it, so an
# up-to-date runner still gets its launcher.
LAUNCHER_DIR=${XDG_BIN_HOME:-$HOME/.local/bin}
launcher=$target/release/agent-launcher
answer=""
if [ -x "$launcher" ]; then answer=$("$launcher" 2>&1 || true); fi
if [ ! -x "$launcher" ]; then
  say "the build left no $launcher; confined critics stay unavailable"
elif [ "${answer#usage: agent-launcher}" = "$answer" ]; then
  say "the new agent-launcher does not answer; the installed one is unchanged"
elif [ -x "$LAUNCHER_DIR/agent-launcher" ] && cmp -s "$launcher" "$LAUNCHER_DIR/agent-launcher"; then
  say "agent-launcher is up to date: $LAUNCHER_DIR/agent-launcher"
elif mkdir -p "$LAUNCHER_DIR" && cp "$launcher" "$LAUNCHER_DIR/.agent-launcher.new" && chmod 0755 "$LAUNCHER_DIR/.agent-launcher.new" && mv -f "$LAUNCHER_DIR/.agent-launcher.new" "$LAUNCHER_DIR/agent-launcher"; then
  say "installed $LAUNCHER_DIR/agent-launcher"
else
  rm -f "$LAUNCHER_DIR/.agent-launcher.new"
  say "could not install $LAUNCHER_DIR/agent-launcher; confined critics stay unavailable"
fi
if [ -x "$DEST_DIR/critique" ] && cmp -s "$built" "$DEST_DIR/critique"; then
  say "already current: $DEST_DIR/critique"
  exit 0
fi
mkdir -p "$DEST_DIR" || { say "could not create $DEST_DIR"; exit 1; }
tmp=$(mktemp "$DEST_DIR/.critique.XXXXXX") || { say "could not install $DEST_DIR/critique"; exit 1; }
trap 'rm -f "$tmp"' EXIT
if cp "$built" "$tmp" && chmod 0755 "$tmp" && mv -f "$tmp" "$DEST_DIR/critique"; then
  say "installed $DEST_DIR/critique"
else
  say "could not install $DEST_DIR/critique"
  exit 1
fi
