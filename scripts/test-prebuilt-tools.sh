#!/usr/bin/env bash
# Tests setup's use of the release's prebuilt tools (scripts/prebuilt-tools.sh, the
# installers that read its result, scripts/release-binaries.sh and bootstrap's record)
# against a fake release over file://: no network, no real cargo, no real home. The failure and
# safety cases are in scripts/test-prebuilt-safety.sh.
#
#   scripts/test-prebuilt-tools.sh
#
# Every case runs under `env -i` with its own HOME, XDG directories, TMPDIR and a PATH of
# symlinks to a few system tools. `curl` is a wrapper that only lets file:// through and
# logs every call; `cargo` fails and logs unless a case asks for a fake build. A case that
# runs git does so in a repository it made, with no global or system git config.
# shellcheck disable=SC1090,SC1091,SC2154,SC2034
. "$(dirname "${BASH_SOURCE[0]}")/test-prebuilt-lib.sh"

# --- 1. the tarball's list is setup's list ------------------------------------

# Setup's own list: the registry's workspace_tools, the installers' tool names and code-nav.
setup_list() {
  {
    awk '/^workspace_tools:/ {on=1; next} on && /^[^ #]/ {on=0} on && /^  - name:/ {print $3}' "$ROOT/registry/estate-tooling.yaml"
    sed -n 's/^BINARIES=(\(.*\))$/\1/p' "$ROOT/scripts/install-workstation-rust.sh" | tr ' ' '\n'
    sed -n 's/^prebuilt_gate "[^"]*" "[^"]*" \(.*\) || rc=\$?$/\1/p' "$ROOT"/scripts/install-model-gateway-rust.sh \
      "$ROOT"/scripts/install-critique-rust.sh "$ROOT"/scripts/install-build-tracker-rust.sh | tr ' ' '\n'
    sed -n 's/^    install: .*install-workspace-tools.sh" \([a-z-]*\)'"'"'$/\1/p' "$ROOT/registry/estate-tooling.yaml"
    # The tools the generated setup script finds by name after the shared step (merge, instance checker).
    sed -n 's/.*pb_dest_of \([a-z-]*\).*/\1/p' "$ROOT/installer/setup-workstation.sh"
  } | grep -v '^$' | grep -v '"' | sort -u
}
want="$(binaries | sort -u)"; have="$(setup_list)"
[ "$want" = "$have" ] || fail "setup's tools differ from scripts/release-tools.list:
$(diff <(echo "$have") <(echo "$want") || true)"
ok "setup's list equals the release list ($(echo "$want" | wc -l | tr -d ' ') tools)"
tarlist="$(tar -tzf "$rel/$name.tar.gz" | sed -n "s|^$name/bin/\(.*\)\$|\1|p" | grep -v '^$' | sort)"
[ "$tarlist" = "$want" ] || fail "the tarball's tools differ from the list: $tarlist"
ok "the built tarball holds exactly the listed tools"
# Binary and package names against the crates themselves.
while read -r binary package where; do
  case "$binary" in ""|"#"*) continue ;; esac
  manifest="$ROOT/scripts/crates/$package/Cargo.toml"
  [ -f "$manifest" ] || fail "no crate $package for $binary"
  declared="$(awk '/^\[\[bin\]\]/ {b=1; next} b && /^name *=/ {gsub(/[" ]/, "", $0); sub(/name=/, "", $0); print; exit}' "$manifest")"
  [ "${declared:-$package}" = "$binary" ] || fail "crate $package builds ${declared:-$package}, the list says $binary"
  grep -q "\"crates/$package\"" "$ROOT/scripts/Cargo.toml" || fail "$package is not a workspace member"
done < "$LIST"
ok "every listed binary is what its crate builds"
# The list is in the kit bundle.
for f in scripts/prebuilt-tools.sh scripts/release-tools.list; do
  sed -n '/^KIT_PATHS=(/,/^)/p' "$ROOT/scripts/publish-installer-artifacts.sh" | grep -qx "  $f" || fail "$f is not in the kit bundle"
done
ok "the kit bundle ships the shared script and the list"
# No tool needs a C library, a build script or a link directive (the musl targets stay static).
! find "$ROOT/scripts/crates" -name build.rs -not -path '*/target/*' | grep -q . || fail "a crate has a build.rs"
! grep -rqE '^\s*(links|build)\s*=' "$ROOT"/scripts/crates/*/Cargo.toml || fail "a crate declares links or build"
! grep -E '^name = "(cc|openssl-sys|libz-sys|pkg-config|cmake|ring|zstd-sys|libgit2-sys|curl-sys)"' "$ROOT/scripts/Cargo.lock" || fail "the lockfile has a C-building dependency"
ok "no C dependency, build script or link directive in the workspace"

# --- 2. the build inputs are complete -----------------------------------------

# Every file a crate includes from outside scripts/ must be a listed input. Files that only a test
# module compiles (tests.rs, tests/) are skipped: a release build does not compile them.
inputs="$(sed -n "/^pb_inputs() {/,/^}/p" "$ROOT/scripts/prebuilt-tools.sh" | sed -n "/<<'EOF'/,/^EOF/p" | sed '1d;$d')"
covered() { # covered REPO_RELATIVE_PATH
  local p=$1 i
  while read -r i; do
    [ -n "$i" ] || continue
    case "$p" in "$i" | "$i"/*) return 0 ;; esac
  done <<EOF
$inputs
EOF
  return 1
}
norm() { # normalise a/b/../c without needing the path to exist
  local out=() part IFS=/
  for part in $1; do
    case "$part" in "" | .) ;; ..) [ "${#out[@]}" -eq 0 ] || unset 'out[${#out[@]}-1]' ;; *) out+=("$part") ;; esac
  done
  echo "${out[*]}"
}
refs=0
while IFS= read -r hit; do
  file=${hit%%:*}; rest=${hit#*:}; rest=${rest#*:}
  rel_dir="$(dirname "${file#"$ROOT"/}")"
  # The literal path inside the macro, possibly on the next lines when it is a concat!.
  lit="$(printf '%s\n' "$rest" | grep -o '"[^"]*\.\./[^"]*"' | head -1 | tr -d '"')" || true
  if [ -z "$lit" ]; then
    lit="$(grep -A4 -F "$rest" "$file" | grep -o '"[^"]*\.\./[^"]*"' | head -1 | tr -d '"')" || true
  fi
  [ -n "$lit" ] || continue
  case "$rest$(grep -A4 -F "$rest" "$file" | head -5)" in
    *CARGO_MANIFEST_DIR*) crate_dir="$(echo "${file#"$ROOT"/}" | sed -n 's|^\(scripts/crates/[^/]*\)/.*|\1|p')"; resolved="$(norm "$crate_dir/$lit")" ;;
    *) resolved="$(norm "$rel_dir/$lit")" ;;
  esac
  covered "$resolved" || fail "$file includes $resolved, which is not a build input in pb_inputs"
  refs=$((refs + 1))
done < <(grep -rnE 'include_(str|bytes)!|include!\(|#\[path *=' "$ROOT/scripts/crates" --include='*.rs' | grep -v '/target/' | grep -vE '^[^:]*(/tests\.rs|/tests/[^:]*|/[a-z_]*_tests\.rs):')
[ "$refs" -ge 4 ] || fail "found only $refs includes from outside scripts/, expected at least the known ones"
ok "every include from outside scripts/ ($refs found) is a build input"
for basic in scripts/crates/model-gateway/src/lib.rs scripts/Cargo.lock .cargo/config.toml; do covered "$basic" || fail "inputs miss $basic"; done
# The files a clean checkout cannot trust itself on are inputs: the manifest of every crate.
for c in "$ROOT"/scripts/crates/*/; do covered "scripts/crates/$(basename "$c")/Cargo.toml" || fail "$c is not covered"; done
ok "the workspace, lockfile, crates and config are inputs"

# --- 3. a release bundle installs its own release -----------------------------

kit="$tmp/bundle-kit"; mkdir "$kit"
# rb: run a command as setup does from release BTAG's kit bundle, whose assets are in BBASE.
rb() { rr KIT_ROOT="$kit" AGENT_KIT_BUNDLE_STAGE="$kit" AGENT_KIT_BUNDLE_TAG="${BTAG:-v1.0.0}" AGENT_KIT_RELEASE_BASE="file://${BBASE:-$rel}" "$@"; }

new_box bundle
rc=0; rb bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "installing the prebuilt tools of release v1.0.0"
no_cargo; no_blocked; leftovers
[ "$(downloads)" = 2 ] || fail "expected the sums and one tarball, got: $(cat "$box/curl.log")"
while read -r p; do [ -x "$p" ] || fail "not installed: $p"; done < <(installed_paths)
grep -q '^tag v1.0.0$' "$home/.local/share/agent-kit/prebuilt-tools.record" || fail "no record"
cp -R "$home" "$tmp/home-v1.0.0"
ok "a release bundle installs every tool of its own release, with no cargo, and cleans up"

# Already installed and unchanged: nothing is downloaded.
: > "$box/curl.log"
rc=0; rb bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "unchanged; nothing downloaded"
[ "$(downloads)" = 0 ] || fail "downloaded again: $(cat "$box/curl.log")"
# --check says what it would do, and changes and downloads nothing.
rc=0; rb bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "unchanged; nothing downloaded"
ok "an install that is current downloads nothing, under --check too"

# The record is checked against the files: one edited file, or one deleted, is not current.
# From here a few tools stand in for all of them (starting every stub is the slow part).
few="agent-launcher estate ci-wait"
echo extra >> "$home/.local/bin/ci-wait"
: > "$box/curl.log"
rc=0; rb AGENT_KIT_PREBUILT_ONLY="$few" bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "would install the prebuilt tools of release v1.0.0" "nothing downloaded or built"
[ "$(downloads)" = 0 ] || fail "--check downloaded"
grep -q extra "$home/.local/bin/ci-wait" || fail "--check changed a file"
rc=0; rb AGENT_KIT_PREBUILT_ONLY="$few" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "installing the prebuilt tools"
! grep -q extra "$home/.local/bin/ci-wait" || fail "an edited tool was not replaced"
rm "$home/.local/bin/estate"
rc=0; rb AGENT_KIT_PREBUILT_ONLY="$few" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "installed $home/.local/bin/estate"
ok "the record is checked against the real files"

# A newer release replaces them, from that release.
rc=0; BTAG=v1.0.1 BBASE="$rel2" rb AGENT_KIT_PREBUILT_ONLY="$few" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "release v1.0.1"
"$home/.local/bin/ci-wait" --help 2>&1 | grep -q two || fail "not replaced by v1.0.1"
grep -q '^tag v1.0.1$' "$home/.local/share/agent-kit/prebuilt-tools.record" || fail "record not updated"
ok "a bundle of another release installs that release"

# The same run, two callers: the installers read the first caller's result and download nothing.
new_box once
# What setup does: the shared step once, then each installer as a child of that shell.
cat > "$box/setup-like.sh" <<EOF
. "$ROOT/scripts/prebuilt-tools.sh"
prebuilt_ensure
for s in install-model-gateway-rust install-critique-rust install-build-tracker-rust install-workstation-rust; do
  bash "$ROOT/scripts/\$s.sh"
done
bash "$ROOT/scripts/install-workspace-tools.sh" agent-launcher code-nav estate
EOF
rc=0; rb AGENT_KIT_PREBUILT_ONLY="model-gateway critique agent-launcher build-tracker agent-kit-keys litellm-harness measure-litellm-budget workstation-kube code-nav estate" bash "$box/setup-like.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "model-gateway (rust): $home/.local/share/agent-kit/model-gateway/model-gateway is from release v1.0.0" \
  "critique runner (rust):" "build-tracker (rust):" "workstation tools (rust):" "workspace tools: $home/.local/bin/code-nav is from release v1.0.0"
[ "$(downloads)" = 2 ] || fail "one run, one download; got: $(cat "$box/curl.log")"
no_cargo; leftovers
ok "the installers use the one download of the run and run no cargo"

# cargo missing altogether: the same result.
new_box nocargo; rm "$box/bin/cargo"
rc=0; rb AGENT_KIT_PREBUILT_ONLY=model-gateway bash "$ROOT/scripts/install-model-gateway-rust.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "is from release v1.0.0"
ok "no cargo on PATH is no obstacle"

# A pin file keeps the node runner for its tool, and only that one.
new_box pin; mkdir -p "$home/.config/agent-kit"; : > "$home/.config/agent-kit/critique-node"
rc=0; rb AGENT_KIT_PREBUILT_ONLY="critique model-gateway" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "skipped critique, pinned by"
[ ! -e "$home/.local/share/agent-kit/critique/critique" ] || fail "a pinned tool was installed"
[ -x "$home/.local/share/agent-kit/model-gateway/model-gateway" ] || fail "an unpinned tool was skipped"
rc=0; rb AGENT_KIT_PREBUILT_ONLY="critique model-gateway" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "unchanged; nothing downloaded"
ok "pin files are honoured"

# --- 4. a bundle is never mistaken for a checkout, and the tag only counts there ---

new_box nostage
# AGENT_KIT_BUNDLE_TAG set in a directory that is not the bundle stage: ignored.
rc=0; rr KIT_ROOT="$kit" AGENT_KIT_BUNDLE_TAG=v1.0.0 AGENT_KIT_RELEASE_BASE="file://$rel" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 10 "$box/out" "building the tools from source: this is neither a release bundle nor a git checkout"
[ "$(downloads)" = 0 ] || fail "downloaded without a release"
ok "a bundle tag outside a bundle is ignored"

# --- 5. forced source, unsupported platform, no tag -----------------------------

new_box forced
rc=0; rb AGENT_KIT_BUILD_FROM_SOURCE=1 bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 10 "$box/out" "building the tools from source: a source build was asked for"
[ "$(downloads)" = 0 ] || fail "forced source build downloaded"
ok "a forced source build downloads nothing, even in a bundle"

new_box platform
printf '#!/bin/sh\necho FreeBSD\n' > "$box/bin/uname.new"; mv "$box/bin/uname.new" "$box/bin/uname"; chmod 0755 "$box/bin/uname"
rc=0; rb bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 10 "$box/out" "there are no prebuilt tools for this platform"
[ "$(downloads)" = 0 ] || fail "downloaded on an unsupported platform"
# The installers then build, when cargo is there, and say why.
rc=0; rb FAKE_CARGO=build KIT_ROOT="$ROOT" bash "$ROOT/scripts/install-model-gateway-rust.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "building the tools from source: there are no prebuilt tools for this platform" "installed $home/.local/share/agent-kit/model-gateway/model-gateway"
grep -q "cargo build" "$box/cargo.log" || fail "no source build on an unsupported platform"
# And skip when there is no cargo.
rm "$box/bin/cargo"; rm -rf "$home/.local"
rc=0; rb KIT_ROOT="$ROOT" bash "$ROOT/scripts/install-model-gateway-rust.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "building the tools from source" "cargo is not on PATH"
ok "an unsupported platform builds from source when cargo is there and says so"

new_box forced-installer
rc=0; rb AGENT_KIT_BUILD_FROM_SOURCE=1 FAKE_CARGO=build KIT_ROOT="$ROOT" bash "$ROOT/scripts/install-workspace-tools.sh" agent-launcher >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "a source build was asked for" "installed $home/.local/bin/agent-launcher"
grep -q "cargo build" "$box/cargo.log" || fail "forced source build did not build"
[ "$(downloads)" = 0 ] || fail "a forced source build downloaded"
ok "an installer builds when a source build is forced"

# --- 6. failures are failures, and never a source build ---------------------------

# preinstalled: a v1.0.0 install that every failing case must leave as it was.
preinstall() { # the v1.0.0 install, copied in from the one made earlier (a bundle install is slow to start 23 tools)
  rm -rf "$home"; cp -R "$tmp/home-v1.0.0" "$home"
  before="$(installed_hashes)"
  record_before="$(cat "$home/.local/share/agent-kit/prebuilt-tools.record")"
  : > "$box/curl.log"
}
unchanged() {
  [ "$before" = "$(installed_hashes)" ] || fail "an installed tool changed"
  [ "$record_before" = "$(cat "$home/.local/share/agent-kit/prebuilt-tools.record")" ] || fail "the record changed"
  no_cargo; no_blocked; leftovers
}
# A copy of the v1.0.1 release dir to mangle.
mangle() { # mangle NAME: copies release 1.0.1 to $tmp/mangled-NAME and sets $m
  m="$tmp/mangled-$1"; rm -rf "$m"; cp -R "$rel2" "$m"
}
retar() { # retar DIR STAGEDIR: re-pack STAGEDIR/<name> into DIR and rewrite its release sums
  local dir=$1 stage=$2 n=agent-kit-tools-v1.0.1-$target
  tar -C "$stage" -czf "$dir/$n.tar.gz" "$n"
  (cd "$dir" && sha "$n.tar.gz" > SHA256SUMS)
}
unpack() { # unpack DIR -> $stage/<name>
  stage="$tmp/stage-$$-$RANDOM"; mkdir -p "$stage"; tar -C "$stage" -xzf "$1/agent-kit-tools-v1.0.1-$target.tar.gz"
  sdir="$stage/agent-kit-tools-v1.0.1-$target"
}
attempt() { # attempt NAME DIR: install release v1.0.1 from DIR over the v1.0.0 install
    rc=0; BTAG=v1.0.1 BBASE="$2" rb bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
}

new_box missing; preinstall
mangle missing; rm "$m/agent-kit-tools-v1.0.1-$target.tar.gz"
attempt missing "$m"
expect 1 "$box/out" "could not download" "may not be published yet" "nothing is built"
unchanged
ok "a missing tarball is a failure that keeps the installed tools and builds nothing"

new_box nosums; preinstall
mangle nosums; rm "$m/SHA256SUMS"
attempt nosums "$m"
expect 1 "$box/out" "could not download" "SHA256SUMS"
unchanged
mangle nosums; : > "$m/SHA256SUMS"
attempt nosums "$m"
expect 1 "$box/out" "has no line for"
unchanged
ok "missing or incomplete SHA256SUMS is a failure"

new_box baddir; preinstall
attempt baddir "$tmp/no-such-release"
expect 1 "$box/out" "could not download"
unchanged
ok "a failed download is a failure"

new_box badsum; preinstall
mangle badsum; echo tamper >> "$m/agent-kit-tools-v1.0.1-$target.tar.gz"
attempt badsum "$m"
expect 1 "$box/out" "does not match its sha256" "nothing is built"
unchanged
ok "a checksum mismatch is an error, never a source build, and installs nothing"

new_box version; preinstall
mangle version; unpack "$m"; printf 'v9.9.9\n%s\n' "$target" > "$sdir/VERSION"; retar "$m" "$stage"
attempt version "$m"
expect 1 "$box/out" "is not release v1.0.1"
unchanged
new_box innersums; preinstall
mangle innersums; unpack "$m"; echo tamper >> "$sdir/bin/estate"; retar "$m" "$stage"
attempt innersums "$m"
expect 1 "$box/out" "own SHA256SUMS does not match"
unchanged
new_box missingtool; preinstall
mangle missingtool; unpack "$m"; rm "$sdir/bin/code-nav"; (cd "$sdir" && sha VERSION bin/* > SHA256SUMS); retar "$m" "$stage"
attempt missingtool "$m"
expect 1 "$box/out" "does not carry code-nav"
unchanged
new_box extrafile; preinstall
mangle extrafile; unpack "$m"; echo x > "$sdir/bin/unlisted"; retar "$m" "$stage"
attempt extrafile "$m"
expect 1 "$box/out" "holds files its SHA256SUMS does not list"
unchanged
ok "a wrong VERSION, inner checksums, a missing tool and an unlisted file are errors"

new_box nostart; preinstall
mangle nostart; unpack "$m"; printf '#!/bin/sh\nexit 0\n' > "$sdir/bin/workstation-kube"; (cd "$sdir" && sha VERSION bin/* > SHA256SUMS); retar "$m" "$stage"
attempt nostart "$m"
expect 1 "$box/out" "the new workstation-kube does not start"
unchanged
ok "one binary that does not start leaves every installed tool as it was"

# Unpacking is guarded: no path outside the staging directory, no links.
new_box tarslip; preinstall
mangle tarslip; unpack "$m"
tar -C "$stage" -cf "$tmp/slip.tar" "agent-kit-tools-v1.0.1-$target"
mkdir -p "$stage/sub"; echo x > "$stage/evil-file"
(cd "$stage/sub" && tar -rPf "$tmp/slip.tar" ../evil-file)
gzip -c "$tmp/slip.tar" > "$m/agent-kit-tools-v1.0.1-$target.tar.gz"
(cd "$m" && sha "agent-kit-tools-v1.0.1-$target.tar.gz" > SHA256SUMS)
attempt tarslip "$m"
expect 1 "$box/out" "outside"
unchanged
new_box tarlink; preinstall
mangle tarlink; unpack "$m"; ln -s ../VERSION "$sdir/bin/link-to-version"; (cd "$sdir" && sha VERSION bin/* > SHA256SUMS); retar "$m" "$stage"
attempt tarlink "$m"
expect 1 "$box/out" "a link or special file"
unchanged
new_box tarabs; preinstall
mangle tarabs; unpack "$m"
abs="$tmp/abs-member"; echo x > "$abs"
tar -czPf "$m/agent-kit-tools-v1.0.1-$target.tar.gz" "$abs" 2>/dev/null
(cd "$m" && sha "agent-kit-tools-v1.0.1-$target.tar.gz" > SHA256SUMS)
attempt tarabs "$m"
expect 1 "$box/out" "outside"
unchanged
ok "a tarball with a path outside its directory, an absolute path or a link is refused"

# --- 7. the installers on failure and under --check ---------------------------

new_box instfail; preinstall
rc=0; BTAG=v1.0.1 BBASE="$tmp/no-such-release" rb KIT_ROOT="$kit" bash "$ROOT/scripts/install-critique-rust.sh" >"$box/out" 2>&1 || rc=$?
expect 1 "$box/out" "could not download" "critique runner (rust): the release tools were not installed"
unchanged
ok "an installer reports a failed release as a failure"

new_box check
for s in install-model-gateway-rust install-critique-rust install-build-tracker-rust install-workstation-rust; do
    rc=0; rb bash "$ROOT/scripts/$s.sh" --check >"$box/out" 2>&1 || rc=$?
  expect 0 "$box/out" "would install the prebuilt tools of release v1.0.0" "would use the prebuilt"
done
rc=0; rb bash "$ROOT/scripts/install-workspace-tools.sh" --check agent-launcher code-nav >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "would use the prebuilt agent-launcher of release v1.0.0"
[ "$(downloads)" = 0 ] || fail "--check downloaded"
no_cargo; leftovers
[ ! -e "$home/.local" ] || fail "--check changed the home: $(find "$home" | head)"
ok "--check downloads, builds and changes nothing, and names the source"

# --- 8. a running binary is replaced safely --------------------------------------

new_box running
mkdir -p "$home/.local/bin"
printf '#!/bin/sh\nexec sleep 30\n' > "$home/.local/bin/agent-launcher"; chmod 0755 "$home/.local/bin/agent-launcher"
"$home/.local/bin/agent-launcher" & pid=$!; bg_pids+=("$pid")
sleep 1
rc=0; rb AGENT_KIT_PREBUILT_ONLY="agent-launcher ci-wait" bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "installed $home/.local/bin/agent-launcher"
kill -0 "$pid" 2>/dev/null || fail "the running tool was killed by the replacement"
"$home/.local/bin/agent-launcher" --help 2>&1 | grep -q 'usage: agent-launcher one' || fail "the new tool is not in place"
kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true
ok "a running binary keeps running while its file is replaced"

# --- 9. a checkout: the tag only counts when every input matches ----------------

if command -v git >/dev/null 2>&1; then
  repo="$tmp/repo"
  g() { (cd "$repo" && env -i GIT_OPTIONAL_LOCKS=0 HOME="$tmp/githome" PATH="$toolbin" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1 \
    GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid git -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"); }
  mkdir -p "$tmp/githome"
  mkrepo() {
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
    echo "docs" > "$repo/README.md"
    g add -A; g commit -q -m init; g tag v1.0.0
  }
  # rk: run a command on the checkout, whose release v1.0.0 is in $rel.
  rk() { rr KIT_ROOT="$repo" AGENT_KIT_RELEASE_BASE="file://$rel" "$@"; }
  co_run() { # co_run [args]: the prebuilt step on the checkout, with git on PATH
    rc=0; rk AGENT_KIT_PREBUILT_ONLY="agent-launcher model-gateway" bash "$ROOT/scripts/prebuilt-tools.sh" "$@" >"$box/out" 2>&1 || rc=$?
  }

  new_box checkout; mkrepo
  snap() { { g rev-parse HEAD; g for-each-ref; g status --porcelain; sha "$repo/.git/index" | awk '{print $1}'; ls "$repo/.git"; } 2>&1; }
  s1="$(snap)"
  co_run --check
  expect 0 "$box/out" "would install the prebuilt tools of release v1.0.0 (checkout)"
  [ "$s1" = "$(snap)" ] || fail "the check changed git state"
  co_run
  expect 0 "$box/out" "installing the prebuilt tools of release v1.0.0 (checkout)"
  [ -x "$home/.local/bin/agent-launcher" ] || fail "checkout install"
  [ "$s1" = "$(snap)" ] || fail "the install changed git state"
  no_cargo
  ok "a clean checkout at a release tag installs that release's tools and leaves git alone"

  # A commit after the tag that touches no input still matches.
  echo more >> "$repo/README.md"; g commit -q -am docs
  co_run --check; expect 0 "$box/out" "release v1.0.0 and unchanged"
  ok "later commits outside the build inputs still match the tag"

  differs() { # differs LABEL: the checkout must now build from source
    co_run --check
    expect 10 "$box/out" "would build the tools from source:"
    [ "$(downloads)" = 0 ] || fail "$1: downloaded"
  }
  : > "$box/curl.log"
  echo "// edit" >> "$repo/scripts/crates/demo/src/lib.rs"; differs "tracked source"
  grep -q "build inputs differ from release v1.0.0" "$box/out" || fail "reason: $(cat "$box/out")"
  g checkout -q -- scripts/crates
  echo "# edit" >> "$repo/scripts/Cargo.lock"; g add scripts/Cargo.lock; differs "staged lockfile"; g reset -q --hard
  echo '// new' > "$repo/scripts/crates/demo/src/extra.rs"; differs "untracked source"; rm "$repo/scripts/crates/demo/src/extra.rs"
  echo 'x' > "$repo/rust-toolchain.toml"; differs "untracked toolchain"; rm "$repo/rust-toolchain.toml"
  mkdir -p "$repo/.cargo"; echo x > "$repo/.cargo/config.toml"; differs "untracked cargo config"; rm -r "$repo/.cargo"
  echo '.cargo/' >> "$repo/.git/info/exclude"; mkdir -p "$repo/.cargo"; echo x > "$repo/.cargo/config.toml"; differs "ignored cargo config"; rm -r "$repo/.cargo"
  echo 'scripts/crates/demo/src/hidden.rs' >> "$repo/.git/info/exclude"; echo '//' > "$repo/scripts/crates/demo/src/hidden.rs"; differs "ignored source"; rm "$repo/scripts/crates/demo/src/hidden.rs"
  echo 'x' >> "$repo/scripts/release-binaries.sh"; differs "release build script"; g checkout -q -- scripts/release-binaries.sh
  echo 'x' >> "$repo/.github/workflows/release.yml"; differs "release workflow"; g checkout -q -- .github/workflows
  echo 'x' >> "$repo/scripts/release-tools.list"; differs "tool list"; g checkout -q -- scripts/release-tools.list
  for f in registry/litellm-tiers.json registry/generated/litellm/routes.json skills/workstation/critique/routing.json skills/workstation/model-gateway/defaults.json skills/workstation/model-gateway/guide-go.md skills/workstation/model-gateway/guide-python.md skills/workstation/model-gateway/guide-rust.md skills/workstation/model-gateway/guide-typescript.md docs/model-gateway/harness-matrix.json; do
    echo x >> "$repo/$f"; differs "$f"; g checkout -q -- "$f"
  done
  g update-index --assume-unchanged scripts/Cargo.toml; echo x >> "$repo/scripts/Cargo.toml"; differs "assume-unchanged"; g update-index --no-assume-unchanged scripts/Cargo.toml; g checkout -q -- scripts/Cargo.toml
  co_run --check; expect 0 "$box/out" "release v1.0.0 and unchanged"
  ok "a changed, staged, untracked or ignored build input, one outside scripts/, the release script, workflow or list each force a source build"

  # No proof, no match: the tag missing, git missing, not a checkout.
  g tag -d v1.0.0 >/dev/null
  co_run --check; expect 10 "$box/out" "no release tag is reachable from HEAD"
  g tag v1.0.0
  rc=0; rk AGENT_KIT_PREBUILT_ONLY="agent-launcher model-gateway" bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
  expect 0 "$box/out" "release v1.0.0 and unchanged"
  rc=0; rk PATH="$box/bin:$toolbin_nogit" bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
  expect 10 "$box/out" "git is not available"
  # A tag name that is not a release (no v + digit) is not used.
  g tag -d v1.0.0 >/dev/null; g tag nightly
  co_run --check; expect 10 "$box/out" "no release tag is reachable"
  g tag -d nightly >/dev/null; g tag v1.0.0
  # A subdirectory of some other repository is not a checkout of this kit.
  mkdir -p "$repo/inner"
    rc=0; rr KIT_ROOT="$repo/inner" PATH="$box/bin:$toolbin" bash "$ROOT/scripts/prebuilt-tools.sh" --check >"$box/out" 2>&1 || rc=$?
  expect 10 "$box/out" "neither a release bundle nor a git checkout"
  ok "a missing tag, a tag that is not a release, no git and no checkout all build from source"

  # A checkout that matches installs through the installer scripts as well, and a failing release does not build.
  new_box checkout-inst; mkrepo
    rc=0; rk AGENT_KIT_PREBUILT_ONLY=model-gateway bash "$ROOT/scripts/install-model-gateway-rust.sh" >"$box/out" 2>&1 || rc=$?
  expect 0 "$box/out" "is from release v1.0.0"; no_cargo
  new_box checkout-fail; mkrepo
    rc=0; rr KIT_ROOT="$repo" AGENT_KIT_RELEASE_BASE="file://$tmp/no-such-release" PATH="$box/bin:$toolbin" bash "$ROOT/scripts/install-model-gateway-rust.sh" >"$box/out" 2>&1 || rc=$?
  expect 1 "$box/out" "could not download" "nothing is built"; no_cargo
  ok "a matching checkout's installers use the release, and a missing release builds nothing"
else
  echo "skip checkout cases: git is not installed"
fi

# --- 11. setup itself, run from a release's kit bundle -------------------------------

# The bundle publish-installer-artifacts.sh stages, and the script stamped with the tag the way
# the release stamps it (a sed stands in for ci-helpers stamp-version), then run for real in the
# sandbox: its own HOME, a PATH of the sandbox tools only (no git, python, node, uv, claude, npm),
# a system prefix and a NixOS marker under the box, and a curl that serves only the fake release.
paths="$(sed -n '/^KIT_PATHS=(/,/^)/p' "$ROOT/scripts/publish-installer-artifacts.sh" | sed '1d;$d')"
# shellcheck disable=SC2086 # the paths are plain words, one per line
tar -C "$ROOT" -czf "$rel/agent-kit-skills.tar.gz" $paths
(cd "$rel" && sha agent-kit-skills.tar.gz > agent-kit-skills.tar.gz.sha256)
setup_run() { # setup_run TAG ARGS...: the stamped installer, outside any checkout
  local tag=$1; shift
  mkdir -p "$box/outer/installer"
  sed "s/@AGENT_KIT_RELEASE_TAG@/$tag/" "$ROOT/installer/setup-workstation.sh" > "$box/outer/installer/setup-workstation.sh"
  rc=0; rr PATH="$box/bin:$toolbin_nogit" AK_SYSTEM_PREFIX="$box/sysprefix" AK_NIXOS_MARKER="$box/not-nixos" \
    bash "$box/outer/installer/setup-workstation.sh" --no-prompt --no-lsp --no-mcp --no-profiles "$@" >"$box/out" 2>&1 </dev/null || rc=$?
}
new_box setup-check
setup_run v1.0.0 --check
grep -qF "would install the prebuilt tools of release v1.0.0 (bundle)" "$box/out" || fail "setup --check: $(grep -n 'prebuilt\|bundle' "$box/out" | head)"
[ "$(grep -c 'agent-kit-tools' "$box/curl.log")" = 0 ] || fail "setup --check downloaded the tools"
[ ! -e "$home/.local/bin/agent-launcher" ] || fail "setup --check installed a tool"
no_cargo; no_github
ok "setup --check from a bundle names the release and downloads nothing"

new_box setup-run
setup_run v1.0.0
grep -qF "installing the prebuilt tools of release v1.0.0 (bundle)" "$box/out" || fail "setup: $(grep -n 'prebuilt\|bundle' "$box/out" | head)"
while read -r p; do [ -x "$p" ] || fail "setup did not install $p"; done < <(installed_paths)
for want in "model-gateway (rust): $home/.local/share/agent-kit/model-gateway/model-gateway is from release v1.0.0" \
  "critique runner (rust): $home/.local/share/agent-kit/critique/critique is from release v1.0.0" \
  "build-tracker (rust): $home/.local/bin/build-tracker is from release v1.0.0" \
  "workstation tools (rust): $home/.local/share/agent-kit/bin/agent-kit-keys is from release v1.0.0" \
  "workspace tools: $home/.local/bin/agent-launcher is from release v1.0.0"; do
  grep -qF "$want" "$box/out" || fail "setup output lacks [$want]: $(grep -n 'rust)\|workspace tools\|prebuilt' "$box/out" | head -20)"
done
[ "$(grep -c 'agent-kit-tools-v1.0.0-.*tar.gz' "$box/curl.log")" = 1 ] || fail "the tools tarball was not downloaded exactly once: $(cat "$box/curl.log")"
no_cargo; no_github; leftovers
ok "setup from a bundle installs every tool of its own release, downloads once, runs no cargo, cleans up"
: > "$box/curl.log"
setup_run v1.0.0
grep -qF "nothing downloaded" "$box/out" || fail "setup, second run: $(grep -n 'prebuilt' "$box/out" | head)"
[ "$(grep -c 'agent-kit-tools' "$box/curl.log")" = 0 ] || fail "a second setup run downloaded the tools again"
no_cargo
ok "a second setup run finds the tools current and downloads none"

new_box setup-missing
mkdir -p "$tmp/rel-v1.0.2"; cp "$rel/agent-kit-skills.tar.gz" "$rel/agent-kit-skills.tar.gz.sha256" "$tmp/rel-v1.0.2/"
setup_run v1.0.2
grep -q 'FAIL.*release v1.0.2: could not download' "$box/out" || fail "setup, missing assets: $(grep -n 'prebuilt\|FAIL' "$box/out" | head)"
[ ! -e "$home/.local/bin/agent-launcher" ] || fail "a tool was installed without its release"
no_cargo
ok "setup reports a release whose assets are missing as a failure and builds nothing"

# --- 10. bootstrap and the record -------------------------------------------------

new_box bootstrap
rc=0; rr AGENT_KIT_TAG=v1.0.0 AGENT_KIT_RELEASE_BASE="file://$rel" AGENT_KIT_SKIP_SETUP=1 sh "$ROOT/scripts/bootstrap.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "installed $home/.local/share/agent-kit/bin/agent-kit-keys" "installed $home/.local/bin/code-nav" \
  "installed $home/.local/share/agent-kit/bin/measure-litellm-budget"
while read -r p; do [ -x "$p" ] || fail "bootstrap did not install $p"; done < <(installed_paths)
# Setup's step sees what bootstrap installed and downloads nothing.
: > "$box/curl.log"
rc=0; rb bash "$ROOT/scripts/prebuilt-tools.sh" >"$box/out" 2>&1 || rc=$?
expect 0 "$box/out" "unchanged; nothing downloaded"
[ "$(downloads)" = 0 ] || fail "downloaded after bootstrap"
ok "bootstrap installs every tool to its place and records it, so setup downloads nothing"

echo "all prebuilt tools tests passed"
