# shellcheck shell=bash disable=SC2154,SC2034
# Shared by scripts/test-prebuilt-tools.sh and scripts/test-prebuilt-safety.sh: a sandbox of tools,
# a fake release built by the real release-binaries.sh, and small assertions. Sourced. Every case
# runs under `env -i` with its own HOME, XDG directories and TMPDIR and a PATH of symlinks to a few
# system tools; `curl` only serves local files (and the fake GitHub release URLs) and logs every
# call; `cargo` fails and logs unless a case asks for a fake build.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tmp="$(mktemp -d)"
tmp="$(cd "$tmp" && pwd -P)"
bg_pids=()
cleanup() {
  local pid
  for pid in ${bg_pids[@]+"${bg_pids[@]}"}; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok $*"; }
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) target=x86_64-unknown-linux-musl ;;
  Linux/aarch64) target=aarch64-unknown-linux-musl ;;
  Darwin/arm64) target=aarch64-apple-darwin ;;
  *) echo "skip: no release target for this machine"; exit 0 ;;
esac
REAL_CURL="$(command -v curl)" || fail "curl is needed"
LIST="$ROOT/scripts/release-tools.list"
# Binary names, one per line, from the list the release build and setup share.
binaries() { awk '!/^#/ && NF {print $1}' "$LIST"; }

# --- a sandbox of tools -------------------------------------------------------

toolbin="$tmp/toolbin"; mkdir "$toolbin"
for c in sh bash uname tar gzip grep sed awk sort tr wc find mktemp cp chmod mv rm mkdir cat printf env \
  dirname basename cmp head tail ls date sleep sha256sum shasum od xargs expr true false test id touch ln \
  readlink git kill rmdir diff cut ps comm; do
  p="$(command -v "$c" 2>/dev/null || true)"; [ -z "$p" ] || ln -s "$p" "$toolbin/$c"
done
# The interpreter running this test is the one every case runs (so /bin/bash 3.2 tests it too).
ln -sf "$BASH" "$toolbin/bash"
# `file` says what the static-link check wants to hear; the stubs are shell scripts.
printf '#!/bin/sh\necho "ELF 64-bit LSB executable, statically linked"\n' > "$toolbin/file"; chmod 0755 "$toolbin/file"
# The same tools without git, for the cases where git is missing.
toolbin_nogit="$tmp/toolbin-nogit"; mkdir "$toolbin_nogit"
for c in "$toolbin"/*; do [ "$(basename "$c")" = git ] || ln -s "$(readlink "$c" 2>/dev/null || echo "$c")" "$toolbin_nogit/$(basename "$c")"; done

new_box() { # new_box NAME: HOME, XDGs, TMPDIR, logs, a fake curl and a cargo that fails
  # One HOME path for every case (emptied here), so an install made once can be copied back in.
  box="$tmp/box-$1"; rm -rf "$box" "${tmp:?}/home"; mkdir -p "$tmp/home" "$box/tmp" "$box/bin" "$box/target"
  # The GitHub release URLs of the fake releases (rel-<tag> under $tmp) are served from disk; any
  # other http(s) URL is refused and logged. Query strings (the bundle's ?sha256=) are dropped.
  cat > "$box/bin/curl" <<EOF
#!/bin/sh
n=\$#
while [ "\$n" -gt 0 ]; do
  a=\$1; shift; n=\$((n - 1))
  case \$a in
    https://github.com/JorisJonkers-dev/agent-kit/releases/download/*)
      path=\${a#https://github.com/JorisJonkers-dev/agent-kit/releases/download/}; path=\${path%%\?*}
      a="file://$tmp/rel-\${path%%/*}/\${path#*/}" ;;
    http*|ftp*|sftp*) echo "BLOCKED \$a" >> "$box/curl.log"; exit 99 ;;
  esac
  set -- "\$@" "\$a"
done
echo "curl \$*" >> "$box/curl.log"
exec "$REAL_CURL" "\$@"
EOF
  cat > "$box/bin/cargo" <<EOF
#!/bin/sh
echo "\$PWD cargo \$*" >> "$box/cargo.log"
if [ "\${FAKE_CARGO:-fail}" = fail ]; then echo "fake cargo: a cargo command ran" >&2; exit 97; fi
# FAKE_CARGO=build: write a stub binary for every -p package under \$CARGO_TARGET_DIR[/TARGET]/release.
dir="\$CARGO_TARGET_DIR"; pkgs=""
while [ "\$#" -gt 0 ]; do
  case "\$1" in --target) dir="\$dir/\$2"; shift ;; -p) pkgs="\$pkgs \$2"; shift ;; esac
  shift
done
mkdir -p "\$dir/release"
while read -r binary package where; do
  case "\$binary" in ""|"#"*) continue ;; esac
  case " \$pkgs " in *" \$package "*) ;; *) continue ;; esac
  printf '#!/bin/sh\necho "usage: %s %s" >&2\nexit 0\n' "\$binary" "\${MARK:-built}" > "\$dir/release/\$binary"
  chmod 0755 "\$dir/release/\$binary"
done < "$LIST"
exit 0
EOF
  chmod 0755 "$box/bin/curl" "$box/bin/cargo"
  : > "$box/curl.log"; : > "$box/cargo.log"
  home="$tmp/home"
  BASE_ENV=(HOME="$home" PATH="$box/bin:$toolbin" TMPDIR="$box/tmp" XDG_DATA_HOME="$home/.local/share" XDG_CONFIG_HOME="$home/.config"
    XDG_CACHE_HOME="$home/.cache" XDG_STATE_HOME="$home/.local/state" CARGO_TARGET_DIR="$box/target"
    GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1 LC_ALL=C)
}
rr() { env -i ${BASE_ENV[@]+"${BASE_ENV[@]}"} "$@"; }
no_cargo() { [ ! -s "$box/cargo.log" ] || fail "cargo ran: $(cat "$box/cargo.log")"; }
downloads() { grep -c '^curl ' "$box/curl.log" || true; }
# Setup's other steps reach for claude.ai and astral.sh; the wrapper refuses them. Only the kit's own
# GitHub release must always be served from disk.
no_github() { ! grep -q 'BLOCKED https://github.com' "$box/curl.log" || fail "a GitHub URL was refused: $(cat "$box/curl.log")"; }
no_blocked() { ! grep -q BLOCKED "$box/curl.log" || fail "a network URL was requested: $(cat "$box/curl.log")"; }
leftovers() { [ -z "$(ls -A "$box/tmp")" ] || fail "temporary files left in $box/tmp: $(ls -A "$box/tmp")"; }
expect() { # expect WANT_RC OUTPUT_FILE PATTERN...: the status, then every pattern in the output
  local want=$1 out=$2 pat; shift 2
  [ "$rc" = "$want" ] || fail "exit $rc, wanted $want: $(cat "$out")"
  for pat in "$@"; do grep -qF -- "$pat" "$out" || fail "output lacks [$pat]: $(cat "$out")"; done
}
installed_paths() { # every path the list installs, with $home as HOME and no pin files
  local binary package where
  while read -r binary package where; do
    case "$binary" in ""|"#"*) continue ;; esac
    case "$where" in
      critique) echo "$home/.local/share/agent-kit/critique/$binary" ;;
      model-gateway) echo "$home/.local/share/agent-kit/model-gateway/$binary" ;;
      workstation) echo "$home/.local/share/agent-kit/bin/$binary" ;;
      *) echo "$home/.local/bin/$binary" ;;
    esac
  done < "$LIST"
}

installed_hashes() { installed_paths | xargs shasum -a 256 2>/dev/null || installed_paths | xargs sha256sum; }

# --- a fake release, built by the real release-binaries.sh --------------------

mkrelease() { # mkrelease TAG MARK DIR [nosmoke]: build, sum and (unless told not to) smoke-test a fake release
  local tag=$1 mark=$2 dir=$3
  new_box "build-$tag-$mark"
  rr FAKE_CARGO=build MARK="$mark" bash "$ROOT/scripts/release-binaries.sh" build "$tag" "$target" "$dir" >"$box/out" 2>&1 \
    || fail "release-binaries.sh build: $(cat "$box/out")"
  rr bash "$ROOT/scripts/release-binaries.sh" sums "$dir" >/dev/null 2>&1 || fail "sums"
  [ "${4:-}" = nosmoke ] || [ -n "${PTT_NOSMOKE:-}" ] || rr bash "$ROOT/scripts/release-binaries.sh" smoke "$tag" "$target" "$dir" >"$box/out" 2>&1 || fail "smoke: $(cat "$box/out")"
}
rel="$tmp/rel-v1.0.0"; mkrelease v1.0.0 one "$rel"
rel2="$tmp/rel-v1.0.1"; mkrelease v1.0.1 two "$rel2" nosmoke
name=agent-kit-tools-v1.0.0-$target

