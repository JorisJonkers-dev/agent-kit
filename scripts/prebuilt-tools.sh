#!/usr/bin/env bash
# The shared step that gives setup its Rust tools without compiling them: it
# installs the prebuilt tools of one GitHub release (the tarball
# agent-kit-tools-<tag>-<target>.tar.gz that scripts/release-binaries.sh builds)
# after checking them, or says why the tools must be built from source.
#
# Sourced by setup and by each installer (scripts/install-*.sh), which then call
# `prebuilt_ensure`; run directly it does the same:
#
#   prebuilt-tools.sh [--check]
#
# Exit status of `prebuilt_ensure` and of a direct run:
#   0   the tools of the release are installed (or, with --check, would be)
#   10  build from source (the reason is printed): a forced source build, an
#       unsupported platform, or a checkout that does not match a release
#   1   a release was wanted and not installed: its assets are missing, a
#       download failed, a checksum or the tarball did not check out, the
#       checkout is a release commit whose tag is not here yet, or the install
#       failed. Nothing is built. The installed tools are untouched, except after
#       a failed rename midway: the message then says which were put back.
#
# Where the release comes from (pb_decide, docs/RUST.md "Setup installs the release's tools"):
#   - a kit bundle (setup run from the bundle of release X): release X, never `latest`;
#   - a git checkout: the newest release tag reachable from HEAD, and only when every
#     build input (pb_inputs) equals that tag's, tracked and untracked;
#   - anything else: no release, build from source.
#
# Environment (all optional):
#   KIT_ROOT                      the kit (default: this script's parent)
#   AGENT_KIT_BUILD_FROM_SOURCE=1 force a source build (setup --build-from-source)
#   AGENT_KIT_RELEASE_BASE        a directory or URL holding the release's assets
#                                 (default the GitHub release; file:// works, as for bootstrap.sh)
#   AGENT_KIT_BUNDLE_TAG          set by setup when it re-runs the copy inside its release's kit
#                                 bundle; honoured only when AGENT_KIT_BUNDLE_STAGE is the kit root
#   AGENT_KIT_PREBUILT_ONLY       install only these tools (a cloud run installs agent-kit-merge)
#   AGENT_KIT_BIN_DIR, WORKSPACE_TOOLS_BIN_DIR, XDG_BIN_HOME, XDG_DATA_HOME, XDG_CONFIG_HOME
#                                 where tools go and where the pin files are (as the installers read them)
#
# Trust: SHA256SUMS comes from the same release over HTTPS. It detects a corrupt or
# truncated download and a tarball swapped without its sums; it does not prove who built
# the files, and release assets can be replaced by whoever can write the release.
# bootstrap.sh stamps the sums into the script it ships, which is stronger.
#
# Portable to bash 3.2 (macOS /bin/bash): no associative arrays, mapfile or ${x,,}.

PB_HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PB_KIT=${KIT_ROOT:-$(dirname "$PB_HERE")}
PB_REPO=JorisJonkers-dev/agent-kit
PB_LIST=$PB_HERE/release-tools.list
PB_WORK=""

# Output goes through setup's own log, warn and fail when it names them (PB_LOG, PB_WARN, PB_FAIL).
pb_log() { if [ -n "${PB_LOG:-}" ]; then "$PB_LOG" "$*"; else printf 'prebuilt tools: %s\n' "$*"; fi; }
pb_warn() { if [ -n "${PB_WARN:-}" ]; then "$PB_WARN" "$*"; else printf 'prebuilt tools: warning: %s\n' "$*" >&2; fi; }
pb_fail() { if [ -n "${PB_FAIL:-}" ]; then "$PB_FAIL" "$*"; else printf 'prebuilt tools: error: %s\n' "$*" >&2; fi; }

# --- the tool list -----------------------------------------------------------

# "binary package where" for every tool wanted here (AGENT_KIT_PREBUILT_ONLY narrows it).
pb_tools() {
  local binary package where
  while read -r binary package where; do
    case "$binary" in "" | "#"*) continue ;; esac
    if [ -n "${AGENT_KIT_PREBUILT_ONLY:-}" ]; then
      case " ${AGENT_KIT_PREBUILT_ONLY} " in *" $binary "*) ;; *) continue ;; esac
    fi
    printf '%s %s %s\n' "$binary" "$package" "$where"
  done < "$PB_LIST"
}

pb_conf_dir() { printf '%s\n' "${XDG_CONFIG_HOME:-$HOME/.config}/agent-kit"; }
pb_data_dir() { printf '%s\n' "${XDG_DATA_HOME:-$HOME/.local/share}/agent-kit"; }
pb_record_path() { printf '%s\n' "$(pb_data_dir)/prebuilt-tools.record"; }

# Where a tool of this group is installed: the places the installers and the launchers look.
pb_dest_dir() {
  case "$1" in
    critique) printf '%s\n' "$(pb_data_dir)/critique" ;;
    model-gateway) printf '%s\n' "$(pb_data_dir)/model-gateway" ;;
    workstation) printf '%s\n' "$(pb_data_dir)/bin" ;;
    build-tracker) printf '%s\n' "${AGENT_KIT_BIN_DIR:-${XDG_BIN_HOME:-$HOME/.local/bin}}" ;;
    *) printf '%s\n' "${AGENT_KIT_BIN_DIR:-${WORKSPACE_TOOLS_BIN_DIR:-${XDG_BIN_HOME:-$HOME/.local/bin}}}" ;;
  esac
}

# The pin file that keeps a node runner (empty when the group has none).
pb_pin_file() {
  case "$1" in
    critique) printf '%s\n' "$(pb_conf_dir)/critique-node" ;;
    model-gateway) printf '%s\n' "$(pb_conf_dir)/model-gateway-node" ;;
    build-tracker) printf '%s\n' "$(pb_conf_dir)/build-tracker-node" ;;
  esac
}

# Where one tool is installed; empty status 1 when this run does not install it.
pb_dest_of() {
  local binary package where
  while read -r binary package where; do
    [ "$binary" = "$1" ] || continue
    printf '%s/%s\n' "$(pb_dest_dir "$where")" "$binary"
    return 0
  done <<EOF
$(pb_tools)
EOF
  return 1
}

# --- the target and the checksum tools ---------------------------------------

pb_target() {
  command -v uname >/dev/null 2>&1 || return 1
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) printf '%s\n' x86_64-unknown-linux-musl ;;
    Linux/aarch64 | Linux/arm64) printf '%s\n' aarch64-unknown-linux-musl ;;
    Darwin/arm64) printf '%s\n' aarch64-apple-darwin ;;
    *) return 1 ;;
  esac
}

# sha256 of one file, hex only.
pb_sha256() {
  local out
  if command -v sha256sum >/dev/null 2>&1; then out=$(sha256sum "$1") || return 1
  elif command -v shasum >/dev/null 2>&1; then out=$(shasum -a 256 "$1") || return 1
  else return 1; fi
  printf '%s\n' "${out%% *}"
}

# `sha256sum -c` or `shasum -a 256 -c`, reading the check lines on stdin, in the current directory.
pb_sha_check() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum -c - >/dev/null 2>&1
  else shasum -a 256 -c - >/dev/null 2>&1; fi
}

# Read-only git: no optional index refresh, no hooks, no network.
pb_git() { GIT_OPTIONAL_LOCKS=0 git -C "$PB_KIT" "$@"; }

# A release tag: v, a digit, then letters, digits, dot, dash and underscore only. The classes are
# spelled out, because a bracket range follows the locale's collation order.
pb_valid_tag() {
  case "$1" in
    "" | */* | *[!abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-]*) return 1 ;;
    v[0123456789]*) return 0 ;;
    *) return 1 ;;
  esac
}

# --- the build inputs --------------------------------------------------------

# Everything the release's build reads, as paths from the repository root. The tarball is
# `cargo build --release --locked` of scripts/Cargo.toml's workspace, run by
# scripts/release-binaries.sh from the repository root:
#   the workspace and its lockfile; every crate (sources, manifests, fixtures a test or a
#   build reads, test-support); the files a crate includes from outside scripts/ (include_str!
#   and include_bytes!, listed by the test that scans every crate for new ones); the
#   toolchain and cargo config cargo and rustup find from the root and from scripts/; the
#   release build script, the tool list and the workflow that picks the toolchain.
pb_inputs() {
  cat <<'EOF'
scripts/Cargo.toml
scripts/Cargo.lock
scripts/crates
scripts/test-support
scripts/release-binaries.sh
scripts/release-tools.list
.github/workflows/release.yml
registry/litellm-tiers.json
registry/generated/litellm/routes.json
skills/workstation/critique/routing.json
skills/workstation/model-gateway/defaults.json
skills/workstation/model-gateway/guide-go.md
skills/workstation/model-gateway/guide-kotlin.md
skills/workstation/model-gateway/guide-python.md
skills/workstation/model-gateway/guide-ruby.md
skills/workstation/model-gateway/guide-rust.md
skills/workstation/model-gateway/guide-typescript.md
docs/model-gateway/harness-matrix.json
rust-toolchain
rust-toolchain.toml
scripts/rust-toolchain
scripts/rust-toolchain.toml
.cargo/config
.cargo/config.toml
scripts/.cargo/config
scripts/.cargo/config.toml
EOF
}

# 0 when the checkout's build inputs equal tag $1's. Sets PB_REASON otherwise.
#
# It compares bytes, not git's idea of changes: every file under the input paths in the work
# tree (tracked, untracked or ignored, found with find) against the blobs of the tag's tree
# (git ls-tree), hashing the work tree's files with `git hash-object --no-filters`. So no
# clean or smudge filter, textconv, external diff, fsmonitor, assume-unchanged or skip-worktree
# bit, ignore rule, autocrlf or path quoting can run a program or hide a difference. A
# difference git would have normalised (CRLF checkouts, LFS) is a mismatch, which builds from
# source: never a false match. Only read-only git commands run: nothing is fetched and no ref,
# the index or the work tree changes. Names with a newline or tab cannot be listed safely and
# count as a difference.
pb_checkout_matches() {
  local tag=$1 path entry meta mode sha work first m_mode m_type m_sha
  local -a paths=() present=()
  while read -r path; do [ -n "$path" ] && paths+=("$path"); done <<EOF
$(pb_inputs)
EOF
  if ! pb_git rev-parse -q --verify "refs/tags/$tag^{commit}" >/dev/null 2>&1; then
    PB_REASON="release $tag is not a tag in this checkout, so nothing proves the source matches it (run git fetch --tags)"
    return 1
  fi
  work=$(mktemp -d "${TMPDIR:-/tmp}/agent-kit-inputs.XXXXXX") || { PB_REASON="could not make a temporary directory to compare the build inputs"; return 1; }
  # The tag's side: path, mode, blob.
  : > "$work/tag"
  if ! pb_git ls-tree -r -z --full-tree "$tag" -- "${paths[@]}" > "$work/tree" 2>/dev/null; then
    rm -rf "$work"; PB_REASON="git could not read release $tag's tree"; return 1
  fi
  while IFS= read -r -d '' entry; do
    meta=${entry%%$'\t'*}; path=${entry#*$'\t'}
    case "$path" in *$'\n'* | *$'\t'*) rm -rf "$work"; PB_REASON="a build input name in release $tag holds a newline or tab, which cannot be compared"; return 1 ;; esac
    read -r m_mode m_type m_sha <<EOF
$meta
EOF
    case "$m_mode/$m_type" in 100644/blob) mode=644 ;; 100755/blob) mode=755 ;; *) mode=other ;; esac
    printf '%s\t%s\t%s\n' "$path" "$mode" "$m_sha" >> "$work/tag"
  done < "$work/tree"
  if [ ! -s "$work/tag" ]; then rm -rf "$work"; PB_REASON="release $tag holds none of the build inputs"; return 1; fi
  # The work tree's side. Missing input paths are simply absent, as they are in the tag.
  for path in "${paths[@]}"; do
    if [ -e "$PB_KIT/$path" ] || [ -L "$PB_KIT/$path" ]; then present+=("$path"); fi
  done
  : > "$work/names"; : > "$work/list"
  if [ "${#present[@]}" -gt 0 ]; then
    # The exact files; a directory entry or a socket is not a build input.
    if ! (cd "$PB_KIT" && find "${present[@]}" \( -type f -o -type l \) ! -name .DS_Store -print0) > "$work/found" 2>/dev/null; then
      rm -rf "$work"; PB_REASON="could not list the build inputs"; return 1
    fi
    while IFS= read -r -d '' path; do
      case "$path" in *$'\n'* | *$'\t'*) rm -rf "$work"; PB_REASON="a build input name holds a newline or tab ($path), which cannot be compared"; return 1 ;; esac
      if [ -L "$PB_KIT/$path" ]; then mode=other; elif [ -x "$PB_KIT/$path" ]; then mode=755; else mode=644; fi
      printf '%s\t%s\n' "$path" "$mode" >> "$work/names"
      printf '%s\n' "$path" >> "$work/list"
    done < "$work/found"
  fi
  : > "$work/here"
  if [ -s "$work/list" ]; then
    if ! pb_git hash-object --no-filters --stdin-paths < "$work/list" > "$work/hashes" 2>/dev/null; then
      rm -rf "$work"; PB_REASON="git could not hash the build inputs"; return 1
    fi
    exec 3< "$work/names"; exec 4< "$work/hashes"
    while IFS=$'\t' read -r -u 3 path mode; do
      IFS= read -r -u 4 sha || { exec 3<&- 4<&-; rm -rf "$work"; PB_REASON="git hashed fewer build inputs than were listed"; return 1; }
      printf '%s\t%s\t%s\n' "$path" "$mode" "$sha" >> "$work/here"
    done
    exec 3<&- 4<&-
  fi
  LC_ALL=C sort "$work/tag" > "$work/tag.s"; LC_ALL=C sort "$work/here" > "$work/here.s"
  if cmp -s "$work/tag.s" "$work/here.s"; then rm -rf "$work"; return 0; fi
  first=$(LC_ALL=C comm -3 "$work/tag.s" "$work/here.s" | sed -n 1p | sed 's/^	*//' | cut -f1)
  rm -rf "$work"
  PB_REASON="build inputs differ from release $tag (first difference: ${first:-unknown})"
  return 1
}

# The version in .release-please-manifest.json at a revision, empty when it has none or it is not
# a plain version. Read with git and sed only.
pb_manifest_version() {
  local v
  v=$(pb_git show "$1:.release-please-manifest.json" 2>/dev/null | sed -n 's/^[ 	]*"\.":[ 	]*"\([^"]*\)".*$/\1/p' | sed -n 1p)
  case "$v" in
    "" | *[!0123456789.abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-]*) return 0 ;;
    [0123456789]*.[0123456789]*.[0123456789]*) printf '%s\n' "$v" ;;
  esac
  return 0
}

# 0 and the version in PB_REL_VERSION when HEAD is a release commit: the manifest's version differs
# from the one in HEAD's first parent. A root or shallow commit with no parent is not one.
pb_release_commit() {
  local here before
  PB_REL_VERSION=""
  pb_git rev-parse -q --verify 'HEAD^{commit}' >/dev/null 2>&1 || return 1
  pb_git rev-parse -q --verify 'HEAD^1^{commit}' >/dev/null 2>&1 || return 1
  here=$(pb_manifest_version HEAD)
  [ -n "$here" ] || return 1
  before=$(pb_manifest_version 'HEAD^1')
  [ "$here" != "$before" ] || return 1
  PB_REL_VERSION=$here
  return 0
}

# Decide where the tools come from. Sets PB_MODE (release|source), PB_TAG, PB_REASON and PB_ORIGIN.
pb_decide() {
  local tag top kit
  PB_MODE=source PB_TAG="" PB_ORIGIN="" PB_REASON=""
  if [ "${AGENT_KIT_BUILD_FROM_SOURCE:-}" = 1 ]; then
    PB_REASON="a source build was asked for (--build-from-source or AGENT_KIT_BUILD_FROM_SOURCE=1)"
    return 0
  fi
  if ! pb_target >/dev/null 2>&1; then
    PB_REASON="there are no prebuilt tools for this platform"
    return 0
  fi
  # A kit bundle: the copy of setup inside release X's bundle was started by the copy stamped X.
  if [ -n "${AGENT_KIT_BUNDLE_TAG:-}" ] && [ -n "${AGENT_KIT_BUNDLE_STAGE:-}" ] \
    && kit=$(cd "$PB_KIT" 2>/dev/null && pwd -P) && [ "$kit" = "$(cd "$AGENT_KIT_BUNDLE_STAGE" 2>/dev/null && pwd -P)" ]; then
    if pb_valid_tag "$AGENT_KIT_BUNDLE_TAG"; then
      PB_MODE=release PB_TAG=$AGENT_KIT_BUNDLE_TAG PB_ORIGIN=bundle
      return 0
    fi
    PB_REASON="the kit bundle carries no usable release tag (${AGENT_KIT_BUNDLE_TAG})"
    return 0
  fi
  if ! command -v git >/dev/null 2>&1; then
    PB_REASON="this is not a release bundle and git is not available to compare the checkout with a release"
    return 0
  fi
  top=$(pb_git rev-parse --show-toplevel 2>/dev/null) || top=""
  if [ -z "$top" ] || [ "$(cd "$top" 2>/dev/null && pwd -P)" != "$(cd "$PB_KIT" 2>/dev/null && pwd -P)" ]; then
    PB_REASON="this is neither a release bundle nor a git checkout, so it names no release"
    return 0
  fi
  # A pull that brought the release commit but not its tag: describe would find the previous
  # release and the inputs would "differ". The checkout names this release, so it is not a case
  # for compiling (#1026): stop and say so.
  if pb_release_commit && ! pb_git rev-parse -q --verify "refs/tags/v$PB_REL_VERSION^{commit}" >/dev/null 2>&1; then
    PB_MODE=missing-tag PB_TAG="v$PB_REL_VERSION"
    PB_REASON="release v$PB_REL_VERSION is not available here yet: this checkout is its release commit, but the tag is not local. Run git fetch --tags and try again, or use --build-from-source"
    return 0
  fi
  tag=$(pb_git describe --tags --abbrev=0 --match 'v[0-9]*' HEAD 2>/dev/null) || tag=""
  if [ -z "$tag" ] || ! pb_valid_tag "$tag"; then
    PB_REASON="no release tag is reachable from HEAD in this checkout"
    return 0
  fi
  if pb_checkout_matches "$tag"; then
    PB_MODE=release PB_TAG=$tag PB_ORIGIN=checkout
    return 0
  fi
  return 0
}

# --- the record of what a release installed ---------------------------------

# The record is: a header, the tag, the target, then "<sha256>  <path>" per installed file.
# Trusting it alone would be wrong (a source build or an edit changes the files after it
# was written), so `pb_current` hashes the files too.
pb_current() {
  local tag=$1 target=$2 rec binary package where dest pin hash have want
  rec=$(pb_record_path)
  [ -f "$rec" ] || return 1
  [ "$(sed -n 1p "$rec")" = "agent-kit-prebuilt-tools 1" ] || return 1
  [ "$(sed -n 2p "$rec")" = "tag $tag" ] || return 1
  [ "$(sed -n 3p "$rec")" = "target $target" ] || return 1
  while read -r binary package where; do
    [ -n "$binary" ] || continue
    pin=$(pb_pin_file "$where")
    [ -z "$pin" ] || [ ! -e "$pin" ] || continue
    dest=$(pb_dest_dir "$where")/$binary
    [ -x "$dest" ] && [ ! -L "$dest" ] || return 1
    want=""
    while read -r hash path; do
      if [ "$path" = "$dest" ]; then want=$hash; break; fi
    done <<EOF
$(sed -n '4,$p' "$rec")
EOF
    [ -n "$want" ] || return 1
    have=$(pb_sha256 "$dest") || return 1
    [ "$have" = "$want" ] || return 1
  done <<EOF
$(pb_tools)
EOF
  return 0
}

# --- fetching and checking ---------------------------------------------------

# Seconds a start check and a download may take; the tests shorten them.
# Chosen for a slow link: the release tarball is about 12 MB, and 600 s allows 20 kB/s.
PB_START_LIMIT=${AGENT_KIT_PREBUILT_START_LIMIT:-30}
PB_DOWNLOAD_LIMIT=${AGENT_KIT_PREBUILT_DOWNLOAD_LIMIT:-600}

# Stop a process and everything below it, by exact pids (ps lists them; no name or group is used).
pb_kill_tree() {
  local root=$1 pids
  pids=$(ps -A -o pid= -o ppid= 2>/dev/null | awk -v r="$root" '
    { pp[$1] = $2; order[NR] = $1 }
    END {
      keep[r] = 1; changed = 1
      while (changed) {
        changed = 0
        for (i = 1; i <= NR; i++) { k = order[i]; if (!(k in keep) && (pp[k] in keep)) { keep[k] = 1; changed = 1 } }
      }
      for (k in keep) print k
    }')
  [ -n "$pids" ] || pids=$root
  # shellcheck disable=SC2086 # a list of pids
  kill -TERM $pids 2>/dev/null
  sleep 0.2 2>/dev/null || sleep 1
  # shellcheck disable=SC2086
  kill -KILL $pids 2>/dev/null
  return 0
}

# pb_run_limited SECONDS OUTFILE CMD...: run CMD with stdin empty and its output in OUTFILE; 124 when
# it ran out of time (it and its children are then stopped). Works on bash 3.2 with no `timeout`.
PB_CHILD=""
pb_run_limited() {
  local limit=$1 out=$2 ticks=0 max code
  shift 2
  max=$((limit * 10))
  "$@" > "$out" 2>&1 < /dev/null &
  PB_CHILD=$!
  while kill -0 "$PB_CHILD" 2>/dev/null; do
    if [ "$ticks" -ge "$max" ]; then
      pb_kill_tree "$PB_CHILD"
      wait "$PB_CHILD" 2>/dev/null
      PB_CHILD=""
      return 124
    fi
    sleep 0.1 2>/dev/null || sleep 1
    ticks=$((ticks + 1))
  done
  wait "$PB_CHILD"
  code=$?
  PB_CHILD=""
  return "$code"
}

pb_download() { # url file
  local out="$2.log" code
  # curl: 30 s to connect, 600 s overall, and give up when under 2 kB/s for a minute.
  # wget has no overall limit of its own, so pb_run_limited bounds both.
  if command -v curl >/dev/null 2>&1; then
    pb_run_limited "$PB_DOWNLOAD_LIMIT" "$out" curl -fsSL --retry 2 --connect-timeout 30 --max-time "$PB_DOWNLOAD_LIMIT" \
      --speed-limit 2048 --speed-time 60 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    pb_run_limited "$PB_DOWNLOAD_LIMIT" "$out" wget -q -T 30 -t 2 -O "$2" "$1"
  else
    return 127
  fi
  code=$?
  [ "$code" = 0 ] || { [ ! -s "$out" ] || sed -n 1,3p "$out" >&2; }
  return "$code"
}

# 0 when every member of the tarball stays inside its own directory and is a plain file or
# directory: no absolute path, no `..`, no link, device or fifo.
pb_tar_safe() { # tarball dirname
  local tarball=$1 dir=$2 names types line count_n count_t
  names=$(tar -tzf "$tarball" 2>/dev/null) || return 1
  types=$(tar -tvzf "$tarball" 2>/dev/null) || return 1
  [ -n "$names" ] || return 1
  count_n=$(printf '%s\n' "$names" | wc -l)
  count_t=$(printf '%s\n' "$types" | wc -l)
  [ "$count_n" -eq "$count_t" ] || return 1
  while IFS= read -r line; do
    case "$line" in
      "$dir" | "$dir/" | "$dir"/*) ;;
      *) return 1 ;;
    esac
    case "/$line/" in */../* | */./*) return 1 ;; esac
    case "$line" in /* | *\\*) return 1 ;; esac
  done <<EOF
$names
EOF
  while IFS= read -r line; do
    case "$line" in -* | d*) ;; *) return 1 ;; esac
  done <<EOF
$types
EOF
  return 0
}

# Run a binary's --help to see that it starts: exit 0 to 2 with some output, as the release
# smoke test requires, within PB_START_LIMIT seconds. A hung tool and its children are stopped.
pb_starts() {
  local code=0 out="$PB_WORK/start.out"
  pb_run_limited "$PB_START_LIMIT" "$out" "$1" --help || code=$?
  if [ "$code" = 124 ]; then PB_START_WHY="did not answer --help within ${PB_START_LIMIT}s"; return 1; fi
  if [ "$code" -gt 2 ]; then PB_START_WHY="exited with status $code"; return 1; fi
  [ -s "$out" ] || { PB_START_WHY="printed nothing for --help"; return 1; }
  return 0
}

# Download, check and unpack the release's tarball into $PB_WORK/stage/<name>; sets PB_KITDIR.
# Returns 1 with the message printed on any problem; nothing is installed yet.
pb_fetch() {
  local tag=$1 target=$2 name base line listed have binary package where
  name=agent-kit-tools-$tag-$target
  base=${AGENT_KIT_RELEASE_BASE:-https://github.com/$PB_REPO/releases/download/$tag}
  pb_log "downloading $name.tar.gz from $base"
  pb_download "$base/SHA256SUMS" "$PB_WORK/SHA256SUMS" \
    || { pb_fail "release $tag: could not download $base/SHA256SUMS (the release's assets may not be published yet, or the download timed out); the installed tools are unchanged and nothing is built"; return 1; }
  pb_download "$base/$name.tar.gz" "$PB_WORK/$name.tar.gz" \
    || { pb_fail "release $tag: could not download $base/$name.tar.gz (the release's assets may not be published yet, or the download timed out); the installed tools are unchanged and nothing is built"; return 1; }
  line=$(grep " $name.tar.gz\$" "$PB_WORK/SHA256SUMS" 2>/dev/null) || line=""
  [ -n "$line" ] || { pb_fail "release $tag: its SHA256SUMS has no line for $name.tar.gz (the release's assets may be incomplete); the installed tools are unchanged and nothing is built"; return 1; }
  printf '%s\n' "$line" > "$PB_WORK/mine"
  (cd "$PB_WORK" && pb_sha_check < mine) \
    || { pb_fail "release $tag: $name.tar.gz does not match its sha256 in SHA256SUMS; refusing to install it, and nothing is built"; return 1; }
  pb_tar_safe "$PB_WORK/$name.tar.gz" "$name" \
    || { pb_fail "release $tag: $name.tar.gz holds a path outside $name/ or a link or special file; refusing to unpack it"; return 1; }
  if ! mkdir "$PB_WORK/stage" || ! tar -xzf "$PB_WORK/$name.tar.gz" -C "$PB_WORK/stage"; then
    pb_fail "release $tag: could not unpack $name.tar.gz"; return 1
  fi
  PB_KITDIR=$PB_WORK/stage/$name
  if [ -n "$(find "$PB_WORK/stage" ! -type f ! -type d 2>/dev/null)" ]; then
    pb_fail "release $tag: $name.tar.gz unpacked to something other than files and directories"; return 1
  fi
  [ "$(sed -n 1p "$PB_KITDIR/VERSION" 2>/dev/null)" = "$tag" ] && [ "$(sed -n 2p "$PB_KITDIR/VERSION" 2>/dev/null)" = "$target" ] \
    || { pb_fail "release $tag: $name.tar.gz is not release $tag for $target (its VERSION says otherwise)"; return 1; }
  (cd "$PB_KITDIR" && pb_sha_check < SHA256SUMS) \
    || { pb_fail "release $tag: the tarball's own SHA256SUMS does not match its files"; return 1; }
  # Exactly the files the sums name, and every tool setup wants.
  have=$(cd "$PB_KITDIR" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort)
  listed=$(awk '{print $2}' "$PB_KITDIR/SHA256SUMS" | LC_ALL=C sort)
  [ "$have" = "$listed" ] \
    || { pb_fail "release $tag: the tarball holds files its SHA256SUMS does not list (or the other way round)"; return 1; }
  while read -r binary package where; do
    [ -n "$binary" ] || continue
    [ -f "$PB_KITDIR/bin/$binary" ] \
      || { pb_fail "release $tag does not carry $binary, which this setup installs; it is not from this source, so nothing is installed and nothing is built"; return 1; }
  done <<EOF
$(pb_tools)
EOF
  # Every binary starts before any is replaced.
  while read -r binary package where; do
    [ -n "$binary" ] || continue
    chmod 0755 "$PB_KITDIR/bin/$binary" 2>/dev/null
    pb_starts "$PB_KITDIR/bin/$binary" \
      || { pb_fail "release $tag: the new $binary does not start: it $PB_START_WHY; the installed tools are unchanged"; return 1; }
  done <<EOF
$(pb_tools)
EOF
  return 0
}

# --- replacing the installed tools --------------------------------------------

PB_TMPS=() PB_DESTS=() PB_BAKS=() PB_HAD=()
PB_DONE=0      # how many renames have been started (the one under way counts)
PB_RESTORED="" PB_STILL=""

# Put back what the renames replaced, newest first, and remove what this run made beside the
# destinations. A tool that had a file before gets it back (it was kept as a hard link, so the
# put-back is an atomic rename too); one that had none is removed again. Sets PB_RESTORED and
# PB_STILL (names that could not be put back).
pb_abort_install() {
  local i dest bak
  PB_RESTORED="" PB_STILL=""
  i=$((PB_DONE - 1))
  while [ "$i" -ge 0 ]; do
    dest=${PB_DESTS[$i]} bak=${PB_BAKS[$i]}
    if [ -n "$bak" ] && [ -e "$bak" ]; then
      if mv -f "$bak" "$dest" 2>/dev/null; then PB_RESTORED="$PB_RESTORED $dest"; else PB_STILL="$PB_STILL $dest"; fi
    elif [ "${PB_HAD[$i]}" = 1 ]; then
      PB_STILL="$PB_STILL $dest"
    elif [ -e "${PB_TMPS[$i]}" ] || [ ! -e "$dest" ]; then
      :  # the rename never happened
    elif rm -f "$dest"; then PB_RESTORED="$PB_RESTORED $dest"; else PB_STILL="$PB_STILL $dest"; fi
    i=$((i - 1))
  done
  i=0
  while [ "$i" -lt "${#PB_TMPS[@]}" ]; do
    rm -f "${PB_TMPS[$i]}"
    [ -z "${PB_BAKS[$i]:-}" ] || rm -f "${PB_BAKS[$i]}"
    i=$((i + 1))
  done
  PB_TMPS=() PB_DESTS=() PB_BAKS=() PB_HAD=() PB_DONE=0
}

# Put the checked tools in place. Each copy is made beside its destination first, so a failed
# copy replaces nothing. Each replacement is a rename (a running binary keeps its old file), after
# the old file is kept as a hard link. A failed rename puts the earlier ones back. The record is
# removed before the first rename and written last, so no state ever carries one that says the
# install succeeded.
pb_install() {
  local tag=$1 target=$2 binary package where dest dir pin tmp rec i n hash line
  local -a recs=()
  rec=$(pb_record_path)
  PB_TMPS=() PB_DESTS=() PB_BAKS=() PB_HAD=() PB_DONE=0
  while read -r binary package where; do
    [ -n "$binary" ] || continue
    pin=$(pb_pin_file "$where")
    if [ -n "$pin" ] && [ -e "$pin" ]; then pb_log "skipped $binary, pinned by $pin"; continue; fi
    dir=$(pb_dest_dir "$where")
    dest=$dir/$binary
    if ! mkdir -p "$dir" || ! tmp=$(mktemp "$dir/.$binary.XXXXXX"); then
      pb_fail "could not install $dest; nothing was replaced"
      pb_abort_install; return 1
    fi
    PB_TMPS+=("$tmp"); PB_DESTS+=("$dest"); PB_BAKS+=(""); PB_HAD+=(0)
    if ! cp "$PB_KITDIR/bin/$binary" "$tmp" || ! chmod 0755 "$tmp"; then
      pb_fail "could not install $dest; nothing was replaced"
      pb_abort_install; return 1
    fi
  done <<EOF
$(pb_tools)
EOF
  rm -f "$rec"
  n=${#PB_TMPS[@]}
  i=0
  while [ "$i" -lt "$n" ]; do
    dest=${PB_DESTS[$i]}
    if [ -e "$dest" ] || [ -L "$dest" ]; then
      PB_HAD[i]=1
      if ln "$dest" "$dest.prev.$$" 2>/dev/null; then PB_BAKS[i]="$dest.prev.$$"; fi
    fi
    PB_DONE=$((i + 1))
    if ! mv -f "${PB_TMPS[$i]}" "$dest"; then
      PB_DONE=$i
      rm -f "${PB_TMPS[$i]}"; [ -z "${PB_BAKS[$i]}" ] || rm -f "${PB_BAKS[$i]}"
      PB_BAKS[i]=""
      pb_abort_install
      pb_fail "could not install $dest. Put back: ${PB_RESTORED:-none}. Still the new release's file (could not be put back): ${PB_STILL:-none}. The record was removed, so the next run installs again; nothing is built"
      return 1
    fi
    pb_log "installed $dest"
    i=$((i + 1))
  done
  # Every rename is done. From here nothing is rolled back, so an interrupt while the kept old
  # files are removed cannot put back some tools and not others; it only removes what is left.
  PB_DONE=0
  i=0
  while [ "$i" -lt "${#PB_BAKS[@]}" ]; do [ -z "${PB_BAKS[$i]}" ] || rm -f "${PB_BAKS[$i]}"; i=$((i + 1)); done
  for dest in ${PB_DESTS[@]+"${PB_DESTS[@]}"}; do
    hash=$(pb_sha256 "$dest") && [ -n "$hash" ] \
      || { pb_fail "installed the tools but could not hash $dest, so no record was written; the next run installs them again"; PB_TMPS=() PB_DESTS=() PB_BAKS=() PB_HAD=() PB_DONE=0; return 1; }
    recs+=("$hash  $dest")
  done
  PB_TMPS=() PB_DESTS=() PB_BAKS=() PB_HAD=() PB_DONE=0
  tmp=""
  if mkdir -p "$(dirname "$rec")" && tmp=$(mktemp "$(dirname "$rec")/.prebuilt-tools.XXXXXX"); then
    PB_TMPS=("$tmp")
    { printf 'agent-kit-prebuilt-tools 1\ntag %s\ntarget %s\n' "$tag" "$target"; for line in ${recs[@]+"${recs[@]}"}; do printf '%s\n' "$line"; done; } > "$tmp"
    if mv -f "$tmp" "$rec"; then PB_TMPS=(); return 0; fi
  fi
  [ -z "$tmp" ] || rm -f "$tmp"
  PB_TMPS=()
  pb_fail "installed the tools but could not write $rec; the next run installs them again"
  return 1
}

# --- signals ------------------------------------------------------------------

# The caller's own INT and TERM handlers, kept in a file and put back afterwards. EXIT is not
# touched: a bundle run's EXIT trap that removes its stage still runs when this step exits on a
# signal.
pb_save_traps() { { trap -p INT; trap -p TERM; } > "$PB_WORK/traps"; }
pb_restore_traps() {
  trap - INT TERM
  # shellcheck disable=SC1090,SC1091
  if [ -s "$PB_WORK/traps" ]; then . "$PB_WORK/traps"; fi
}
pb_on_signal() {
  [ -z "$PB_CHILD" ] || pb_kill_tree "$PB_CHILD"
  pb_abort_install
  [ -z "$PB_STILL" ] || pb_fail "interrupted. Still the new release's file (could not be put back):$PB_STILL. The next run installs again"
  pb_cleanup
  exit 130
}

pb_cleanup() {
  if [ -n "$PB_WORK" ] && [ -d "$PB_WORK" ]; then rm -rf "$PB_WORK"; fi
  PB_WORK=""
}

# --- the entry point ---------------------------------------------------------

# A saved result is this setup run's only when the shell that made it (AGENT_KIT_PREBUILT_OWNER)
# is this process or one of its ancestors and it was made for this kit. A value left in the
# environment of some earlier run is neither.
pb_owner_is_ancestor() {
  local p=$$ n=0
  while [ -n "$p" ] && [ "$p" -gt 1 ] 2>/dev/null && [ "$n" -lt 30 ]; do
    [ "$p" = "$1" ] && return 0
    p=$(ps -o ppid= -p "$p" 2>/dev/null | tr -d ' ')
    n=$((n + 1))
  done
  return 1
}
pb_result_trusted() {
  [ -n "${AGENT_KIT_PREBUILT_RC:-}" ] && [ -n "${AGENT_KIT_PREBUILT_OWNER:-}" ] \
    && [ "${AGENT_KIT_PREBUILT_KIT:-}" = "$PB_KIT" ] && pb_owner_is_ancestor "$AGENT_KIT_PREBUILT_OWNER"
}
pb_forget_result() {
  unset AGENT_KIT_PREBUILT_RC AGENT_KIT_PREBUILT_TAG AGENT_KIT_PREBUILT_REASON AGENT_KIT_PREBUILT_PENDING \
    AGENT_KIT_PREBUILT_MODE AGENT_KIT_PREBUILT_OWNER AGENT_KIT_PREBUILT_KIT
}

PB_FRESH=0
# prebuilt_ensure [--check]: see the header for the result. It runs once per setup run: the result
# is exported, and a second call from an installer setup started repeats it without downloading
# anything. A result that did not come from this run is thrown away and the step runs.
prebuilt_ensure() {
  local check=0 rc target
  [ "${1:-}" = --check ] && check=1
  PB_FRESH=0
  if pb_result_trusted; then
    case "${AGENT_KIT_PREBUILT_RC}" in
      0) pb_log "the tools of release ${AGENT_KIT_PREBUILT_TAG:-?} are handled by this run's prebuilt step" ;;
      10) pb_log "building from source: ${AGENT_KIT_PREBUILT_REASON:-no release matches}" ;;
      *) pb_warn "the release's tools were not installed by this run's prebuilt step: ${AGENT_KIT_PREBUILT_REASON:-see above}" ;;
    esac
    return "${AGENT_KIT_PREBUILT_RC}"
  fi
  pb_forget_result
  PB_FRESH=1
  pb_decide
  if [ "$PB_MODE" = source ]; then
    rc=10
    if [ "$check" = 1 ]; then pb_log "would build the tools from source: $PB_REASON"
    else pb_log "building the tools from source: $PB_REASON"; fi
  elif [ "$PB_MODE" = missing-tag ]; then
    rc=1
    if [ "$check" = 1 ]; then pb_log "would stop, nothing built: $PB_REASON"; pb_warn "$PB_REASON"
    else pb_fail "$PB_REASON"; fi
  else
    target=$(pb_target)
    if pb_current "$PB_TAG" "$target"; then
      rc=0
      PB_REASON="the installed tools are release $PB_TAG and unchanged"
      pb_log "$PB_REASON; nothing downloaded"
    elif [ "$check" = 1 ]; then
      rc=0
      AGENT_KIT_PREBUILT_PENDING=1
      PB_REASON="the tools of release $PB_TAG are not installed yet"
      pb_log "would install the prebuilt tools of release $PB_TAG (${PB_ORIGIN}); nothing downloaded or built"
    else
      pb_log "installing the prebuilt tools of release $PB_TAG (${PB_ORIGIN})"
      if PB_WORK=$(mktemp -d "${TMPDIR:-/tmp}/agent-kit-prebuilt.XXXXXX"); then
        pb_save_traps
        trap pb_on_signal INT TERM
        if pb_fetch "$PB_TAG" "$target" && pb_install "$PB_TAG" "$target"; then
          rc=0
          PB_REASON="installed the tools of release $PB_TAG"
        else
          rc=1
          PB_REASON="release $PB_TAG could not be installed"
        fi
        pb_restore_traps
        pb_cleanup
      else
        pb_fail "could not make a temporary directory"
        rc=1
        PB_REASON="release $PB_TAG could not be installed"
      fi
    fi
  fi
  AGENT_KIT_PREBUILT_RC=$rc
  AGENT_KIT_PREBUILT_TAG=$PB_TAG
  AGENT_KIT_PREBUILT_REASON=$PB_REASON
  AGENT_KIT_PREBUILT_PENDING=${AGENT_KIT_PREBUILT_PENDING:-0}
  AGENT_KIT_PREBUILT_OWNER=$$
  AGENT_KIT_PREBUILT_KIT=$PB_KIT
  case "$rc" in
    0) AGENT_KIT_PREBUILT_MODE=release ;;
    10) AGENT_KIT_PREBUILT_MODE=source ;;
    *) AGENT_KIT_PREBUILT_MODE=failed ;;
  esac
  export AGENT_KIT_PREBUILT_RC AGENT_KIT_PREBUILT_TAG AGENT_KIT_PREBUILT_REASON AGENT_KIT_PREBUILT_PENDING \
    AGENT_KIT_PREBUILT_MODE AGENT_KIT_PREBUILT_OWNER AGENT_KIT_PREBUILT_KIT
  return "$rc"
}

# What an installer does first: prebuilt_gate LABEL CHECK TOOL...
# Returns 10 when the caller builds from source; otherwise the caller exits with the status
# (0: every named tool is installed from the release, or would be; 1: failed).
prebuilt_gate() {
  local label=$1 check=$2 tool dest pin rc=0 target
  shift 2
  local flag=""
  [ "$check" = 1 ] && flag=--check
  prebuilt_ensure $flag || rc=$?
  [ "$rc" = 10 ] && return 10
  [ "$rc" = 0 ] || { printf '%s: the release tools were not installed (the error is above) and nothing is built\n' "$label"; return 1; }
  if [ "$check" = 1 ] || [ "${AGENT_KIT_PREBUILT_PENDING:-0}" = 1 ]; then
    for tool in "$@"; do
      printf '%s: would use the prebuilt %s of release %s\n' "$label" "$tool" "$AGENT_KIT_PREBUILT_TAG"
    done
    return 0
  fi
  # A result that setup's step made earlier says the tools were installed; the files are checked
  # against the record all the same, so nothing that changed since reads as the release's.
  if [ "$PB_FRESH" = 0 ]; then
    target=$(pb_target) || target=""
    if ! pb_current "$AGENT_KIT_PREBUILT_TAG" "$target"; then
      printf '%s: the installed tools do not match the record of release %s; run setup again\n' "$label" "$AGENT_KIT_PREBUILT_TAG"
      return 1
    fi
  fi
  for tool in "$@"; do
    if ! dest=$(pb_dest_of "$tool"); then
      printf '%s: %s is not in the release tool list; nothing installed\n' "$label" "$tool"; return 1
    fi
    pin=$(pb_pin_file "$(pb_group_of "$tool")")
    if [ -n "$pin" ] && [ -e "$pin" ]; then printf '%s: %s is pinned by %s; left alone\n' "$label" "$tool" "$pin"; continue; fi
    if [ -x "$dest" ]; then printf '%s: %s is from release %s\n' "$label" "$dest" "$AGENT_KIT_PREBUILT_TAG"
    else printf '%s: %s is missing after the release install\n' "$label" "$dest"; return 1; fi
  done
  return 0
}

pb_group_of() {
  local binary package where
  while read -r binary package where; do
    [ "$binary" = "$1" ] && { printf '%s\n' "$where"; return 0; }
  done <<EOF
$(pb_tools)
EOF
  return 1
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  case "${1:-}" in
    "" | --check) ;;
    *) echo "usage: prebuilt-tools.sh [--check]" >&2; exit 2 ;;
  esac
  prebuilt_ensure "$@"
  exit $?
fi
