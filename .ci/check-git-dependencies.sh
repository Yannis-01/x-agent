#!/usr/bin/env bash
set -euo pipefail

manifest="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/Cargo.toml"
if (( $# == 0 )); then
    set -- cordis-rs codeagent-flaghub-sdk
fi
for package in "$@"; do
    repository="$(sed -n "s/^${package} = { git = \"\([^\"]*\)\".*/\1/p" "$manifest")"
    if [[ -z "$repository" ]]; then
        echo "Missing git dependency ${package} in Cargo.toml." >&2
        exit 1
    fi
    if ! git ls-remote --exit-code "$repository" HEAD >/dev/null; then
        echo "Cannot read ${package} at ${repository}. The build identity needs SSH read access." >&2
        exit 1
    fi
done
