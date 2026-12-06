#!/usr/bin/env bash
# Stage a local integration bundle. Print its new directory on stdout.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "Usage: $0 CORE_RELEASE_DIR TUI_RELEASE_DIR STAGING_PARENT" >&2
    exit 2
fi
core=$1
tui=$2
mkdir -p "$3"
parent=$(cd "$3" && pwd -P)
stage=$(mktemp -d "$parent/core-tui.XXXXXXXX")
# Only clean the directory allocated by this invocation.
trap 'rc=$?; if (( rc != 0 )); then rm -rf -- "$stage"; fi' EXIT
files=(bin/codeagent bin/tui/codeagent-tui)
sources=("$core/codeagent" "$tui/codeagent-tui")
bundle=macos-arm64
archive=codeagent-v2-tui-macos-arm64.zip
mkdir -p "$stage/$bundle/bin/tui"
for i in "${!files[@]}"; do
    src=${sources[$i]}
    if [[ ! -f "$src" || ! -x "$src" ]] || ! file -b "$src" | grep -q 'Mach-O.*executable'; then
        echo "Expected an executable Mach-O binary: $src" >&2
        exit 1
    fi
    lipo "$src" -verify_arch arm64
    install -m 755 "$src" "$stage/$bundle/${files[$i]}"
done
(
    cd "$stage/$bundle"
    zip -q "$stage/$archive" "${files[@]}"
    shasum -a 256 "${files[@]}" > "$stage/binaries.sha256"
)
unzip -qo "$stage/$archive" -d "$stage/unpacked"
(
    cd "$stage/unpacked"
    [[ -f bin/codeagent && ! -L bin/codeagent ]]
    shasum -a 256 -c "$stage/binaries.sha256" >&2
    for name in "${files[@]}"; do test -x "$name"; done
)
rm -r -- "$stage/unpacked"
(cd "$stage" && shasum -a 256 "$archive" > archive.sha256)
printf '%s\n' "$stage"
