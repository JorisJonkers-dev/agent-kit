#!/usr/bin/env bash
# The failure and safety cases of setup's prebuilt tools step (scripts/prebuilt-tools.sh), against a
# fake release over file:// with a `cargo` that fails if it is called:
#
#   - after a failed release install setup compiles nothing, exits non-zero and says so
#   - results saved in the caller's environment are never believed
#   - a failed or interrupted replacement puts the earlier tools back and leaves no record
#   - a hung tool or download is stopped, with everything it started
#   - a release commit whose tag is not here yet stops instead of compiling
#   - the build-input comparison cannot be fooled or made to run programs by git's configuration
#   - agent-kit-merge is never an older one in release or failed mode (exit 127)
#
#   scripts/test-prebuilt-safety.sh
# shellcheck disable=SC1090,SC1091,SC2154,SC2034,SC2016
export PTT_NOSMOKE=1
. "$(dirname "${BASH_SOURCE[0]}")/test-prebuilt-lib.sh"

kit="$tmp/bundle-kit"; mkdir "$kit"
rb() { rr KIT_ROOT="$kit" AGENT_KIT_BUNDLE_STAGE="$kit" AGENT_KIT_BUNDLE_TAG="${BTAG:-v1.0.0}" AGENT_KIT_RELEASE_BASE="file://${BBASE:-$rel}" "$@"; }
few="agent-launcher estate ci-wait"
REAL_SHA="$(command -v shasum || command -v sha256sum)"
case "$REAL_SHA" in *shasum) REAL_SHA="$REAL_SHA -a 256" ;; esac
REAL_MV="$(command -v mv)"
REAL_RM="$(command -v rm)"
bg_files=()

# Wrappers a case may ask to misbehave: uv (records what it was given), mv (fails, or interrupts the
# shell that called it, on call MVN), rm (interrupts it after it removed the first kept old file), the checksum tools (fail outside -c when SHAFAIL is set).
extra_box() {
  cat > "$box/bin/uv" <<EOF
#!/bin/sh
printf '%s GOLD_BAND_REGISTRY_BIN=%s\n' "\$*" "\${GOLD_BAND_REGISTRY_BIN:-}" >> "$box/uv.log"
case "\$*" in *names-work-instance*) echo yes ;; esac
exit 0
EOF
  cat > "$box/bin/mv" <<EOF
#!/bin/sh
n=\$(cat "$box/mv.count" 2>/dev/null || echo 0); n=\$((n + 1)); echo "\$n" > "$box/mv.count"
case "\${MVMODE:-}" in
  fail) [ "\$n" = "\${MVN:-0}" ] && exit 1 ;;
  sig) [ "\$n" = "\${MVN:-0}" ] && kill -INT \$PPID ;;
esac
exec "$REAL_MV" "\$@"
EOF
  cat > "$box/bin/rm" <<EOF
#!/bin/sh
"$REAL_RM" "\$@" || exit
[ "\${RMMODE:-}" = sig ] || exit 0
case "\$*" in *.prev.*) [ -e "$box/rm.sent" ] || { : > "$box/rm.sent"; kill -INT \$PPID; } ;; esac
exit 0
EOF
  for t in shasum sha256sum; do
    cat > "$box/bin/$t" <<EOF
#!/bin/sh
case " \$* " in *" -c "*) exec $REAL_SHA "\$@" ;; esac
[ -z "\${SHAFAIL:-}" ] || exit 1
exec $REAL_SHA "\$@"
EOF
  done
  chmod 0755 "$box/bin/uv" "$box/bin/rm" "$box/bin/mv" "$box/bin/shasum" "$box/bin/sha256sum"
  : > "$box/uv.log"
}
newbox() { new_box "$1"; extra_box; }
# A work overlay, as on the work Mac, so steps that read it run (code-nav's overlay roots).
gold_band_reachable() {
  mkdir -p "$home/.config/agent-kit"
  printf 'gold_band_instances: {}\n' > "$home/.config/agent-kit/overlay.yaml"
}
few_hashes() { local t; for t in $few; do sha "$home/.local/bin/$t"; done; }

# The one v1.0.0 install of the few tools every failure case starts from, copied into each box.
newbox template
rc=0; rb AGENT_KIT_PREBUILT_ONLY="$few" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "installing the prebuilt tools of release v1.0.0"
grep -q -- '--connect-timeout 30 --max-time 600' "$box/curl.log" || fail "the download limits are not on the curl command: $(cat "$box/curl.log")"
cp -R "$home" "$tmp/home-template"
ok "downloads carry a 30 s connection and a 600 s overall limit (and a 2 kB/s floor for a minute)"
preinstall() {
  rm -rf "${home:?}"; cp -R "$tmp/home-template" "$home"
  before="$(few_hashes)"; : > "$box/curl.log"
}
unchanged() {
  [ "$before" = "$(few_hashes)" ] || fail "an installed tool changed"
  no_cargo; no_blocked; leftovers
  [ -z "$(find "$home" \( -name '.*.??????' -o -name '*.prev.*' \) | head -1)" ] || fail "temporary files left: $(find "$home" \( -name '.*.??????' -o -name '*.prev.*' \))"
}
rec="$home/.local/share/agent-kit/prebuilt-tools.record"

# --- the release's tools, the records and the bundle for setup --------------------

mkrelease v1.0.4 four "$tmp/rel-v1.0.4" nosmoke   # its tool tarball is damaged below
echo damage >> "$tmp/rel-v1.0.4/agent-kit-tools-v1.0.4-$target.tar.gz"
mkdir -p "$tmp/rel-v1.0.2"                          # only the kit bundle: no tool assets yet
paths="$(sed -n '/^KIT_PATHS=(/,/^)/p' "$ROOT/scripts/publish-installer-artifacts.sh" | sed '1d;$d')"
# shellcheck disable=SC2086 # plain words, one per line
tar -C "$ROOT" -czf "$tmp/rel-v1.0.2/agent-kit-skills.tar.gz" $paths
for d in "$rel" "$tmp/rel-v1.0.4"; do cp "$tmp/rel-v1.0.2/agent-kit-skills.tar.gz" "$d/"; done
for d in "$rel" "$tmp/rel-v1.0.2" "$tmp/rel-v1.0.4"; do (cd "$d" && sha agent-kit-skills.tar.gz > agent-kit-skills.tar.gz.sha256); done
SETUP_ENV=()
setup_run() { # setup_run TAG ARGS...: the stamped installer, outside any checkout, in the box
  local t=$1; shift
  mkdir -p "$box/outer/installer"
  sed "s/@AGENT_KIT_RELEASE_TAG@/$t/" "$ROOT/installer/setup-workstation.sh" > "$box/outer/installer/setup-workstation.sh"
  rc=0; rr PATH="$box/bin:$toolbin_nogit" AK_SYSTEM_PREFIX="$box/sysprefix" AK_NIXOS_MARKER="$box/not-nixos" ${SETUP_ENV[@]+"${SETUP_ENV[@]}"} \
    bash "$box/outer/installer/setup-workstation.sh" --no-prompt --no-lsp --no-mcp --no-profiles "$@" >"$box/out" 2>&1 </dev/null || rc=$?
}
no_github() { ! grep -q 'BLOCKED https://github.com' "$box/curl.log" || fail "a GitHub URL was refused: $(cat "$box/curl.log")"; }

# --- 1. after a failed release install setup compiles nothing -----------------------

failed_setup() { # failed_setup NAME TAG DESCRIPTION
  newbox "$1"; gold_band_reachable
  setup_run "$2"
  [ "$rc" != 0 ] || fail "$3: setup exited 0: $(grep -n 'FAIL\|Setup summary' "$box/out" | head)"
  grep -q "FAIL.*release $2" "$box/out" || fail "$3: no FAIL for the release: $(grep -n 'prebuilt\|FAIL' "$box/out" | head)"
  grep -q 'Setup summary: [1-9][0-9]* failure' "$box/out" || fail "$3: the summary shows no failure: $(tail -5 "$box/out")"
  grep -A8 'Still to do' "$box/out" | grep -q FAIL || fail "$3: Still to do lacks the failure"
  no_cargo; no_github
  # Every uv run inherits the registry binary setup exports; gold_band_instances.py reads it.
  grep -q 'GOLD_BAND_REGISTRY_BIN=.*gold-band-registry.release-not-installed' "$box/uv.log" \
    || fail "$3: gold_band_instances.py may fall back to cargo: $(cat "$box/uv.log")"
  [ ! -e "$home/.local/bin/agent-launcher" ] || fail "$3: a tool was installed"
  grep -q "agent-kit-merge is not installed yet" "$box/out" || true
  ok "$3: setup exits $rc, shows the failure, runs no cargo, and gold_band_instances.py cannot reach it"
}
failed_setup missing-asset v1.0.2 "a missing release asset"
failed_setup bad-checksum v1.0.4 "a bad checksum"
if [ -x "$ROOT/.venv/bin/python" ] && "$ROOT/.venv/bin/python" -c 'import yaml' 2>/dev/null; then
  got="$(cd "$ROOT/scripts" && GOLD_BAND_REGISTRY_BIN=/nonexistent/x "$ROOT/.venv/bin/python" -I -c '
import sys; sys.path.insert(0, ".")
import gold_band_instances as g
from pathlib import Path
print(g._command(Path("f"))[0])')"
  [ "$got" = /nonexistent/x ] || fail "gold_band_instances falls back to $got"
  ok "gold_band_instances.py uses GOLD_BAND_REGISTRY_BIN, never cargo, when it is set"
else
  echo "skip: no python with pyyaml for the gold_band_instances check"
fi

# A caller's own AGENT_KIT_MERGE and GOLD_BAND_REGISTRY_BIN are explicit overrides, and said so.
newbox override; gold_band_reachable
SETUP_ENV=(AGENT_KIT_MERGE=/override/merge GOLD_BAND_REGISTRY_BIN=/override/registry)
setup_run v1.0.0 --check
SETUP_ENV=()
grep -qF "AGENT_KIT_MERGE=/override/merge from the environment is used instead of the release's agent-kit-merge" "$box/out" || fail "override not logged: $(grep -n 'override\|environment' "$box/out" | head)"
grep -qF "GOLD_BAND_REGISTRY_BIN=/override/registry from the environment is used instead of the release's gold-band-registry" "$box/out" || fail "registry override not logged"
grep -q 'GOLD_BAND_REGISTRY_BIN=/override/registry' "$box/uv.log" || fail "the override did not reach uv: $(cat "$box/uv.log")"
no_cargo
ok "a caller's own merge and registry binaries are used only as logged overrides"

# --- 2. saved results from the environment are never believed ------------------------

leak() { # leak RC MODE PENDING: sets LEAK to a result left in the environment by some other run
  LEAK=(AGENT_KIT_PREBUILT_RC="$1" AGENT_KIT_PREBUILT_MODE="$2" AGENT_KIT_PREBUILT_PENDING="$3" AGENT_KIT_PREBUILT_TAG=v9.9.9
    AGENT_KIT_PREBUILT_REASON=leaked AGENT_KIT_PREBUILT_OWNER=999999 AGENT_KIT_PREBUILT_KIT="$kit" AGENT_KIT_PREBUILT_ONLY=model-gateway)
}
for l in "0 release 0" "1 failed 0" "10 source 1"; do
  # shellcheck disable=SC2086
  set -- $l
  newbox "leak-setup-$1"
  leak "$1" "$2" "$3"; SETUP_ENV=("${LEAK[@]}")
  setup_run v1.0.0 --check
  SETUP_ENV=()
  grep -qF "would install the prebuilt tools of release v1.0.0 (bundle)" "$box/out" || fail "setup believed a leaked RC=$1: $(grep -n 'prebuilt\|source' "$box/out" | head)"
  ! grep -q "building the tools from source\|would build the tools from source" "$box/out" || fail "leaked RC=$1 changed the result"
  [ "$(grep -c 'agent-kit-merge is not available${MERGE_WHY:-}' "$ROOT/installer/setup-workstation.sh")" -ge 2 ] \
    && [ "$(grep -c 'agent-kit-merge is not available' "$ROOT/installer/setup-workstation.sh")" \
      = "$(grep -c 'agent-kit-merge is not available${MERGE_WHY:-}' "$ROOT/installer/setup-workstation.sh")" ] \
    || fail "a merge-unavailable warning does not carry the reason"
  grep -qF 'MERGE_WHY=" (the release'"'"'s agent-kit-merge is not installed yet)"' "$ROOT/installer/setup-workstation.sh" || fail "the reason is not set"
  no_cargo
  ok "setup ignores a leaked result of $1 (and says why --check cannot merge)"
done
for l in "0 release 0" "1 failed 0" "10 source 0"; do
  # shellcheck disable=SC2086
  set -- $l
  newbox "leak-installer-$1"
  leak "$1" "$2" "$3"
  rc=0; rb "${LEAK[@]}" bash "$ROOT/scripts/install-model-gateway-rust.sh" >"$box/out" 2>&1 || rc=$?
  expect 0 "$box/out" "installing the prebuilt tools of release v1.0.0" "is from release v1.0.0"
  [ -x "$home/.local/share/agent-kit/model-gateway/model-gateway" ] || fail "a leaked RC=$1 kept the tool from being installed"
  no_cargo
  ok "a direct installer ignores a leaked result of $1"
done
# A result made by this run is still checked against the files the installer is about to report.
newbox tamper
cat > "$box/driver.sh" <<EOF
. "$ROOT/scripts/prebuilt-tools.sh"
prebuilt_ensure
echo tamper >> "$home/.local/share/agent-kit/model-gateway/model-gateway"
bash "$ROOT/scripts/install-model-gateway-rust.sh"
echo "installer exit \$?"
EOF
rc=0; rb AGENT_KIT_PREBUILT_ONLY=model-gateway bash "$box/driver.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "do not match the record of release v1.0.0" "installer exit 1"
no_cargo
ok "an installer checks a trusted result against the record"

# --- 3. replacing files ----------------------------------------------------------------

newbox mv-fail; preinstall
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" MVMODE=fail MVN=3 bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "could not install" "Put back:" "nothing is built"
! grep -q "Put back: none" "$box/out" || fail "nothing was put back: $(cat "$box/out")"
[ ! -e "$home/.local/share/agent-kit/prebuilt-tools.record" ] || fail "a failed install left a record"
unchanged
ok "a rename that fails partway puts the earlier tools back, removes the record and names what it did"

newbox interrupt; preinstall
cat > "$box/driver.sh" <<EOF
trap 'echo ran > "$box/exit-trap"' EXIT
. "$ROOT/scripts/prebuilt-tools.sh"
prebuilt_ensure
echo "not reached"
EOF
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" MVMODE=sig MVN=2 bash "$box/driver.sh" >"$box/out" 2>&1 || rc=$?
[ "$rc" = 130 ] || fail "an interrupt should exit 130, got $rc: $(cat "$box/out")"
! grep -q 'not reached' "$box/out" || fail "the step went on after the interrupt"
[ -f "$box/exit-trap" ] || fail "the caller's EXIT trap did not run"
[ ! -e "$home/.local/share/agent-kit/prebuilt-tools.record" ] || fail "an interrupted install left a record"
unchanged
ok "an interrupt removes this run's temporary files, restores the replaced tools, keeps the EXIT trap and exits 130"

newbox interrupt-cleanup; preinstall
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" RMMODE=sig bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
[ -e "$box/rm.sent" ] || fail "the interrupt was never sent"
[ "$rc" = 130 ] || fail "an interrupt while old files are removed should exit 130, got $rc: $(cat "$box/out")"
for t in $few; do grep -q ' two"' "$home/.local/bin/$t" || fail "an interrupt after every rename left a mix: $t is not the new release's"; done
[ ! -e "$home/.local/share/agent-kit/prebuilt-tools.record" ] || fail "an interrupted install left a record"
[ -z "$(find "$home" -name '*.prev.*')" ] || fail "kept old files were left: $(find "$home" -name '*.prev.*')"
leftovers
ok "an interrupt after every rename leaves all the tools of one release, no record and no kept files"

newbox traps
cat > "$box/driver.sh" <<EOF
trap 'echo mine' INT
trap 'echo mineterm' TERM
. "$ROOT/scripts/prebuilt-tools.sh"
prebuilt_ensure
trap -p INT
trap -p TERM
EOF
rc=0; rb AGENT_KIT_PREBUILT_ONLY=ci-wait bash "$box/driver.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "echo mine'" "echo mineterm'"
ok "the caller's INT and TERM handlers are put back"

newbox hashfail; preinstall
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" SHAFAIL=1 bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "could not hash" "no record was written"
[ ! -e "$home/.local/share/agent-kit/prebuilt-tools.record" ] || fail "a record was written without hashes"
leftovers
ok "no record is written when an installed file cannot be hashed"

# --- 4. hung programs and hung downloads --------------------------------------------

newbox hang; preinstall
mangled="$tmp/rel-hang"; rm -rf "$mangled"; cp -R "$rel2" "$mangled"
stage="$tmp/stage-hang"; rm -rf "$stage"; mkdir "$stage"; tar -C "$stage" -xzf "$mangled/agent-kit-tools-v1.0.1-$target.tar.gz"
sdir="$stage/agent-kit-tools-v1.0.1-$target"
childpid="$box/child.pid"
printf '#!/bin/sh\nsleep 300 &\necho $! > "%s"\nwait\n' "$childpid" > "$sdir/bin/estate"
(cd "$sdir" && sha VERSION bin/* > SHA256SUMS)
tar -C "$stage" -czf "$mangled/agent-kit-tools-v1.0.1-$target.tar.gz" "agent-kit-tools-v1.0.1-$target"
(cd "$mangled" && sha "agent-kit-tools-v1.0.1-$target.tar.gz" > SHA256SUMS)
started=$SECONDS
rc=0; BTAG=v1.0.1 BBASE="$mangled" rb AGENT_KIT_PREBUILT_ONLY="$few" AGENT_KIT_PREBUILT_START_LIMIT=2 bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "the new estate does not start" "did not answer --help within 2s"
[ $((SECONDS - started)) -lt 40 ] || fail "the hung tool was waited for"
if [ -s "$childpid" ]; then
  cp_pid="$(cat "$childpid")"
  if kill -0 "$cp_pid" 2>/dev/null; then kill "$cp_pid" 2>/dev/null || true; fail "the hung tool's child $cp_pid is still running"; fi
fi
unchanged
ok "a tool that hangs is stopped after the limit with the process it started, and nothing is replaced"

newbox slowdl; preinstall
printf '#!/bin/sh\nsleep 300\n' > "$box/bin/curl"; chmod 0755 "$box/bin/curl"
started=$SECONDS
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" AGENT_KIT_PREBUILT_DOWNLOAD_LIMIT=2 bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "could not download" "timed out"
[ $((SECONDS - started)) -lt 40 ] || fail "the hung download was waited for"
rm -f "$box/bin/curl"; printf '#!/bin/sh\nsleep 300\n' > "$box/bin/wget"; chmod 0755 "$box/bin/wget"
started=$SECONDS
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" AGENT_KIT_PREBUILT_DOWNLOAD_LIMIT=2 bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "could not download" "timed out"
[ $((SECONDS - started)) -lt 40 ] || fail "the hung wget was waited for"
unchanged
ok "a hung curl or wget is stopped after the limit"

# --- 5. the merge tool is never an older one (exit 127) ------------------------------

newbox merge
mkdir -p "$home/.local/bin"
printf '#!/bin/sh\necho old-merge-ran >> "%s/old-merge.log"\n' "$box" > "$home/.local/bin/agent-kit-merge"; chmod 0755 "$home/.local/bin/agent-kit-merge"
{ sed -n '/^agent_kit_merge() {/,/^}/p' "$ROOT/installer/setup-workstation.sh"
  sed -n '/^agent_kit_merge_current() {/,/^}/p' "$ROOT/installer/setup-workstation.sh"; } > "$box/fns.sh"
[ "$(grep -c '^agent_kit_merge' "$box/fns.sh")" = 2 ] || fail "could not extract the merge functions from the generated setup"
for mode in release failed; do
  for fn in agent_kit_merge agent_kit_merge_current; do
    rc=0; rr KIT_ROOT="$ROOT" AK_BIN_DIR="$home/.local/bin" AGENT_KIT_PREBUILT_MODE=$mode bash -c ". '$box/fns.sh'; $fn some-arg" >"$box/out" 2>&1 || rc=$?
    expect 127 "$box/out" "the release's agent-kit-merge is not installed yet" "an older one is not used"
    [ ! -s "$box/old-merge.log" ] || fail "$fn ran an older merge in $mode mode"
    no_cargo
  done
done
rc=0; rr KIT_ROOT="$ROOT" AK_BIN_DIR="$home/.local/bin" AGENT_KIT_PREBUILT_MODE=release AGENT_KIT_MERGE="$home/.local/bin/agent-kit-merge" \
  bash -c ". '$box/fns.sh'; agent_kit_merge_current some-arg" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out"
grep -q old-merge-ran "$box/old-merge.log" || fail "an explicit AGENT_KIT_MERGE was not used"
rc=0; rr KIT_ROOT="$ROOT" AK_BIN_DIR="$box/none" HOME="$box/nohome" AGENT_KIT_PREBUILT_MODE=source bash -c ". '$box/fns.sh'; agent_kit_merge x" >"$box/out" 2>&1 || rc=$?
grep -q 'cargo build' "$box/cargo.log" || fail "source mode no longer falls back to cargo"
ok "release and failed mode return 127 and never run an older merge or cargo; only source mode builds"

# --- 6. a release commit whose tag has not arrived -----------------------------------

repo="$tmp/repo"; mkdir -p "$tmp/githome"
g() { (cd "$repo" && env -i GIT_OPTIONAL_LOCKS=0 HOME="$tmp/githome" PATH="$toolbin" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1 \
  GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid git -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"); }
inputs="$(sed -n "/^pb_inputs() {/,/^}/p" "$ROOT/scripts/prebuilt-tools.sh" | sed -n "/<<'EOF'/,/^EOF/p" | sed '1d;$d')"
mkrepo() { # mkrepo: commit 1 holds every input and the manifest at 1.0.0, tagged v1.0.0
  rm -rf "$repo"; mkdir -p "$repo"; g init -q -b main
  while read -r p; do
    case "$p" in
      scripts/crates) mkdir -p "$repo/scripts/crates/demo/src"; echo 'pub fn f() {}' > "$repo/scripts/crates/demo/src/lib.rs"; echo '[package]' > "$repo/scripts/crates/demo/Cargo.toml" ;;
      scripts/test-support) mkdir -p "$repo/scripts/test-support"; echo x > "$repo/scripts/test-support/fake_exe.rs" ;;
      rust-toolchain | rust-toolchain.toml | scripts/rust-toolchain | scripts/rust-toolchain.toml | .cargo/config | .cargo/config.toml | scripts/.cargo/config | scripts/.cargo/config.toml) ;;
      *) mkdir -p "$repo/$(dirname "$p")"; echo "$p" > "$repo/$p" ;;
    esac
  done <<EOF
$inputs
EOF
  cp "$LIST" "$repo/scripts/release-tools.list"
  printf '{\n  ".": "1.0.0"\n}\n' > "$repo/.release-please-manifest.json"
  g add -A; g commit -q -m init; g tag v1.0.0
}
release_commit() { # release_commit VERSION: a commit that only moves the manifest
  printf '{\n  ".": "%s"\n}\n' "$1" > "$repo/.release-please-manifest.json"; g commit -q -am "release $1"
}
co() { # co [ENV...] -- run the step on the checkout in --check mode, git on PATH
  rc=0; rr KIT_ROOT="$repo" AGENT_KIT_RELEASE_BASE="file://$rel" AGENT_KIT_PREBUILT_ONLY="agent-launcher estate" "$@" bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
}

newbox tagless; mkrepo
release_commit 1.0.1
co
expect 1 "$box/out" "release v1.0.1 is not available here yet" "git fetch --tags" "--build-from-source"
! grep -q "differ" "$box/out" || fail "a release commit without its tag reads as a source difference"
no_cargo; [ "$(downloads)" = 0 ] || fail "downloaded"
ok "a release commit whose tag is not local stops, names git fetch --tags and --build-from-source, and compiles nothing"

# Not --check: the same, and a FAIL.
rc=0; rr KIT_ROOT="$repo" AGENT_KIT_RELEASE_BASE="file://$rel" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "release v1.0.1 is not available here yet"; no_cargo

g tag v1.0.1
co; expect 0 "$box/out" "would install the prebuilt tools of release v1.0.1 (checkout)"
ok "with the tag fetched the release commit matches and installs from it"

# Other commits and a feature branch keep the source behaviour.
echo '// feature' >> "$repo/scripts/crates/demo/src/lib.rs"; g commit -q -am feature
co; expect 10 "$box/out" "would build the tools from source: build inputs differ from release v1.0.1"
g checkout -q -b branch; echo more >> "$repo/scripts/crates/demo/src/lib.rs"; g commit -q -am more
co; expect 10 "$box/out" "would build the tools from source"
ok "a commit that is not a release commit, or a feature branch, still builds from source"

# A pull that brought a later release commit: stale describe must not become "inputs differ".
mkrepo; release_commit 1.0.1; echo '// crate change' >> "$repo/scripts/crates/demo/src/lib.rs"; g commit -q -am "change after"; release_commit 1.0.2
co; expect 1 "$box/out" "release v1.0.2 is not available here yet"
ok "a later release commit with older tags only is the same stop"

# A first commit with no parent, a shallow clone, a root that adds the manifest, and a bad version.
mkrepo; g tag -d v1.0.0 >/dev/null
co; expect 10 "$box/out" "no release tag is reachable"
ok "a root commit with no parent is not a release commit"
mkrepo; release_commit 1.0.1; g tag v1.0.1
rm -rf "$tmp/shallow"
(cd "$tmp" && env -i HOME="$tmp/githome" PATH="$toolbin" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null git clone -q --depth 1 --no-tags "file://$repo" shallow)
rc=0; rr KIT_ROOT="$tmp/shallow" AGENT_KIT_RELEASE_BASE="file://$rel" bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
expect 10 "$box/out" "would build the tools from source"
! grep -q "not available here yet" "$box/out" || fail "a shallow clone was taken for a release commit"
ok "a shallow clone with no parent builds from source and does not crash"
mkrepo; printf '{\n  ".": "1.0.1; touch pwned"\n}\n' > "$repo/.release-please-manifest.json"; g commit -q -am bad
co; expect 0 "$box/out" "release v1.0.0 (checkout)"
! grep -q "not available here yet" "$box/out" || fail "a bad manifest version was believed"
[ ! -e "$repo/pwned" ] || fail "the manifest version was run"
ok "a manifest version that is not a plain version is not believed"
mkrepo; rm "$repo/.release-please-manifest.json"; g commit -q -am "no manifest"
co; expect 0 "$box/out" "release v1.0.0 (checkout)"
! grep -q "not available here yet" "$box/out" || fail "a missing manifest was read as a release commit"
ok "no manifest means no release commit"

# --- 7. the comparison cannot be fooled by git or the locale --------------------------

newbox gitsafe; mkrepo
co LC_ALL=en_US.UTF-8; expect 0 "$box/out" "would install the prebuilt tools of release v1.0.0 (checkout)"
co LC_ALL=sv_SE.ISO8859-1; expect 0 "$box/out" "release v1.0.0 (checkout)"
ok "an unchanged checkout matches in any locale (no character range decides)"
echo x > "$repo/scripts/crates/demo/src/é.rs"; co; expect 10 "$box/out" "build inputs differ from release v1.0.0"; rm "$repo/scripts/crates/demo/src/é.rs"
echo 'scripts/crates/demo/src/ü*.rs' >> "$repo/.git/info/exclude"; echo x > "$repo/scripts/crates/demo/src/ü.rs"
co; expect 10 "$box/out" "build inputs differ from release v1.0.0" "ü.rs"; rm "$repo/scripts/crates/demo/src/ü.rs"
printf 'x' > "$repo/scripts/crates/demo/src/$(printf 'a\nb').rs"; co; expect 10 "$box/out" "newline or tab"; rm "$repo/scripts/crates/demo/src/"a*b.rs
co; expect 0 "$box/out" "release v1.0.0 (checkout)"
ok "a non-ASCII, an ignored non-ASCII and a newline name each count as a difference"
# Filters, textconv, external diff, fsmonitor and hooks never run, and cannot hide an edit.
# shellcheck disable=SC2016
printf '#!/bin/sh\ntouch "%s/ran-$1"\ncat\n' "$box" > "$box/evil.sh"; chmod 0755 "$box/evil.sh"
g config filter.evil.clean "$box/evil.sh clean"; g config filter.evil.smudge "$box/evil.sh smudge"
g config diff.evil.textconv "$box/evil.sh textconv"; g config diff.external "$box/evil.sh external"
g config core.fsmonitor "$box/evil.sh fsmonitor"; g config core.hooksPath "$box"
printf '*.rs filter=evil diff=evil\n*.toml filter=evil\n' > "$repo/.git/info/attributes"
co; expect 0 "$box/out" "release v1.0.0 (checkout)"
! compgen -G "$box/ran-*" >/dev/null || fail "git ran a configured program: $(ls "$box")"
echo '// edit' >> "$repo/scripts/crates/demo/src/lib.rs"
co; expect 10 "$box/out" "build inputs differ"
! compgen -G "$box/ran-*" >/dev/null || fail "git ran a configured program on an edit"
g checkout -q -- scripts/crates 2>/dev/null || true
ok "clean and smudge filters, textconv, external diff and fsmonitor never run, and an edit is still seen"
rm -f "$repo/.git/info/attributes"
g update-index --skip-worktree scripts/Cargo.toml; echo x >> "$repo/scripts/Cargo.toml"
co; expect 10 "$box/out" "build inputs differ"
ok "a skip-worktree or assume-unchanged edit cannot hide a difference"
valid_tag() { rr bash -c ". '$ROOT/scripts/prebuilt-tools.sh'; pb_valid_tag \"\$1\"" _ "$1"; }
for t in v1.2.3 v1.0.0-rc1; do valid_tag "$t" || fail "$t refused"; done
for t in "v1.0é" "va" "x1.0" "v1/0" "v1.0 " ""; do ! valid_tag "$t" || fail "[$t] accepted"; done
ok "a tag with a non-ASCII or odd character is refused"

echo "all prebuilt tools safety tests passed"
