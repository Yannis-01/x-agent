#!/usr/bin/env bash
# Test doubles for the CI SDK and external tools. Real Bash, process groups and
# child processes exercise the same branch lifetime as the Linux CI runner.
set -eu
barrier() {
    local phase=$1 child
    bash -c 'while [[ ! -e "$STATE/$1.release" ]]; do sleep 0.02; done' -- "$phase" &
    child=$!
    echo "$child" > "$STATE/$phase.pid"
    wait "$child"
}

case "${0##*/}" in
    runWithLog) shift 3; exec "$@" ;;
    saveReport) cat > "$STATE/report" ;;
    saveDist) find "$@" -type f -printf '%f\n' > "$STATE/dist" ;;
    saveLogs)
        for path in "$@"; do
            if [[ -f "$path" ]]; then cp -- "$path" "$STATE/"; fi
        done
        ;;
    rustc) echo 'host: x86_64-unknown-linux-gnu' ;;
    cargo)
        dir=${CARGO_TARGET_DIR:-target}
        case "$1" in
            build)
                barrier build
                [[ ! -e "$STATE/build.fail" ]] || exit 47
                dir="$dir/release"
                suffix=""
                ;;
            zigbuild) dir="$dir/aarch64-unknown-linux-gnu/release"; suffix="" ;;
            xwin) dir="$dir/x86_64-pc-windows-msvc/release"; suffix=".exe" ;;
            *) exit 92 ;;
        esac
        mkdir -p "$dir"
        for bin in codeagent-core codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack; do
            echo fixture > "$dir/$bin$suffix"
            chmod +x "$dir/$bin$suffix"
        done
        ;;
    bot-gate)
        if [[ "$1" == run ]]; then
            barrier gate
            echo 'fixture BotGate diagnostics'
            [[ ! -e "$STATE/gate.fail" ]] || exit 17
        fi
        ;;
esac
