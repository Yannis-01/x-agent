#!/usr/bin/env bash
# Test doubles for the CI SDK and external tools. Real Bash, process groups and
# child processes exercise the same branch lifetime as the Linux CI runner.
set -eu
barrier() {
    local phase=$1 child
    printf '%s\n' "$CARGO_MAKEFLAGS" > "$STATE/$phase.flags"
    printf '%s\n' "${CARGO_TARGET_DIR:-target}" > "$STATE/$phase.target"
    bash -c 'while [[ ! -e "$STATE/$1.release" ]]; do sleep 0.02; done' -- "$phase" &
    child=$!
    echo "$child" > "$STATE/$phase.pid"
    wait "$child"
}

case "${0##*/}" in
    runWithLog) shift 3; exec "$@" ;;
    saveReport) cat > "$STATE/report" ;;
    saveDist)
        [[ ! -e "$STATE/saveDist.fail" ]] || exit 53
        find "$@" -type f -print > "$STATE/dist"
        echo saved >> "$STATE/saveDist.calls"
        ;;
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
                dir="$dir/release"
                suffix=""
                ;;
            zigbuild) dir="$dir/aarch64-unknown-linux-gnu/release"; suffix="" ;;
            xwin) dir="$dir/x86_64-pc-windows-msvc/release"; suffix=".exe" ;;
            *) exit 92 ;;
        esac
        available_bins=(codeagent codeagent-core codeagent-server)
        requested_bins=()
        while (( $# )); do
            case "$1" in
                --workspace)
                    available_bins+=(codeagent-client codeagent-tui codeagent-plugin-pack
                                     codeagent-updater codeagent-launcher)
                    ;;
                --bin)
                    shift
                    requested_bins+=("$1")
                    ;;
            esac
            shift
        done
        phase=${CARGO_TARGET_DIR##*/}
        barrier "$phase"
        [[ ! -e "$STATE/$phase.fail" ]] || exit 47
        mkdir -p "$dir"
        for bin in "${available_bins[@]}"; do
            if (( ${#requested_bins[@]} )) && [[ " ${requested_bins[*]} " != *" $bin "* ]]; then
                continue
            fi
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
