#!/usr/bin/env bash
# Installs zword (https://github.com/sai2fast/zword), the decompiler for agents: `zword`, its
# command line, and `zword-mcp`, its MCP server, into ~/.local/bin, built from source at a
# pinned tag and commit. It also creates the analysis store and the import root with private
# permissions, which the MCP registration names (registry/estate-tooling.yaml, `zword`).
#
#   install-zword.sh [--check]
#
#   --check            report what would happen; build and create nothing.
#   ZWORD_BIN_DIR      where the binaries go (default ~/.local/bin).
#   ZWORD_SRC_DIR      the source checkout setup keeps (default
#                      ${XDG_DATA_HOME:-~/.local/share}/agent-kit/src/zword).
#   ZWORD_STORE        the analysis store (default ~/.cache/zword-store).
#   ZWORD_IMPORT_ROOT  the only folder the MCP server imports files from
#                      (default ~/.local/share/zword-samples).
#
# Why a source build: zword is a very young project (its first releases are from 2026-12-09
# and -10), and its release archives are younger than the estate's 7-day release age. The
# owner approved building v0.2.1 from source with `--locked`; its lockfile has no HTTP client
# or TLS crate (only axum and hyper, for the MCP server's local listener). The pin is the tag
# AND the commit: the checkout must be at ZWORD_COMMIT, so a moved tag fails the install. A
# later bump changes both, to a release at least 7 days old, after reading the upstream change.
#
# The build runs in the checkout with its own rust-toolchain.toml (rustup installs the pinned
# compiler on first use). It never sets CARGO_TARGET_DIR, so a Cargo shim such as mbx's keeps
# managing the target directory. Both new binaries must report the pinned commit before either
# is installed, so a bad build leaves the installed ones as they were.
#
# Exit status: 0 installed, already current, or skipped (no cargo or git); 1 the fetch, the
# pin check, the build, a smoke check or the install failed; 2 bad usage.
set -eu

ZWORD_TAG=v0.2.1
ZWORD_COMMIT=f1623bdaf8a377e0be57e0c1f29943b287d13d5f
ZWORD_REPO=https://github.com/sai2fast/zword

BIN_DIR=${ZWORD_BIN_DIR:-$HOME/.local/bin}
SRC=${ZWORD_SRC_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/agent-kit/src/zword}
STORE=${ZWORD_STORE:-$HOME/.cache/zword-store}
IMPORT_ROOT=${ZWORD_IMPORT_ROOT:-$HOME/.local/share/zword-samples}
CHECK=0
case "${1:-}" in
  --check) CHECK=1 ;;
  "") ;;
  *) echo "usage: install-zword.sh [--check]" >&2; exit 2 ;;
esac

say() { printf 'zword: %s\n' "$*"; }
short=${ZWORD_COMMIT:0:12}

# private_dir DIR: create DIR with mode 700, or report an existing one other accounts can open.
# An existing folder is never changed: it may hold the owner's samples or analyses.
private_dir() {
  if [ -d "$1" ]; then
    mode=$(stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1")
    case $mode in
      700) ;;
      *) say "warning: $1 has mode $mode; other accounts may read it (chmod 700 \"$1\")" ;;
    esac
  elif [ "$CHECK" = 1 ]; then
    say "would create $1 (mode 700)"
  else
    if ! { (umask 077 && mkdir -p "$1") && chmod 700 "$1"; }; then say "could not create $1"; return 1; fi
    say "created $1 (mode 700)"
  fi
}

# current NAME: the installed binary reports the pinned version and commit.
current() {
  [ -x "$BIN_DIR/$1" ] && "$BIN_DIR/$1" --version 2>/dev/null | grep -q "^$1 ${ZWORD_TAG#v} (commit $short,"
}

private_dir "$STORE"
private_dir "$IMPORT_ROOT"

if current zword && current zword-mcp; then
  say "already current: $ZWORD_TAG ($short) in $BIN_DIR"
  exit 0
fi
if ! command -v git >/dev/null 2>&1; then say "skipped, git is not on PATH"; exit 0; fi
if ! command -v cargo >/dev/null 2>&1; then say "skipped, cargo is not on PATH (install rustup)"; exit 0; fi
if [ "$CHECK" = 1 ]; then
  say "would build $ZWORD_TAG ($short) in $SRC and install zword and zword-mcp into $BIN_DIR"
  exit 0
fi

# The checkout: fetched at the tag, then held to the commit.
if [ ! -d "$SRC/.git" ]; then
  mkdir -p "$(dirname "$SRC")"
  git clone --quiet --no-checkout "$ZWORD_REPO" "$SRC" || { say "could not clone $ZWORD_REPO"; exit 1; }
fi
git -C "$SRC" fetch --quiet --force origin "refs/tags/$ZWORD_TAG:refs/tags/$ZWORD_TAG" \
  || { say "could not fetch $ZWORD_TAG"; exit 1; }
tagged=$(git -C "$SRC" rev-parse "refs/tags/$ZWORD_TAG^{commit}")
if [ "$tagged" != "$ZWORD_COMMIT" ]; then
  say "$ZWORD_TAG is $tagged upstream, not the pinned $ZWORD_COMMIT; installed nothing (a moved tag is a supply-chain event)"
  exit 1
fi
if [ -n "$(git -C "$SRC" status --porcelain --untracked-files=no)" ]; then
  say "$SRC has local changes; installed nothing (build only the pinned source)"
  exit 1
fi
if [ "$(git -C "$SRC" rev-parse HEAD 2>/dev/null || true)" != "$ZWORD_COMMIT" ]; then
  git -C "$SRC" checkout --quiet --detach "$ZWORD_COMMIT" || { say "could not check out $ZWORD_COMMIT"; exit 1; }
fi

say "building $ZWORD_TAG ($short); the first build takes several minutes"
if ! (cd "$SRC" && cargo build --quiet --release --locked --bin zword --bin zword-mcp) >&2; then
  say "the build failed; the installed binaries are unchanged"
  exit 1
fi
for name in zword zword-mcp; do
  built=$SRC/target/release/$name
  if ! "$built" --version 2>/dev/null | grep -q "^$name ${ZWORD_TAG#v} (commit $short,"; then
    say "the new $name does not report $ZWORD_TAG ($short); the installed binaries are unchanged"
    exit 1
  fi
done

mkdir -p "$BIN_DIR" || { say "could not create $BIN_DIR"; exit 1; }
for name in zword zword-mcp; do
  # Through a temporary file in the same folder, so a running server keeps its old binary.
  tmp=$(mktemp "$BIN_DIR/.$name.XXXXXX")
  if ! { cp "$SRC/target/release/$name" "$tmp" && chmod 755 "$tmp" && mv -f "$tmp" "$BIN_DIR/$name"; }; then
    rm -f "$tmp"; say "could not install $BIN_DIR/$name"; exit 1
  fi
done
say "installed $ZWORD_TAG ($short): $BIN_DIR/zword, $BIN_DIR/zword-mcp"
