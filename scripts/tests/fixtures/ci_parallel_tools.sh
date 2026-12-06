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
        find "$@" \( -type f -o -type l \) -print > "$STATE/dist"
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
        binaries=()
        while (( $# )); do
            if [[ "$1" == -p ]]; then
                shift
                case "$1" in
                    codeagent-core) binaries+=(codeagent) ;;
                    codeagent-tui) binaries+=(codeagent-tui) ;;
                    core-sdk) binaries+=(codeagent-client) ;;
                    agent-client-tui) binaries+=(codeagent-tui) ;;
                    codeagent-plugin-extension-management) binaries+=(codeagent-plugin-pack) ;;
                    codeagent-plugin-updates-and-operations) binaries+=(codeagent-updater codeagent-launcher) ;;
                    *) exit 93 ;;
                esac
            fi
            shift
        done
        if (( ${#binaries[@]} == 0 )); then
            binaries=(codeagent codeagent-server)
        fi
        phase=${CARGO_TARGET_DIR##*/}
        if [[ $phase != tui ]]; then
            barrier "$phase"
            [[ ! -e "$STATE/$phase.fail" ]] || exit 47
        fi
        mkdir -p "$dir"
        for bin in "${binaries[@]}"; do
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
